//! The purge fence (PL7 Mail, ADR-0115, plan M3 step 0).
//!
//! `outreach.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the
//! row `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. A Mail
//! write path that runs from a job, a consumer, an MCP tool, a proposal apply or a route reads the
//! row `FOR SHARE` in its own transaction and writes nothing while it is set: a service call
//! answers `Unavailable`, the sweep and the back-fill stop, a consumer defers the event (it keeps
//! its cursor and burns no attempt). The fence is cleared only by [`clear_purge_fence_before`],
//! which the composition root calls when the plugin is enabled again. The check holds across
//! processes and does not depend on the plugin gate's refresh.
//!
//! The provider call of a send (and of an approved proposal) runs inside a [`Hold`]: the
//! transaction that read the row stays open for the whole call and its settling writes, so the
//! purge handler waits for the send to be recorded, and a send that starts after the fence was set
//! never reaches Gmail. The settling writes of a send run in the hold's own transaction, which is
//! [`exempt`] (the hold proves the fence was open when the send began).
//!
//! A person's send needs two Mail-pool connections: the hold, and the short transaction of
//! [`claim_tx`] that commits the `sending` claim before the provider call, so a crash after Gmail
//! took the message leaves the claim behind (ADR-0110 section 11, M1). The settling writes then
//! update that committed row inside the hold. `[db.plugin_pools.mail]` therefore may not be
//! smaller than two (`wrapt-db` enforces it); on a pool of one the claim transaction times out
//! waiting and the send answers `Unavailable` before it reaches Gmail. The proposal apply path
//! still keeps its claim in the hold and works on a pool of one.
//!
//! What is covered: every transaction the module opens goes through [`begin`], is a read
//! annotated `// fence-ok: <why>`, a privacy transaction that marks itself with [`exempt`], or a
//! consumer that checks [`is_set`] first. The structure test
//! `every_pool_transaction_in_the_module_passes_through_the_fence_or_says_why_not` reads the
//! sources and fails on a transaction that does none of these. Reads are not fenced.

use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};
use wrapt_outreach_api::OutreachError;

use crate::SCHEMA;
use crate::service::unavailable;

/// The transaction-local setting that marks maintenance (privacy erasure and expiry, the purge's
/// own deletes) and the settling writes of a send held under a [`Hold`].
const EXEMPT_SETTING: &str = "outreach.fence_exempt";

/// Marks the caller's transaction as maintenance the fence does not stop: C15 erasure and
/// retention expiry (personal data stays erasable while a failed purge leaves the plugin in
/// maintenance, ADR-0115), the purge handler's deletes, and the writes of a send under a
/// [`Hold`]. The mark lasts to the end of the transaction. An exempt transaction takes no fence
/// lock, so it never holds a purge back.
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
        "SELECT purging_since IS NOT NULL FROM outreach.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// [`is_set`] as an [`OutreachError`]: `Err(OutreachError::Unavailable)` when set.
///
/// # Errors
/// `Unavailable` when the fence is set or the store does not answer.
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), OutreachError> {
    if is_set(tx).await.map_err(unavailable)? {
        tracing::info!("an outreach write was refused: the purge fence is set");
        return Err(OutreachError::Unavailable);
    }
    Ok(())
}

/// Begins a transaction and checks the fence in it.
///
/// # Errors
/// `Unavailable` when the fence is set or the store does not answer.
pub(crate) async fn begin(db: &Db, cx: &Ctx) -> Result<Tx, OutreachError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    ensure_open(&mut tx).await?;
    Ok(tx)
}

/// Whether the fence is set, in a short read transaction of its own.
///
/// # Errors
/// `Unavailable` when the store does not answer.
pub(crate) async fn is_set_now(db: &Db, cx: &Ctx) -> Result<bool, OutreachError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let set = is_set(&mut tx).await.map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    Ok(set)
}

/// A transaction that keeps the fence row `FOR SHARE` while the caller makes an outbound call
/// (the Gmail send) and records its outcome. The caller's own Mail writes run in this same
/// transaction ([`Hold::lock`]) and [`Hold::release`] commits them together with the end of the
/// lock; dropping the guard rolls them back. A hold keeps one Mail-pool connection for the whole
/// provider call; a caller that needs its claim durable before that call takes a second one with
/// [`claim_tx`], so such a path needs a Mail pool of at least two.
pub(crate) struct Hold(tokio::sync::Mutex<Tx>);

impl Hold {
    /// The held transaction, for the caller's own Mail statements.
    pub(crate) async fn lock(&self) -> tokio::sync::MutexGuard<'_, Tx> {
        self.0.lock().await
    }

    /// Commits what the hold wrote and ends it (the fence row lock ends with it).
    pub(crate) async fn release(self) -> Result<(), OutreachError> {
        self.0.into_inner().commit().await.map_err(unavailable)
    }
}

/// Opens a [`Hold`], or `Ok(None)` while the fence is set.
///
/// # Errors
/// `Unavailable` when the store does not answer.
pub(crate) async fn hold(db: &Db, cx: &Ctx) -> Result<Option<Hold>, OutreachError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    if is_set(&mut tx).await.map_err(unavailable)? {
        tx.rollback().await.map_err(unavailable)?;
        return Ok(None);
    }
    // The transaction sits idle while another connection makes the outbound call, which may run
    // longer than the session's idle-in-transaction timeout; the timeout must not end the
    // transaction, or the row lock would go and a purge could finish before the send is recorded.
    sqlx::query("SET LOCAL idle_in_transaction_session_timeout = 0")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    // The hold read the fence open and keeps the lock: its own writes are the settling writes.
    exempt(&mut tx).await.map_err(unavailable)?;
    Ok(Some(Hold(tokio::sync::Mutex::new(tx))))
}

/// A short transaction of its own for the `sending` claim of a send under `hold`: the caller
/// inserts the claim, then commits it before the provider call, so the claim outlives a crash
/// during the call (the hold's own transaction commits only at [`Hold::release`]). It takes a
/// second connection of the Mail pool and is [`exempt`]: `hold` (taken as proof) read the fence
/// open and keeps the row `FOR SHARE`, so the purge cannot start until the send is recorded.
///
/// # Errors
/// `Unavailable` when the store does not answer or no connection frees up in the acquire
/// timeout (a Mail pool of one).
pub(crate) async fn claim_tx(db: &Db, cx: &Ctx, _hold: &Hold) -> Result<Tx, OutreachError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    exempt(&mut tx).await.map_err(unavailable)?;
    Ok(tx)
}

/// Sets the fence, stamped with the database clock (the real time, whatever clock the caller's
/// context carries; [`clear_purge_fence_before`] compares it with the time an enable started).
/// Takes the row `FOR UPDATE` first, so it waits for the writers that hold it `FOR SHARE`, and
/// only then sets it. Idempotent: every call advances the time, so an enable that started before a
/// retried purge cannot clear its fence.
///
/// # Errors
/// `Unavailable` when the store does not answer.
pub(crate) async fn set(db: &Db, cx: &Ctx) -> Result<(), OutreachError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    exempt(&mut tx).await.map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO outreach.purge_fence (id, purging_since) VALUES (true, NULL) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query("SELECT 1 FROM outreach.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    sqlx::query(
        "UPDATE outreach.purge_fence \
         SET purging_since = clock_timestamp() WHERE id",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// Clears the purge fence for an enable that started at `started`: only when it is not set or
/// was set before `started`. A purge that set it after the enable began keeps it, so a delayed
/// enable cannot undo a later purge. The composition root calls it when the Mail plugin is
/// enabled again, so the writers resume. Idempotent.
///
/// # Errors
/// [`OutreachError::Unavailable`] when the store does not answer.
pub async fn clear_purge_fence_before(
    db: &Db,
    cx: &Ctx,
    started: wrapt_core::Timestamp,
) -> Result<(), OutreachError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "UPDATE outreach.purge_fence SET purging_since = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}
