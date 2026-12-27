//! The `notes.housekeeping` job (plan D4, D10): periodic cleanup that needs no leader.
//!
//! It deletes `notes.doc_request` rows older than 24 hours, enqueues `notes.project` for pages
//! whose newest update is newer than their projection and older than 10 seconds (a lost job,
//! plan D11) and deletes projection history older than 24 hours. The 30-day trash purge and the
//! 90-day agent-edit expiry are the `notes.trash` and `notes.agent_edit` sweeper rules now
//! (`NotesPrivacy::expire`, SV7 D5), so legal holds apply to them.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use uuid::Uuid;

use crate::collab::purge_requests;
use crate::{NotesDeps, SCHEMA};

/// The job kind.
pub const HOUSEKEEPING_KIND: &str = "notes.housekeeping";

/// How long a finished or abandoned server-operation request is kept (plan D10).
pub const REQUEST_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// How long a projection's history row is kept (plan D11, D16: windows are served from it).
pub const HISTORY_RETENTION: Duration = Duration::from_secs(24 * 60 * 60);

/// How old the newest unprojected update must be before the sweep enqueues the projection.
pub const SWEEP_AGE: Duration = Duration::from_secs(10);

/// The most pages one sweep enqueues; the rest wait for the next minute.
const SWEEP_BATCH: i64 = 200;

struct Housekeeping {
    deps: NotesDeps,
}

impl Housekeeping {
    /// Enqueues `notes.project` for unprojected pages and prunes the history; returns how many of
    /// each.
    async fn project_sweep(&self) -> Result<(usize, u64), wrapt_db::DbError> {
        let cx = Ctx::system("notes.housekeeping", self.deps.clock.clone());
        let now = self.deps.clock.now();
        let cutoff = Timestamp::from_jiff(
            now.as_jiff()
                .checked_sub(jiff::SignedDuration::try_from(SWEEP_AGE).unwrap_or_default())
                .unwrap_or_else(|_| now.as_jiff()),
        );
        let oldest = Timestamp::from_jiff(
            now.as_jiff()
                .checked_sub(jiff::SignedDuration::try_from(HISTORY_RETENTION).unwrap_or_default())
                .unwrap_or_else(|_| now.as_jiff()),
        );
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &cx).await?;
        // Retention cleanup runs while the plugin is disabled or in maintenance, fence or not.
        crate::fence::exempt(&mut tx).await?;
        let stale: Vec<Uuid> = sqlx::query_scalar(
            "SELECT n.id FROM notes.note n
             JOIN LATERAL (SELECT max(u.seq) AS seq, max(u.created_at) AS at
                             FROM notes.doc_update u WHERE u.note_id = n.id) newest ON true
             WHERE n.deleted_at IS NULL AND newest.seq IS NOT NULL AND newest.at < $1
               AND newest.seq > COALESCE(
                   (SELECT p.doc_seq FROM notes.projection p WHERE p.note_id = n.id), 0)
             ORDER BY n.id LIMIT $2",
        )
        .bind(cutoff)
        .bind(SWEEP_BATCH)
        .fetch_all(&mut *tx)
        .await?;
        let mut enqueued = 0;
        for note in &stale {
            // A bound-less handle (no worker registry) leaves the sweep to a later run.
            if let Ok(true) =
                crate::project::enqueue(&self.deps.jobs, &mut tx, *note, Duration::ZERO).await
            {
                enqueued += 1;
            }
        }
        // The projection a page serves now stays, whatever its age: a window cursor may name it.
        let pruned = sqlx::query(
            "DELETE FROM notes.projection_history h
             WHERE h.created_at < $1
               AND h.doc_seq IS DISTINCT FROM
                   (SELECT p.doc_seq FROM notes.projection p WHERE p.note_id = h.note_id)",
        )
        .bind(oldest)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        tx.commit().await?;
        Ok((enqueued, pruned))
    }
}

impl JobHandler for Housekeeping {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let purged = purge_requests(cx.db(), &self.deps.clock, REQUEST_RETENTION)
                .await
                .map_err(|_| JobError::retryable("the old document requests cannot be deleted"))?;
            let (swept, history) = self
                .project_sweep()
                .await
                .map_err(|_| JobError::retryable("the projections cannot be swept"))?;
            tracing::debug!(purged, swept, history, "notes.housekeeping finished");
            Ok(())
        })
    }
}

/// The `notes.housekeeping` kind and its handler (maintenance queue).
#[must_use]
pub fn housekeeping_job(deps: NotesDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: HOUSEKEEPING_KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(5 * 60),
            critical: false,
        },
        Arc::new(Housekeeping { deps }),
    )
}

/// Every minute, never overlapping.
#[must_use]
pub fn housekeeping_schedule() -> StaticSchedule {
    StaticSchedule {
        name: HOUSEKEEPING_KIND,
        cron: "* * * * *",
        timezone: "UTC",
        kind: HOUSEKEEPING_KIND,
        args: serde_json::json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}
