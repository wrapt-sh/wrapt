//! The backfill job and its schedules (plan D8): whole kinds indexed under a fenced lease, and
//! the cleanup of documents whose entity the provider no longer lists.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sqlx::{query, query_as, query_scalar};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Tx, TxOptions};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_search_api::SearchProvider;

use crate::SCHEMA;
use crate::indexer::{IndexError, Indexer};
use crate::providers::Providers;

/// The job kind.
pub const JOB_KIND: &str = "search.backfill";
/// The queue the job and its schedules run on.
pub const QUEUE: &str = "bulk";
/// Entities indexed between two progress updates.
pub const PAGE_SIZE: u32 = 200;
/// Entities indexed in one transaction: a chunk holds its row locks across its provider reads.
const CHUNK: usize = 25;

/// Which kinds a run takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BackfillMode {
    /// Only kinds that have never completed a run.
    Missing,
    /// Every kind: a completed kind starts a new run (the nightly reconciler).
    Full,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BackfillArgs {
    mode: BackfillMode,
    #[serde(default)]
    kinds: Option<Vec<String>>,
}

/// How one kind's run ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KindOutcome {
    /// Every entity was indexed and the leftovers removed.
    Completed {
        /// Entities indexed (or confirmed unchanged) by this attempt.
        indexed: u64,
        /// Entities whose documents the cleanup removed.
        removed: u64,
        /// Entities the provider failed on permanently; when above zero the cleanup is skipped,
        /// so a failing entity's documents are never deleted for it.
        skipped: u64,
    },
    /// A `missing` run found the kind already complete.
    AlreadyComplete,
    /// Another run holds the kind's lease.
    Busy,
    /// This run's lease was taken over; it stopped without touching the kind's state.
    LeaseLost,
    /// The cancellation token fired.
    Cancelled,
}

enum Claim {
    Owned { after_id: Option<Uuid> },
    Busy,
    AlreadyComplete,
}

/// Runs the backfill of one `kind` as run `run_id` (plan D8).
///
/// `run_id` is the job's id, so a retry of the same job resumes its own run. The run owns the
/// kind through a lease of two minutes, renewed with every page; a run whose lease was taken over
/// finds its fenced update changing nothing and stops.
///
/// # Errors
/// [`IndexError::Retryable`] for a database or provider failure (the run can be resumed with the
/// same `run_id`); [`IndexError::Permanent`] for a provider failure listing the kind.
#[tracing::instrument(skip_all, fields(kind, run = %run_id, mode = ?mode))]
pub async fn run_kind(
    indexer: &Indexer,
    cx: &Ctx,
    provider: &dyn SearchProvider,
    kind: &str,
    mode: BackfillMode,
    run_id: Uuid,
    cancel: &CancellationToken,
) -> Result<KindOutcome, IndexError> {
    let mut after = match claim(indexer, cx, kind, run_id, mode).await? {
        Claim::Owned { after_id } => after_id,
        Claim::Busy => {
            tracing::info!("another run owns the kind; skipped");
            return Ok(KindOutcome::Busy);
        }
        Claim::AlreadyComplete => return Ok(KindOutcome::AlreadyComplete),
    };

    let (mut indexed, mut skipped) = (0u64, 0u64);
    loop {
        if cancel.is_cancelled() {
            return Ok(KindOutcome::Cancelled);
        }
        let ids = provider
            .list_ids(cx, word_of(kind), after, PAGE_SIZE)
            .await?;
        let Some(last) = ids.last().copied() else {
            break;
        };
        let mut page_skipped = false;
        for chunk in ids.chunks(CHUNK) {
            if cancel.is_cancelled() {
                return Ok(KindOutcome::Cancelled);
            }
            for (id, result) in indexer.index_entities(cx, provider, chunk).await? {
                match result {
                    Ok(_) => indexed += 1,
                    Err(IndexError::Permanent(_)) => {
                        // Refs and counts only, never content. The entity keeps what it has.
                        tracing::warn!(entity = %id, "entity skipped: a permanent indexing failure");
                        skipped += 1;
                        page_skipped = true;
                    }
                    Err(other) => return Err(other),
                }
            }
        }
        if !advance(indexer, cx, kind, run_id, last, page_skipped).await? {
            tracing::info!("the lease was taken over; stopping");
            return Ok(KindOutcome::LeaseLost);
        }
        after = Some(last);
    }

    match finish(indexer, cx, provider, kind, run_id).await? {
        Some(removed) => Ok(KindOutcome::Completed {
            indexed,
            removed,
            skipped,
        }),
        None => Ok(KindOutcome::LeaseLost),
    }
}

/// The kind without the module, which [`Providers::kinds`] adds to that of a plugin.
fn word_of(kind: &str) -> &str {
    kind.split_once('.').map_or(kind, |(_, word)| word)
}

async fn begin(indexer: &Indexer, cx: &Ctx) -> Result<Tx, IndexError> {
    Tx::begin_with(
        indexer.db(),
        SCHEMA,
        cx,
        TxOptions {
            statement_timeout: Some(Duration::from_secs(60)),
        },
    )
    .await
    .map_err(|e| IndexError::from_db(&e))
}

/// Claims the kind with one statement (plan D8, "Claim").
async fn claim(
    indexer: &Indexer,
    cx: &Ctx,
    kind: &str,
    run_id: Uuid,
    mode: BackfillMode,
) -> Result<Claim, IndexError> {
    let mut tx = begin(indexer, cx).await?;
    query(
        "INSERT INTO search.backfill (kind, updated_at) VALUES ($1, clock_timestamp()) \
         ON CONFLICT (kind) DO NOTHING",
    )
    .bind(kind)
    .execute(&mut *tx)
    .await
    .map_err(IndexError::from_sqlx)?;
    // A free kind starts a new run (no cursor, `run_started_at` now); an expired or own lease
    // resumes the run it holds, with its cursor and its `cleanup_blocked` flag. `completed_at` is cleared: a run is in progress.
    let claimed: Option<(Option<Uuid>,)> = query_as(
        "UPDATE search.backfill SET \
           after_id = CASE WHEN run_id IS NULL THEN NULL ELSE after_id END, \
           run_started_at = CASE WHEN run_id IS NULL THEN clock_timestamp() ELSE run_started_at END, \
           cleanup_blocked = CASE WHEN run_id IS NULL THEN false ELSE cleanup_blocked END, \
           run_id = $2, lease_until = now() + interval '2 minutes', completed_at = NULL, \
           updated_at = clock_timestamp() \
         WHERE kind = $1 \
           AND (run_id IS NULL OR lease_until < now() OR run_id = $2) \
           AND ($3 OR completed_at IS NULL) \
         RETURNING after_id",
    )
    .bind(kind)
    .bind(run_id)
    .bind(mode == BackfillMode::Full)
    .fetch_optional(&mut *tx)
    .await
    .map_err(IndexError::from_sqlx)?;
    let result = if let Some((after_id,)) = claimed {
        Claim::Owned { after_id }
    } else {
        let (owner, completed): (Option<Uuid>, bool) = query_as(
            "SELECT run_id, completed_at IS NOT NULL FROM search.backfill WHERE kind = $1",
        )
        .bind(kind)
        .fetch_one(&mut *tx)
        .await
        .map_err(IndexError::from_sqlx)?;
        if mode == BackfillMode::Missing && owner.is_none() && completed {
            Claim::AlreadyComplete
        } else {
            Claim::Busy
        }
    };
    tx.commit().await.map_err(|e| IndexError::from_db(&e))?;
    Ok(result)
}

/// The fenced progress update: false when this run no longer owns the kind. A page with a
/// permanent failure blocks the run's cleanup in the same update that moves the cursor past it,
/// so a resumed or taken-over run still knows.
async fn advance(
    indexer: &Indexer,
    cx: &Ctx,
    kind: &str,
    run_id: Uuid,
    last: Uuid,
    page_skipped: bool,
) -> Result<bool, IndexError> {
    let mut tx = begin(indexer, cx).await?;
    let updated = query(
        "UPDATE search.backfill SET after_id = $3, cleanup_blocked = cleanup_blocked OR $4, lease_until = now() + interval '2 minutes', \
           updated_at = clock_timestamp() \
         WHERE kind = $1 AND run_id = $2",
    )
    .bind(kind)
    .bind(run_id)
    .bind(last)
    .bind(page_skipped)
    .execute(&mut *tx)
    .await
    .map_err(IndexError::from_sqlx)?
    .rows_affected();
    tx.commit().await.map_err(|e| IndexError::from_db(&e))?;
    Ok(updated == 1)
}

/// Cleanup and completion in one transaction that first re-checks ownership (plan D8). Returns
/// the number of entities removed, or `None` when the lease was lost.
///
/// The `DELETE` takes each row's lock and, under READ COMMITTED, re-evaluates `checked_at` after
/// waiting for it, so an entity another transaction is re-indexing right now is not deleted.
async fn finish(
    indexer: &Indexer,
    cx: &Ctx,
    provider: &dyn SearchProvider,
    kind: &str,
    run_id: Uuid,
) -> Result<Option<u64>, IndexError> {
    let mut tx = begin(indexer, cx).await?;
    let state: Option<(Option<Timestamp>, bool)> = query_as(
        "SELECT run_started_at, cleanup_blocked FROM search.backfill \
         WHERE kind = $1 AND run_id = $2 FOR UPDATE",
    )
    .bind(kind)
    .bind(run_id)
    .fetch_optional(&mut *tx)
    .await
    .map_err(IndexError::from_sqlx)?;
    let Some((Some(started), blocked)) = state else {
        tx.rollback().await.map_err(|e| IndexError::from_db(&e))?;
        return Ok(None);
    };
    let mut removed = 0u64;
    if !blocked {
        let gone: i64 = query_scalar(
            "WITH gone AS ( \
               DELETE FROM search.entity_state WHERE kind = $1 AND checked_at < $2 \
                 AND split_part(ref, '-', 1) = ANY($3) \
               RETURNING entity_id), \
             docs AS ( \
               DELETE FROM search.document WHERE entity_id IN (SELECT entity_id FROM gone) \
               RETURNING 1) \
             SELECT count(*) FROM gone",
        )
        .bind(word_of(kind))
        .bind(started)
        // Another plugin may use the same word for its records.
        .bind(provider.prefixes())
        .fetch_one(&mut *tx)
        .await
        .map_err(IndexError::from_sqlx)?;
        removed = u64::try_from(gone).unwrap_or(0);
    } else {
        tracing::warn!("cleanup skipped: an entity of this run failed permanently");
    }
    query(
        "UPDATE search.backfill SET completed_at = now(), run_id = NULL, after_id = NULL, \
           lease_until = NULL, updated_at = clock_timestamp() WHERE kind = $1",
    )
    .bind(kind)
    .execute(&mut *tx)
    .await
    .map_err(IndexError::from_sqlx)?;
    tx.commit().await.map_err(|e| IndexError::from_db(&e))?;
    Ok(Some(removed))
}

/// The job kind and its handler.
#[must_use]
pub fn backfill_job(providers: Providers) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: JOB_KIND,
            queue: QUEUE,
            max_attempts: 5,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(BackfillHandler { providers }),
    )
}

/// `search.backfill.missing`: every five minutes, so a new provider's kind is indexed within
/// minutes of a deploy. A run with nothing to do costs one indexed read.
#[must_use]
pub fn backfill_missing_schedule() -> StaticSchedule {
    schedule(
        "search.backfill.missing",
        "*/5 * * * *",
        serde_json::json!({"mode": "missing"}),
    )
}

/// `search.backfill.nightly`: the reconciler (ADR-0011), at 02:37 UTC.
#[must_use]
pub fn backfill_nightly_schedule() -> StaticSchedule {
    schedule(
        "search.backfill.nightly",
        "37 2 * * *",
        serde_json::json!({"mode": "full"}),
    )
}

fn schedule(name: &'static str, cron: &'static str, args: serde_json::Value) -> StaticSchedule {
    StaticSchedule {
        name,
        cron,
        timezone: "UTC",
        kind: JOB_KIND,
        args,
        queue: Some(QUEUE),
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

struct BackfillHandler {
    providers: Providers,
}

impl JobHandler for BackfillHandler {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: BackfillArgs = cx.args()?;
            let run_id = cx.job_id().as_uuid();
            let indexer = self.providers.indexer(cx.db());
            let mut failure: Option<JobError> = None;
            for kind in self.providers.kinds() {
                if args
                    .kinds
                    .as_ref()
                    .is_some_and(|wanted| !wanted.contains(&kind))
                {
                    continue;
                }
                let Some(provider) = self.providers.by_kind(&kind) else {
                    continue;
                };
                match run_kind(
                    &indexer,
                    cx.cx(),
                    provider.as_ref(),
                    &kind,
                    args.mode,
                    run_id,
                    cx.cancelled(),
                )
                .await
                {
                    Ok(KindOutcome::Cancelled) => return Err(JobError::Cancelled),
                    Ok(outcome) => tracing::info!(kind, ?outcome, "search backfill"),
                    Err(IndexError::Retryable(m)) => {
                        failure.get_or_insert_with(|| JobError::retryable(m));
                    }
                    Err(IndexError::Permanent(m)) => {
                        failure.get_or_insert_with(|| JobError::permanent("search_backfill", m));
                    }
                    // Its plugin is away: the next run takes the kind up where this one stopped.
                    Err(IndexError::Away(m)) => {
                        tracing::info!(kind, why = %m, "search backfill waits for a plugin");
                    }
                }
            }
            failure.map_or(Ok(()), Err)
        })
    }
}

/// Operational metadata for one previously started kind.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct BackfillStatus {
    /// Provider kind.
    pub kind: String,
    /// A live lease means a run is currently active.
    pub running: bool,
    /// Start time of the current or most recent run.
    pub run_started_at: Option<Timestamp>,
    /// Most recent successful completion.
    pub completed_at: Option<Timestamp>,
    /// Permanent indexing failures prevented cleanup.
    pub cleanup_blocked: bool,
}
impl Providers {
    /// Returns stored backfill metadata; the caller joins never-run registered kinds.
    /// # Errors
    /// A database failure.
    pub async fn backfill_status(
        &self,
        db: &wrapt_db::Db,
        cx: &Ctx,
    ) -> Result<Vec<BackfillStatus>, wrapt_db::DbError> {
        let mut tx = Tx::begin(db, SCHEMA, cx).await?;
        let rows = sqlx::query_as("SELECT kind,coalesce(lease_until > $1,false) AS running,run_started_at,completed_at,cleanup_blocked FROM search.backfill ORDER BY kind").bind(cx.now()).fetch_all(&mut *tx).await?;
        tx.commit().await?;
        Ok(rows)
    }
}
impl BackfillMode {
    /// Builds the standard bulk reindex job, preserving the handler's strict args shape.
    #[must_use]
    pub fn reindex_draft(self, kinds: Option<Vec<String>>) -> wrapt_jobs::JobDraft {
        let args = match kinds {
            Some(kinds) => serde_json::json!({"mode":self,"kinds":kinds}),
            None => serde_json::json!({"mode":self}),
        };
        wrapt_jobs::JobDraft::new(JOB_KIND, &args).queue(QUEUE)
    }
}
