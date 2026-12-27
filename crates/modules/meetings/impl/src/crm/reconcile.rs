//! The reconciler of the merges the Directory performed (ADR-0126 section 8, DR5b): the job
//! `meetings.directory_merged_reconcile` pages `DirectoryReads::merges_since` from a stored
//! watermark (`meetings.directory_merged_state`) and, for every merge that still has rows under
//! the loser's key, queues the same re-point job the `meetings.crm_merged` consumer queues. A
//! merge whose events retention trimmed past the consumer's cursor (`events.consumer_gap`) is
//! applied all the same. It runs on a schedule and right after Meetings is enabled
//! ([`request_directory_merged`]); the job is held while Meetings or the Directory is off.
//!
//! The re-point is idempotent by the merge record id (a second queueing finds nothing under the
//! old key and logs nothing).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::{DirectoryReads, EntityKind, MergeMirror, MergeWatermark};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule,
};

use super::merged::{Args, CRM_MERGED_KIND, Kind};
use crate::SCHEMA;
use crate::deps::MeetingsDeps;

/// The reconciler's job kind and schedule name.
pub const DIRECTORY_MERGED_RECONCILE: &str = "meetings.directory_merged_reconcile";

/// Records read from the Directory per batch.
const BATCH: usize = 100;
/// The row of `meetings.directory_merged_state` the reconciler keeps its watermark in.
const STATE: &str = "reconcile";
/// How far behind its watermark a run starts again (a merge committed after a page was read is
/// still seen; the re-point is idempotent by record id).
const OVERLAP: Duration = Duration::from_secs(5 * 60);

/// What a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryMergedProgress {
    /// Merge records looked at.
    pub seen: u64,
    /// Merges that still had rows under the loser's key, whose re-point job was queued.
    pub applied: u64,
}

/// Pages the Directory's merge records and queues the re-point of the ones Meetings has not
/// applied. Cheap to clone.
#[derive(Clone)]
pub struct DirectoryMergedReconciler {
    deps: MeetingsDeps,
    reads: Arc<dyn DirectoryReads>,
}

impl std::fmt::Debug for DirectoryMergedReconciler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryMergedReconciler")
            .finish_non_exhaustive()
    }
}

fn failed(error: impl std::fmt::Display) -> String {
    tracing::warn!(%error, "the meetings directory merge reconciler failed a batch");
    "the application of a batch of directory merges failed".to_owned()
}

impl DirectoryMergedReconciler {
    /// A reconciler over Meetings' dependencies and the Directory's reads.
    #[must_use]
    pub const fn new(deps: MeetingsDeps, reads: Arc<dyn DirectoryReads>) -> Self {
        Self { deps, reads }
    }

    /// Reads the watermark, backed off by [`OVERLAP`].
    async fn watermark(&self, cx: &Ctx) -> Result<Option<MergeWatermark>, String> {
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        let row = sqlx::query(
            "SELECT after_at, after_id FROM meetings.directory_merged_state WHERE name = $1",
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

    /// Queues the re-point of every merge the Directory recorded since the stored watermark that
    /// still has rows under the loser's key, `batch` records per transaction (0 means [`BATCH`]),
    /// and stores the new watermark with each batch.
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

    /// The re-point a merge needs: the keys of its two records from their numbers in the
    /// Directory (`None` when either is not there).
    async fn args_of(&self, cx: &Ctx, merge: &MergeMirror) -> Result<Option<Args>, String> {
        let ids = [merge.from_id, merge.into_id];
        let (kind, keys): (Kind, Vec<(Uuid, String)>) = match merge.entity {
            EntityKind::Person => (
                Kind::Person,
                self.reads
                    .people(cx, &ids)
                    .await
                    .map_err(failed)?
                    .iter()
                    .map(|p| (p.row.id, format!("P-{}", p.row.number)))
                    .collect(),
            ),
            EntityKind::Organization => (
                Kind::Company,
                self.reads
                    .organizations(cx, &ids)
                    .await
                    .map_err(failed)?
                    .iter()
                    .map(|o| (o.row.id, format!("C-{}", o.row.number)))
                    .collect(),
            ),
        };
        let key = |id: Uuid| keys.iter().find(|(i, _)| *i == id).map(|(_, k)| k.clone());
        let (Some(from), Some(into)) = (key(merge.from_id), key(merge.into_id)) else {
            return Ok(None);
        };
        Ok(Some(Args::of_merge(
            kind,
            merge.id,
            (merge.from_id, from),
            (merge.into_id, into),
        )))
    }

    /// One transaction: queues the re-point of the merges of `page` that still have rows under the
    /// loser's key and stores `last` as the watermark. A purge fence in progress stops the run.
    async fn apply_page(
        &self,
        cx: &Ctx,
        page: &[MergeMirror],
        last: MergeWatermark,
    ) -> Result<u64, String> {
        let mut todo = Vec::new();
        for merge in page {
            // Already undone: Meetings was off through the merge and its undo.
            if merge.undone_at.is_some() {
                continue;
            }
            if let Some(args) = self.args_of(cx, merge).await? {
                todo.push(args);
            }
        }
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| "the jobs handle is not bound yet".to_owned())?;
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        crate::fence::ensure_open(&mut tx)
            .await
            .map_err(|_| "the meetings purge fence is set".to_owned())?;
        let mut applied = 0u64;
        for args in todo {
            let pending: bool = match args.kind {
                Kind::Person => sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM meetings.participant WHERE person_ref = $1)",
                )
                .bind(&args.from_ref)
                .fetch_one(&mut *tx)
                .await
                .map_err(failed)?,
                Kind::Company => sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM meetings.meeting_company \
                     WHERE company_ref = $1 OR company_id = $2)",
                )
                .bind(&args.from_ref)
                .bind(args.from_id)
                .fetch_one(&mut *tx)
                .await
                .map_err(failed)?,
            };
            if !pending {
                continue;
            }
            let record = args.merge_record.unwrap_or_default();
            jobs.enqueue(
                &mut tx,
                JobDraft::new(CRM_MERGED_KIND, &args)
                    .unique_key(&format!("crm_merged:{record}:reconcile")),
            )
            .await
            .map_err(failed)?;
            applied += 1;
        }
        sqlx::query(
            "INSERT INTO meetings.directory_merged_state (name, after_at, after_id) \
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
    job: DirectoryMergedReconciler,
}

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if cx.cancelled().is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let system = Ctx::system(DIRECTORY_MERGED_RECONCILE, self.job.deps.clock.clone());
            match self.job.run(&system, 0).await {
                Ok(p) => {
                    if p.applied > 0 {
                        tracing::info!(applied = p.applied, "meetings queued directory merges");
                    }
                    Ok(())
                }
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `meetings.directory_merged_reconcile` kind and its handler (idempotent; a retry continues
/// from the last committed watermark).
#[must_use]
pub fn directory_merged_reconcile_job(
    deps: MeetingsDeps,
    reads: Arc<dyn DirectoryReads>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DIRECTORY_MERGED_RECONCILE,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Reconcile {
            job: DirectoryMergedReconciler::new(deps, reads),
        }),
    )
}

/// Every five minutes. A missed fire runs once, a running job is not doubled.
#[must_use]
pub fn directory_merged_reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DIRECTORY_MERGED_RECONCILE,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: DIRECTORY_MERGED_RECONCILE,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Asks for a reconciliation now: the composition calls it when Meetings is enabled, so merges
/// made while it was off (and whose events retention may have trimmed) are applied at once
/// instead of at the next scheduled run. The job stays held until the gate opens.
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_merged(
    deps: &MeetingsDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let jobs = deps.jobs.get().ok_or("the jobs are not bound")?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(failed)?;
    jobs.enqueue(
        &mut tx,
        JobDraft::new(DIRECTORY_MERGED_RECONCILE, &json!({}))
            .unique_key(&format!("merged:{started}")),
    )
    .await
    .map_err(failed)?;
    tx.commit().await.map_err(failed)?;
    Ok(())
}
