//! The purge fence (PL5, ADR-0115, plan T3 step 0).
//!
//! `meetings.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the
//! row `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. A Meetings
//! write path that runs from a job, a consumer or a route reads the row `FOR SHARE` in its own
//! transaction and writes nothing while it is set: a job ends cancelled (no retry), a consumer
//! defers the event (it waits with its cursor kept), a route answers `Unavailable`. The fence is cleared only by
//! [`clear_purge_fence`], which the composition root calls when the plugin is enabled again. The
//! check holds across processes and does not depend on the plugin gate's refresh.
//!
//! What is covered (the choke points, not every transaction):
//! - `meeting::load(.., lock = true)`: every write that takes a meeting row lock (the REST edits
//!   through `write::open`, the `meetings.process` steps through `process::recheck`, the CRM match
//!   result, recording fetch and packaging, the apply handler, the calendar resolution);
//! - `meeting::lock_keys`: the import and the calendar resolution, which may create a meeting;
//! - the consumers and jobs that write without a meeting lock: the Granola, calendar and
//!   recording ingest consumers, the task-state, CRM and project consumers, the calendar series
//!   jobs, the held-meeting job and the Zoom host check.
//!
//! Reads are not fenced. Privacy transactions (erasure and retention expiry) are exempt through
//! [`exempt`].

use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_events::HandlerError;

use crate::SCHEMA;
use crate::deps::MeetingsDeps;
use crate::failure::Failure;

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
        "SELECT purging_since IS NOT NULL FROM meetings.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// The transaction-local setting that marks a privacy transaction.
const EXEMPT_SETTING: &str = "meetings.fence_exempt";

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
/// `FOR SHARE`, and only then sets it. Every call restamps, so a retried purge
/// advances the time and an enable that started before it cannot clear the fence.
///
/// # Errors
/// [`Failure`] when the store does not answer.
pub(crate) async fn set(deps: &MeetingsDeps, cx: &Ctx) -> Result<(), Failure> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await?;
    sqlx::query(
        "INSERT INTO meetings.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("SELECT 1 FROM meetings.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE meetings.purge_fence SET purging_since = clock_timestamp() \
         WHERE id",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Clears the purge fence. The composition root calls it when the Meetings plugin is enabled
/// again, so the writers resume. Idempotent.
///
/// # Errors
/// [`wrapt_meetings_api::MeetingsError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence(
    deps: &MeetingsDeps,
    cx: &Ctx,
) -> Result<(), wrapt_meetings_api::MeetingsError> {
    let unavailable = |_: wrapt_db::DbError| wrapt_meetings_api::MeetingsError::Unavailable;
    let unavailable_sql = |_: sqlx::Error| wrapt_meetings_api::MeetingsError::Unavailable;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query("UPDATE meetings.purge_fence SET purging_since = NULL WHERE id")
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
/// [`wrapt_meetings_api::MeetingsError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &MeetingsDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), wrapt_meetings_api::MeetingsError> {
    let unavailable = |_: wrapt_db::DbError| wrapt_meetings_api::MeetingsError::Unavailable;
    let unavailable_sql = |_: sqlx::Error| wrapt_meetings_api::MeetingsError::Unavailable;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "UPDATE meetings.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(unavailable_sql)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(())
}

/// The consumers' `dedupe` (`wrapt_events::dedupe`) with the fence: while the fence is set it
/// returns a deferred [`HandlerError`], so the event waits with its cursor kept and no attempt
/// used (the pattern of the Campaigns consumers) and the consumer writes and enqueues nothing.
/// Acknowledging it instead would lose an event that arrives in the window where the plugin was
/// enabled again but the fence is not yet cleared (ADR-0115, "Enable clears the fence,
/// asynchronously"). A set fence also means the event is not recorded as processed: a purge
/// deletes the rows it would have written. Privacy transactions are exempt ([`exempt`]) and are
/// never deferred. `Ok(false)` still means the event was already processed.
///
/// # Errors
/// [`HandlerError::Defer`] while the fence is set; a retryable error on a database failure.
pub(crate) async fn dedupe(
    tx: &mut Tx,
    consumer: &str,
    event_id: wrapt_events::EventId,
) -> Result<bool, HandlerError> {
    let retryable = |error: &dyn std::fmt::Display| {
        tracing::warn!(%error, consumer, "a meetings consumer could not check the fence");
        HandlerError::retryable("the meetings store is unavailable")
    };
    if is_set(tx).await.map_err(|e| retryable(&e))? {
        tracing::info!(
            consumer,
            "a meetings consumer deferred an event: the purge fence is set"
        );
        return Err(HandlerError::defer("the meetings purge fence is set"));
    }
    wrapt_events::dedupe(tx, consumer, event_id)
        .await
        .map_err(|e| retryable(&e))
}
