//! The durable claim of an identity push window (plan `db-external-calls-rest` D1, ADR-0074 "As
//! built (raw batch claim)").
//!
//! The push commits an `analytics.identity_push_claim` row (the window `(lower, upper]` of
//! identity rows, the canonical persons it writes, a lease) in a short transaction, writes to
//! ClickHouse with no transaction open, and deletes the claim in a second short transaction that
//! advances `pushed_seq`. A claim is deleted only after ClickHouse finished the window's writes:
//! every insert answered, or [`recover_expired`] found no query of the push running and no async
//! insert of it queued. Every release first runs the release repair ([`repair`]): a person of the
//! window that Postgres no longer holds (an erasure or a retention expiry ran while the window was
//! in flight) is tombstoned in ClickHouse at a version above everything the window wrote.
//!
//! The ClickHouse statements here run with no Postgres transaction open.

use std::time::Duration;

use uuid::Uuid;
use wrapt_analytics_api::AnalyticsError;
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::settle::settled;
use wrapt_core::Ctx;
use wrapt_db::{Db, Tx};

use crate::SCHEMA;
use crate::service::unavailable;

/// Identity rows per window.
pub(crate) const WINDOW: usize = 5_000;
/// Windows one push call drains.
pub(crate) const MAX_WINDOWS: usize = 20;
/// How long the pusher may keep sending after it took the claim.
pub(crate) const PUSH_BUDGET: Duration = Duration::from_secs(120);
/// How long after the last statement may have been sent a claim's lease runs.
pub(crate) const LEASE_GRACE: Duration = Duration::from_secs(60);
/// Persons per repair statement set.
const REPAIR_CHUNK: usize = 500;
/// How many times the barrier recovers an expired claim before it reports busy.
const BARRIER_ROUNDS: usize = 3;

/// The prefix every ClickHouse query id of a claim starts with.
pub(crate) fn query_prefix(claim: Uuid) -> String {
    format!("analytics-identity-push-{}-", claim.hyphenated())
}

/// A claim: the window and the persons it writes.
#[derive(Debug, Clone)]
pub(crate) struct Claim {
    pub(crate) id: Uuid,
    pub(crate) lower: i64,
    pub(crate) upper: i64,
    pub(crate) persons: Vec<Uuid>,
}

/// A claim row as the barrier, the purge and the recovery see it.
#[derive(Debug, Clone, sqlx::FromRow)]
pub(crate) struct Row {
    pub(crate) id: Uuid,
    pub(crate) persons: Vec<Uuid>,
    pub(crate) expired: bool,
}

/// Locks the `identity_state` row (serialises claimers, barriers and completions) and returns
/// `pushed_seq`.
pub(crate) async fn lock_state(tx: &mut Tx) -> Result<i64, AnalyticsError> {
    sqlx::query_scalar("SELECT pushed_seq FROM analytics.identity_state FOR UPDATE")
        .fetch_one(&mut **tx)
        .await
        .map_err(unavailable)
}

/// The claim rows (at most one in practice), with whether the lease has ended on the database
/// clock.
pub(crate) async fn rows(tx: &mut Tx) -> Result<Vec<Row>, AnalyticsError> {
    sqlx::query_as(
        "SELECT id, persons, lease_until <= clock_timestamp() AS expired
           FROM analytics.identity_push_claim ORDER BY claimed_at",
    )
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)
}

/// The `upper` of the window above `lower`: the `window`-th smallest `seq` across the four identity
/// tables, or the largest when fewer remain. `None` when nothing is above `lower`.
pub(crate) async fn window_upper(
    tx: &mut Tx,
    lower: i64,
    window: usize,
) -> Result<Option<i64>, AnalyticsError> {
    let limit = i64::try_from(window).unwrap_or(i64::MAX);
    sqlx::query_scalar(
        "SELECT max(seq) FROM (
           SELECT seq FROM (
             (SELECT seq FROM analytics.person WHERE seq > $1 ORDER BY seq LIMIT $2)
             UNION ALL (SELECT seq FROM analytics.identity_link WHERE seq > $1 ORDER BY seq LIMIT $2)
             UNION ALL (SELECT seq FROM analytics.account WHERE seq > $1 ORDER BY seq LIMIT $2)
             UNION ALL (SELECT seq FROM analytics.account_member WHERE seq > $1 ORDER BY seq LIMIT $2)
           ) u ORDER BY seq LIMIT $2) w",
    )
    .bind(lower)
    .bind(limit)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)
}

/// Inserts the claim in the caller's (claim) transaction. The lease ends `PUSH_BUDGET +
/// LEASE_GRACE` after the database clock now.
pub(crate) async fn insert(tx: &mut Tx, claim: &Claim) -> Result<(), AnalyticsError> {
    let lease = (PUSH_BUDGET + LEASE_GRACE).as_secs_f64();
    sqlx::query(
        "INSERT INTO analytics.identity_push_claim (id, lower_seq, upper_seq, persons, claimed_at, lease_until)
         VALUES ($1, $2, $3, $4, clock_timestamp(), clock_timestamp() + $5::float8 * interval '1 second')",
    )
    .bind(claim.id)
    .bind(claim.lower)
    .bind(claim.upper)
    .bind(&claim.persons)
    .bind(lease)
    .execute(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(())
}

/// The release repair (plan D1.6): tombstones, in ClickHouse, the claim's persons that
/// `analytics.person` no longer holds, at a version drawn from `identity_seq` after the window's
/// writes. A short transaction finds them and draws the version; the statements run with no
/// transaction open.
///
/// # Errors
/// A store or ClickHouse failure; the caller keeps the claim.
pub(crate) async fn repair(
    db: &Db,
    ch: &ClickHouse,
    database: &str,
    cx: &Ctx,
    claim: Uuid,
    persons: &[Uuid],
) -> Result<(), AnalyticsError> {
    if persons.is_empty() {
        return Ok(());
    }
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let found: Result<(Vec<Uuid>, i64), sqlx::Error> = async {
        let gone: Vec<Uuid> = sqlx::query_scalar(
            "SELECT p FROM unnest($1::uuid[]) AS p
              WHERE NOT EXISTS (SELECT 1 FROM analytics.person WHERE person_id = p)",
        )
        .bind(persons)
        .fetch_all(&mut *tx)
        .await?;
        if gone.is_empty() {
            return Ok((gone, 0));
        }
        let version: i64 = sqlx::query_scalar("SELECT nextval('analytics.identity_seq')")
            .fetch_one(&mut *tx)
            .await?;
        Ok((gone, version))
    }
    .await;
    let _ = tx.rollback().await;
    let (gone, version) = found.map_err(unavailable)?;
    if gone.is_empty() {
        return Ok(());
    }
    let tagged = ch.tagged(&format!("{}repair-", query_prefix(claim)));
    for chunk in gone.chunks(REPAIR_CHUNK) {
        for statement in crate::erasure::identity_tombstones(database, chunk, version) {
            tagged.execute(&statement).await.map_err(unavailable)?;
        }
    }
    Ok(())
}

/// Deletes the claim `id` regardless of its lease (the holder or a settled recovery).
pub(crate) async fn release(db: &Db, cx: &Ctx, id: Uuid) -> Result<(), AnalyticsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query("DELETE FROM analytics.identity_push_claim WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)
}

/// The completion: `identity_state FOR UPDATE`, delete the claim and, when it was still there,
/// move `pushed_seq` from `lower` to `upper`. Not fenced: it only moves a watermark that a purge
/// resets anyway. Returns whether the claim was still there.
pub(crate) async fn complete(db: &Db, cx: &Ctx, claim: &Claim) -> Result<bool, AnalyticsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    lock_state(&mut tx).await?;
    let deleted = sqlx::query("DELETE FROM analytics.identity_push_claim WHERE id = $1")
        .bind(claim.id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
    if deleted == 1 {
        sqlx::query("UPDATE analytics.identity_state SET pushed_seq = $2 WHERE pushed_seq = $1")
            .bind(claim.lower)
            .bind(claim.upper)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
    }
    tx.commit().await.map_err(unavailable)?;
    Ok(deleted == 1)
}

/// Releases a claim after the push failed: when ClickHouse has finished every query of the claim
/// the repair runs and the claim is deleted, so the window is tried again on the next run; when a
/// query still runs the claim stays and expires.
pub(crate) async fn settle_failed(
    db: &Db,
    ch: &ClickHouse,
    database: &str,
    cx: &Ctx,
    claim: &Claim,
) {
    match settled(ch, &query_prefix(claim.id)).await {
        Ok(true) => {}
        Ok(false) => {
            tracing::warn!(claim = %claim.id, "an identity push failed while a query of it still runs; the claim stays");
            return;
        }
        Err(e) => {
            tracing::warn!(claim = %claim.id, error = %e, "an identity push claim could not be settled; the claim stays");
            return;
        }
    }
    let released = async {
        repair(db, ch, database, cx, claim.id, &claim.persons).await?;
        release(db, cx, claim.id).await
    }
    .await;
    if let Err(e) = released {
        tracing::warn!(claim = %claim.id, error = %e, "an identity push claim could not be released; the claim stays");
    }
}

/// Settles the claims whose lease has ended (plan D1.6), for each with no transaction open: kills
/// the claim's queries, keeps the claim while any still runs or an async insert of it is queued,
/// runs the release repair, then deletes the claim (only while its lease is still over). An error
/// keeps the claim (logged); a later pass tries again. Returns the number of claims released.
pub(crate) async fn recover_expired(
    db: &Db,
    ch: &ClickHouse,
    database: &str,
    cx: &Ctx,
) -> Result<usize, AnalyticsError> {
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let found = rows(&mut tx).await;
    let _ = tx.rollback().await;
    let mut released = 0;
    for claim in found?.into_iter().filter(|c| c.expired) {
        match settled(ch, &query_prefix(claim.id)).await {
            Ok(true) => {}
            Ok(false) => {
                tracing::info!(claim = %claim.id, "an expired identity push claim still has a query running; kept");
                continue;
            }
            Err(e) => {
                tracing::warn!(claim = %claim.id, error = %e, "an expired identity push claim could not be settled; kept");
                continue;
            }
        }
        if let Err(e) = repair(db, ch, database, cx, claim.id, &claim.persons).await {
            tracing::warn!(claim = %claim.id, error = %e, "the repair of an expired identity push claim failed; kept");
            continue;
        }
        let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
        let deleted = sqlx::query(
            "DELETE FROM analytics.identity_push_claim
              WHERE id = $1 AND lease_until <= clock_timestamp()",
        )
        .bind(claim.id)
        .execute(&mut *tx)
        .await
        .map_err(unavailable)?
        .rows_affected();
        tx.commit().await.map_err(unavailable)?;
        released += usize::try_from(deleted).unwrap_or(0);
    }
    Ok(released)
}

/// What the erasure barrier found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Barrier {
    /// No claim: every batch that could carry an erased person has landed.
    Clear,
    /// A live claim, or one that cannot be settled yet: try again later.
    Busy,
}

/// The erasure barrier (plan D1.7): a short transaction takes `identity_state FOR SHARE` (it waits
/// for a claim transaction in progress, whose reads may predate the erasure) and reads the claims.
/// No claim: [`Barrier::Clear`]. A live claim: [`Barrier::Busy`]. Only expired claims: they are
/// recovered and the barrier looks again, at most [`BARRIER_ROUNDS`] times.
///
/// # Errors
/// A store failure.
pub(crate) async fn barrier(
    db: &Db,
    ch: &ClickHouse,
    database: &str,
    cx: &Ctx,
) -> Result<Barrier, AnalyticsError> {
    for _ in 0..BARRIER_ROUNDS {
        let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
        let read: Result<Vec<Row>, AnalyticsError> = async {
            sqlx::query("SELECT 1 FROM analytics.identity_state FOR SHARE")
                .execute(&mut *tx)
                .await
                .map_err(unavailable)?;
            rows(&mut tx).await
        }
        .await;
        let _ = tx.rollback().await;
        let claims = read?;
        if claims.is_empty() {
            return Ok(Barrier::Clear);
        }
        if claims.iter().any(|c| !c.expired) {
            return Ok(Barrier::Busy);
        }
        recover_expired(db, ch, database, cx).await?;
    }
    Ok(Barrier::Busy)
}

/// The number of claims, after recovering the expired ones (the plugin purge, plan D1.9).
///
/// # Errors
/// A store failure.
pub(crate) async fn remaining_after_recovery(
    db: &Db,
    ch: Option<(&ClickHouse, &str)>,
    cx: &Ctx,
) -> Result<usize, AnalyticsError> {
    if let Some((ch, database)) = ch {
        recover_expired(db, ch, database, cx).await?;
    }
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    let found = rows(&mut tx).await;
    let _ = tx.rollback().await;
    // Without ClickHouse an expired claim cannot be settled here; the purge deletes its row.
    Ok(found?.iter().filter(|c| ch.is_some() || !c.expired).count())
}
