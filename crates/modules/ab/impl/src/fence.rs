//! The purge fence (PL7 A/B Tests, ADR-0115, plan T3 step 0).
//!
//! `experiments.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the
//! row `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. An A/B
//! write path that runs from a job, a consumer or a route reads the row `FOR SHARE` in its own
//! transaction and writes nothing while it is set: a route answers `Disabled`, a job snoozes, the
//! consumer retries (it is held with its cursor, never acknowledged). The fence is cleared only
//! by [`enable_after_purge`], which the composition root calls when the plugin is enabled
//! again. The check holds across processes and does not depend on the plugin gate's refresh.
//!
//! The payload object upload of `ab.publish_payload` holds no transaction: it runs under a
//! publication claim (`experiments.publish_claim`) that the plugin purge refuses to pass (D5).
//!
//! The writes A/B makes outside its own transaction (the graph back-fill of the project
//! back-fill) run inside a [`Hold`]: the
//! transaction that read the row stays open for the call, so the purge handler waits for the call
//! to end, and a call that starts after the fence was set never starts. Nothing inside a hold
//! opens a second A/B transaction that reads the fence.
//!
//! Privacy erasure, export and retention do not read the fence: they stay allowed while the
//! plugin is disabled or in maintenance, as the other removable modules.
//!
//! Reads are not fenced.

use wrapt_ab_api::AbError;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};

use crate::service::unavailable;
use crate::{AbDeps, SCHEMA};

/// Whether the fence is set, read `FOR SHARE` in the caller's transaction (a purge that sets it
/// waits for this transaction to end).
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM experiments.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// [`is_set`] as a [`AbError`]: `Err(AbError::Disabled)` when set (jobs snooze on it,
/// routes answer as for a module that is off).
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), AbError> {
    if is_set(tx).await.map_err(unavailable)? {
        return Err(AbError::Disabled);
    }
    Ok(())
}

/// A transaction that keeps the fence row `FOR SHARE` while the caller writes into another
/// module. Dropping the guard (or [`Hold::release`]) ends the transaction and the row lock.
pub(crate) struct Hold(Tx);

impl Hold {
    /// Ends the hold.
    pub(crate) async fn release(self) -> Result<(), AbError> {
        self.0.rollback().await.map_err(unavailable)
    }
}

/// Opens a [`Hold`], or `Ok(None)` while the fence is set.
pub(crate) async fn hold(db: &Db, cx: &Ctx) -> Result<Option<Hold>, AbError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    if is_set(&mut tx).await.map_err(unavailable)? {
        tx.rollback().await.map_err(unavailable)?;
        return Ok(None);
    }
    // The transaction sits idle while another connection makes the outbound call, which may run
    // longer than the session's idle-in-transaction timeout; the timeout must not end the
    // transaction, or the row lock would go and a purge could finish before the write commits.
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    Ok(Some(Hold(tx)))
}

/// Sets the fence, stamped with the database clock. Takes the row `FOR UPDATE` first, so it
/// waits for the writers that hold it `FOR SHARE`, and only then sets it. Every call advances the time, so an
/// enable that started before a retried purge cannot clear its fence.
///
/// # Errors
/// [`AbError::Internal`] when the store does not answer.
pub(crate) async fn set(deps: &AbDeps, cx: &Ctx) -> Result<(), AbError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO experiments.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query("SELECT 1 FROM experiments.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    sqlx::query(
        "UPDATE experiments.purge_fence \
         SET purging_since = clock_timestamp() WHERE id",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// The enable step after a purge (PL7): in one transaction the fence row is taken `FOR UPDATE`
/// (a purge setting the fence waits for it, so the two never interleave). When the fence was set
/// at or after `started` a later purge owns it and nothing happens (`Ok(false)`: a stale callback
/// neither restores nor clears). Otherwise `restore` runs first (an error leaves the fence as it
/// is and returns that error, so writes stay refused), then the fence is cleared (`Ok(true)`).
/// Idempotent.
///
/// # Errors
/// The `restore` error text, or a store failure.
pub async fn enable_after_purge<F, Fut>(
    deps: &AbDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
    restore: F,
) -> Result<bool, String>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<(), String>>,
{
    let store = |e: sqlx::Error| e.to_string();
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| e.to_string())?;
    // The restore call may outlast the session's idle-in-transaction timeout.
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0")
        .execute(&mut *tx)
        .await
        .map_err(store)?;
    let since: Option<Option<wrapt_core::Timestamp>> =
        sqlx::query_scalar("SELECT purging_since FROM experiments.purge_fence WHERE id FOR UPDATE")
            .fetch_optional(&mut *tx)
            .await
            .map_err(store)?;
    if since.flatten().is_some_and(|set| set >= started) {
        tx.rollback().await.map_err(|e| e.to_string())?;
        return Ok(false);
    }
    restore().await?;
    sqlx::query("UPDATE experiments.purge_fence SET purging_since = NULL WHERE id")
        .execute(&mut *tx)
        .await
        .map_err(store)?;
    tx.commit().await.map_err(|e| e.to_string())?;
    Ok(true)
}
