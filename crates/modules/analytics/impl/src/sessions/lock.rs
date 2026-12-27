//! One session writer per property at a time (plan DT5 D5a; plan `db-external-calls-rest` D2).
//!
//! The incremental job, the nightly job and the rebuild take a lease on the property: a row in
//! `analytics.session_writer` committed in a short fenced transaction. The rewrite in ClickHouse
//! runs with no transaction open and no pooled connection held; the lease is renewed while it
//! runs and deleted when the writer is done. Inside the lease a writer reads the session rules,
//! then the ClickHouse version clock, writes the sessions; so a writer that finishes later always
//! carries a higher version and the newer rules.
//!
//! * Every ClickHouse statement of a writer goes through the tagged handle `f` receives (query id
//!   `analytics-sessions-<holder>-<uuid>`), so a recoverer can kill and settle them by prefix.
//! * The row is deleted only after the writer's statements ended: when `f` succeeded, or after
//!   `settled` found no query of the writer left. A writer that did not succeed keeps its compat
//!   lock while its cleanup retries `settled` (every [`LeaseTiming::settle_every`]); past
//!   [`LeaseTiming::settle_bound`] the lock is released with an error log and the row is left for
//!   a newer writer's recovery.
//! * An expired lease is final (the renewal statement refuses it) and is recovered by the next
//!   writer once the old holder's queries are settled.
//! * Cross-release fence (D2.6): an older release excludes writers only through the Postgres
//!   session-level advisory lock `(hashtext('analytics.sessions'), property_id)`. A writer also
//!   takes that lock on a detached connection ([`CompatLock`]) before its claim and keeps it
//!   until its release, so older and newer writers never overlap in either direction.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;
use uuid::Uuid;
use wrapt_analytics_api::{AnalyticsError, WRITER_LOCK_BUSY};
use wrapt_clickhouse::ClickHouse;
use wrapt_clickhouse::settle::settled;
use wrapt_core::Ctx;
use wrapt_core::time::SystemClock;
use wrapt_db::lease::{AdvisoryKey, CompatLock, Renewal};
use wrapt_db::{Db, Tx};

use crate::SCHEMA;
use crate::service::unavailable;

/// The text hashed into the first key of the compat lock (`hashtext(LOCK_NAMESPACE)`); the second
/// key is the property id. A test holds the lock (an older writer) with
/// `SELECT pg_advisory_lock(hashtext('analytics.sessions'), <property_id>)` on its own connection.
pub const LOCK_NAMESPACE: &str = "analytics.sessions";
/// How often a waiting writer tries again.
pub const LOCK_RETRY: Duration = Duration::from_secs(1);
/// How long a writer waits before it gives up (the job fails and retries).
pub const LOCK_WAIT: Duration = Duration::from_secs(10 * 60);

/// Lease timing of a writer (plan D2, D7). Production uses the default; a test shortens it.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct LeaseTiming {
    /// How long a claim or a renewal keeps the lease.
    pub lease: Duration,
    /// How often the lease is renewed.
    pub renew_every: Duration,
    /// How long before the lease ends the holder stops on its own clock.
    pub grace: Duration,
    /// How often the cleanup of a writer that did not finish looks again for its queries.
    pub settle_every: Duration,
    /// How long that cleanup keeps the compat lock while a query of the writer still runs.
    pub settle_bound: Duration,
}

impl Default for LeaseTiming {
    fn default() -> Self {
        Self {
            lease: Duration::from_secs(120),
            renew_every: Duration::from_secs(20),
            grace: Duration::from_secs(30),
            settle_every: Duration::from_secs(5),
            settle_bound: Duration::from_secs(120 + 5 * 60),
        }
    }
}

/// The prefix of every ClickHouse query id of a writer.
pub(crate) fn query_prefix(holder: Uuid) -> String {
    format!("analytics-sessions-{}-", holder.hyphenated())
}

fn system_ctx() -> Ctx {
    Ctx::system("analytics-sessions-writer", Arc::new(SystemClock))
}

/// How many times one attempt looks at the row (insert, find an expired holder, recover, again).
const CLAIM_ROUNDS: usize = 3;

/// What a writer holds while it runs: its row and the compat lock. Dropped before
/// [`Parts::release`] ran (a cancelled job, a panic), it settles and releases in a spawned task.
struct Held(Option<Parts>);

struct Parts {
    db: Db,
    ch: ClickHouse,
    cx: Ctx,
    property_id: i32,
    holder: Uuid,
    compat: Option<CompatLock>,
    settle_every: Duration,
    settle_bound: Duration,
}

impl Parts {
    async fn delete_row(&self) {
        let deleted = async {
            // fence-ok: releasing the writer's own lease must work while a purge runs.
            let mut tx = Tx::begin(&self.db, SCHEMA, &self.cx)
                .await
                .map_err(unavailable)?;
            sqlx::query(
                "DELETE FROM analytics.session_writer WHERE property_id = $1 AND holder = $2",
            )
            .bind(self.property_id)
            .bind(self.holder)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
            tx.commit().await.map_err(unavailable)
        }
        .await;
        if let Err(e) = deleted {
            tracing::warn!(property_id = self.property_id, holder = %self.holder, error = ?e, "the sessions writer row could not be deleted; it expires");
        }
    }

    /// Whether no query of the writer is left: kills them and looks.
    async fn settled_now(&self) -> bool {
        match settled(&self.ch, &query_prefix(self.holder)).await {
            Ok(true) => true,
            Ok(false) => {
                tracing::warn!(property_id = self.property_id, holder = %self.holder, "a sessions writer ended while a query of it still runs; the compat lock is kept");
                false
            }
            Err(e) => {
                tracing::warn!(property_id = self.property_id, holder = %self.holder, error = %e, "a sessions writer could not be settled; the compat lock is kept");
                false
            }
        }
    }

    /// Deletes the row after success. Otherwise retries `settled` every `settle_every` while the
    /// compat lock stays held (an older release's writer must not start while a query of this
    /// writer runs), until it answers true (the row is deleted) or `settle_bound` has passed
    /// (an error is logged and the row stays for a newer writer's recovery). Then releases the
    /// compat lock.
    async fn release(&mut self, succeeded: bool) {
        let may_delete = succeeded
            || {
                let deadline = Instant::now() + self.settle_bound;
                loop {
                    if self.settled_now().await {
                        break true;
                    }
                    if Instant::now() + self.settle_every >= deadline {
                        tracing::error!(property_id = self.property_id, holder = %self.holder, "a sessions writer's queries could not be settled in time; the compat lock is released and the row stays for a newer writer's recovery");
                        break false;
                    }
                    tokio::time::sleep(self.settle_every).await;
                }
            };
        if may_delete {
            self.delete_row().await;
        }
        if let Some(compat) = self.compat.take() {
            compat.release().await;
        }
    }
}

impl Held {
    async fn release(&mut self, succeeded: bool) {
        if succeeded {
            if let Some(parts) = self.0.as_mut() {
                parts.release(true).await;
            }
            self.0 = None;
        }
        // A writer that did not succeed is settled by the spawned task of the drop: the retries
        // can take minutes and own the compat lock meanwhile, and the caller does not wait.
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        let Some(mut parts) = self.0.take() else {
            return;
        };
        // A runtime is needed for the cleanup; without one the compat connection just closes.
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            parts.release(false).await;
        });
    }
}

/// One expired row: `(holder)`; recovery deletes it once the holder's queries are settled.
/// Returns whether the row is gone (settled and deleted, or already gone).
async fn recover(
    db: &Db,
    ch: &ClickHouse,
    cx: &Ctx,
    property_id: i32,
    old: Uuid,
) -> Result<bool, AnalyticsError> {
    match settled(ch, &query_prefix(old)).await {
        Ok(true) => {}
        Ok(false) => {
            tracing::info!(property_id, holder = %old, "an expired sessions lease still has a query running; kept");
            return Ok(false);
        }
        Err(e) => {
            tracing::warn!(property_id, holder = %old, error = %e, "an expired sessions lease could not be settled; kept");
            return Ok(false);
        }
    }
    // fence-ok: recovery deletes a dead writer's row; the purge itself calls it.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(unavailable)?;
    sqlx::query(
        "DELETE FROM analytics.session_writer
          WHERE property_id = $1 AND holder = $2 AND lease_until <= clock_timestamp()",
    )
    .bind(property_id)
    .bind(old)
    .execute(&mut *tx)
    .await
    .map_err(unavailable)?;
    tx.commit().await.map_err(unavailable)?;
    Ok(true)
}

/// Settles and deletes every expired lease row (the plugin purge). An error keeps the row
/// (logged).
///
/// # Errors
/// A store failure.
pub(crate) async fn recover_expired(db: &Db, ch: &ClickHouse) -> Result<(), AnalyticsError> {
    let cx = system_ctx();
    let mut tx = Tx::begin(db, SCHEMA, &cx).await.map_err(unavailable)?;
    let found: Result<Vec<(i32, Uuid)>, sqlx::Error> = sqlx::query_as(
        "SELECT property_id::integer, holder FROM analytics.session_writer
          WHERE lease_until <= clock_timestamp()",
    )
    .fetch_all(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    for (property_id, holder) in found.map_err(unavailable)? {
        recover(db, ch, &cx, property_id, holder).await?;
    }
    Ok(())
}

/// How many lease rows block a purge: without ClickHouse an expired row cannot be settled here
/// and does not count (the purge deletes it with the other rows).
///
/// # Errors
/// A store failure.
pub(crate) async fn remaining(db: &Db, can_settle: bool) -> Result<i64, AnalyticsError> {
    let cx = system_ctx();
    let mut tx = Tx::begin(db, SCHEMA, &cx).await.map_err(unavailable)?;
    let count = sqlx::query_scalar(
        "SELECT count(*) FROM analytics.session_writer
          WHERE $1 OR lease_until > clock_timestamp()",
    )
    .bind(can_settle)
    .fetch_one(&mut *tx)
    .await;
    let _ = tx.rollback().await;
    count.map_err(unavailable)
}

/// One attempt to become the property's writer: the compat lock, then the claim. `None` is busy.
async fn attempt(
    db: &Db,
    ch: &ClickHouse,
    cx: &Ctx,
    key: i32,
    property_id: i32,
    timing: LeaseTiming,
) -> Result<Option<(Held, Instant)>, AnalyticsError> {
    let lease = timing.lease;
    let Some(compat) = CompatLock::try_acquire(db, AdvisoryKey::Two(key, property_id))
        .await
        .map_err(unavailable)?
    else {
        return Ok(None);
    };
    let holder = Uuid::now_v7();
    for _ in 0..CLAIM_ROUNDS {
        let claimed_at = Instant::now();
        // The claim is fenced: a writer never starts while the purge fence is set.
        let mut tx = crate::fence::begin_write(db, cx).await?;
        let inserted = sqlx::query(
            "INSERT INTO analytics.session_writer (property_id, holder, claimed_at, lease_until)
             VALUES ($1, $2, clock_timestamp(), clock_timestamp() + $3::float8 * interval '1 second')
             ON CONFLICT (property_id) DO NOTHING",
        )
        .bind(property_id)
        .bind(holder)
        .bind(lease.as_secs_f64())
        .execute(&mut *tx)
        .await;
        let inserted = match inserted {
            Ok(done) => done.rows_affected(),
            Err(e) => {
                let _ = tx.rollback().await;
                return Err(unavailable(e));
            }
        };
        if inserted == 1 {
            tx.commit().await.map_err(unavailable)?;
            let parts = Parts {
                db: db.clone(),
                ch: ch.clone(),
                cx: cx.clone(),
                property_id,
                holder,
                compat: Some(compat),
                settle_every: timing.settle_every,
                settle_bound: timing.settle_bound,
            };
            return Ok(Some((Held(Some(parts)), claimed_at)));
        }
        let row: Result<Option<(Uuid, bool)>, sqlx::Error> = sqlx::query_as(
            "SELECT holder, lease_until <= clock_timestamp() FROM analytics.session_writer
              WHERE property_id = $1",
        )
        .bind(property_id)
        .fetch_optional(&mut *tx)
        .await;
        let _ = tx.rollback().await;
        match row.map_err(unavailable)? {
            // Deleted between the insert and the read: claim again.
            None => {}
            // A live writer.
            Some((_, false)) => return Ok(None),
            Some((old, true)) => {
                let gone = recover(db, ch, cx, property_id, old).await?;
                if !gone {
                    return Ok(None);
                }
            }
        }
    }
    Ok(None)
}

/// A renewal: extends the lease only while it has not expired and the row is still the holder's.
async fn renew(
    db: &Db,
    cx: &Ctx,
    property_id: i32,
    holder: Uuid,
    lease: Duration,
) -> Result<bool, String> {
    // fence-ok: a renewal only extends the writer's own lease.
    let mut tx = Tx::begin(db, SCHEMA, cx).await.map_err(|e| e.to_string())?;
    let done = sqlx::query(
        "UPDATE analytics.session_writer
            SET lease_until = clock_timestamp() + $3::float8 * interval '1 second'
          WHERE property_id = $1 AND holder = $2 AND lease_until > clock_timestamp()",
    )
    .bind(property_id)
    .bind(holder)
    .bind(lease.as_secs_f64())
    .execute(&mut *tx)
    .await;
    match done {
        Ok(done) => {
            tx.commit().await.map_err(|e| e.to_string())?;
            Ok(done.rows_affected() == 1)
        }
        Err(e) => {
            let _ = tx.rollback().await;
            Err(e.to_string())
        }
    }
}

/// Runs `f` while holding the property's writer lease. `f` receives the writer's tagged
/// ClickHouse handle and must use it for every statement.
///
/// # Errors
/// `Conflict(WRITER_LOCK_BUSY)` when the lease could not be had within [`LOCK_WAIT`], `Disabled`
/// while the purge fence is set, a store failure, `Internal` when the lease was lost while `f`
/// ran, or `f`'s own error.
pub async fn with_property_lock<F, Fut, T>(
    db: &Db,
    ch: &ClickHouse,
    property_id: u16,
    f: F,
) -> Result<T, AnalyticsError>
where
    F: FnOnce(ClickHouse) -> Fut,
    Fut: Future<Output = Result<T, AnalyticsError>>,
{
    Box::pin(with_property_lock_for(db, ch, property_id, LOCK_WAIT, f)).await
}

/// [`with_property_lock`] with a chosen wait.
///
/// # Errors
/// As [`with_property_lock`].
#[doc(hidden)]
pub async fn with_property_lock_for<F, Fut, T>(
    db: &Db,
    ch: &ClickHouse,
    property_id: u16,
    wait: Duration,
    f: F,
) -> Result<T, AnalyticsError>
where
    F: FnOnce(ClickHouse) -> Fut,
    Fut: Future<Output = Result<T, AnalyticsError>>,
{
    with_property_lock_hooked(db, ch, property_id, wait, f, std::future::ready(())).await
}

/// Test seam: like [`with_property_lock_for`], but awaits `before_release` right before the
/// release, so a test can cancel the future at exactly that point. Production passes a ready
/// future, which costs nothing.
///
/// # Errors
/// As [`with_property_lock`].
#[doc(hidden)]
pub async fn with_property_lock_hooked<F, Fut, T, H>(
    db: &Db,
    ch: &ClickHouse,
    property_id: u16,
    wait: Duration,
    f: F,
    before_release: H,
) -> Result<T, AnalyticsError>
where
    F: FnOnce(ClickHouse) -> Fut,
    Fut: Future<Output = Result<T, AnalyticsError>>,
    H: Future<Output = ()>,
{
    Box::pin(with_property_lock_with(
        db,
        ch,
        property_id,
        wait,
        LeaseTiming::default(),
        f,
        before_release,
    ))
    .await
}

/// [`with_property_lock_hooked`] with chosen lease timing (tests).
///
/// # Errors
/// As [`with_property_lock`].
#[doc(hidden)]
pub async fn with_property_lock_with<F, Fut, T, H>(
    db: &Db,
    ch: &ClickHouse,
    property_id: u16,
    wait: Duration,
    timing: LeaseTiming,
    f: F,
    before_release: H,
) -> Result<T, AnalyticsError>
where
    F: FnOnce(ClickHouse) -> Fut,
    Fut: Future<Output = Result<T, AnalyticsError>>,
    H: Future<Output = ()>,
{
    let cx = system_ctx();
    let pid = i32::from(property_id);
    let key: i32 = sqlx::query_scalar("SELECT hashtext($1)")
        .bind(LOCK_NAMESPACE)
        .fetch_one(db.pool())
        .await
        .map_err(unavailable)?;
    let deadline = Instant::now() + wait;
    let (mut held, claimed_at) = loop {
        if let Some(got) = attempt(db, ch, &cx, key, pid, timing).await? {
            break got;
        }
        if Instant::now() >= deadline {
            tracing::warn!(
                property_id,
                "the sessions writer lease stayed busy; giving up"
            );
            return Err(AnalyticsError::Conflict(WRITER_LOCK_BUSY.to_owned()));
        }
        tokio::time::sleep(LOCK_RETRY).await;
    };
    let Some(holder) = held.0.as_ref().map(|p| p.holder) else {
        return Err(AnalyticsError::Internal);
    };
    let renewal = {
        let (db, cx) = (db.clone(), cx.clone());
        Renewal::start(
            claimed_at,
            timing.lease,
            timing.grace,
            timing.renew_every,
            move || {
                let (db, cx) = (db.clone(), cx.clone());
                Box::pin(async move { renew(&db, &cx, pid, holder, timing.lease).await })
            },
        )
    };
    let writer = ch.tagged(&query_prefix(holder));
    let outcome = tokio::select! {
        biased;
        () = renewal.lost() => None,
        result = f(writer) => Some(result),
    };
    // No renewal after the work ended: a lease that is not extended any more runs out by itself.
    drop(renewal);
    let succeeded = matches!(outcome, Some(Ok(_)));
    if outcome.is_none() {
        tracing::error!(
            property_id,
            %holder,
            "the sessions writer lost its lease; the work was dropped"
        );
    }
    before_release.await;
    held.release(succeeded).await;
    outcome.unwrap_or(Err(AnalyticsError::Internal))
}
