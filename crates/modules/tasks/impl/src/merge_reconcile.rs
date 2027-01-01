//! The reconciler of the person and organization merges the Directory performed (ADR-0126
//! section 8, DR5b): the job `tasks.directory_merged_reconcile` pages
//! `DirectoryReads::merges_since` from a stored watermark (`tasks.directory_merged_state`) and
//! applies, for every person and organization merge, what the consumer `tasks.crm_merged` would
//! have: the ref-typed custom fields that still hold the loser's key move to the survivor. A merge
//! whose events retention trimmed past the consumer's cursor (`events.consumer_gap`) is applied
//! all the same. It runs on a schedule; the job is held while Tasks or the Directory is off. Tasks
//! does not require the Directory (ADR-0126 section 2): without it the job is held and no
//! Directory event arrives.
//!
//! The deal-backed `source_ref`s are not touched here: the CRM moves its deals after the
//! Directory's merge and tells Tasks through `crm.company.merged`. The moves are idempotent (a
//! field that no longer holds the loser's key is not changed and not logged again).

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_directory_api::{
    DirectoryError, DirectoryReads, EntityKind, MergeMirror, MergeWatermark,
};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;
use crate::TasksDeps;
use crate::crm_merged::{Repoint, apply_repoint, automation_ctx};
use crate::service::{Failure, Service};

/// The reconciler's job kind and schedule name.
pub const DIRECTORY_MERGED_RECONCILE: &str = "tasks.directory_merged_reconcile";

/// Records read from the Directory per batch.
const BATCH: usize = 100;
/// The row of `tasks.directory_merged_state` the reconciler keeps its watermark in.
const STATE: &str = "reconcile";
/// How far behind its watermark a run starts again (the moves are idempotent).
const OVERLAP: Duration = Duration::from_secs(5 * 60);

/// What a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryMergedProgress {
    /// Merge records looked at.
    pub seen: u64,
    /// Merges that still had tasks naming the loser, whose fields this run moved.
    pub applied: u64,
}

/// Pages the Directory's merge records and applies the moves Tasks has not applied. Cheap to
/// clone.
#[derive(Clone)]
pub struct DirectoryMergedReconciler {
    deps: TasksDeps,
    reads: Arc<dyn DirectoryReads>,
}

impl std::fmt::Debug for DirectoryMergedReconciler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryMergedReconciler")
            .finish_non_exhaustive()
    }
}

fn failed(error: impl std::fmt::Debug) -> String {
    tracing::warn!(
        ?error,
        "the tasks directory merge reconciler failed a batch"
    );
    "the application of a batch of directory merges failed".to_owned()
}

impl DirectoryMergedReconciler {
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
            let page = match self.reads.merges_since(cx, after, limit).await {
                Ok(page) => page,
                // The plugin with the contacts is not there or off: the next run asks again.
                Err(DirectoryError::Unavailable) => return Ok(progress),
                Err(error) => return Err(failed(error)),
            };
            let Some(last) = page.last().map(MergeMirror::watermark) else {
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

    /// The keys of the two records of a merge, from their numbers in the Directory.
    async fn keys(
        &self,
        cx: &Ctx,
        merge: &MergeMirror,
    ) -> Result<Option<(String, String)>, String> {
        let ids = [merge.from_id, merge.into_id];
        let keys: Vec<(Uuid, String)> = match merge.entity {
            EntityKind::Person => self
                .reads
                .people(cx, &ids)
                .await
                .map_err(failed)?
                .iter()
                .map(|p| (p.row.id, format!("P-{}", p.row.number)))
                .collect(),
            EntityKind::Organization => self
                .reads
                .organizations(cx, &ids)
                .await
                .map_err(failed)?
                .iter()
                .map(|o| (o.row.id, format!("C-{}", o.row.number)))
                .collect(),
        };
        let key = |id: Uuid| keys.iter().find(|(i, _)| *i == id).map(|(_, k)| k.clone());
        Ok(key(merge.from_id).zip(key(merge.into_id)))
    }

    /// One transaction: applies the moves of the merges of `page` and stores `last` as the
    /// watermark. A fence set by a purge in progress stops the run.
    async fn apply_page(
        &self,
        cx: &Ctx,
        page: &[MergeMirror],
        last: MergeWatermark,
    ) -> Result<u64, String> {
        let mut merges = Vec::new();
        for merge in page {
            if let Some((from, into)) = self.keys(cx, merge).await? {
                merges.push(Repoint {
                    record: merge.id,
                    fields: vec![(from, into)],
                    sources: Vec::new(),
                });
            }
        }
        let service = Service::new(self.deps.clone());
        let mut tx = match service.begin(cx).await {
            Ok(tx) => tx,
            Err(Failure::Fenced) => return Err("the tasks purge fence is set".to_owned()),
            Err(error) => return Err(failed(error)),
        };
        let mut applied = 0u64;
        for merge in &merges {
            let changed = apply_repoint(&service, &mut tx, cx, None, merge)
                .await
                .map_err(failed)?;
            applied += u64::from(changed > 0);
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
    job: DirectoryMergedReconciler,
}

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            if cx.cancelled().is_cancelled() {
                return Err(JobError::Cancelled);
            }
            let Ok(system) = automation_ctx(
                DIRECTORY_MERGED_RECONCILE,
                self.job.deps.clock.clone(),
                None,
            ) else {
                return Err(JobError::retryable("the merge context is invalid"));
            };
            match Box::pin(self.job.run(&system, 0)).await {
                Ok(p) => {
                    if p.applied > 0 {
                        tracing::info!(applied = p.applied, "tasks applied directory merges");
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

/// The `tasks.directory_merged_reconcile` kind and its handler (idempotent; a retry continues
/// from the last committed watermark).
#[must_use]
pub fn directory_merged_reconcile_job(
    deps: TasksDeps,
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
