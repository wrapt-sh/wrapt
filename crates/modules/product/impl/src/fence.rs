//! The purge fence (PL7, ADR-0115, plan T3 step 0).
//!
//! `product.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the
//! row `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. A Product
//! write path that runs from a job, a consumer or a route reads the row `FOR SHARE` in its own
//! transaction and writes nothing while it is set: a route answers `Disabled`, a job snoozes, the
//! consumer retries (it is held with its cursor, never acknowledged). The fence is cleared only
//! by [`clear_purge_fence_before`], which the composition root calls when the plugin is enabled
//! again. The check holds across processes and does not depend on the plugin gate's refresh.
//!
//! The writes Product makes into other modules (the daily usage publish into Analytics, the
//! consumer's fact into the CRM's signal feed, the graph back-fill) run inside a [`Hold`]: the
//! transaction that read the row stays open for the call, so the purge handler waits for the call
//! to end, and a call that starts after the fence was set never starts. The call is made with the
//! guard still in hand; nothing inside a hold opens a second Product transaction.
//!
//! Reads are not fenced.

use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_product_api::ProductError;

use crate::SCHEMA;
use crate::service::{ProductDeps, unavailable};

/// Whether the fence is set, read `FOR SHARE` in the caller's transaction (a purge that sets it
/// waits for this transaction to end).
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM product.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// [`is_set`] as a [`ProductError`]: `Err(ProductError::Disabled)` when set (jobs snooze on it,
/// routes answer as for a module that is off).
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), ProductError> {
    if is_set(tx).await.map_err(unavailable)? {
        return Err(ProductError::Disabled);
    }
    Ok(())
}

/// A transaction that keeps the fence row `FOR SHARE` while the caller writes into another
/// module. Dropping the guard (or [`Hold::release`]) ends the transaction and the row lock.
pub(crate) struct Hold(Tx);

impl Hold {
    /// Ends the hold.
    pub(crate) async fn release(self) -> Result<(), ProductError> {
        self.0.rollback().await.map_err(unavailable)
    }
}

/// Opens a [`Hold`], or `Ok(None)` while the fence is set.
pub(crate) async fn hold(db: &Db, cx: &Ctx) -> Result<Option<Hold>, ProductError> {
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
/// [`ProductError::Internal`] when the store does not answer.
pub(crate) async fn set(deps: &ProductDeps, cx: &Ctx) -> Result<(), ProductError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO product.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query("SELECT 1 FROM product.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    sqlx::query(
        "UPDATE product.purge_fence \
         SET purging_since = clock_timestamp() WHERE id",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// Clears the purge fence for an enable that started at `started`: only when it is not set or
/// was set before `started`. A purge that set it after the enable began keeps it, so a delayed
/// enable cannot undo a later purge. The composition root calls it when the Product Analytics
/// plugin is enabled again, so the writers resume. Idempotent.
///
/// # Errors
/// [`ProductError::Internal`] when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &ProductDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), ProductError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "UPDATE product.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}
