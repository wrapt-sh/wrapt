//! The purge fence (PL7, ADR-0115, plan T2).
//!
//! `notes.purge_fence` holds one row, and a statement-level trigger on every other Notes table
//! (migration `20261122120000_purge_fence.sql`) reads it `FOR SHARE` and refuses the write while
//! `purging_since` is set. The plugin purge sets it first, taking the row `FOR UPDATE`, which
//! waits for every writer in flight (they hold it `FOR SHARE` to commit); a writer that starts
//! later sees it set. The check holds across processes and does not depend on the plugin gate's
//! refresh. A fenced write surfaces as a database error (`55000`): routes answer `503`, jobs
//! retry and are then held by the gate.
//!
//! Every maintenance path whose transaction must still write while the fence is set marks it
//! with [`exempt`]: C15 erasure and retention cleanup (`NotesPrivacy`, page purges, forced
//! compaction, `notes.housekeeping`), the collaboration leader's upkeep and the requests of a
//! system caller (privacy rewrites), and the purge handler's own deletes. The mark is
//! transaction-local; an exempt transaction takes no fence lock, so it never holds a purge back.
//! The fence is cleared by [`clear_purge_fence`] or [`clear_purge_fence_before`], which the
//! composition root calls when the plugin is enabled again.

use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_notes_api::NotesError;

use crate::{NotesDeps, SCHEMA};

/// The transaction-local setting the trigger reads.
const EXEMPT_SETTING: &str = "notes.fence_exempt";

/// Marks the caller's transaction as maintenance the fence does not stop (see the module
/// documentation). The mark lasts to the end of the transaction and covers every helper it calls.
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

/// Sets the fence, stamped with the database clock (the real time, whatever clock the caller's
/// context carries; [`clear_purge_fence_before`] compares it with the time an enable started).
/// Takes the row `FOR UPDATE` first, so it waits for the writers that hold it `FOR SHARE`, and
/// only then sets it. Every call advances the time, so an
/// enable that started before a retried purge cannot clear its fence.
///
/// # Errors
/// A database failure.
pub(crate) async fn set(deps: &NotesDeps, cx: &Ctx) -> Result<(), String> {
    let store = |e: &dyn std::fmt::Display| e.to_string();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| store(&e))?;
    sqlx::query(
        "INSERT INTO notes.purge_fence (id, purging_since) VALUES (true, NULL) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .map_err(|e| store(&e))?;
    sqlx::query("SELECT 1 FROM notes.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(|e| store(&e))?;
    sqlx::query(
        "UPDATE notes.purge_fence SET purging_since = clock_timestamp() \
         WHERE id",
    )
    .execute(&mut *tx)
    .await
    .map_err(|e| store(&e))?;
    tx.commit().await.map_err(|e| store(&e))?;
    Ok(())
}

/// Records that the purge completed, as its last step: sets `purged` and removes the leader row
/// a leader may have taken after the purge deleted the rows. The collaboration leader refuses
/// to take over once it is set (see `take_epoch`). Never cleared: a purged plugin cannot be
/// enabled. Idempotent.
///
/// # Errors
/// A database failure.
pub(crate) async fn mark_purged(deps: &NotesDeps, cx: &Ctx) -> Result<(), String> {
    let store = |e: &dyn std::fmt::Display| e.to_string();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| store(&e))?;
    exempt(&mut tx).await.map_err(|e| store(&e))?;
    // The row lock waits for a leader that is taking over (it holds the row `FOR SHARE`).
    sqlx::query("SELECT 1 FROM notes.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(|e| store(&e))?;
    sqlx::query("UPDATE notes.purge_fence SET purged = true WHERE id")
        .execute(&mut *tx)
        .await
        .map_err(|e| store(&e))?;
    sqlx::query("DELETE FROM notes.collab_leader")
        .execute(&mut *tx)
        .await
        .map_err(|e| store(&e))?;
    tx.commit().await.map_err(|e| store(&e))?;
    Ok(())
}

/// Clears the purge fence. The composition root calls it when the Notes plugin is enabled again,
/// so the writers resume. Idempotent.
///
/// # Errors
/// [`NotesError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence(deps: &NotesDeps, cx: &Ctx) -> Result<(), NotesError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|_| NotesError::Unavailable)?;
    sqlx::query("UPDATE notes.purge_fence SET purging_since = NULL WHERE id")
        .execute(&mut *tx)
        .await
        .map_err(|_| NotesError::Unavailable)?;
    tx.commit().await.map_err(|_| NotesError::Unavailable)?;
    Ok(())
}

/// [`clear_purge_fence`] for an enable that started at `started`: clears the fence only when it
/// is not set or was set before `started`. A purge that set it after the enable began keeps it,
/// so a delayed enable cannot undo a later purge. Idempotent.
///
/// # Errors
/// [`NotesError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &NotesDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), NotesError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|_| NotesError::Unavailable)?;
    sqlx::query(
        "UPDATE notes.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(|_| NotesError::Unavailable)?;
    tx.commit().await.map_err(|_| NotesError::Unavailable)?;
    Ok(())
}
