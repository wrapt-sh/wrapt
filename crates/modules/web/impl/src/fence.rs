//! The purge fence (PL7, ADR-0115, plan T3 step 0).
//!
//! `web.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the row
//! `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. A Web write
//! path that runs from a job, a consumer or a route reads the row `FOR SHARE` in its own
//! transaction and writes nothing while it is set: a route answers `Disabled`, a job snoozes, a
//! consumer acknowledges the event without queueing work. The fence is cleared only by
//! [`clear_purge_fence_before`], which the composition root calls when the plugin is enabled
//! again. The check holds across processes and does not depend on the plugin gate's refresh.
//!
//! The writes Web makes into other modules (the CRM intake and signal feed, the Analytics
//! catalog and session rebuild) run inside a [`hold`] of the fence: the transaction that read the
//! row stays open for the call, so the purge handler waits for the call to end, and a call that
//! starts after the fence was set never starts.
//!
//! Reads are not fenced.

use std::sync::Arc;

use tokio::sync::Mutex;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_web_api::WebError;

use crate::SCHEMA;
use crate::service::{WebDeps, unavailable};

/// Whether the fence is set, read `FOR SHARE` in the caller's transaction (a purge that sets it
/// waits for this transaction to end).
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM web.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// [`is_set`] as a [`WebError`]: `Err(WebError::Disabled)` when set (jobs snooze on it, routes
/// answer as for a module that is off).
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), WebError> {
    if is_set(tx).await.map_err(unavailable)? {
        return Err(WebError::Disabled);
    }
    Ok(())
}

tokio::task_local! {
    /// The transaction of the [`Hold`] whose [`Hold::scope`] this task runs in, so the Web reads
    /// that happen inside the call (the session rules the Analytics rebuilder asks for) reuse its
    /// connection instead of taking a second one from the same pool.
    static HELD: Arc<Mutex<Tx>>;
}

/// The transaction of the enclosing [`Hold::scope`], if any.
pub(crate) fn held() -> Option<Arc<Mutex<Tx>>> {
    HELD.try_with(Arc::clone).ok()
}

/// A transaction that keeps the fence row `FOR SHARE` while the caller writes into another
/// module: `Ok(None)` when the fence is set. The caller does its own Web writes in this same
/// transaction ([`Hold::lock`]) and ends it with [`Hold::commit`]; dropping the guard rolls it
/// back. Nothing inside a hold opens a second transaction from the Web pool (a pool of one
/// connection must not stall).
pub(crate) struct Hold(Arc<Mutex<Tx>>);

impl Hold {
    /// The held transaction, for the caller's own Web statements.
    pub(crate) async fn lock(&self) -> tokio::sync::MutexGuard<'_, Tx> {
        self.0.lock().await
    }

    /// Runs `fut` with the held transaction visible to [`held`].
    pub(crate) async fn scope<F: std::future::Future>(&self, fut: F) -> F::Output {
        HELD.scope(Arc::clone(&self.0), fut).await
    }

    /// Commits the held transaction (the fence row lock ends with it).
    pub(crate) async fn commit(self) -> Result<(), WebError> {
        let tx = Arc::try_unwrap(self.0)
            .map_err(|_| WebError::Internal)?
            .into_inner();
        tx.commit().await.map_err(unavailable)
    }
}

/// Opens a [`Hold`], or `Ok(None)` while the fence is set.
pub(crate) async fn hold(db: &wrapt_db::Db, cx: &Ctx) -> Result<Option<Hold>, WebError> {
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
    Ok(Some(Hold(Arc::new(Mutex::new(tx)))))
}

/// Sets the fence, stamped with the database clock. Takes the row `FOR UPDATE` first, so it
/// waits for the writers that hold it `FOR SHARE`, and only then sets it. Every call advances the time, so an
/// enable that started before a retried purge cannot clear its fence.
///
/// # Errors
/// [`WebError::Internal`] when the store does not answer.
pub(crate) async fn set(deps: &WebDeps, cx: &Ctx) -> Result<(), WebError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO web.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query("SELECT 1 FROM web.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    sqlx::query(
        "UPDATE web.purge_fence SET purging_since = clock_timestamp() \
         WHERE id",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// Clears the purge fence for an enable that started at `started`: only when it is not set or
/// was set before `started`. A purge that set it after the enable began keeps it, so a delayed
/// enable cannot undo a later purge. The composition root calls it when the Web Analytics plugin
/// is enabled again, so the writers resume. Idempotent.
///
/// # Errors
/// [`WebError::Internal`] when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &WebDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), WebError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "UPDATE web.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}
