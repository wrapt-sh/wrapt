//! Purging and the two jobs (plan BD1b tasks 4, 5 and 8): `boards.housekeeping` projects the
//! boards whose projection is behind; `boards.autoversion` takes the daily automatic versions.
//!
//! The 30-day trash purge and the 90-day retention of automatic versions and agent edits are
//! privacy-sweeper rules (`boards.trash`, `boards.auto_version`, `boards.agent_edit`), run
//! through the privacy handler's `expire` so legal holds apply (module author guide section 8).
//!
//! Purging a board erases its files (the board owns them), then deletes its rows (the foreign
//! keys cascade to members, the document store, versions, the index and agent edits) and purges
//! its graph entity (ADR-0003). Legal holds are passed in by the privacy sweeper.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use uuid::Uuid;
use wrapt_boards_api::BoardsError;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::BoardsDeps;
use crate::service::{Failure, Service};

/// The housekeeping job kind.
pub const HOUSEKEEPING_KIND: &str = "boards.housekeeping";
/// The automatic-version job kind.
pub const AUTOVERSION_KIND: &str = "boards.autoversion";

/// How long a finished server-operation request is kept.
const REQUEST_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a purge claim holds the board before another run may take the purge over.
const PURGE_LEASE: Duration = Duration::from_secs(10 * 60);

/// The most boards one run purges, and the page of boards the automatic-version job reads.
const BATCH: i64 = 100;

/// The most pages one automatic-version run drains (the rest waits for the next run).
pub(crate) const MAX_AUTO_PAGES: usize = 100;

impl Service {
    /// Purges the boards with `ids` (all, or those still due before `cutoff`), skipping `held`.
    /// With `force` (a privacy erasure) age and state do not matter. Returns how many went.
    pub(crate) async fn purge_ids(
        &self,
        ids: &[Uuid],
        held: &[Uuid],
        force: bool,
    ) -> Result<u32, Failure> {
        self.purge_inner(ids, held, None, force).await
    }

    async fn purge_inner(
        &self,
        ids: &[Uuid],
        held: &[Uuid],
        cutoff: Option<Timestamp>,
        force: bool,
    ) -> Result<u32, Failure> {
        let cx = Ctx::system("boards.purge", self.deps.clock.clone());
        let mut purged = 0;
        for id in ids.iter().filter(|id| !held.contains(id)) {
            // Claim: a short transaction commits the purge's lease; no lock is held across the
            // Files call. A board whose purge is claimed is committed to its purge (restore
            // answers a conflict), so the claim is cleared only by the completion.
            let mut tx = self.begin_write(&cx).await?;
            let row: Option<(Option<Timestamp>, Option<Uuid>, bool)> = sqlx::query_as(
                "SELECT deleted_at, purge_claim, \
                        COALESCE(purge_claim_until > clock_timestamp(), false) \
                 FROM boards.board WHERE id = $1 FOR UPDATE",
            )
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some((deleted_at, claim, live)) = row else {
                continue;
            };
            if claim.is_some() && live {
                // Another purger is working on it.
                continue;
            }
            let due = force
                || claim.is_some()
                || match (deleted_at, cutoff) {
                    (Some(at), Some(cutoff)) => at < cutoff,
                    _ => false,
                };
            if !due {
                continue;
            }
            if deleted_at.is_none() {
                // The graph purges deleted entities only.
                match self.deps.graph.delete(&mut tx, *id).await {
                    Ok(())
                    | Err(
                        wrapt_graph::GraphError::NotFound
                        | wrapt_graph::GraphError::InvalidState(_),
                    ) => {}
                    Err(other) => return Err(other.into()),
                }
                sqlx::query("UPDATE boards.board SET deleted_at = $2 WHERE id = $1")
                    .bind(id)
                    .bind(self.deps.clock.now())
                    .execute(&mut *tx)
                    .await?;
            }
            let mine = Uuid::now_v7();
            sqlx::query(
                "UPDATE boards.board SET purge_claim = $2, \
                     purge_claim_until = clock_timestamp() + $3 * interval '1 second' \
                 WHERE id = $1",
            )
            .bind(id)
            .bind(mine)
            .bind(PURGE_LEASE.as_secs_f64())
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;

            // The files, with no transaction open. An error may follow irreversible store work,
            // so the claim stays and its lease ends now: the next run takes it over and calls
            // again (the eraser is idempotent).
            if let Err(error) = self.deps.files_eraser.erase_owners(&[*id]).await {
                if let Err(e) = self.end_lease(&cx, *id, mine).await {
                    tracing::warn!(error = ?e, %id, "ending a board purge lease failed");
                }
                return Err(crate::service::unavailable(error));
            }

            // Completion: still ours, then the graph and the rows.
            let mut tx = self.begin_write(&cx).await?;
            let current: Option<Option<Uuid>> =
                sqlx::query_scalar("SELECT purge_claim FROM boards.board WHERE id = $1 FOR UPDATE")
                    .bind(id)
                    .fetch_optional(&mut *tx)
                    .await?;
            if current != Some(Some(mine)) {
                continue;
            }
            match self.deps.graph.purge(&mut tx, *id).await {
                Ok(()) | Err(wrapt_graph::GraphError::NotFound) => {}
                Err(other) => return Err(other.into()),
            }
            sqlx::query("DELETE FROM boards.board WHERE id = $1")
                .bind(id)
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
            purged += 1;
        }
        Ok(purged)
    }

    /// Ends the lease of the purge claim `mine` now, so the next run takes the purge over.
    async fn end_lease(&self, cx: &Ctx, id: Uuid, mine: Uuid) -> Result<(), Failure> {
        let mut tx = self.begin_write(cx).await?;
        sqlx::query(
            "UPDATE boards.board SET purge_claim_until = clock_timestamp() \
             WHERE id = $1 AND purge_claim = $2",
        )
        .bind(id)
        .bind(mine)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Purges the boards trashed before `cutoff`, except `held`.
    pub(crate) async fn purge_due(&self, cutoff: Timestamp, held: &[Uuid]) -> Result<u32, Failure> {
        let cx = Ctx::system("boards.purge", self.deps.clock.clone());
        let mut tx = self.begin(&cx).await?;
        let due: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM boards.board
             WHERE id <> ALL($2) AND (deleted_at < $1 \
                 OR (purge_claim IS NOT NULL AND purge_claim_until <= clock_timestamp())) \
             ORDER BY deleted_at, id LIMIT $3",
        )
        .bind(cutoff)
        .bind(held)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        self.purge_inner(&due, held, Some(cutoff), false).await
    }
}

/// Purges the boards that were trashed before `cutoff` (the 30-day rule), except those under a
/// legal hold. The privacy sweeper's `expire` calls it with the holds; the housekeeping job with
/// none.
///
/// # Errors
/// [`BoardsError::Unavailable`] when the database fails.
pub async fn purge_due(
    deps: &BoardsDeps,
    cutoff: Timestamp,
    held: &[Uuid],
) -> Result<u32, BoardsError> {
    Ok(Service::new(deps.clone()).purge_due(cutoff, held).await?)
}

/// Purges the boards `ids` at any age and in any state (a privacy erasure bypasses the trash),
/// except those under a legal hold.
///
/// # Errors
/// [`BoardsError::Unavailable`] when the database fails.
pub async fn purge_now(deps: &BoardsDeps, ids: &[Uuid], held: &[Uuid]) -> Result<u32, BoardsError> {
    Ok(Service::new(deps.clone())
        .purge_ids(ids, held, true)
        .await?)
}

/// Retries the pending thumbnail retirements of every board; returns how many are still pending
/// (a file under a legal hold, or a files service that failed).
///
/// # Errors
/// [`BoardsError::Unavailable`] when the database fails.
pub async fn settle_thumbnail_retirements(deps: &BoardsDeps) -> Result<u64, BoardsError> {
    Ok(Service::new(deps.clone()).settle_retirements(None).await?)
}

struct Housekeeping {
    service: Service,
}

impl JobHandler for Housekeeping {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            // The plugin purge's fence: a run that starts while it is set writes nothing and is
            // not retried (the purge deletes what it would have touched).
            match self
                .service
                .begin_write(&Ctx::system(
                    "boards.housekeeping",
                    self.service.deps.clock.clone(),
                ))
                .await
            {
                Ok(tx) => {
                    let _ = tx.rollback().await;
                }
                Err(Failure::Fenced) => return Ok(()),
                Err(_) => return Err(JobError::retryable("the boards store is unavailable")),
            }
            // Finished server-operation requests are a 24-hour ledger.
            let requests = wrapt_collab::purge_requests(
                &self.service.deps.db,
                &*crate::collab::collab_store(),
                &self.service.deps.clock,
                REQUEST_RETENTION,
            )
            .await
            .map_err(|_| JobError::retryable("the request ledger cannot be pruned"))?;
            // A flush whose projection job could not be enqueued is caught here.
            let projected = match self.service.project_stale().await {
                Ok(n) => n,
                Err(Failure::Fenced) => return Ok(()),
                Err(_) => return Err(JobError::retryable("the stale boards cannot be projected")),
            };
            // A replaced or erased thumbnail whose retirement did not finish is retried here.
            let pending = match self.service.settle_retirements(None).await {
                Ok(n) => n,
                Err(Failure::Fenced) => return Ok(()),
                Err(_) => {
                    return Err(JobError::retryable(
                        "the thumbnail retirements cannot be settled",
                    ));
                }
            };
            tracing::debug!(projected, requests, pending, "boards.housekeeping finished");
            Ok(())
        })
    }
}

struct AutoVersion {
    service: Service,
    batch: i64,
}

impl JobHandler for AutoVersion {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let taken = match self.service.take_auto_versions(self.batch).await {
                Ok(n) => n,
                Err(Failure::Fenced) => return Ok(()),
                Err(_) => {
                    return Err(JobError::retryable(
                        "the automatic versions cannot be taken",
                    ));
                }
            };
            tracing::debug!(taken, "boards.autoversion finished");
            Ok(())
        })
    }
}

/// The `boards.housekeeping` kind and its handler (maintenance queue).
#[must_use]
pub fn housekeeping_job(deps: BoardsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: HOUSEKEEPING_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Housekeeping {
            service: Service::new(deps),
        }),
    )
}

/// The `boards.autoversion` kind and its handler (maintenance queue).
#[must_use]
pub fn autoversion_job(deps: BoardsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    autoversion_job_in_batches(deps, BATCH)
}

/// [`autoversion_job`] with a page of `batch` boards: a run drains eligible pages by keyset on
/// the board id, at most [`MAX_AUTO_PAGES`] of them.
#[must_use]
pub fn autoversion_job_in_batches(deps: BoardsDeps, batch: i64) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: AUTOVERSION_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(AutoVersion {
            service: Service::new(deps),
            batch: batch.max(1),
        }),
    )
}

/// Every ten minutes, never overlapping.
#[must_use]
pub fn housekeeping_schedule() -> StaticSchedule {
    StaticSchedule {
        name: HOUSEKEEPING_KIND,
        cron: "*/10 * * * *",
        timezone: "UTC",
        kind: HOUSEKEEPING_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// Once a day, at 03:17 UTC, never overlapping.
#[must_use]
pub fn autoversion_schedule() -> StaticSchedule {
    StaticSchedule {
        name: AUTOVERSION_KIND,
        cron: "17 3 * * *",
        timezone: "UTC",
        kind: AUTOVERSION_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

/// How one thumbnail file's retirement ended: done (retired, or nothing of Boards' to retire) or
/// still pending (a legal hold, or a files service that failed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Settled {
    Done,
    Held,
    Pending,
}

/// Retires `file` if it is a generated thumbnail of the board `board_key`. A file that is not
/// (another entity's file, or one already retired) is never touched and counts as done.
pub(crate) async fn settle_file(
    eraser: &dyn crate::files::FilesEraser,
    board_key: &str,
    file: Uuid,
) -> Settled {
    match eraser.is_board_thumbnail(file, board_key).await {
        Ok(true) => {}
        Ok(false) => return Settled::Done,
        Err(error) => {
            tracing::warn!(%error, %file, "checking a thumbnail file failed");
            return Settled::Pending;
        }
    }
    match eraser.retire(file).await {
        Ok(done) if done.retained_on_hold > 0 => Settled::Held,
        Ok(_) => Settled::Done,
        Err(error) => {
            tracing::warn!(%error, %file, "retiring a thumbnail file failed");
            Settled::Pending
        }
    }
}

impl Service {
    /// Retries the pending thumbnail retirements of `board` (or of every board) and deletes the
    /// obligations that finished. Returns how many are still pending.
    pub(crate) async fn settle_retirements(&self, board: Option<Uuid>) -> Result<u64, Failure> {
        let cx = Ctx::system("boards.thumbnail", self.deps.clock.clone());
        let mut tx = self.begin_write(&cx).await?;
        let rows: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
            "SELECT t.board_id, t.file_id, b.number FROM boards.thumbnail_retirement t \
             JOIN boards.board b ON b.id = t.board_id \
             WHERE ($1::uuid IS NULL OR t.board_id = $1) \
             ORDER BY t.created_at, t.file_id LIMIT $2",
        )
        .bind(board)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await?;
        tx.rollback().await?;
        let mut remaining = 0;
        for (board_id, file, number) in rows {
            let key = format!("{}-{number}", wrapt_boards_api::PREFIX);
            if settle_file(&*self.deps.files_eraser, &key, file).await == Settled::Done {
                let mut tx = self.begin_write(&cx).await?;
                sqlx::query(
                    "DELETE FROM boards.thumbnail_retirement WHERE board_id = $1 AND file_id = $2",
                )
                .bind(board_id)
                .bind(file)
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
            } else {
                remaining += 1;
            }
        }
        Ok(remaining)
    }
}
