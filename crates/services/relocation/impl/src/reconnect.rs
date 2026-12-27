//! The reconnect list of a moved server (OV4g plan D6): what the new server reads about the move
//! it received (the old origin, when it committed, the bundle's origin inventory), which items an
//! administrator marked fixed, and which provider tests passed on the source during the move.

use std::sync::Arc;

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_relocation_api::{Manifest, ReceiveState};

use crate::target::{latest_receive, load_manifest};
use crate::{RelocationError, SCHEMA};

/// The move this instance received and committed.
#[derive(Debug, Clone)]
pub struct CommittedMove {
    /// The old server's public origin.
    pub source_origin: String,
    /// When the move committed here.
    pub committed_at: Timestamp,
    /// The bundle's manifest, when the receive stored it.
    pub manifest: Option<Manifest>,
}

/// The latest receive when it committed, `None` for an instance that never received a move.
///
/// # Errors
/// A database failure.
pub async fn committed_move(
    db: &Db,
    clock: &Arc<dyn Clock>,
) -> Result<Option<CommittedMove>, RelocationError> {
    let Some(row) = latest_receive(db, clock).await? else {
        return Ok(None);
    };
    let Some(committed_at) = row
        .committed_at
        .filter(|_| row.state == ReceiveState::Committed)
    else {
        return Ok(None);
    };
    Ok(Some(CommittedMove {
        source_origin: row.source_origin,
        committed_at,
        manifest: load_manifest(db, clock, row.id).await?,
    }))
}

/// An item an administrator marked fixed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoneItem {
    /// The list's stable key.
    pub item: String,
    /// Who marked it.
    pub done_by: Option<Uuid>,
    /// When.
    pub done_at: Timestamp,
}

/// Every item marked fixed.
///
/// # Errors
/// A database failure.
pub async fn reconnect_done(db: &Db, cx: &Ctx) -> Result<Vec<DoneItem>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let rows = sqlx::query("SELECT item, done_by, done_at FROM relocation.reconnect_done")
        .fetch_all(&mut *tx)
        .await?;
    tx.rollback().await?;
    rows.iter()
        .map(|r| {
            Ok(DoneItem {
                item: r.try_get("item")?,
                done_by: r.try_get("done_by")?,
                done_at: r.try_get("done_at")?,
            })
        })
        .collect()
}

/// Marks `item` fixed; marking it again keeps the first record.
///
/// # Errors
/// A database failure.
pub async fn mark_reconnect_done(
    db: &Db,
    cx: &Ctx,
    item: &str,
    by: Option<Uuid>,
) -> Result<(), RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    sqlx::query(
        "INSERT INTO relocation.reconnect_done (item, done_by, done_at) VALUES ($1, $2, $3)
         ON CONFLICT (item) DO NOTHING",
    )
    .bind(item)
    .bind(by)
    .bind(cx.now())
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// The providers whose test at `origin` passed during `attempt`.
///
/// # Errors
/// A database failure.
pub async fn passed_provider_tests(
    db: &Db,
    cx: &Ctx,
    attempt: Uuid,
    origin: &str,
) -> Result<Vec<Uuid>, RelocationError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let ids = sqlx::query_scalar(
        "SELECT provider_id FROM relocation.provider_test
         WHERE attempt_id = $1 AND origin = $2 AND status = 'passed'",
    )
    .bind(attempt)
    .bind(origin)
    .fetch_all(&mut *tx)
    .await?;
    tx.rollback().await?;
    Ok(ids)
}
