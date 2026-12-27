//! Singletons (plan D11): one leader at a time for a long-running loop, by a lease row in
//! `jobs.singleton`.
//!
//! This deviates from ADR-0007's session advisory lock (recorded in the ADR's implementation
//! notes): a lease needs no dedicated connection per singleton, replaces a leader whose process
//! is stuck but whose connection lives, and can be tested with a manual clock.
//!
//! - **Acquire** is one statement that takes over a row whose lease ended and bumps its `epoch`,
//!   the fencing token. A standby does not poll alone: every `poll`, one **acquire round** per
//!   process tries every name a [`run`](Singletons::run) call waits for, with one statement
//!   that skips (and so never locks) a name whose lease is live.
//! - **Heartbeats** are one **process heartbeat**: every `heartbeat`, one statement in one
//!   transaction extends every lease this process holds, however many. No row (taken over)
//!   fires that lease's [`lost`](LeaderToken::lost) signal; no successful heartbeat by
//!   `lease_until - ttl/3` (checked against the clock) fires it too: the leader stops itself
//!   before a standby can acquire. A process that holds no lease sends no heartbeat.
//! - **Release** happens only after the work future has returned, so a standby never overlaps a
//!   draining leader, and never while a heartbeat statement is in flight: a lease that leaves
//!   the process (release, token drop) abandons the heartbeat in flight (its transaction rolls
//!   back) and the heartbeat restarts for the leases still held, so no heartbeat lands after a
//!   release.
//!
//! The leases a process holds are keyed by `(name, epoch)`: a stale token never touches a newer
//! lease of the same name.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use tokio::sync::oneshot;
use tokio::time::{MissedTickBehavior, interval, interval_at};
use tokio_util::sync::CancellationToken;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::{Db, RetryPolicy, Tx, retry_tx};

use crate::SCHEMA;
use crate::backoff;
use crate::error::JobsError;

/// The longest the self-fencing check waits between two looks at the clock.
const FENCE_TICK: Duration = Duration::from_millis(50);

/// Settings of [`Singletons`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingletonConfig {
    /// This process's name in `jobs.singleton.holder`; unique per process.
    pub holder: String,
    /// How long a lease lasts without a heartbeat (4 s).
    pub ttl: Duration,
    /// How often the leader extends its lease (1 s).
    pub heartbeat: Duration,
    /// How often a standby tries to acquire (1 s).
    pub poll: Duration,
}

impl SingletonConfig {
    /// The defaults (`ttl` 4 s, `heartbeat` 1 s, `poll` 1 s) for `holder`.
    #[must_use]
    pub fn new(holder: impl Into<String>) -> Self {
        Self {
            holder: holder.into(),
            ttl: Duration::from_secs(4),
            heartbeat: Duration::from_secs(1),
            poll: Duration::from_secs(1),
        }
    }
}

impl Default for SingletonConfig {
    /// The defaults with a fresh holder name.
    fn default() -> Self {
        Self::new(format!("holder-{}", uuid::Uuid::now_v7()))
    }
}

/// A row of `jobs.singleton`, for the admin view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingletonRow {
    /// The singleton's name.
    pub name: String,
    /// The process that leads it.
    pub holder: String,
    /// The fencing epoch of the current lease.
    pub epoch: i64,
    /// When the lease ends unless extended.
    pub lease_until: Timestamp,
    /// When the current leader acquired it.
    pub acquired_at: Timestamp,
    /// The leader's last heartbeat.
    pub heartbeat_at: Timestamp,
}

/// A lease this process holds, as the process heartbeat sees it.
struct Held {
    /// The lease end the last successful statement (or the acquire) covered.
    covered_until: Timestamp,
    lost: CancellationToken,
}

/// A `run` call waiting for the acquire round to hand it the lease of `name`.
struct Waiter {
    id: u64,
    name: String,
    tx: oneshot::Sender<LeaderToken>,
}

/// What the background tasks share: the leases held and the names waited for.
#[derive(Default)]
struct Keeper {
    held: HashMap<(String, i64), Held>,
    waiting: Vec<Waiter>,
    next_waiter: u64,
}

struct Inner {
    db: Db,
    cx: Ctx,
    clock: Arc<dyn Clock>,
    config: SingletonConfig,
    keeper: Mutex<Keeper>,
    /// Held by a heartbeat statement while it runs; `release` waits for it.
    beat_gate: tokio::sync::Mutex<()>,
    /// Notified when a lease leaves the map outside the heartbeat task (release, token drop):
    /// the heartbeat in flight may include it and is abandoned.
    removed: Arc<tokio::sync::Notify>,
    heartbeat_started: AtomicBool,
    round_started: AtomicBool,
}

/// Elects leaders by lease rows. Cheap to clone; clones share one configuration, the leases held
/// and the background tasks.
#[derive(Clone)]
pub struct Singletons {
    inner: Arc<Inner>,
}

impl fmt::Debug for Singletons {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Singletons")
            .field("config", &self.inner.config)
            .finish_non_exhaustive()
    }
}

struct TokenInner {
    /// Keeps the process heartbeat running while a token lives.
    process: Arc<Inner>,
    name: String,
    epoch: i64,
    stopping: CancellationToken,
    lost: CancellationToken,
}

impl Drop for TokenInner {
    /// Stops extending exactly this lease and abandons the heartbeat in flight (which may include
    /// it); the lease then runs out. A later lease of the same name (another epoch) is not
    /// touched.
    fn drop(&mut self) {
        self.process
            .keeper()
            .held
            .remove(&(self.name.clone(), self.epoch));
        self.process.removed.notify_one();
    }
}

/// Proof of leadership, with the lease's fencing epoch and two stop signals. Clones share the
/// signals; the process heartbeat stops extending the lease when the last clone is dropped (the
/// lease then runs out).
#[derive(Clone)]
pub struct LeaderToken {
    inner: Arc<TokenInner>,
}

impl fmt::Debug for LeaderToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LeaderToken")
            .field("name", &self.inner.name)
            .field("epoch", &self.inner.epoch)
            .field("stopping", &self.inner.stopping.is_cancelled())
            .field("lost", &self.inner.lost.is_cancelled())
            .finish()
    }
}

impl LeaderToken {
    /// The lease's epoch: it grows with every takeover, so it can fence writes.
    #[must_use]
    pub fn epoch(&self) -> i64 {
        self.inner.epoch
    }

    /// The singleton's name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.inner.name
    }

    /// Graceful stop: the process is shutting down. Finish the current unit of work, return, and
    /// the lease is released afterwards.
    #[must_use]
    pub fn stopping(&self) -> &CancellationToken {
        &self.inner.stopping
    }

    /// Hard stop: the lease was taken over, or no heartbeat succeeded by `lease_until - ttl/3`.
    /// Drop in-flight effects at once.
    #[must_use]
    pub fn lost(&self) -> &CancellationToken {
        &self.inner.lost
    }
}

/// The result of one process heartbeat statement.
struct Beat {
    /// The leases the statement tried to extend.
    keys: Vec<(String, i64)>,
    /// The lease end it set.
    until: Timestamp,
    /// The leases it found still this holder's.
    alive: HashSet<(String, i64)>,
}

type HeartbeatFuture = Pin<Box<dyn Future<Output = Result<Option<Beat>, JobsError>> + Send>>;

impl Inner {
    fn keeper(&self) -> MutexGuard<'_, Keeper> {
        self.keeper.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One statement that tries to take the lease of every name in `names` (sorted, no
    /// duplicates, so two processes lock rows in the same order). A name whose lease is live is
    /// skipped without touching its row; a name whose lease ended gets the next `epoch`. Returns
    /// `(name, epoch)` of each name taken and the lease end set.
    async fn acquire_names(
        &self,
        names: &[String],
    ) -> Result<(Vec<(String, i64)>, Timestamp), JobsError> {
        retry_tx(&self.db, SCHEMA, &self.cx, &RetryPolicy::default(), |tx| {
            let (names, holder) = (names.to_vec(), self.config.holder.clone());
            let (clock, ttl) = (Arc::clone(&self.clock), self.config.ttl);
            Box::pin(async move {
                let now = clock.now();
                let until = backoff::after(now, ttl);
                let rows = sqlx::query!(
                    "INSERT INTO jobs.singleton \
                           (name, holder, epoch, lease_until, acquired_at, heartbeat_at) \
                         SELECT w.n, $2::text, 1::bigint, $3::timestamptz, $4::timestamptz, \
                           $4::timestamptz \
                         FROM unnest($1::text[]) AS w(n) \
                         WHERE NOT EXISTS (SELECT 1 FROM jobs.singleton s \
                           WHERE s.name = w.n AND s.lease_until >= $4::timestamptz) \
                         ORDER BY w.n \
                         ON CONFLICT (name) DO UPDATE SET holder = $2, \
                           epoch = jobs.singleton.epoch + 1, lease_until = $3, \
                           acquired_at = $4, heartbeat_at = $4 \
                         WHERE jobs.singleton.lease_until < $4 \
                         RETURNING name, epoch",
                    &names,
                    holder,
                    until,
                    now,
                )
                .fetch_all(&mut **tx)
                .await?;
                Ok::<_, JobsError>((rows.into_iter().map(|r| (r.name, r.epoch)).collect(), until))
            })
        })
        .await
    }

    /// Records a lease just acquired, makes sure the process heartbeat runs, and returns its token.
    fn register(self: &Arc<Self>, name: &str, epoch: i64, until: Timestamp) -> LeaderToken {
        let lost = CancellationToken::new();
        self.keeper().held.insert(
            (name.to_owned(), epoch),
            Held {
                covered_until: until,
                lost: lost.clone(),
            },
        );
        if !self.heartbeat_started.swap(true, Ordering::SeqCst) {
            tokio::spawn(heartbeat_task(Arc::downgrade(self)));
        }
        LeaderToken {
            inner: Arc::new(TokenInner {
                process: Arc::clone(self),
                name: name.to_owned(),
                epoch,
                stopping: CancellationToken::new(),
                lost,
            }),
        }
    }

    /// Ends the lease now, if it is still this token's. See [`Singletons::release`].
    async fn release(&self, leader: &LeaderToken) -> Result<(), JobsError> {
        self.keeper()
            .held
            .remove(&(leader.inner.name.clone(), leader.inner.epoch));
        // A heartbeat statement in flight may include this lease: the heartbeat task abandons it
        // (its transaction rolls back and the gate is released) and the wait below ends, so no
        // heartbeat lands after the release. Later heartbeats no longer include it.
        self.removed.notify_one();
        drop(self.beat_gate.lock().await);
        retry_tx(&self.db, SCHEMA, &self.cx, &RetryPolicy::default(), |tx| {
            let (name, holder, epoch) = (
                leader.inner.name.clone(),
                self.config.holder.clone(),
                leader.inner.epoch,
            );
            let clock = Arc::clone(&self.clock);
            Box::pin(async move {
                sqlx::query!(
                    "UPDATE jobs.singleton SET lease_until = $4 \
                     WHERE name = $1 AND holder = $2 AND epoch = $3",
                    name,
                    holder,
                    epoch,
                    clock.now(),
                )
                .execute(&mut **tx)
                .await?;
                Ok::<_, JobsError>(())
            })
        })
        .await
    }

    /// Fires `lost` for, and forgets, every lease that can no longer be trusted. Returns whether
    /// there was one.
    fn fence(&self) -> bool {
        let third = self.config.ttl / 3;
        let now = self.clock.now();
        let mut keeper = self.keeper();
        let fenced: Vec<(String, i64)> = keeper
            .held
            .iter()
            .filter(|(_, held)| fenced(now, held.covered_until, third))
            .map(|(key, _)| key.clone())
            .collect();
        for key in &fenced {
            if let Some(held) = keeper.held.remove(key) {
                tracing::warn!(singleton = %key.0, epoch = key.1, "no heartbeat succeeded in time; stopping (self-fencing)");
                held.lost.cancel();
            }
        }
        !fenced.is_empty()
    }

    /// Starts one process heartbeat, unless no lease is held.
    fn start_beat(self: &Arc<Self>) -> Option<HeartbeatFuture> {
        if self.keeper().held.is_empty() {
            return None;
        }
        Some(Box::pin(heartbeat_once(Arc::clone(self))))
    }

    /// Applies a finished heartbeat to the leases still held with the same key: extended, or
    /// taken over. A lease released or fenced meanwhile is left alone.
    fn apply(&self, beat: &Beat) {
        let mut keeper = self.keeper();
        for key in &beat.keys {
            if beat.alive.contains(key) {
                if let Some(held) = keeper.held.get_mut(key) {
                    held.covered_until = beat.until;
                }
            } else if let Some(held) = keeper.held.remove(key) {
                tracing::warn!(singleton = %key.0, epoch = key.1, "the lease was taken over");
                held.lost.cancel();
            }
        }
    }

    /// One acquire round: one statement for every name a `run` call waits for.
    async fn round(self: &Arc<Self>) {
        let names: Vec<String> = {
            let mut keeper = self.keeper();
            keeper.waiting.retain(|w| !w.tx.is_closed());
            let mut names: Vec<String> = keeper.waiting.iter().map(|w| w.name.clone()).collect();
            names.sort();
            names.dedup();
            names
        };
        if names.is_empty() {
            return;
        }
        let (taken, until) = match self.acquire_names(&names).await {
            Ok(result) => result,
            Err(e) => {
                tracing::warn!(error = %e, "could not try to acquire the leases");
                return;
            }
        };
        for (name, epoch) in taken {
            let token = self.register(&name, epoch, until);
            let waiter = {
                let mut keeper = self.keeper();
                keeper
                    .waiting
                    .iter()
                    .position(|w| w.name == name)
                    .map(|i| keeper.waiting.remove(i))
            };
            let unclaimed = match waiter {
                Some(w) => w.tx.send(token).err(),
                None => Some(token),
            };
            // The `run` call is gone (shutdown in between): give the lease back at once.
            if let Some(token) = unclaimed
                && let Err(e) = self.release(&token).await
            {
                tracing::warn!(singleton = %name, error = %e, "could not release the lease; it will run out");
            }
        }
    }
}

impl Singletons {
    /// Singletons over `db`. `cx` is a system context (it begins the transactions); `clock` is
    /// the clock every lease time comes from.
    #[must_use]
    pub fn new(db: Db, cx: Ctx, clock: Arc<dyn Clock>, config: SingletonConfig) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                cx,
                clock,
                config,
                keeper: Mutex::new(Keeper::default()),
                beat_gate: tokio::sync::Mutex::new(()),
                removed: Arc::new(tokio::sync::Notify::new()),
                heartbeat_started: AtomicBool::new(false),
                round_started: AtomicBool::new(false),
            }),
        }
    }

    /// Tries once to become the leader of `name`. On success the lease is held and the process
    /// heartbeat (one statement for every lease of this process) extends it until the token's
    /// last clone is dropped, the lease is lost, or [`release`](Self::release) is called.
    ///
    /// # Errors
    /// A database error.
    pub async fn try_acquire(&self, name: &str) -> Result<Option<LeaderToken>, JobsError> {
        let inner = &self.inner;
        let (taken, until) = inner.acquire_names(&[name.to_owned()]).await?;
        Ok(taken
            .into_iter()
            .next()
            .map(|(name, epoch)| inner.register(&name, epoch, until)))
    }

    /// Gives up the lease: stops extending it (waiting for a heartbeat statement in flight),
    /// then ends the lease at once if it is still this token's, so a standby takes over at its
    /// next acquire round. Leaves a lease that was taken over, or a newer lease of the same name,
    /// untouched.
    ///
    /// # Errors
    /// A database error.
    pub async fn release(&self, leader: &LeaderToken) -> Result<(), JobsError> {
        self.inner.release(leader).await
    }

    /// Joins the acquire round for `name`: the returned receiver gets the token when a round
    /// takes the lease. The `u64` identifies the waiter.
    fn wait_for(&self, name: &str) -> (u64, oneshot::Receiver<LeaderToken>) {
        let inner = &self.inner;
        let (tx, rx) = oneshot::channel();
        let id = {
            let mut keeper = inner.keeper();
            keeper.next_waiter += 1;
            let id = keeper.next_waiter;
            keeper.waiting.push(Waiter {
                id,
                name: name.to_owned(),
                tx,
            });
            id
        };
        if !inner.round_started.swap(true, Ordering::SeqCst) {
            tokio::spawn(round_task(Arc::downgrade(inner)));
        }
        (id, rx)
    }

    /// Competes for `name` until `shutdown` resolves. While leader, runs `work` with the
    /// token. The work future is dropped at once when the lease is lost; on shutdown the token's
    /// [`stopping`](LeaderToken::stopping) signal fires and the work is awaited, and only then
    /// is the lease released. The first attempt is made at once. While not leading, the call
    /// waits in the process's acquire round (one statement every `poll` for all the names the
    /// process waits for); when the work returns or the lease is lost, the lease is released
    /// (if still held) and the call competes again in the next round.
    ///
    /// # Errors
    /// None today: database errors are logged and retried at the next round.
    pub async fn run<F, Fut>(
        &self,
        name: &str,
        shutdown: impl Future<Output = ()> + Send,
        mut work: F,
    ) -> Result<(), JobsError>
    where
        F: FnMut(LeaderToken) -> Fut + Send,
        Fut: Future<Output = ()> + Send,
    {
        tokio::pin!(shutdown);
        let mut next = match self.try_acquire(name).await {
            Ok(leader) => leader,
            Err(e) => {
                tracing::warn!(singleton = name, error = %e, "could not try to acquire the lease");
                None
            }
        };
        loop {
            if let Some(leader) = next.take() {
                let shut = lead(&leader, shutdown.as_mut(), work(leader.clone())).await;
                if let Err(e) = self.release(&leader).await {
                    tracing::warn!(singleton = name, error = %e, "could not release the lease; it will run out");
                }
                if shut {
                    return Ok(());
                }
            }
            let (id, mut rx) = self.wait_for(name);
            tokio::select! {
                got = &mut rx => next = got.ok(),
                () = shutdown.as_mut() => {
                    self.inner.keeper().waiting.retain(|w| w.id != id);
                    // A round may have handed the lease over in the meantime.
                    rx.close();
                    if let Ok(leader) = rx.try_recv()
                        && let Err(e) = self.release(&leader).await
                    {
                        tracing::warn!(singleton = name, error = %e, "could not release the lease; it will run out");
                    }
                    return Ok(());
                }
            }
        }
    }

    /// The lease rows, for the admin view.
    ///
    /// # Errors
    /// A database error.
    pub async fn list(&self) -> Result<Vec<SingletonRow>, JobsError> {
        let inner = &self.inner;
        let mut tx = Tx::begin(&inner.db, SCHEMA, &inner.cx).await?;
        let rows = sqlx::query!(
            "SELECT name, holder, epoch, lease_until, acquired_at, heartbeat_at \
             FROM jobs.singleton ORDER BY name"
        )
        .fetch_all(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(rows
            .into_iter()
            .map(|r| SingletonRow {
                name: r.name,
                holder: r.holder,
                epoch: r.epoch,
                lease_until: r.lease_until,
                acquired_at: r.acquired_at,
                heartbeat_at: r.heartbeat_at,
            })
            .collect())
    }
}

/// Runs `work` as leader. Returns whether shutdown was seen. A lost lease drops the work.
async fn lead<Fut: Future<Output = ()>>(
    leader: &LeaderToken,
    mut shutdown: Pin<&mut (impl Future<Output = ()> + Send)>,
    work: Fut,
) -> bool {
    tokio::pin!(work);
    let mut shut = false;
    loop {
        tokio::select! {
            () = work.as_mut() => return shut,
            () = leader.lost().cancelled() => {
                tracing::warn!(singleton = leader.name(), epoch = leader.epoch(), "the lease was lost; the work was dropped");
                return shut;
            }
            () = shutdown.as_mut(), if !shut => {
                shut = true;
                leader.stopping().cancel();
            }
        }
    }
}

/// Whether the lease can no longer be trusted: it ends within `ttl/3`.
fn fenced(now: Timestamp, covered_until: Timestamp, third: Duration) -> bool {
    now >= backoff::before(covered_until, third)
}

/// Tries every waiting name once per `poll`. Ends when the `Singletons` and its tokens are gone.
async fn round_task(inner: Weak<Inner>) {
    let Some(poll) = inner
        .upgrade()
        .map(|i| i.config.poll.max(Duration::from_millis(1)))
    else {
        return;
    };
    let mut tick = interval_at(tokio::time::Instant::now() + poll, poll);
    tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let Some(inner) = inner.upgrade() else {
            return;
        };
        inner.round().await;
    }
}

/// The process heartbeat: extends every lease this process holds with one statement per beat and
/// fires `lost` for a lease that was taken over or can no longer be trusted. Never extends a
/// lease after firing, nor one that was released or dropped (the heartbeat in flight is
/// abandoned and restarted for the leases still held). Ends when the `Singletons` and its tokens are
/// gone.
async fn heartbeat_task(inner: Weak<Inner>) {
    // The notifier is held on its own, so waiting for it does not keep the `Inner` alive.
    let Some((beat, removed)) = inner.upgrade().map(|i| {
        (
            i.config.heartbeat.max(Duration::from_millis(1)),
            Arc::clone(&i.removed),
        )
    }) else {
        return;
    };
    let mut beat_tick = interval_at(tokio::time::Instant::now() + beat, beat);
    beat_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut fence_tick = interval(beat.min(FENCE_TICK));
    fence_tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut pending: Option<HeartbeatFuture> = None;
    loop {
        tokio::select! {
            result = async {
                match pending.as_mut() {
                    Some(p) => p.await,
                    None => std::future::pending().await,
                }
            } => {
                pending = None;
                let Some(inner) = inner.upgrade() else { return };
                match result {
                    Ok(Some(beat)) => inner.apply(&beat),
                    Ok(None) => {}
                    Err(e) => {
                        tracing::warn!(error = %e, "heartbeat failed; trying again");
                    }
                }
            }
            _ = beat_tick.tick(), if pending.is_none() => {
                let Some(inner) = inner.upgrade() else { return };
                inner.fence();
                pending = inner.start_beat();
            }
            () = removed.notified() => {
                let Some(inner) = inner.upgrade() else { return };
                if pending.is_some() {
                    // A lease left the map (release, token drop): the heartbeat in flight may
                    // include it. Drop it (its transaction rolls back) and beat again at once for
                    // the leases still held.
                    pending = inner.start_beat();
                }
            }
            _ = fence_tick.tick() => {
                let Some(inner) = inner.upgrade() else { return };
                if inner.fence() && pending.is_some() {
                    // The heartbeat in flight may extend a lease that just fenced: drop it (its
                    // transaction rolls back) and beat again at once for the leases still held.
                    pending = inner.start_beat();
                }
            }
        }
    }
}

/// One process heartbeat: extends every lease held now. `None` when none is held.
async fn heartbeat_once(inner: Arc<Inner>) -> Result<Option<Beat>, JobsError> {
    // Held while the statement runs: a release waits for it.
    let _gate = inner.beat_gate.lock().await;
    let mut keys: Vec<(String, i64)> = inner.keeper().held.keys().cloned().collect();
    if keys.is_empty() {
        return Ok(None);
    }
    keys.sort();
    let (names, epochs): (Vec<String>, Vec<i64>) = keys.iter().cloned().unzip();
    let now = inner.clock.now();
    let until = backoff::after(now, inner.config.ttl);
    let mut tx = Tx::begin(&inner.db, SCHEMA, &inner.cx).await?;
    let rows = sqlx::query!(
        "UPDATE jobs.singleton s SET lease_until = $4, heartbeat_at = $5 \
         FROM unnest($2::text[], $3::bigint[]) AS h(name, epoch) \
         WHERE s.name = h.name AND s.epoch = h.epoch AND s.holder = $1 \
         RETURNING s.name, s.epoch",
        inner.config.holder,
        &names,
        &epochs,
        until,
        now,
    )
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Some(Beat {
        keys,
        until,
        alive: rows.into_iter().map(|r| (r.name, r.epoch)).collect(),
    }))
}
