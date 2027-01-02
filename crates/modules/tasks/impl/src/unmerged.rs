//! The undo of a merge (ADR-0126 section 8, OD4 a, DR5c part 2): Tasks puts back the fields its
//! own re-point moved when the Directory undoes the merge.
//! * the held consumer `tasks.directory_unmerged` of `directory.person.unmerged` and
//!   `directory.organization.unmerged`;
//! * the reconciler job `tasks.directory_unmerged_reconcile`, which pages the Directory's
//!   undone merges ([`DirectoryReads::unmerges_since`]) from a stored watermark
//!   (`tasks.directory_merged_state`, row `unmerge`), so an undo whose event retention trimmed
//!   (`events.consumer_gap`) is applied all the same. It runs on a schedule and right after
//!   Tasks is enabled ([`request_directory_unmerged`]).
//!
//! Both are idempotent by `tasks.merge_move.undone_at`. The restore itself is
//! [`super::unmerge_restore::apply`]; a merge's re-point pages and its undo take the same
//! advisory lock ([`lock_merge`]), so an undo never runs against a page in flight.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::{
    DirectoryError, DirectoryReads, EntityUnmergedV1, MergeWatermark, UnmergeMirror,
};
use wrapt_events::{ConsumerSpec, Event, EventFilter, EventHandler, HandlerCtx, HandlerError};
use wrapt_jobs::{
    JobCtx, JobDraft, JobError, JobHandler, JobSpec, LateJobs, Misfire, Overlap, StaticSchedule,
};

use crate::crm_merged::automation_ctx;
use crate::service::{Failure, Service};
use crate::unmerge_restore;
use crate::{LateTasks, SCHEMA, TasksDeps};

/// The consumer's name, as listed in the composition pins and `processed_event`.
pub const DIRECTORY_UNMERGED_CONSUMER: &str = "tasks.directory_unmerged";
/// The reconciler's job kind and schedule name.
pub const DIRECTORY_UNMERGED_RECONCILE: &str = "tasks.directory_unmerged_reconcile";

const TYPES: &[&str] = &[
    "directory.person.unmerged",
    "directory.organization.unmerged",
];

/// Records read from the Directory per batch.
const BATCH: usize = 100;
/// The row of `tasks.directory_merged_state` the reconciler keeps its watermark in (the merge
/// reconciler's row is `reconcile`).
const STATE: &str = "unmerge";
/// How far behind its watermark a run starts again (a transaction that began before the last page
/// and committed after it is still seen; the restore is idempotent by `undone_at`).
const OVERLAP: Duration = Duration::from_secs(5 * 60);

/// A merge the Directory undid, as Tasks needs it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DirectoryUnmerge {
    pub(crate) record: Uuid,
}

/// Takes the advisory lock of a merge record for the rest of the transaction: the merge's pages and
/// its undo never run at the same time.
pub(crate) async fn lock_merge(tx: &mut Tx, record: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("tasks.merge_move:{record}"))
        .execute(&mut **tx)
        .await?;
    Ok(())
}

// ----------------------------------------------------------------------------- the consumer

/// The `tasks.directory_unmerged` consumer over the late-bound Tasks handles. The
/// composition holds it while Tasks (its owner) or the Directory is not enabled, so its cursor
/// stays and it catches up on enable.
#[must_use]
pub fn directory_unmerged_consumer(late: LateTasks) -> ConsumerSpec {
    ConsumerSpec::new(
        DIRECTORY_UNMERGED_CONSUMER,
        EventFilter::Types(TYPES.to_vec()),
        Arc::new(Unmerged(late)),
    )
}

struct Unmerged(LateTasks);

fn retryable<T: std::fmt::Debug>(error: T) -> HandlerError {
    tracing::warn!(?error, "the tasks directory unmerge consumer failed");
    HandlerError::retryable("the tasks restore of an undone directory merge is unavailable")
}

impl EventHandler for Unmerged {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a Event,
    ) -> BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            if !TYPES.contains(&event.event_type.as_str()) {
                return Ok(());
            }
            if !event.known {
                return Err(HandlerError::unsupported(
                    "the directory event version is unknown",
                ));
            }
            let undone: EntityUnmergedV1 =
                serde_json::from_value(event.payload.clone()).map_err(|_| {
                    HandlerError::unsupported("the directory unmerge event is malformed")
                })?;
            let deps = self
                .0
                .get()
                .ok_or_else(|| HandlerError::retryable("tasks are not wired yet"))?;
            let ctx = automation_ctx(
                DIRECTORY_UNMERGED_CONSUMER,
                cx.ctx().clock().clone(),
                Some(cx.ctx().correlation_id()),
            )?;
            let mut tx = Tx::begin(cx.db(), SCHEMA, &ctx).await.map_err(retryable)?;
            if !crate::fence::dedupe(&mut tx, cx.consumer(), event.id)
                .await
                .map_err(retryable)?
            {
                tx.commit().await.map_err(retryable)?;
                return Ok(());
            }
            let service = Service::new(deps.clone());
            Box::pin(unmerge_restore::apply(
                &service,
                &mut tx,
                &ctx,
                Some(event.id.as_uuid()),
                DirectoryUnmerge {
                    record: undone.merge_record_id,
                },
            ))
            .await
            .map_err(|e| retryable(format!("{e:?}")))?;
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
    /// Merges whose rows this run restored or listed as kept.
    pub applied: u64,
}

/// Pages the Directory's undone merges and restores the ones Tasks has not. Cheap to clone.
#[derive(Clone)]
pub struct DirectoryUnmergedReconciler {
    deps: TasksDeps,
    reads: Arc<dyn DirectoryReads>,
}

impl std::fmt::Debug for DirectoryUnmergedReconciler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryUnmergedReconciler")
            .finish_non_exhaustive()
    }
}

fn failed(error: impl std::fmt::Display) -> String {
    tracing::warn!(%error, "the tasks directory unmerge reconciler failed a batch");
    "the restore of a batch of undone directory merges failed".to_owned()
}

impl DirectoryUnmergedReconciler {
    /// A reconciler over Tasks' dependencies and the Directory's reads.
    #[must_use]
    pub const fn new(deps: TasksDeps, reads: Arc<dyn DirectoryReads>) -> Self {
        Self { deps, reads }
    }

    /// Reads the watermark, backed off by [`OVERLAP`].
    async fn watermark(&self, cx: &Ctx) -> Result<Option<MergeWatermark>, String> {
        // fence-ok: a read of the reconciler's own cursor.
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        let row = sqlx::query(
            "SELECT after_at, after_id FROM tasks.directory_merged_state WHERE name = $1",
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
            let page = match self.reads.unmerges_since(cx, after, limit).await {
                Ok(page) => page,
                // The plugin with the contacts is not there or off: the next run asks again.
                Err(DirectoryError::Unavailable) => return Ok(progress),
                Err(error) => return Err(failed(error)),
            };
            let Some(last) = page.last().map(UnmergeMirror::watermark) else {
                return Ok(progress);
            };
            let applied = Box::pin(self.apply_page(cx, &page, last)).await?;
            progress.seen += u64::try_from(page.len()).map_err(failed)?;
            progress.applied += applied;
            after = Some(last);
            if page.len() < size {
                return Ok(progress);
            }
        }
    }

    /// One transaction: restores the rows of `page` and stores `last` as the watermark. A purge
    /// fence in progress stops the run.
    async fn apply_page(
        &self,
        cx: &Ctx,
        page: &[UnmergeMirror],
        last: MergeWatermark,
    ) -> Result<u64, String> {
        let service = Service::new(self.deps.clone());
        let mut tx = match service.begin(cx).await {
            Ok(tx) => tx,
            Err(Failure::Fenced) => return Err("the tasks purge fence is set".to_owned()),
            Err(error) => return Err(failed(format!("{error:?}"))),
        };
        let mut applied = 0u64;
        for undone in page {
            let done = Box::pin(unmerge_restore::apply(
                &service,
                &mut tx,
                cx,
                None,
                DirectoryUnmerge {
                    record: undone.merge_record,
                },
            ))
            .await
            .map_err(|error: Failure| failed(format!("{error:?}")))?;
            applied += u64::from(done);
        }
        sqlx::query(
            "INSERT INTO tasks.directory_merged_state (name, after_at, after_id) \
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
    job: DirectoryUnmergedReconciler,
}

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if cx.cancelled().is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let Ok(system) = automation_ctx(
                DIRECTORY_UNMERGED_RECONCILE,
                self.job.deps.clock.clone(),
                None,
            ) else {
                return Err(JobError::retryable("the unmerge context is invalid"));
            };
            match Box::pin(self.job.run(&system, 0)).await {
                Ok(p) => {
                    if p.applied > 0 {
                        tracing::info!(
                            applied = p.applied,
                            "tasks restored undone directory merges"
                        );
                    }
                    Ok(())
                }
                // A purge is running: the work ends without a write and without a retry.
                Err(message) if message.contains("fence") => Err(JobError::Cancelled),
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `tasks.directory_unmerged_reconcile` kind and its handler (idempotent; a retry continues
/// from the last committed watermark).
#[must_use]
pub fn directory_unmerged_reconcile_job(
    deps: TasksDeps,
    reads: Arc<dyn DirectoryReads>,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: DIRECTORY_UNMERGED_RECONCILE,
            queue: "maintenance",
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(Reconcile {
            job: DirectoryUnmergedReconciler::new(deps, reads),
        }),
    )
}

/// Every five minutes. A missed fire runs once, a running job is not doubled.
#[must_use]
pub fn directory_unmerged_reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: DIRECTORY_UNMERGED_RECONCILE,
        cron: "*/5 * * * *",
        timezone: "UTC",
        kind: DIRECTORY_UNMERGED_RECONCILE,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// Asks for a reconciliation now: the composition calls it when Tasks is enabled, so undos made
/// while it was off (and whose events retention may have trimmed) are applied at once instead of
/// at the next scheduled run. The job stays held until the gate opens.
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_unmerged(
    deps: &TasksDeps,
    jobs: &LateJobs,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let jobs = jobs.get().ok_or("the jobs are not bound")?;
    let service = Service::new(deps.clone());
    let mut tx = service
        .begin(cx)
        .await
        .map_err(|e| failed(format!("{e:?}")))?;
    jobs.enqueue(
        &mut tx,
        JobDraft::new(DIRECTORY_UNMERGED_RECONCILE, &json!({}))
            .unique_key(&format!("unmerged:{started}")),
    )
    .await
    .map_err(failed)?;
    tx.commit().await.map_err(failed)?;
    Ok(())
}
