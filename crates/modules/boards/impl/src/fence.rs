//! The purge fence (PL7, ADR-0115, plan T3), the Meetings fence (PL5) for Boards.
//!
//! `boards.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the row
//! `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. A Boards write
//! path reads the row `FOR SHARE` in its own transaction (`Service::begin_write`) and writes
//! nothing while it is set: a route answers `Unavailable`, a job ends without writing, the
//! collaboration flush hook and the leader's request handler refuse. The fence is cleared only by
//! [`clear_purge_fence`] and [`clear_purge_fence_before`], which the composition root calls when
//! the plugin is enabled again.
//!
//! Reads are not fenced, except that the search provider reads nothing while it is set (so a
//! delayed index operation cannot recreate documents). Privacy transactions (erasure and
//! retention expiry) are exempt through [`exempt`], and so is a flush for a privacy request
//! ([`PrivacyGuard`]).

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;

use crate::service::Failure;
use crate::{BoardsDeps, SCHEMA};

/// Whether the fence is set, read `FOR SHARE` in the caller's transaction (a purge that sets it
/// waits for this transaction to end).
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    if is_exempt(tx).await? {
        return Ok(false);
    }
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM boards.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// The transaction-local setting that marks a privacy transaction.
const EXEMPT_SETTING: &str = "boards.fence_exempt";

/// Marks the caller's transaction as privacy maintenance (C15 erasure, retention expiry): the
/// fence does not stop it, so personal data stays erasable and expirable while a failed purge
/// leaves the plugin in maintenance (ADR-0115). The mark lasts to the end of the transaction and
/// covers every helper the transaction calls; ordinary writers never set it. Such a
/// transaction does not take the fence row `FOR SHARE`, so it does not hold the purge back.
///
/// # Errors
/// A database failure.
pub(crate) async fn exempt(tx: &mut Tx) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT set_config($1, 'on', true)")
        .bind(EXEMPT_SETTING)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

async fn is_exempt(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    let on: Option<String> = sqlx::query_scalar("SELECT current_setting($1, true)")
        .bind(EXEMPT_SETTING)
        .fetch_one(&mut **tx)
        .await?;
    Ok(on.as_deref() == Some("on"))
}

/// [`is_set`] as a [`Failure`]: `Err(Failure::Fenced)` when set.
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), Failure> {
    if is_set(tx).await? {
        return Err(Failure::Fenced);
    }
    Ok(())
}

/// Sets the fence, stamped with the database clock (the real time, whatever clock the caller's
/// context carries; [`clear_purge_fence_before`] compares it with the time an enable started).
/// Takes the row `FOR UPDATE` first, so it waits for the writers that hold it
/// `FOR SHARE`, and only then sets it. Every purge stamps the fence again (a fence left by an
/// earlier failed purge gets the new time), so an enable that began before this purge never
/// clears it ([`clear_purge_fence_before`]).
///
/// # Errors
/// [`Failure`] when the store does not answer.
pub(crate) async fn set(deps: &BoardsDeps, cx: &Ctx) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query(
        "INSERT INTO boards.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("SELECT 1 FROM boards.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await?;
    sqlx::query("UPDATE boards.purge_fence SET purging_since = clock_timestamp() WHERE id")
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// Clears the purge fence. The composition root calls it when the Boards plugin is enabled
/// again, so the writers resume. Idempotent.
///
/// # Errors
/// [`wrapt_boards_api::BoardsError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence(
    deps: &BoardsDeps,
    cx: &Ctx,
) -> Result<(), wrapt_boards_api::BoardsError> {
    let unavailable = |_: wrapt_db::DbError| wrapt_boards_api::BoardsError::Unavailable;
    let unavailable_sql = |_: sqlx::Error| wrapt_boards_api::BoardsError::Unavailable;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query("UPDATE boards.purge_fence SET purging_since = NULL WHERE id")
        .execute(&mut *tx)
        .await
        .map_err(unavailable_sql)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

/// [`clear_purge_fence`] for an enable that started at `started`: clears the fence only when it
/// is not set or was set before `started`. A purge that set it after the enable began keeps it,
/// so a delayed enable cannot undo a later purge. Idempotent.
///
/// # Errors
/// [`wrapt_boards_api::BoardsError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &BoardsDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), wrapt_boards_api::BoardsError> {
    let unavailable = |_: wrapt_db::DbError| wrapt_boards_api::BoardsError::Unavailable;
    let unavailable_sql = |_: sqlx::Error| wrapt_boards_api::BoardsError::Unavailable;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "UPDATE boards.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(unavailable_sql)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

/// Boards whose document a privacy request is working on in this process: a flush of such a
/// document is exempt from the fence, so the dirty document settles before the redaction applies
/// (the actor flushes before it runs a server operation, and the flush hook has no view of why).
static PRIVACY: Mutex<Option<HashMap<Uuid, usize>>> = Mutex::new(None);

/// Marks `board` as being worked on by a privacy request until dropped.
#[derive(Debug)]
pub(crate) struct PrivacyGuard(Uuid);

impl PrivacyGuard {
    /// Marks `board`.
    pub(crate) fn new(board: Uuid) -> Self {
        let mut map = PRIVACY.lock().unwrap_or_else(PoisonError::into_inner);
        *map.get_or_insert_with(HashMap::new)
            .entry(board)
            .or_insert(0) += 1;
        Self(board)
    }
}

impl Drop for PrivacyGuard {
    fn drop(&mut self) {
        let mut map = PRIVACY.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(map) = map.as_mut()
            && let Some(n) = map.get_mut(&self.0)
        {
            *n -= 1;
            if *n == 0 {
                map.remove(&self.0);
            }
        }
    }
}

/// Whether a privacy request is working on `board` in this process.
pub(crate) fn privacy_active(board: Uuid) -> bool {
    PRIVACY
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .as_ref()
        .is_some_and(|map| map.contains_key(&board))
}

/// Whether a queued privacy request (a redaction a worker handed to the leader) is waiting or
/// running for `board`: its flush is exempt too.
///
/// # Errors
/// A database failure.
pub(crate) async fn privacy_queued(tx: &mut Tx, board: Uuid) -> Result<bool, sqlx::Error> {
    let found: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM boards.doc_request \
         WHERE doc_id = $1 AND kind IN ('redact', 'items_privacy') AND finished_at IS NULL LIMIT 1",
    )
    .bind(board)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(found.is_some())
}
