//! The purge fence (PL7, ADR-0115, plan T3).
//!
//! `analytics.purge_fence` holds one row. The plugin purge sets `purging_since` first, taking the
//! row `FOR UPDATE`, which waits for every in-flight writer that holds it `FOR SHARE`. An
//! Analytics write path that runs from a job, a consumer or a route reads the row `FOR SHARE` in
//! its own transaction ([`begin_write`], [`ensure_open`]) and writes nothing while it is set: a
//! route answers `Disabled`, a job snoozes, the consumer defers. The fence is cleared only by
//! [`clear_purge_fence_before`], which the composition root calls when the plugin is enabled
//! again. The check holds across processes and does not depend on the plugin gate's refresh.
//!
//! The writes Analytics makes outside Postgres (ClickHouse, the archive, CRM exports) hold no
//! transaction open: each commits a durable claim row in a short fenced transaction
//! ([`begin_write`] checks the fence in it), writes with no transaction open, renews the claim's
//! lease, and deletes the row. A purge that set the fence waits for no transaction; it fails
//! while a live claim row remains and recovers an expired one (`crm_sync_claim`,
//! `reconcile_claim`, the sessions writer and identity push claims). `fence::hold` is gone.
//!
//! `quiesce` and `collector_seen` carry the collector protocol (plan decision 2): while the
//! fence is set the snapshot says `accepting: false`, each collector instance flushes and reports
//! `quiesced`, and the purge proceeds only when every instance seen in the last 24 h has.
//!
//! Privacy transactions (C15 erasure, retention expiry) are exempt through [`exempt`]. Reads are
//! not fenced.

use wrapt_analytics_api::AnalyticsError;
use wrapt_core::{Ctx, Timestamp};
use wrapt_db::{Db, Tx};

use crate::SCHEMA;
use crate::service::{AnalyticsDeps, unavailable};

/// The transaction-local setting that marks a privacy transaction.
const EXEMPT_SETTING: &str = "analytics.fence_exempt";

/// How long a collector instance counts as alive for the purge.
const SEEN_WINDOW_HOURS: i32 = 24;

/// Whether the fence is set, read `FOR SHARE` in the caller's transaction (a purge that sets it
/// waits for this transaction to end). An exempt transaction never sees it set.
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    if is_exempt(tx).await? {
        return Ok(false);
    }
    is_set_for_external(tx).await
}

/// Whether the fence is set, read `FOR SHARE` in the caller's transaction **ignoring** its
/// exemption. Retention expiry keeps its Postgres deletes exempt but fences its ClickHouse work
/// with this read (plan `db-external-calls-analytics` D3.2): a purge that sets the fence waits for
/// the transaction, and while the fence is set the work is parked and nothing is sent.
///
/// # Errors
/// A database failure.
pub(crate) async fn is_set_for_external(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    let set: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL FROM analytics.purge_fence WHERE id FOR SHARE",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(set.unwrap_or(false))
}

/// Marks the caller's transaction as privacy maintenance (C15 erasure, retention expiry): the
/// fence does not stop it, so personal data stays erasable and expirable while a failed purge
/// leaves the plugin in maintenance (ADR-0115). The mark lasts to the end of the transaction;
/// ordinary writers never set it. Such a transaction does not take the fence row `FOR SHARE`.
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

/// [`is_set`] as an [`AnalyticsError`]: `Err(AnalyticsError::Disabled)` while the fence is set.
///
/// # Errors
/// `Disabled` when set, `Internal` when the store does not answer.
pub(crate) async fn ensure_open(tx: &mut Tx) -> Result<(), AnalyticsError> {
    if is_set(tx).await.map_err(unavailable)? {
        return Err(AnalyticsError::Disabled);
    }
    Ok(())
}

/// Opens a transaction and checks the fence in it: the write that follows is inside the guarded
/// transaction.
///
/// # Errors
/// `Disabled` while the fence is set, `Internal` when the store does not answer.
pub(crate) async fn begin_write(db: &Db, cx: &Ctx) -> Result<Tx, AnalyticsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    if let Err(e) = ensure_open(&mut tx).await {
        let _ = tx.rollback().await;
        return Err(e);
    }
    Ok(tx)
}

/// A start-of-job (or per-batch) check in its own short transaction.
///
/// # Errors
/// `Disabled` while the fence is set, `Internal` when the store does not answer.
pub(crate) async fn check(db: &Db, cx: &Ctx) -> Result<(), AnalyticsError> {
    let tx = begin_write(db, cx).await?;
    tx.rollback().await.map_err(unavailable)
}

/// Sets the fence and the collector `quiesce` flag, stamped with the database clock. Takes the row
/// `FOR UPDATE` first, so it waits for the writers that hold it `FOR SHARE`, and only then sets
/// it. Idempotent: every attempt stamps the fence with its own time (and bumps the change counter), so
/// a delayed enable that started before this attempt cannot clear it ([`clear_purge_fence_before`]).
///
/// # Errors
/// `Internal` when the store does not answer.
pub(crate) async fn set(deps: &AnalyticsDeps, cx: &Ctx) -> Result<(), AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO analytics.purge_fence (id, purging_since) VALUES (true, clock_timestamp()) \
         ON CONFLICT (id) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    sqlx::query("SELECT 1 FROM analytics.purge_fence WHERE id FOR UPDATE")
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    sqlx::query(
        "UPDATE analytics.purge_fence SET \
            purging_since = clock_timestamp(), \
            quiesce = true, \
            quiesce_at = COALESCE(quiesce_at, clock_timestamp()), \
            change_counter = change_counter + 1 \
         WHERE id",
    )
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// Clears the purge fence for an enable that started at `started`: only when it is not set or the
/// latest purge attempt stamped it before `started`. A purge attempt after the enable began keeps
/// it, so a delayed enable cannot undo a later purge. The composition root calls it when the plugin is enabled again, so
/// the writers resume and the collector accepts again. Idempotent.
///
/// # Errors
/// `Internal` when the store does not answer.
pub async fn clear_purge_fence_before(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    started: Timestamp,
) -> Result<(), AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "UPDATE analytics.purge_fence \
         SET purging_since = NULL, quiesce = false, quiesce_at = NULL \
         WHERE id AND (purging_since IS NULL OR purging_since < $1)",
    )
    .bind(started)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// What the collector snapshot reports about the fence: whether collectors should keep accepting.
///
/// # Errors
/// `Internal` when the store does not answer.
pub async fn accepting(deps: &AnalyticsDeps, cx: &Ctx) -> Result<bool, AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let stopped = collectors_stop(&mut tx).await.map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    Ok(!stopped)
}

/// Whether a purge has told the collectors to stop.
///
/// # Errors
/// A database failure.
pub(crate) async fn collectors_stop(tx: &mut Tx) -> Result<bool, sqlx::Error> {
    let stopped: Option<bool> = sqlx::query_scalar(
        "SELECT purging_since IS NOT NULL OR quiesce FROM analytics.purge_fence WHERE id",
    )
    .fetch_optional(&mut **tx)
    .await?;
    Ok(stopped.unwrap_or(false))
}

/// Records that a collector `instance` asked for a snapshot and reported `state` (`accepting` or
/// `quiesced`; anything else is stored as `accepting`).
///
/// # Errors
/// `Internal` when the store does not answer.
pub async fn record_collector_seen(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    instance: &str,
    state: &str,
) -> Result<(), AnalyticsError> {
    let instance: String = instance.chars().take(200).collect();
    if instance.is_empty() {
        return Ok(());
    }
    let state = if state == "quiesced" {
        "quiesced"
    } else {
        "accepting"
    };
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "INSERT INTO analytics.collector_seen (instance, state, seen_at) \
         VALUES ($1, $2, clock_timestamp()) \
         ON CONFLICT (instance) DO UPDATE SET state = EXCLUDED.state, seen_at = EXCLUDED.seen_at",
    )
    .bind(&instance)
    .bind(state)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// Records that the collector `instance` of a server started (ADR-0133). `alone` names the
/// collectors it takes the place of (`<alone>-…`): a server that is the only one knows that they
/// are gone, also after a crash, and a purge does not wait for them. The new row stays as the
/// evidence that a collector was here ([`super::purge_plugin`]).
///
/// # Errors
/// `Internal` when the store does not answer.
pub async fn record_collector_started(
    deps: &AnalyticsDeps,
    cx: &Ctx,
    instance: &str,
    alone: Option<&str>,
) -> Result<(), AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    if let Some(name) = alone {
        sqlx::query("DELETE FROM analytics.collector_seen WHERE starts_with(instance, $1)")
            .bind(format!("{name}-"))
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
    }
    sqlx::query(
        "INSERT INTO analytics.collector_seen (instance, state, seen_at) \
         VALUES ($1, 'accepting', clock_timestamp()) ON CONFLICT (instance) DO NOTHING",
    )
    .bind(instance)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// The collector instances seen in the last 24 hours that have not reported `quiesced` since the
/// quiesce was set.
///
/// # Errors
/// `Internal` when the store does not answer.
pub(crate) async fn collectors_pending(
    deps: &AnalyticsDeps,
    cx: &Ctx,
) -> Result<Vec<String>, AnalyticsError> {
    let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.map_err(unavailable)?;
    let pending: Vec<String> = sqlx::query_scalar(
        "SELECT c.instance FROM analytics.collector_seen c, analytics.purge_fence f \
         WHERE c.seen_at > clock_timestamp() - make_interval(hours => $1) \
           AND NOT (c.state = 'quiesced' AND f.quiesce_at IS NOT NULL AND c.seen_at >= f.quiesce_at) \
         ORDER BY c.instance",
    )
    .bind(SEEN_WINDOW_HOURS)
    .fetch_all(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.rollback().await.map_err(unavailable)?;
    Ok(pending)
}
