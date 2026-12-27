//! The reconciler of the person merges the Directory performed (ADR-0126 section 8, DR5b): the job
//! `campaigns.directory_merged_reconcile` pages `DirectoryReads::merges_since` from a stored
//! watermark (`campaigns.directory_merged_state`) and applies, for every person merge, what the
//! consumers `campaigns.merged` and `campaigns.partner_merge` would have: the loser's lead links
//! move, the durable redirect is recorded, the loser's partners move to the survivor. A merge whose
//! events retention trimmed past the consumers' cursors (`events.consumer_gap`) is applied all the
//! same. It runs on a schedule and right after Campaigns is enabled ([`request_directory_merged`]);
//! the job is held while Campaigns or the Directory is off.
//!
//! The moves are idempotent by the merge record id, so a pass over a merge a consumer already
//! applied finds nothing and logs nothing. A loser that already has a durable redirect was merged
//! before (the consumer or an earlier pass), so its redirect is not written again: the chain is
//! followed to the person it ended as, never overwritten by an older record.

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

use crate::CampaignsDeps;
use crate::SCHEMA;
use crate::lead_repo;
use crate::merge_consumer::apply_merge;
use crate::merge_log::PersonMerge;
use crate::partner_merge::canonical_person;
use crate::partner_repo as prepo;
use crate::service::Service;

/// The reconciler's job kind and schedule name.
pub const DIRECTORY_MERGED_RECONCILE: &str = "campaigns.directory_merged_reconcile";

/// Records read from the Directory per batch.
const BATCH: usize = 100;
/// The row of `campaigns.directory_merged_state` the reconciler keeps its watermark in.
const STATE: &str = "reconcile";
/// How far behind its watermark a run starts again (the moves are idempotent by record id).
const OVERLAP: Duration = Duration::from_secs(5 * 60);

/// What a run did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DirectoryMergedProgress {
    /// Merge records looked at.
    pub seen: u64,
    /// Person merges whose moves this run applied.
    pub applied: u64,
}

/// Pages the Directory's merge records and applies the moves of the person merges Campaigns has
/// not applied. Cheap to clone.
#[derive(Clone)]
pub struct DirectoryMergedReconciler {
    deps: CampaignsDeps,
    reads: Arc<dyn DirectoryReads>,
}

impl std::fmt::Debug for DirectoryMergedReconciler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryMergedReconciler")
            .finish_non_exhaustive()
    }
}

fn failed(error: impl std::fmt::Display) -> String {
    tracing::warn!(%error, "the campaigns directory merge reconciler failed a batch");
    "the application of a batch of directory merges failed".to_owned()
}

impl DirectoryMergedReconciler {
    /// A reconciler over Campaigns' dependencies and the Directory's reads.
    #[must_use]
    pub const fn new(deps: CampaignsDeps, reads: Arc<dyn DirectoryReads>) -> Self {
        Self { deps, reads }
    }

    /// Reads the watermark, backed off by [`OVERLAP`].
    async fn watermark(&self, cx: &Ctx) -> Result<Option<MergeWatermark>, String> {
        // fence-ok: a read of the reconciler's own cursor.
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        let row = sqlx::query(
            "SELECT after_at, after_id FROM campaigns.directory_merged_state WHERE name = $1",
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

    /// Applies the moves of every person merge the Directory recorded since the stored watermark,
    /// `batch` records per transaction (0 means [`BATCH`]), and stores the new watermark with
    /// each batch.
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

    /// The keys of the two people of a merge, from their numbers in the Directory.
    async fn keys(
        &self,
        cx: &Ctx,
        merge: &MergeMirror,
    ) -> Result<Option<(String, String)>, String> {
        let rows = self
            .reads
            .people(cx, &[merge.from_id, merge.into_id])
            .await
            .map_err(failed)?;
        let key = |id: Uuid| {
            rows.iter()
                .find(|p| p.row.id == id)
                .map(|p| format!("P-{}", p.row.number))
        };
        Ok(key(merge.from_id).zip(key(merge.into_id)))
    }

    /// One transaction: applies the moves of the person merges of `page` and stores `last` as the
    /// watermark. A fence set by a purge in progress stops the run.
    async fn apply_page(
        &self,
        cx: &Ctx,
        page: &[MergeMirror],
        last: MergeWatermark,
    ) -> Result<u64, String> {
        let mut merges = Vec::new();
        for merge in page.iter().filter(|m| m.entity == EntityKind::Person) {
            if let Some((loser, winner)) = self.keys(cx, merge).await? {
                merges.push((
                    PersonMerge {
                        record: merge.id,
                        loser,
                        winner,
                    },
                    merge.at,
                ));
            }
        }
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, cx).await.map_err(failed)?;
        if crate::fence::is_set(&mut tx).await.map_err(failed)? {
            return Err("the campaigns purge fence is set".to_owned());
        }
        let mut applied = 0u64;
        for (merge, at) in &merges {
            let done = self
                .apply(&mut tx, cx, merge, *at)
                .await
                .map_err(|error| failed(format!("{error:?}")))?;
            applied += u64::from(done);
        }
        sqlx::query(
            "INSERT INTO campaigns.directory_merged_state (name, after_at, after_id) \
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

    /// Applies one merge in `tx`: the lead links and the redirect (unless the loser was merged
    /// already and nothing is left on it), then the partners; whether anything changed.
    async fn apply(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        merge: &PersonMerge,
        at: wrapt_core::Timestamp,
    ) -> Result<bool, crate::service::Failure> {
        // The moves and the undo of one merge never run at the same time, and a merge the
        // Directory has undone is never applied.
        crate::unmerged::lock_merge(tx, merge.record).await?;
        if crate::unmerged::merge_is_undone(&self.deps, merge.record).await? {
            return Ok(false);
        }
        let redirect = lead_repo::redirect_of(tx, &merge.loser).await?;
        // A loser that was merged before ends on the person its redirect chain ends on; a new one
        // on its survivor as the graph knows it now.
        let winner = if redirect.is_some() {
            lead_repo::follow_redirects(tx, &merge.loser).await?
        } else {
            canonical_person(&self.deps, tx, &merge.winner).await?
        };
        if winner == merge.loser {
            return Ok(false);
        }
        let merge = PersonMerge {
            winner,
            ..merge.clone()
        };
        let mut changed = false;
        let pending_leads = !lead_repo::lead_rows_of_person(tx, &merge.loser)
            .await?
            .is_empty();
        if redirect.is_none() || pending_leads {
            changed |= apply_merge(tx, &merge, at).await?;
        }
        if !prepo::partners_of_person(tx, &merge.loser)
            .await?
            .is_empty()
        {
            changed |= Service::new(self.deps.clone())
                .repoint_partners(tx, cx, &merge)
                .await?
                > 0;
        }
        Ok(changed)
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
            crate::fence::snooze_if_set(&self.job.deps.db, &system).await?;
            match self.job.run(&system, 0).await {
                Ok(p) => {
                    if p.applied > 0 {
                        tracing::info!(applied = p.applied, "campaigns applied directory merges");
                    }
                    Ok(())
                }
                Err(message) => Err(JobError::retryable(message)),
            }
        })
    }
}

/// The `campaigns.directory_merged_reconcile` kind and its handler (idempotent; a retry continues
/// from the last committed watermark).
#[must_use]
pub fn directory_merged_reconcile_job(
    deps: CampaignsDeps,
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

/// Asks for a reconciliation now: the composition calls it when Campaigns is enabled, so merges
/// made while it was off (and whose events retention may have trimmed) are applied at once
/// instead of at the next scheduled run. The job stays held until the gate opens.
///
/// # Errors
/// A database or job failure, as text.
pub async fn request_directory_merged(
    deps: &CampaignsDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), String> {
    let jobs = deps.jobs.get().ok_or("the jobs are not bound")?;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(failed)?;
    if crate::fence::is_set(&mut tx).await.map_err(failed)? {
        return Ok(());
    }
    jobs.enqueue(
        &mut tx,
        JobDraft::new(DIRECTORY_MERGED_RECONCILE, &json!({}))
            .unique_key(&format!("merged:{started}")),
    )
    .await
    .map_err(|e| failed(format!("{e:?}")))?;
    tx.commit().await.map_err(failed)?;
    Ok(())
}
