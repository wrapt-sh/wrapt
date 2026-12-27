//! Revoking issued playback grants (CC3 plan D2 "Revocation").
//!
//! A grant lets a browser read a bundle prefix for hours, so a change that takes access away must
//! end the grants at once, before any bytes are deleted. The change marks the obligation on the
//! meeting (`media_revoke_due_at`) in its own transaction; the call to Files happens after the
//! commit; a failed call stays owed and the recordings sweep retries it.
//!
//! Reuse for delete and erasure (G4): call [`mark_due`] in the transaction, then [`revoke_media`]
//! after the commit.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobDraft, JobError, JobHandler, JobSpec, Jobs};

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;

/// Marks the grants of every bundle of `meeting` as owed for revocation, when it has any. Call it
/// in the transaction that takes access away.
///
/// # Errors
/// A store failure.
pub(crate) async fn mark_due(tx: &mut Tx, meeting: Uuid, now: Timestamp) -> Result<bool, Failure> {
    let marked = sqlx::query(
        "UPDATE meetings.meeting SET media_revoke_due_at = $2 \
         WHERE id = $1 AND EXISTS ( \
           SELECT 1 FROM meetings.recording WHERE meeting_id = $1 AND package_prefix IS NOT NULL)",
    )
    .bind(meeting)
    .bind(now)
    .execute(&mut **tx)
    .await?
    .rows_affected();
    Ok(marked > 0)
}

/// The job kind that settles the owed revocation of one meeting.
pub const REVOKE_MEDIA_KIND: &str = "meetings.revoke_media";

/// Enqueues the revocation of one meeting's grants, once while it is pending or running. Call it
/// in the transaction that marked the obligation, so the job exists exactly when the mark does.
///
/// # Errors
/// A store failure.
pub(crate) async fn enqueue_revoke(jobs: &Jobs, tx: &mut Tx, meeting: Uuid) -> Result<(), Failure> {
    jobs.enqueue(
        tx,
        JobDraft::new(REVOKE_MEDIA_KIND, &json!({"meeting_id": meeting}))
            .unique_key(&format!("revoke_media:{meeting}")),
    )
    .await?;
    Ok(())
}

#[derive(Deserialize)]
struct RevokeArgs {
    meeting_id: Uuid,
}

struct Revoke(MeetingsDeps);

impl JobHandler for Revoke {
    fn run<'a>(&'a self, job: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: RevokeArgs = job.args()?;
            let cx = Ctx::system(REVOKE_MEDIA_KIND, self.0.clock.clone());
            tokio::select! {
                biased;
                () = job.cancelled().cancelled() => Err(JobError::Cancelled),
                result = settle_one(&self.0, &cx, args.meeting_id) => result,
            }
        })
    }
}

/// `meetings.revoke_media {meeting_id}`: ends the playback grants one meeting owes. A Files
/// failure retries with backoff; the recordings sweep stays the backstop.
#[must_use]
pub fn revoke_media_job(deps: MeetingsDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: REVOKE_MEDIA_KIND,
            queue: "default",
            max_attempts: 6,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(Revoke(deps)),
    )
}

async fn settle_one(deps: &MeetingsDeps, cx: &Ctx, meeting: Uuid) -> Result<(), JobError> {
    settle(deps, cx, Some(meeting), 1)
        .await
        .map_err(|f| f.job_error())?;
    // Still owed: Files did not answer.
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| Failure::from(e).job_error())?;
    let owed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM meetings.meeting WHERE id = $1 AND media_revoke_due_at IS NOT NULL)",
    )
    .bind(meeting)
    .fetch_one(&mut *tx)
    .await
    .map_err(|e| Failure::from(e).job_error())?;
    tx.rollback()
        .await
        .map_err(|e| Failure::from(e).job_error())?;
    if owed {
        return Err(JobError::retryable(
            "playback grants could not be revoked yet",
        ));
    }
    Ok(())
}

/// After the commit: revokes the grants one meeting owes. A failure stays owed for the sweep.
pub(crate) async fn revoke_media(deps: &MeetingsDeps, meeting: Uuid) {
    let system = Ctx::system("meetings.recordings", deps.clock.clone());
    if let Err(e) = settle(deps, &system, Some(meeting), 50).await {
        tracing::warn!(error = %e, "media grant revocations stay owed for the sweep");
    }
}

/// Revokes what is owed (all meetings, or one), at most `batch`; stops at the first answer of
/// "unavailable". Returns how many meetings were settled.
pub(crate) async fn settle(
    deps: &MeetingsDeps,
    cx: &Ctx,
    meeting: Option<Uuid>,
    batch: i64,
) -> Result<usize, Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    let due: Vec<(Uuid, Timestamp)> = sqlx::query_as(
        "SELECT id, media_revoke_due_at FROM meetings.meeting \
         WHERE media_revoke_due_at IS NOT NULL AND ($1::uuid IS NULL OR id = $1) \
         ORDER BY media_revoke_due_at, id LIMIT $2",
    )
    .bind(meeting)
    .bind(batch)
    .fetch_all(&mut *tx)
    .await?;
    let mut work = Vec::with_capacity(due.len());
    for (id, at) in due {
        let prefixes: Vec<String> = sqlx::query_scalar(
            "SELECT DISTINCT package_prefix FROM meetings.recording \
             WHERE meeting_id = $1 AND package_prefix IS NOT NULL",
        )
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
        work.push((id, at, prefixes));
    }
    tx.rollback().await?;
    let mut settled = 0;
    for (id, at, prefixes) in work {
        if !prefixes.is_empty()
            && let Err(e) = deps.files.revoke_media_grants(cx, &prefixes).await
        {
            tracing::warn!(error = %e, "grants could not be revoked yet");
            break;
        }
        let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
        // A newer obligation (marked after we read, so with a later time) stays.
        sqlx::query(
            "UPDATE meetings.meeting SET media_revoke_due_at = NULL \
             WHERE id = $1 AND media_revoke_due_at = $2",
        )
        .bind(id)
        .bind(at)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        settled += 1;
    }
    Ok(settled)
}
