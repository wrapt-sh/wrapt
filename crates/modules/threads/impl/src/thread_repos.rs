//! Which repositories a thread works on.
//!
//! One function answers it for everything that needs the list (today the GitHub token minted by
//! `GET /sandbox/{id}/credentials`). It reads `threads.thread_repo`, which a thread's start fills
//! from its Project's repositories (threads-ux-v2), so the read stays
//! the same with Projects.

use sqlx::Row;
use uuid::Uuid;
use wrapt_db::Tx;

/// The repositories (`owner/name`, sorted) of a thread.
///
/// # Errors
/// The database error of the read.
pub async fn thread_repositories(tx: &mut Tx, thread_id: Uuid) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query("SELECT repo FROM threads.thread_repo WHERE thread_id = $1 ORDER BY repo")
        .bind(thread_id)
        .fetch_all(&mut **tx)
        .await?
        .iter()
        .map(|row| row.try_get("repo"))
        .collect()
}
