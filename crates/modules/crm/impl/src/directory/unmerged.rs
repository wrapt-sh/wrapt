//! The undo of a merge (ADR-0126 section 8, OD4 a, DR5c part 2): the CRM restores the rows its own
//! merge moved when the Directory undoes the merge, whoever started it.
//! * the held consumer `crm.directory_unmerged` of `directory.person.unmerged` and
//!   `directory.organization.unmerged`;
//! * the reconciler job `crm.directory_unmerged_reconcile`, which pages the Directory's undone
//!   merges ([`DirectoryReads::unmerges_since`]) from a stored watermark, so an undo whose event
//!   retention trimmed (`events.consumer_gap`) is applied all the same. It runs on a schedule and
//!   right after the CRM is enabled ([`request_directory_unmerged`]).
//!
//! Both are idempotent by `crm.merge_record.undone_at`, and a merge record the CRM never applied
//! is left alone. The restore itself is [`Service::apply_directory_unmerge`].

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::{
    DirectoryReads, EntityKind, EntityUnmergedV1, MergeWatermark, UnmergeMirror,
};
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};

use crate::service::{Service, unavailable};
use crate::{CrmDeps, LateCrm, SCHEMA};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const UNMERGED_CONSUMER: &str = "crm.directory_unmerged";
/// The reconciler's job kind and schedule name.
pub const UNMERGED_RECONCILE_KIND: &str = "crm.directory_unmerged_reconcile";

const TYPES: &[&str] = &[
    "directory.person.unmerged",
    "directory.organization.unmerged",
];

/// Records read from the Directory per batch.
const BATCH: usize = 100;
/// The row of `crm.directory_merged_state` the reconciler keeps its watermark in (the merge
/// reconciler's row is `reconcile`).
const STATE: &str = "unmerge";
/// How far behind its watermark a run starts again (a transaction that began before the last page
/// and committed after it is still seen; the restore is idempotent by `undone_at`).
const OVERLAP: Duration = Duration::from_secs(5 * 60);

/// A merge the Directory undid, as the CRM needs it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DirectoryUnmerge {
    pub(crate) record: Uuid,
    pub(crate) kind: EntityKind,
    pub(crate) loser: Uuid,
    pub(crate) survivor: Uuid,
}

// ----------------------------------------------------------------------------- the consumer

/// The `crm.directory_unmerged` consumer over the late-bound CRM handles. The composition holds it
/// while the CRM (its owner) or the Directory is not enabled, so its cursor stays and it catches
/// up on enable.
#[must_use]
pub fn directory_unmerged_consumer(late: LateCrm) -> ConsumerSpec {
    ConsumerSpec::new(
        UNMERGED_CONSUMER,
        EventFilter::Types(TYPES.to_vec()),
        Arc::new(Unmerged(late)),
    )
}

struct Unmerged(LateCrm);

fn retryable<T: std::fmt::Debug>(error: T) -> HandlerError {
    tracing::warn!(?error, "the crm directory unmerge consumer failed");
    HandlerError::retryable("the crm restore of an undone directory merge is unavailable")
}

impl EventHandler for Unmerged {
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
            let undone: EntityUnmergedV1 =
                serde_json::from_value(event.payload.clone()).map_err(|_| {
                    HandlerError::unsupported("the directory unmerge event is malformed")
                })?;
            let kind = if event.event_type == "directory.person.unmerged" {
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
            let mut tx = Tx::begin(cx.db(), SCHEMA, &ctx).await.map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            service
                .apply_directory_unmerge(
                    &mut tx,
                    &ctx,
                    DirectoryUnmerge {
                        record: undone.merge_record_id,
                        kind,
                        loser: undone.from_id,
                        survivor: undone.into_id,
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
pub struct DirectoryUnmergedProgress {
    /// Undone merges looked at.
    pub seen: u64,
    /// Merges whose rows this run restored.
    pub applied: u64,
}

/// Pages the Directory's undone merges and restores the ones the CRM has not. Cheap to clone.
#[derive(Clone)]
pub struct CrmDirectoryUnmerged {
    deps: CrmDeps,
    reads: Arc<dyn DirectoryReads>,
}

impl std::fmt::Debug for CrmDirectoryUnmerged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CrmDirectoryUnmerged")
            .finish_non_exhaustive()
    }
}

fn failed(error: impl std::fmt::Display) -> String {
    tracing::warn!(%error, "the crm directory unmerge reconciler failed a batch");
    "the restore of a batch of undone directory merges failed".to_owned()
}

impl CrmDirectoryUnmerged {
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

    /// Restores the rows of every merge the Directory undid since the stored watermark, `batch`
    /// records per transaction (0 means [`BATCH`]), and stores the new watermark with each batch.
    ///
    /// # Errors
    /// A storage or Directory failure, to retry; the batches committed before it stay.
    pub async fn run(&self, cx: &Ctx, batch: usize) -> Result<DirectoryUnmergedProgress, String> {
        let size = if batch == 0 { BATCH } else { batch };
        let limit = i64::try_from(size).map_err(failed)?;
        let mut progress = DirectoryUnmergedProgress::default();
        let mut after = self.watermark(cx).await?;
        loop {
            let page = self
                .reads
                .unmerges_since(cx, after, limit)
                .await
                .map_err(failed)?;
            let Some(last) = page.last().map(UnmergeMirror::watermark) else {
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

    /// One transaction: restores the rows of `page` and stores `last` as the watermark. A fence
    /// set by a purge in progress stops the run.
    async fn apply_page(
        &self,
        cx: &Ctx,
        page: &[UnmergeMirror],
        last: MergeWatermark,
    ) -> Result<u64, String> {
        let service = Service::new(self.deps.clone());
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        if crate::fence::is_set(&mut tx).await.map_err(failed)? {
            return Err("the crm purge fence is set".to_owned());
        }
        let mut applied = 0u64;
        for undone in page {
            let done = service
                .apply_directory_unmerge(
                    &mut tx,
                    cx,
                    DirectoryUnmerge {
                        record: undone.merge_record,
                        kind: undone.kind,
                        loser: undone.from_id,
                        survivor: undone.into_id,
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
    job: CrmDirectoryUnmerged,
}

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if cx.cancelled().is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let system = Ctx::system(UNMERGED_RECONCILE_KIND, self.job.deps.clock.clone());
            match self.job.run(&system, 0).await {
                Ok(p) => {
                    if p.applied > 0 {
                        tracing::info!(applied = p.applied, "crm restored undone directory merges");
                    }
                    Ok(())
                }
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `crm.directory_unmerged_reconcile` kind and its handler (idempotent; a retry continues
/// from the last committed watermark).
#[must_use]
pub fn directory_unmerged_reconcile_job(
    deps: CrmDeps,
    reads: Arc<dyn DirectoryReads>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: UNMERGED_RECONCILE_KIND,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Reconcile {
            job: CrmDirectoryUnmerged::new(deps, reads),
        }),
    )
}

/// Every five minutes. A missed fire runs once, a running job is not doubled.
#[must_use]
pub fn directory_unmerged_reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: UNMERGED_RECONCILE_KIND,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: UNMERGED_RECONCILE_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Asks for a reconciliation now: the composition calls it when the CRM is enabled, so undos made
/// while it was off (and whose events retention may have trimmed) are applied at once instead of
/// at the next scheduled run. The job stays held until the gate opens.
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_unmerged(
    deps: &CrmDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let jobs = deps.jobs.get().ok_or("the jobs are not bound")?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(failed)?;
    jobs.enqueue(
        &mut tx,
        JobDraft::new(UNMERGED_RECONCILE_KIND, &json!({}))
            .unique_key(&format!("unmerged:{started}")),
    )
    .await
    .map_err(|e| failed(unavailable(e)))?;
    tx.commit().await.map_err(failed)?;
    Ok(())
}
