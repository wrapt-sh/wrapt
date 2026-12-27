//! The merges the CRM did not start (ADR-0126 section 8, DR5b design D7).
//!
//! A merge of two people or organizations is the Directory's: it merges the `P`/`C` rows and
//! emits `directory.person.merged` or `directory.organization.merged`. When the CRM's own
//! endpoint starts it, the CRM moves its facets in the same transaction and records them in
//! `crm.merge_record` under the Directory's merge record id. When the Directory starts it (an
//! administrator merging a Web-only person into a CRM person), the CRM moves its facets from the
//! event, here:
//! * the held consumer `crm.directory_merged`;
//! * the reconciler job `crm.directory_merged_reconcile`, which pages the Directory's merge
//!   records from a stored watermark, so a merge whose event retention trimmed
//!   (`events.consumer_gap`) is applied all the same. It runs on a schedule and right after the
//!   CRM is enabled ([`request_directory_merged`]).
//!
//! Both are idempotent by the merge record id: a record that `crm.merge_record` has is skipped.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_crm_api::{MergeCompany, MergePerson, MergeSide, Origin};
use wrapt_db::Tx;
use wrapt_directory_api::{
    DirectoryReads, EntityKind, EntityMergedV1, MergeChoices, MergeMirror,
    MergeSide as DirectorySide, MergeWatermark,
};
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};

use crate::service::merge::Via;
use crate::service::{Failure, Service, unavailable};
use crate::{CrmDeps, LateCrm, SCHEMA, repo};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const MERGED_CONSUMER: &str = "crm.directory_merged";
/// The reconciler's job kind and schedule name.
pub const MERGED_RECONCILE_KIND: &str = "crm.directory_merged_reconcile";

const TYPES: &[&str] = &["directory.person.merged", "directory.organization.merged"];

/// Records read from the Directory per batch.
const BATCH: usize = 100;
/// The row of `crm.directory_merged_state` the reconciler keeps its watermark in.
const STATE: &str = "reconcile";
/// How far behind its watermark a run starts again (a transaction that began before the last page
/// and committed after it is still seen; the moves are idempotent by record id).
const OVERLAP: Duration = Duration::from_secs(5 * 60);

/// A merge the Directory performed, as the CRM needs it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DirectoryMerge {
    pub(crate) record: Uuid,
    pub(crate) kind: EntityKind,
    pub(crate) loser: Uuid,
    pub(crate) survivor: Uuid,
    /// Who merged, for the CRM's record (the moves run as the CRM's own system actor).
    pub(crate) actor: Uuid,
}

/// The field choices recorded with a Directory merge (`MergeChoices`, sides only); none when the
/// Directory holds no record or no choice.
fn directory_choices(found: Option<MergeMirror>) -> MergeChoices {
    found
        .and_then(|m| m.choices.get("directory").cloned())
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

/// The legacy `origin` of a row of `table`, `None` when the CRM holds none.
async fn origin_of(tx: &mut Tx, table: &'static str, id: Uuid) -> Result<Option<String>, Failure> {
    Ok(sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT origin FROM crm.{table} WHERE id = $1"
    )))
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?)
}

impl Service {
    /// Moves the CRM's facets for a merge the Directory performed and the CRM did not start: the
    /// moves of the CRM's own endpoint, by today's default rules (the survivor's deal stays, the
    /// loser's fields win only where the survivor has none), without the graph merge and the
    /// Directory call (the Directory did both). Returns whether it applied something: a record
    /// `crm.merge_record` already has, or a merge of rows the CRM does not hold or has already
    /// merged, is left as it is.
    pub(crate) async fn apply_directory_merge(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        reads: &dyn DirectoryReads,
        merge: DirectoryMerge,
    ) -> Result<bool, Failure> {
        sqlx::query("SET LOCAL statement_timeout = '60s'")
            .execute(&mut **tx)
            .await?;
        crate::service::merge::lock_merge_shared(tx).await?;
        // Serialized with the undo of this record; the undo state is read after the lock, so an
        // undo that committed first is seen (its CRM restore found nothing and ended).
        crate::service::merge::lock_merge_record(tx, merge.record).await?;
        let found = reads
            .merge_record(cx, merge.record)
            .await
            .map_err(unavailable)?;
        if found.as_ref().is_some_and(|m| m.undone_at.is_some()) {
            return Ok(false);
        }
        let done: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM crm.merge_record WHERE id = $1)")
                .bind(merge.record)
                .fetch_one(&mut **tx)
                .await?;
        if done {
            return Ok(false);
        }
        // The field choices the administrator made in the Directory (sides only): the CRM's
        // survivor takes the same, so its reverse write does not undo them.
        let choices = directory_choices(found);
        let ids = [merge.loser, merge.survivor];
        match merge.kind {
            EntityKind::Person => {
                sqlx::query("SELECT id FROM crm.person WHERE id = ANY($1) ORDER BY id FOR UPDATE")
                    .bind(ids.as_slice())
                    .fetch_all(&mut **tx)
                    .await?;
                self.adopt_survivor(tx, cx, merge).await?;
                let (Some(loser), Some(survivor)) = (
                    repo::read_person_raw(tx, merge.loser, true).await?,
                    repo::read_person_raw(tx, merge.survivor, true).await?,
                ) else {
                    return Ok(false);
                };
                if loser.status == "merged"
                    || survivor.status == "merged"
                    || repo::project_of(loser.project_id) != repo::project_of(survivor.project_id)
                {
                    return Ok(false);
                }
                let input = MergePerson {
                    into: survivor.key(),
                    fields: (choices.display_name == Some(DirectorySide::From))
                        .then(|| BTreeMap::from([("full_name".to_owned(), MergeSide::Loser)])),
                };
                self.merge_person_body(
                    tx,
                    cx,
                    loser,
                    survivor,
                    &input,
                    Via::Directory {
                        record: merge.record,
                        primary_email_from_loser: choices.primary_email
                            == Some(DirectorySide::From),
                    },
                )
                .await?;
            }
            EntityKind::Organization => {
                sqlx::query("SELECT id FROM crm.company WHERE id = ANY($1) ORDER BY id FOR UPDATE")
                    .bind(ids.as_slice())
                    .fetch_all(&mut **tx)
                    .await?;
                self.adopt_survivor(tx, cx, merge).await?;
                let (Some(loser), Some(survivor)) = (
                    repo::read_company_raw(tx, merge.loser, true).await?,
                    repo::read_company_raw(tx, merge.survivor, true).await?,
                ) else {
                    return Ok(false);
                };
                if loser.status == "merged"
                    || survivor.status == "merged"
                    || loser.deleted_at.is_some()
                    || survivor.deleted_at.is_some()
                    || repo::project_of(loser.project_id) != repo::project_of(survivor.project_id)
                {
                    return Ok(false);
                }
                let input = MergeCompany {
                    into: survivor.key(),
                    fields: (choices.name == Some(DirectorySide::From))
                        .then(|| BTreeMap::from([("name".to_owned(), MergeSide::Loser)])),
                    deal_survivors: None,
                };
                self.merge_company_body(
                    tx,
                    cx,
                    loser,
                    survivor,
                    &input,
                    Via::Directory {
                        record: merge.record,
                        primary_email_from_loser: false,
                    },
                )
                .await?;
            }
        }
        sqlx::query("UPDATE crm.merge_record SET actor = $2 WHERE id = $1")
            .bind(merge.record)
            .bind(merge.actor)
            .execute(&mut **tx)
            .await?;
        Ok(true)
    }

    /// A CRM facet exists only on an adopted record: when the loser is the CRM's and the survivor
    /// is a record the CRM has not adopted, the survivor is adopted first, with the loser's origin.
    async fn adopt_survivor(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        merge: DirectoryMerge,
    ) -> Result<(), Failure> {
        let table = match merge.kind {
            EntityKind::Person => "person",
            EntityKind::Organization => "company",
        };
        let (Some(loser), Some(survivor)) = (
            origin_of(tx, table, merge.loser).await?,
            origin_of(tx, table, merge.survivor).await?,
        ) else {
            return Ok(());
        };
        if survivor != repo::UNADOPTED_ORIGIN || loser == repo::UNADOPTED_ORIGIN {
            return Ok(());
        }
        let origin = Origin::parse(&loser).unwrap_or(Origin::Manual);
        match merge.kind {
            EntityKind::Person => {
                self.adopt_directory_person(tx, cx, merge.survivor, origin, true)
                    .await?;
            }
            EntityKind::Organization => {
                self.adopt_directory_company(tx, cx, merge.survivor, origin)
                    .await?;
            }
        }
        Ok(())
    }
}

// ----------------------------------------------------------------------------- the consumer

/// The `crm.directory_merged` consumer over the late-bound CRM handles. The composition holds it
/// while the CRM (its owner) or the Directory is not enabled, so its cursor stays and it catches
/// up on enable.
#[must_use]
pub fn directory_merged_consumer(late: LateCrm) -> ConsumerSpec {
    ConsumerSpec::new(
        MERGED_CONSUMER,
        EventFilter::Types(TYPES.to_vec()),
        Arc::new(Merged(late)),
    )
}

struct Merged(LateCrm);

fn retryable<T: std::fmt::Debug>(error: T) -> HandlerError {
    tracing::warn!(?error, "the crm directory merge consumer failed");
    HandlerError::retryable("the crm merge of a directory merge is unavailable")
}

impl EventHandler for Merged {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the directory event version is unknown",
                ));
            }
            let merged: EntityMergedV1 = serde_json::from_value(event.payload.clone())
                .map_err(|_| HandlerError::unsupported("the directory merge event is malformed"))?;
            let kind = if event.event_type == "directory.person.merged" {
                EntityKind::Person
            } else {
                EntityKind::Organization
            };
            let deps = self
                .0
                .deps()
                .ok_or_else(|| HandlerError::retryable("the crm is not wired yet"))?;
            let service = Service::new(deps.clone());
            let ctx = cx.ctx().clone();
            // A merge that is already undone is never applied (the CRM was off through both the
            // merge and its undo): the apply checks it under the merge record's lock.
            let reads =
                self.0.directory_reads().get().cloned().ok_or_else(|| {
                    HandlerError::retryable("the directory reads are not bound yet")
                })?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, &ctx).await.map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            service
                .apply_directory_merge(
                    &mut tx,
                    &ctx,
                    reads.as_ref(),
                    DirectoryMerge {
                        record: merged.merge_record_id,
                        kind,
                        loser: merged.from_id,
                        survivor: merged.into_id,
                        actor: event.actor.user_id().as_uuid(),
                    },
                )
                .await
                .map_err(retryable)?;
            tx.commit().await.map_err(retryable)?;
            Ok(())
        })
    }
}

// --------------------------------------------------------------------------- the reconciler

/// What a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryMergedProgress {
    /// Merge records looked at.
    pub seen: u64,
    /// Merges whose moves this run applied.
    pub applied: u64,
}

/// Pages the Directory's merge records and applies the moves of the ones the CRM has not. Cheap
/// to clone.
#[derive(Clone)]
pub struct CrmDirectoryMerged {
    deps: CrmDeps,
    reads: Arc<dyn DirectoryReads>,
}

impl std::fmt::Debug for CrmDirectoryMerged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrmDirectoryMerged").finish_non_exhaustive()
    }
}

fn failed(error: impl std::fmt::Display) -> String {
    tracing::warn!(%error, "the crm directory merge reconciler failed a batch");
    "the application of a batch of directory merges failed".to_owned()
}

impl CrmDirectoryMerged {
    /// A reconciler over the CRM's dependencies and the Directory's reads.
    #[must_use]
    pub const fn new(deps: CrmDeps, reads: Arc<dyn DirectoryReads>) -> Self {
        Self { deps, reads }
    }

    /// Reads the watermark, backed off by [`OVERLAP`].
    async fn watermark(&self, cx: &Ctx) -> Result<Option<MergeWatermark>, String> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        let row = sqlx::query(
            "SELECT after_at, after_id FROM crm.directory_merged_state WHERE name = $1",
        )
        .bind(STATE)
        .fetch_optional(&mut *tx)
        .await
        .map_err(failed)?;
        let _ = tx.rollback().await;
        let Some(row) = row else { return Ok(None) };
        let at: Option<wrapt_core::Timestamp> = row.try_get("after_at").map_err(failed)?;
        Ok(at.and_then(|at| {
            at.as_jiff()
                .checked_sub(jiff::SignedDuration::try_from(OVERLAP).ok()?)
                .ok()
                .map(|t| MergeWatermark {
                    at: wrapt_core::Timestamp::from_jiff(t),
                    id: Uuid::nil(),
                })
        }))
    }

    /// Applies the moves of every merge the Directory recorded since the stored watermark, `batch`
    /// records per transaction (0 means [`BATCH`]), and stores the new watermark with each batch.
    ///
    /// # Errors
    /// A storage or Directory failure, to retry; the batches committed before it stay.
    pub async fn run(&self, cx: &Ctx, batch: usize) -> Result<DirectoryMergedProgress, String> {
        let size = if batch == 0 { BATCH } else { batch };
        let limit = i64::try_from(size).map_err(failed)?;
        let mut progress = DirectoryMergedProgress::default();
        let mut after = self.watermark(cx).await?;
        loop {
            let page = self
                .reads
                .merges_since(cx, after, limit)
                .await
                .map_err(failed)?;
            let Some(last) = page.last().map(MergeMirror::watermark) else {
                return Ok(progress);
            };
            let applied = self.apply_page(cx, &page, last).await?;
            progress.seen += u64::try_from(page.len()).map_err(failed)?;
            progress.applied += applied;
            after = Some(last);
            if page.len() < size {
                return Ok(progress);
            }
        }
    }

    /// One transaction: applies the moves of `page` and stores `last` as the watermark. A fence
    /// set by a purge in progress stops the run.
    async fn apply_page(
        &self,
        cx: &Ctx,
        page: &[MergeMirror],
        last: MergeWatermark,
    ) -> Result<u64, String> {
        let service = Service::new(self.deps.clone());
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        if crate::fence::is_set(&mut tx).await.map_err(failed)? {
            return Err("the crm purge fence is set".to_owned());
        }
        let mut applied = 0u64;
        for merge in page {
            // Already undone: the CRM was off through the merge and its undo.
            if merge.undone_at.is_some() {
                continue;
            }
            let done = service
                .apply_directory_merge(
                    &mut tx,
                    cx,
                    self.reads.as_ref(),
                    DirectoryMerge {
                        record: merge.id,
                        actor: merge.actor,
                        kind: merge.entity,
                        loser: merge.from_id,
                        survivor: merge.into_id,
                    },
                )
                .await
                .map_err(|error| failed(format!("{error:?}")))?;
            applied += u64::from(done);
        }
        sqlx::query(
            "INSERT INTO crm.directory_merged_state (name, after_at, after_id) \
             VALUES ($1, $2, $3) ON CONFLICT (name) DO UPDATE SET \
             after_at = EXCLUDED.after_at, after_id = EXCLUDED.after_id, updated_at = now()",
        )
        .bind(STATE)
        .bind(last.at)
        .bind(last.id)
        .execute(&mut *tx)
        .await
        .map_err(failed)?;
        tx.commit().await.map_err(failed)?;
        Ok(applied)
    }
}

struct Reconcile {
    job: CrmDirectoryMerged,
}

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if cx.cancelled().is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let system = Ctx::system(MERGED_RECONCILE_KIND, self.job.deps.clock.clone());
            match self.job.run(&system, 0).await {
                Ok(p) => {
                    if p.applied > 0 {
                        tracing::info!(applied = p.applied, "crm applied directory merges");
                    }
                    Ok(())
                }
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `crm.directory_merged_reconcile` kind and its handler (idempotent; a retry continues from
/// the last committed watermark).
#[must_use]
pub fn directory_merged_reconcile_job(
    deps: CrmDeps,
    reads: Arc<dyn DirectoryReads>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: MERGED_RECONCILE_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Reconcile {
            job: CrmDirectoryMerged::new(deps, reads),
        }),
    )
}

/// Every five minutes. A missed fire runs once, a running job is not doubled.
#[must_use]
pub fn directory_merged_reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: MERGED_RECONCILE_KIND,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: MERGED_RECONCILE_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Asks for a reconciliation now: the composition calls it when the CRM is enabled, so merges
/// made while it was off (and whose events retention may have trimmed) are applied at once
/// instead of at the next scheduled run. The job stays held until the gate opens.
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_merged(
    deps: &CrmDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let jobs = deps.jobs.get().ok_or("the jobs are not bound")?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(failed)?;
    jobs.enqueue(
        &mut tx,
        JobDraft::new(MERGED_RECONCILE_KIND, &json!({})).unique_key(&format!("merged:{started}")),
    )
    .await
    .map_err(|e| failed(unavailable(e)))?;
    tx.commit().await.map_err(failed)?;
    Ok(())
}
