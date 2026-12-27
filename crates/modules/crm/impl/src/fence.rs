//! The purge fence (PL7 CRM, ADR-0115, plan T3 step 0).
//!
//! `crm.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the row
//! `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. A CRM write
//! path that runs from a job, a consumer or a route reads the row `FOR SHARE` in its own
//! transaction and writes nothing while it is set: a route or job answers `Disabled`, a consumer
//! acknowledges the event. The fence is cleared only by [`clear_purge_fence`], which the
//! composition root calls when the plugin is enabled again. The check holds across processes and
//! does not depend on the plugin gate's refresh.
//!
//! What is covered (the choke points, not every transaction):
//! - [`crate::service::in_tx`]: every route, tool, apply handler, feed and job write that runs
//!   through the retried transaction;
//! - `Service::begin_write`: the writes that open a transaction of their own (override removal,
//!   the replay ledger of tool calls, the summary reconcile, the Inbox resolve enqueue);
//! - the consumers (`dedupe`), the apply ledger settlement and the two back-fills.
//!
//! Reads are not fenced, except the search provider (a delayed index operation must not rebuild
//! documents). Privacy transactions (erasure) and the retention job are exempt through [`exempt`].

use wrapt_core::Ctx;
use wrapt_crm_api::CrmError;
use wrapt_db::Tx;

use crate::SCHEMA;
use crate::service::Failure;

/// Whether the fence is set, read `FOR SHARE` in the caller's transaction (a purge that sets it
/// waits for this transaction to end). An exempt transaction (see [`exempt`]) never sees it set
/// and does not hold the purge back.
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    if is_exempt(tx).await? {
        return Ok(false);
    }
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM crm.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// The transaction-local setting that marks a privacy or retention transaction.
const EXEMPT_SETTING: &str = "crm.fence_exempt";

/// Marks the caller's transaction as privacy maintenance (C15 erasure, retention expiry): the
/// fence does not stop it, so personal data stays erasable and expirable while a failed purge
/// leaves the plugin in maintenance (ADR-0115). The mark lasts to the end of the transaction and
/// covers every helper the transaction calls; ordinary writers never set it.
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

/// [`is_set`] as a [`Failure`]: `Err(Disabled)` when set (the plugin is being purged).
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), Failure> {
    if is_set(tx).await? {
        return Err(Failure::Error(CrmError::Disabled));
    }
    Ok(())
}

/// Sets the fence, stamped with the database clock. Takes the row `FOR UPDATE` first, so it waits
/// for the writers that hold it `FOR SHARE`, and only then sets it. Every call advances the time, so an
/// enable that started before a retried purge cannot clear its fence.
///
/// # Errors
/// [`CrmError::Unavailable`] when the store does not answer.
pub(crate) async fn set(deps: &crate::CrmDeps, cx: &Ctx) -> Result<(), CrmError> {
    let unavailable = |_: wrapt_db::DbError| CrmError::Unavailable;
    let unavailable_sql = |_: sqlx::Error| CrmError::Unavailable;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO crm.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable_sql)?;
    sqlx::query("SELECT 1 FROM crm.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(unavailable_sql)?;
    sqlx::query(
        "UPDATE crm.purge_fence SET purging_since = clock_timestamp() \
         WHERE id",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable_sql)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

/// Clears the purge fence. The composition root calls it when the CRM plugin is enabled again, so
/// the writers resume. Idempotent.
///
/// # Errors
/// [`CrmError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence(deps: &crate::CrmDeps, cx: &Ctx) -> Result<(), CrmError> {
    let unavailable = |_: wrapt_db::DbError| CrmError::Unavailable;
    let unavailable_sql = |_: sqlx::Error| CrmError::Unavailable;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query("UPDATE crm.purge_fence SET purging_since = NULL WHERE id")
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
/// [`CrmError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &crate::CrmDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), CrmError> {
    let unavailable = |_: wrapt_db::DbError| CrmError::Unavailable;
    let unavailable_sql = |_: sqlx::Error| CrmError::Unavailable;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "UPDATE crm.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(unavailable_sql)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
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
            "a crm consumer skipped an event: the purge fence is set"
        );
        return Ok(false);
    }
    wrapt_events::dedupe(tx, consumer, event_id).await
}
