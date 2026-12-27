//! The per-source write rate limit (ADR-0103, ADR-0034): at most
//! [`MAX_BATCHES_PER_MINUTE`] write batches per agent source in any minute.
//!
//! What counts: each `boards.agent_edit` row of the source (a direct batch, a revert, an
//! automatic application) except those a person approved, plus the source's gated requests in
//! `boards.tool_request` (a proposal or a record-only call). Replays and refused requests write
//! nothing, so they are not counted.
//!
//! Admission is atomic across boards: [`admit`] takes a transaction-scoped advisory lock keyed
//! by the source **before** it counts, and the caller keeps that transaction open until its row
//! is written. A second batch of the same source, on any board, waits at the lock, then counts
//! the first one's row: one slot left admits exactly one of two simultaneous batches.

use sqlx::PgConnection;
use wrapt_boards_api::{BoardsError, MAX_BATCHES_PER_MINUTE};
use wrapt_core::time::Timestamp;

fn unavailable(error: &sqlx::Error) -> BoardsError {
    tracing::warn!(%error, "the boards rate limit check failed");
    BoardsError::Unavailable
}

/// Takes the source's lock and checks that one more batch fits in the last minute, as of `now`.
///
/// # Errors
/// [`BoardsError::RateLimited`] with the seconds until the oldest counted entry leaves the
/// window; [`BoardsError::Unavailable`] when a statement fails.
pub async fn admit(
    conn: &mut PgConnection,
    source: &str,
    now: Timestamp,
) -> Result<(), BoardsError> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("boards.rate:{source}"))
        .execute(&mut *conn)
        .await
        .map_err(|e| unavailable(&e))?;
    let (count, oldest): (i64, Option<Timestamp>) = sqlx::query_as(
        "SELECT count(*), min(at) FROM (
             SELECT created_at AS at FROM boards.agent_edit
              WHERE source_ref = $1 AND created_at > $2 - interval '1 minute'
                AND COALESCE(summary->>'human_approved', 'false') <> 'true'
             UNION ALL
             SELECT created_at FROM boards.tool_request
              WHERE starts_with(actor_key, $1 || ':')
                AND created_at > $2 - interval '1 minute'
                AND result->>'status' IN ('proposed', 'recorded')
         ) recent",
    )
    .bind(source)
    .bind(now)
    .fetch_one(conn)
    .await
    .map_err(|e| unavailable(&e))?;
    if usize::try_from(count).unwrap_or(usize::MAX) < MAX_BATCHES_PER_MINUTE {
        return Ok(());
    }
    let wait = oldest.map_or(60, |at| {
        let ends = at.as_jiff().as_second() + 60;
        u64::try_from((ends - now.as_jiff().as_second()).clamp(1, 60)).unwrap_or(60)
    });
    Err(BoardsError::RateLimited {
        retry_after_secs: wait,
    })
}
