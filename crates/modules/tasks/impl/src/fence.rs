//! The purge fence (PL7, ADR-0115, plan T3 step 0).
//!
//! `tasks.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the row
//! `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. A Tasks write
//! path that runs from a job, a consumer, an MCP tool, a proposal apply or a route reads the row
//! `FOR SHARE` in its own transaction and writes nothing while it is set: a service call answers
//! `Unavailable`, a job ends cancelled (no retry), a consumer acknowledges the event. The fence
//! is cleared only by [`clear_purge_fence`], which the composition root calls when the plugin is
//! enabled again. The check holds across processes and does not depend on the plugin gate's
//! refresh.
//!
//! What is covered: every transaction the module opens goes through [`begin`], [`retry_tx`] or
//! [`dedupe`] (they check the fence in their own transaction), is a privacy transaction marked
//! through [`exempt`], or is a read annotated `// fence-ok: <why>`. The structure test
//! `every_pool_transaction_in_the_module_passes_through_the_fence_or_says_why_not` reads the
//! sources and fails on a transaction that does none of these. The search provider's
//! `documents` and `list_ids` read nothing while the fence is set, so a delayed index operation
//! cannot rebuild a document. Reads of the service are not fenced. Privacy transactions
//! (erasure and retention expiry) are exempt.

use futures_core::future::BoxFuture;
use wrapt_core::Ctx;
use wrapt_db::{Db, DbError, RetryPolicy, Transient, Tx};

use crate::SCHEMA;
use crate::TasksDeps;
use crate::service::Failure;

/// Whether the fence is set, read `FOR SHARE` in the caller's transaction (a purge that sets it
/// waits for this transaction to end). An exempt transaction never sees it set.
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    if is_exempt(tx).await? {
        return Ok(false);
    }
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM tasks.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// The transaction-local setting that marks a privacy transaction.
const EXEMPT_SETTING: &str = "tasks.fence_exempt";

/// Marks the caller's transaction as privacy maintenance (C15 erasure, retention expiry): the
/// fence does not stop it, so personal data stays erasable and expirable while a failed purge
/// leaves the plugin in maintenance (ADR-0115). The mark lasts to the end of the transaction;
/// ordinary writers never set it. Such a transaction does not take the fence row `FOR SHARE`, so
/// it does not hold the purge back.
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
///
/// # Errors
/// `Fenced`, or a database failure.
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), Failure> {
    if is_set(tx).await? {
        return Err(Failure::Fenced);
    }
    Ok(())
}

/// Begins a transaction and checks the fence in it.
///
/// # Errors
/// `Fenced`, or a database failure.
pub(crate) async fn begin(db: &Db, cx: &Ctx) -> Result<Tx, Failure> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    ensure_open(&mut tx).await?;
    Ok(tx)
}

/// `wrapt_db::retry_tx` with the fence checked first in every attempt: the same retry policy
/// (a transient conflict runs the work again in a new transaction), written out here because the
/// check has to run in the transaction before the closure borrows it.
///
/// # Errors
/// The closure's error, `Fenced`, or a database failure.
pub(crate) async fn retry_tx<T, F>(db: &Db, cx: &Ctx, work: F) -> Result<T, Failure>
where
    F: for<'t> FnMut(&'t mut Tx) -> BoxFuture<'t, Result<T, Failure>>,
{
    retry(db, cx, false, work).await
}

/// [`retry_tx`] for the privacy sweeper's expiry: the transaction is marked exempt instead of
/// checked.
///
/// # Errors
/// The closure's error or a database failure.
pub(crate) async fn retry_tx_exempt<T, F>(db: &Db, cx: &Ctx, work: F) -> Result<T, Failure>
where
    F: for<'t> FnMut(&'t mut Tx) -> BoxFuture<'t, Result<T, Failure>>,
{
    retry(db, cx, true, work).await
}

async fn retry<T, F>(db: &Db, cx: &Ctx, exempt_tx: bool, mut work: F) -> Result<T, Failure>
where
    F: for<'t> FnMut(&'t mut Tx) -> BoxFuture<'t, Result<T, Failure>>,
{
    let policy = RetryPolicy::default();
    let mut attempt = 1_u32;
    loop {
        let outcome: Result<T, Failure> = async {
            let mut tx = Tx::begin(db, SCHEMA, cx).await?;
            if exempt_tx {
                exempt(&mut tx).await?;
            } else {
                ensure_open(&mut tx).await?;
            }
            let value = work(&mut tx).await?;
            tx.commit().await?;
            Ok(value)
        }
        .await;
        match outcome {
            Err(error) if attempt < policy.max_attempts && error.is_transient_conflict() => {
                tracing::warn!(
                    attempt,
                    "a tasks transaction hit a transient conflict; running it again"
                );
                tokio::time::sleep(policy.delay(attempt, 0.0)).await;
                attempt += 1;
            }
            other => return other,
        }
    }
}

/// Whether the fence is set, in a short read transaction of its own.
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set_now(db: &Db, cx: &Ctx) -> Result<bool, Failure> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    let set = is_set(&mut tx).await?;
    tx.rollback().await?;
    Ok(set)
}

/// Sets the fence, stamped with the database clock (the real time, whatever clock the caller's
/// context carries; [`clear_purge_fence_before`] compares it with the time an enable started).
/// Takes the row `FOR UPDATE` first, so it waits for the writers that hold it `FOR SHARE`, and
/// only then sets it. Every call advances the time, so an
/// enable that started before a retried purge cannot clear its fence.
///
/// # Errors
/// [`Failure`] when the store does not answer.
pub(crate) async fn set(deps: &TasksDeps, cx: &Ctx) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    // Waits for the files that are being saved, and refuses new ones from here on: Files takes
    // the other side of this lock (`guard_shared`) and cannot read the row below.
    sqlx::query("SELECT wrapt_api_v1.fence_set($1)")
        .bind(wrapt_tasks_api::MODULE)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO tasks.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("SELECT 1 FROM tasks.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE tasks.purge_fence SET purging_since = clock_timestamp() \
         WHERE id",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Clears the purge fence. The composition root calls it when the Tasks plugin is enabled again,
/// so the writers resume; it also restores the first project's default catalog if a purge that
/// failed late had deleted it. Idempotent.
///
/// # Errors
/// [`wrapt_tasks_api::TasksError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence(
    deps: &TasksDeps,
    cx: &Ctx,
) -> Result<(), wrapt_tasks_api::TasksError> {
    clear(deps, cx, None).await
}

/// [`clear_purge_fence`] for an enable that started at `started`: clears the fence only when it
/// is not set or was set before `started`. A purge that set it after the enable began keeps it,
/// so a delayed enable cannot undo a later purge. Idempotent.
///
/// # Errors
/// [`wrapt_tasks_api::TasksError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &TasksDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), wrapt_tasks_api::TasksError> {
    clear(deps, cx, Some(started)).await
}

async fn clear(
    deps: &TasksDeps,
    cx: &Ctx,
    started: Option<wrapt_core::Timestamp>,
) -> Result<(), wrapt_tasks_api::TasksError> {
    let unavailable = |_: DbError| wrapt_tasks_api::TasksError::Unavailable;
    let unavailable_sql = |_: sqlx::Error| wrapt_tasks_api::TasksError::Unavailable;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    // In the order of `set`: Files' fence, then the own one.
    sqlx::query("SELECT wrapt_api_v1.fence_clear($1, COALESCE($2, 'infinity'))")
        .bind(wrapt_tasks_api::MODULE)
        .bind(started)
        .execute(&mut *tx)
        .await
        .map_err(unavailable_sql)?;
    let cleared = sqlx::query(
        "UPDATE tasks.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR $1::timestamptz IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(unavailable_sql)?
    .rows_affected()
        > 0;
    if cleared {
        restore_catalog(&mut tx).await.map_err(unavailable_sql)?;
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

/// Restores the first project's default catalog when it has no task type, in the transaction
/// that clears the fence (which holds the fence row, so a purge cannot start in between): a
/// purge that failed in its last steps, after the catalog rows were deleted, would otherwise
/// leave the plugin enabled with a first project that cannot create tasks.
async fn restore_catalog(tx: &mut Tx) -> Result<(), sqlx::Error> {
    crate::catalog_seed::restore_default_catalog(tx).await?;
    Ok(())
}

/// Gives the first project the types and fields every project begins with, when it has none. For
/// Tasks as a program of its own: its package has only the tables, and a purge, which only Wrapt
/// does, deletes them all, so there is no fence to clear.
///
/// # Errors
/// [`wrapt_tasks_api::TasksError::Unavailable`] when the store does not answer.
pub async fn seed_first_project(
    deps: &TasksDeps,
    cx: &Ctx,
) -> Result<(), wrapt_tasks_api::TasksError> {
    let unavailable = |error: &dyn std::fmt::Display| {
        tracing::error!(%error, "the first project has no types yet");
        wrapt_tasks_api::TasksError::Unavailable
    };
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx)
        .await
        .map_err(|e| unavailable(&e))?;
    restore_catalog(&mut tx)
        .await
        .map_err(|e| unavailable(&e))?;
    tx.commit().await.map_err(|e| unavailable(&e))
}

/// The consumers' `dedupe` (`wrapt_events::dedupe`) with the fence: `Ok(false)`, "nothing to
/// do", while the fence is set, so the consumer acknowledges the event and writes and enqueues
/// nothing. A set fence also means the event is not recorded as processed: a purge deletes the
/// rows it would have written.
///
/// # Errors
/// A database failure.
pub(crate) async fn dedupe(
    tx: &mut Tx,
    consumer: &str,
    event_id: wrapt_events::EventId,
) -> Result<bool, wrapt_events::EventsError> {
    if is_set(tx).await? {
        tracing::info!(
            consumer,
            "a tasks consumer skipped an event: the purge fence is set"
        );
        return Ok(false);
    }
    wrapt_events::dedupe(tx, consumer, event_id).await
}

impl Failure {
    /// Whether the failure is the purge fence.
    pub(crate) fn is_fenced(&self) -> bool {
        matches!(self, Self::Fenced)
    }
}
