//! Lease helpers for work that calls external systems (plan D0). They touch no table.
//!
//! * [`Renewal`]: renews a lease on a schedule and tells the holder when it must stop.
//! * [`CompatLock`]: a session-level advisory lock on a detached connection.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use sqlx::{Connection, PgConnection};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::Db;

/// What a renewal closure answers: `Ok(true)` the lease is still held and was extended,
/// `Ok(false)` it is not held, `Err` the renewal failed (the lease may still be held).
pub type RenewFuture = Pin<Box<dyn Future<Output = Result<bool, String>> + Send>>;

#[derive(Clone, Copy)]
struct State {
    deadline: Instant,
    lost: bool,
}

/// Renews a lease every `every` and keeps a holder deadline on the local monotonic clock.
///
/// The deadline is the instant just before the last renewal that answered "held", plus
/// `lease - grace` (initially `claimed_at + lease - grace`). [`Renewal::lost`] resolves when a
/// renewal answers "not held" or when the deadline passes without a newer confirmed renewal;
/// renewal errors alone do not end it before the deadline. The holder then stops before its next
/// external call. Dropping the `Renewal` stops the task.
#[derive(Debug)]
pub struct Renewal {
    rx: watch::Receiver<State>,
    task: JoinHandle<()>,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("State")
            .field("deadline", &self.deadline)
            .field("lost", &self.lost)
            .finish()
    }
}

impl Renewal {
    /// Starts the renewal task. `claimed_at` is the local instant taken just before the claim
    /// was made; `renew` is called every `every` (the first call after `every`).
    pub fn start<F>(
        claimed_at: Instant,
        lease: Duration,
        grace: Duration,
        every: Duration,
        renew: F,
    ) -> Renewal
    where
        F: Fn() -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send>>
            + Send
            + Sync
            + 'static,
    {
        let span = lease.saturating_sub(grace);
        let (tx, rx) = watch::channel(State {
            deadline: claimed_at + span,
            lost: false,
        });
        let renew = Arc::new(renew);
        let task = tokio::spawn(async move {
            let mut tick = tokio::time::interval_at(Instant::now() + every, every);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let before = Instant::now();
                match renew().await {
                    Ok(true) => {
                        tx.send_modify(|s| {
                            let next = before + span;
                            if next > s.deadline {
                                s.deadline = next;
                            }
                        });
                    }
                    Ok(false) => {
                        tx.send_modify(|s| s.lost = true);
                        return;
                    }
                    Err(message) => {
                        tracing::warn!(error = %message, "lease renewal failed");
                    }
                }
            }
        });
        Renewal { rx, task }
    }

    /// Whether the lease is lost now: a renewal said "not held", or the deadline has passed.
    #[must_use]
    pub fn is_lost(&self) -> bool {
        let s = *self.rx.borrow();
        s.lost || Instant::now() >= s.deadline
    }

    /// The current holder deadline.
    #[must_use]
    pub fn deadline(&self) -> Instant {
        self.rx.borrow().deadline
    }

    /// Resolves when the lease is lost (see the type's description). Cancel-safe; callable many
    /// times and concurrently.
    pub async fn lost(&self) {
        let mut rx = self.rx.clone();
        loop {
            let s = *rx.borrow_and_update();
            if s.lost {
                return;
            }
            tokio::select! {
                () = tokio::time::sleep_until(s.deadline) => {
                    // A renewal may have moved the deadline while we slept.
                    if Instant::now() >= rx.borrow().deadline {
                        return;
                    }
                }
                changed = rx.changed() => {
                    if changed.is_err() {
                        // The task ended: only "not held" or a drop ends it; judge by the state.
                        let s = *rx.borrow();
                        if s.lost {
                            return;
                        }
                        tokio::time::sleep_until(s.deadline).await;
                        return;
                    }
                }
            }
        }
    }
}

impl Drop for Renewal {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The key of a [`CompatLock`]: Postgres' one-bigint or two-int advisory lock key space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdvisoryKey {
    /// `pg_try_advisory_lock(bigint)`.
    One(i64),
    /// `pg_try_advisory_lock(int, int)`.
    Two(i32, i32),
}

/// A session-level advisory lock held on a connection detached from the pool, so it never counts
/// against the request pool and is never returned to it holding a lock. The connection is idle
/// and never in a transaction. Dropping the lock closes the connection; the session ends and
/// Postgres releases the lock.
pub struct CompatLock {
    conn: Option<PgConnection>,
    key: AdvisoryKey,
}

impl std::fmt::Debug for CompatLock {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CompatLock")
            .field("key", &self.key)
            .finish()
    }
}

impl CompatLock {
    /// Tries to take the lock. `None` when another session holds it (the connection is closed).
    ///
    /// # Errors
    /// The pool or the statement failed.
    pub async fn try_acquire(db: &Db, key: AdvisoryKey) -> Result<Option<CompatLock>, sqlx::Error> {
        let mut conn = db.pool().acquire().await?.detach();
        let taken: Result<bool, sqlx::Error> = match key {
            AdvisoryKey::One(k) => {
                sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
                    .bind(k)
                    .fetch_one(&mut conn)
                    .await
            }
            AdvisoryKey::Two(a, b) => {
                sqlx::query_scalar("SELECT pg_try_advisory_lock($1, $2)")
                    .bind(a)
                    .bind(b)
                    .fetch_one(&mut conn)
                    .await
            }
        };
        match taken {
            Ok(true) => Ok(Some(CompatLock {
                conn: Some(conn),
                key,
            })),
            Ok(false) => {
                let _ = conn.close().await;
                Ok(None)
            }
            Err(e) => {
                let _ = conn.close().await;
                Err(e)
            }
        }
    }

    /// Whether this lock is still granted to the lock's own session: asks the connection that
    /// holds it, so a session Postgres ended (a restart, `pg_terminate_backend`, a network
    /// loss) is noticed as `Ok(false)` or an `Err`, never as a held lock.
    ///
    /// # Errors
    /// The statement failed, for example because the session is gone.
    pub async fn check(&mut self) -> Result<bool, sqlx::Error> {
        let Some(conn) = self.conn.as_mut() else {
            return Ok(false);
        };
        // `pg_locks` splits a bigint key into `classid` (high half) and `objid` (low half,
        // `objsubid` 1) and an int pair into `classid`, `objid` (`objsubid` 2).
        let (class, obj, sub): (i64, i64, i16) = match self.key {
            AdvisoryKey::One(k) => ((k >> 32) & 0xffff_ffff, k & 0xffff_ffff, 1),
            AdvisoryKey::Two(a, b) => (i64::from(a) & 0xffff_ffff, i64::from(b) & 0xffff_ffff, 2),
        };
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks
             WHERE locktype = 'advisory' AND pid = pg_backend_pid() AND granted
               AND classid = $1::bigint::oid AND objid = $2::bigint::oid AND objsubid = $3)",
        )
        .bind(class)
        .bind(obj)
        .bind(sub)
        .fetch_one(conn)
        .await
    }

    /// Unlocks and closes the connection.
    pub async fn release(mut self) {
        if let Some(conn) = self.conn.take() {
            let mut conn = conn;
            let _ = match self.key {
                AdvisoryKey::One(k) => {
                    sqlx::query("SELECT pg_advisory_unlock($1)")
                        .bind(k)
                        .execute(&mut conn)
                        .await
                }
                AdvisoryKey::Two(a, b) => {
                    sqlx::query("SELECT pg_advisory_unlock($1, $2)")
                        .bind(a)
                        .bind(b)
                        .execute(&mut conn)
                        .await
                }
            };
            let _ = conn.close().await;
        }
    }
}
