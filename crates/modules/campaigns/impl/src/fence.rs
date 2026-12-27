//! The purge fence (PL7, ADR-0115, plan T3).
//!
//! `campaigns.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the
//! row `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. A Campaigns
//! write path that runs from a job, a consumer, a proposal apply or a route reads the row
//! `FOR SHARE` in its own transaction and writes nothing while it is set: a service call answers
//! `Disabled`, a job snoozes (it keeps its attempts and runs again once the fence is cleared), a
//! consumer defers the event (its cursor stays). The fence is cleared only by
//! [`clear_purge_fence_before`], which the composition root calls when the plugin is enabled
//! again. The check holds across processes and does not depend on the plugin gate's refresh.
//!
//! What is covered: every transaction the module opens goes through [`begin`], [`hold`] or
//! `Service::begin` / `in_tx` (they check the fence in their own transaction), is a privacy
//! transaction marked through [`exempt`], or is a read annotated `// fence-ok: <why>`. The
//! structure test `every_pool_transaction_in_the_module_passes_through_the_fence_or_says_why_not`
//! reads the sources and fails on a transaction that does none of these. A write into another
//! module that is made outside a Campaigns transaction (a task, the launch annotation, a CRM
//! person) runs inside a [`Hold`]: the transaction that read the row stays open for the call, so
//! the purge handler waits for the call to end, and a call that starts after the fence was set
//! never starts. The search provider's `documents` and `list_ids` read nothing while the fence is
//! set, so a delayed index operation cannot rebuild a document. Reads of the service are not
//! fenced. Privacy transactions (erasure and retention expiry) are exempt.

use wrapt_campaigns_api::CampaignsError;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};

use crate::SCHEMA;
use crate::service::Failure;

/// The transaction-local setting that marks a privacy transaction.
const EXEMPT_SETTING: &str = "campaigns.fence_exempt";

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
        "SELECT purging_since IS NOT NULL FROM campaigns.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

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

/// [`is_set`] as a [`Failure`]: `Err(Failure::Error(CampaignsError::Disabled))` when set.
///
/// # Errors
/// `Disabled`, or a database failure.
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), Failure> {
    if is_set(tx).await? {
        return Err(Failure::Error(CampaignsError::Disabled));
    }
    Ok(())
}

/// Begins a transaction and checks the fence in it.
///
/// # Errors
/// `Disabled`, or a database failure.
pub(crate) async fn begin(db: &Db, cx: &Ctx) -> Result<Tx, Failure> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    ensure_open(&mut tx).await?;
    Ok(tx)
}

/// How long a job waits while the fence is set.
const FENCED_DELAY: std::time::Duration = std::time::Duration::from_secs(60);

/// A job's first step: `Err(snooze)` while the fence is set, so the job keeps its attempts and
/// runs again after the fence is cleared (a purge cancels the queued ones). The later
/// transactions of the job check the fence again, so a fence set meanwhile still stops its
/// writes.
///
/// # Errors
/// A snooze while the fence is set, or a retryable failure when the store does not answer.
pub(crate) async fn snooze_if_set(db: &Db, cx: &Ctx) -> Result<(), wrapt_jobs::JobError> {
    fn unavailable<E>(_: E) -> wrapt_jobs::JobError {
        wrapt_jobs::JobError::retryable("the fence could not be read")
    }
    // fence-ok: a read of the fence itself, in the same transaction.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let set = is_set(&mut tx).await.map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    if set {
        tracing::info!("a campaigns job waits: the purge fence is set");
        return Err(wrapt_jobs::JobError::snooze(FENCED_DELAY));
    }
    Ok(())
}

/// A transaction that keeps the fence row `FOR SHARE` while the caller writes into another
/// module. Dropping the guard (or [`Hold::release`]) ends the transaction and the row lock.
pub(crate) struct Hold(Tx);

impl Hold {
    /// Ends the hold.
    pub(crate) async fn release(self) -> Result<(), Failure> {
        self.0.rollback().await?;
        Ok(())
    }
}

/// Opens a [`Hold`]; `Disabled` while the fence is set.
///
/// # Errors
/// `Disabled`, or a database failure.
pub(crate) async fn hold(db: &Db, cx: &Ctx) -> Result<Hold, Failure> {
    let mut tx = begin(db, cx).await?;
    // The transaction sits idle while another connection makes the outbound call, which may run
    // longer than the session's idle-in-transaction timeout; the timeout must not end the
    // transaction, or the row lock would go and a purge could finish before the write commits.
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0")
        .execute(&mut *tx)
        .await?;
    Ok(Hold(tx))
}

/// Sets the fence, stamped with the database clock (the real time, whatever clock the caller's
/// context carries; [`clear_purge_fence_before`] compares it with the time an enable started).
/// Takes the row `FOR UPDATE` first, so it waits for the writers that hold it `FOR SHARE`, and
/// only then sets it. Every call advances the time, also on a fence that is already set (a retry
/// of a failed purge), so an enable that started before this purge cannot clear the fence.
///
/// # Errors
/// A database failure.
pub(crate) async fn set(db: &Db, cx: &Ctx) -> Result<(), Failure> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await?;
    sqlx::query(
        "INSERT INTO campaigns.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query("SELECT 1 FROM campaigns.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "UPDATE campaigns.purge_fence \
         SET purging_since = clock_timestamp() WHERE id",
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Clears the purge fence for an enable that started at `started`: only when it is not set or was
/// set before `started`. A purge that set it after the enable began keeps it, so a delayed enable
/// cannot undo a later purge. The composition root calls it when the Campaigns plugin is enabled
/// again, so the writers resume. Idempotent.
///
/// # Errors
/// [`CampaignsError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &crate::CampaignsDeps,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), CampaignsError> {
    let failed = |_: wrapt_db::DbError| CampaignsError::Unavailable;
    let failed_sql = |_: sqlx::Error| CampaignsError::Unavailable;
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(failed)?;
    sqlx::query(
        "UPDATE campaigns.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(failed_sql)?;
    tx.commit().await.map_err(failed)
}
