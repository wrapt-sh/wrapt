//! The instance mode in every process, and the admission barrier (plan D2 step 5).
//!
//! Every process that serves or works runs one [`ModeWatcher`]. It reads `relocation.instance`
//! (every 2 seconds, and at once when `relocation_mode` is notified), keeps the mode in memory
//! for the gates, registers the process in `relocation.process` with a heartbeat, and
//! acknowledges `moving` once nothing it admitted is still running:
//!
//! * [`Inflight`] counts the work the process admitted: write requests, MCP write calls, collab
//!   updates, event-consumer batches, detached webhook deliveries. A guard is taken **before** the
//!   mode is checked ([`ModeWatcher::admit`]), and the watcher stores the new mode **before** it
//!   reads the counter, so a piece of work is either counted when the watcher looks, or sees
//!   `moving` and is refused;
//! * `quiet_at` is written only after the process has seen `moving` and its counter is zero; the
//!   drain of the freeze waits for every live process (heartbeat younger than the staleness
//!   threshold) to be quiet after the freeze began.
//!
//! The platform crates (`jobs`, `events`, `collab`, `http`, `mcp`) do not depend on this crate:
//! the app hands them closures over [`ModeWatcher::admit`] and [`ModeWatcher::mode`].

use std::future::Future;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, PoisonError, RwLock};
use std::time::Duration;

use sqlx::Row;
use sqlx::postgres::PgListener;
use tokio::sync::{Notify, watch};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::{Db, Tx};
use wrapt_relocation_api::Mode;

use crate::{RelocationError, SCHEMA};

/// The channel the freeze and the cancel notify, so every process re-reads the mode at once.
pub const MODE_CHANNEL: &str = "relocation_mode";

/// How often a process re-reads the mode and beats its heart (plan D8: 2 seconds).
pub const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// A heartbeat older than this means the process is dead (plan D2 step 5: 10 seconds).
pub const HEARTBEAT_STALE: Duration = Duration::from_secs(10);

/// What kind of process registered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessKind {
    /// `serve`.
    Server,
    /// `wrapt-worker`.
    Worker,
    /// `serve --with-worker`.
    ServerWithWorker,
}

impl ProcessKind {
    /// The text stored in `relocation.process.kind`.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Server => "server",
            Self::Worker => "worker",
            Self::ServerWithWorker => "server_with_worker",
        }
    }

    const fn code(self) -> u8 {
        match self {
            Self::Server => 0,
            Self::Worker => 1,
            Self::ServerWithWorker => 2,
        }
    }

    const fn from_code(code: u8) -> Self {
        match code {
            1 => Self::Worker,
            2 => Self::ServerWithWorker,
            _ => Self::Server,
        }
    }
}

/// The counter of work a process admitted. Cloning shares the counter.
#[derive(Debug, Clone, Default)]
pub struct Inflight {
    inner: Arc<InflightInner>,
}

#[derive(Debug, Default)]
struct InflightInner {
    count: AtomicUsize,
    /// Wakes the watcher when the counter returns to zero, so `quiet_at` is written at once.
    idle: Notify,
}

impl Inflight {
    /// Counts one piece of work until the guard drops.
    pub fn enter(&self) -> InflightGuard {
        self.inner.count.fetch_add(1, Ordering::SeqCst);
        InflightGuard {
            inner: Arc::clone(&self.inner),
        }
    }

    /// How many pieces of work are counted now.
    #[must_use]
    pub fn count(&self) -> usize {
        self.inner.count.load(Ordering::SeqCst)
    }
}

/// One counted piece of work; dropping it ends the count.
#[derive(Debug)]
#[must_use = "dropping the guard ends the count at once"]
pub struct InflightGuard {
    inner: Arc<InflightInner>,
}

impl Drop for InflightGuard {
    fn drop(&mut self) {
        if self.inner.count.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.inner.idle.notify_one();
        }
    }
}

/// What the watcher knows about the instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeSnapshot {
    /// The instance mode.
    pub mode: Mode,
    /// Whether the freeze completed (the attempt is past `freezing`): the runner control plane is
    /// refused from then on (plan D2 step 6).
    pub frozen: bool,
    /// The new origin once moved.
    pub moved_to: Option<String>,
    /// When the copy this computer keeps is deleted, once moved (RFC 3339).
    pub fallback_delete_at: Option<String>,
    /// Whether the new server confirmed the move, once moved.
    pub commit_acked: bool,
}

impl Default for ModeSnapshot {
    fn default() -> Self {
        Self {
            mode: Mode::Normal,
            frozen: false,
            moved_to: None,
            fallback_delete_at: None,
            commit_acked: false,
        }
    }
}

const fn mode_code(mode: Mode) -> u8 {
    match mode {
        Mode::Normal => 0,
        Mode::Moving => 1,
        Mode::Moved => 2,
        Mode::Receiving => 3,
    }
}

const fn mode_of(code: u8) -> Mode {
    match code {
        1 => Mode::Moving,
        2 => Mode::Moved,
        3 => Mode::Receiving,
        _ => Mode::Normal,
    }
}

struct Inner {
    db: Db,
    clock: Arc<dyn Clock>,
    process_id: Uuid,
    kind: AtomicU8,
    mode: AtomicU8,
    frozen: AtomicBool,
    internal_closed: AtomicBool,
    moved_to: RwLock<Option<String>>,
    moved_extra: RwLock<(Option<String>, bool)>,
    inflight: Inflight,
    interval: Duration,
    changes: watch::Sender<ModeSnapshot>,
    wake: Notify,
}

/// The instance mode of this process. Cheap to clone; clones share everything.
#[derive(Clone)]
pub struct ModeWatcher {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for ModeWatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ModeWatcher")
            .field("process_id", &self.inner.process_id)
            .field("mode", &self.mode())
            .field("inflight", &self.inner.inflight.count())
            .finish_non_exhaustive()
    }
}

impl ModeWatcher {
    /// A watcher for a process of `kind`. It starts in `normal`: call [`refresh`](Self::refresh)
    /// (or run it) before the process serves, so a restart during a move starts frozen.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>, kind: ProcessKind) -> Self {
        Self::with_interval(db, clock, kind, POLL_INTERVAL)
    }

    /// As [`new`](Self::new) with another polling interval (tests).
    #[must_use]
    pub fn with_interval(
        db: Db,
        clock: Arc<dyn Clock>,
        kind: ProcessKind,
        interval: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                db,
                clock,
                process_id: Uuid::now_v7(),
                kind: AtomicU8::new(kind.code()),
                mode: AtomicU8::new(mode_code(Mode::Normal)),
                frozen: AtomicBool::new(false),
                internal_closed: AtomicBool::new(false),
                moved_to: RwLock::new(None),
                moved_extra: RwLock::new((None, false)),
                inflight: Inflight::default(),
                interval,
                changes: watch::channel(ModeSnapshot::default()).0,
                wake: Notify::new(),
            }),
        }
    }

    /// Sets what kind of process this is (`serve --with-worker` learns it after the build).
    pub fn set_kind(&self, kind: ProcessKind) {
        self.inner.kind.store(kind.code(), Ordering::SeqCst);
    }

    /// This process's id in `relocation.process`.
    #[must_use]
    pub fn process_id(&self) -> Uuid {
        self.inner.process_id
    }

    /// The mode this process last read.
    #[must_use]
    pub fn mode(&self) -> Mode {
        mode_of(self.inner.mode.load(Ordering::SeqCst))
    }

    /// Whether the freeze completed (see [`ModeSnapshot::frozen`]).
    #[must_use]
    pub fn frozen(&self) -> bool {
        self.inner.frozen.load(Ordering::SeqCst)
    }

    /// Whether the freeze closed the admission of runner control-plane writes.
    #[must_use]
    pub fn internal_closed(&self) -> bool {
        self.inner.internal_closed.load(Ordering::SeqCst)
    }

    /// The new origin once moved.
    #[must_use]
    pub fn moved_to(&self) -> Option<String> {
        self.inner
            .moved_to
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// When the copy this computer keeps is deleted, and whether the new server confirmed the
    /// move, once moved (the extensions of the 410 `moved` answer).
    #[must_use]
    pub fn moved_extra(&self) -> (Option<String>, bool) {
        self.inner
            .moved_extra
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The counter of work this process admitted.
    #[must_use]
    pub fn inflight(&self) -> Inflight {
        self.inner.inflight.clone()
    }

    /// Follows changes of the mode (the realtime banner).
    #[must_use]
    pub fn subscribe(&self) -> watch::Receiver<ModeSnapshot> {
        self.inner.changes.subscribe()
    }

    /// Admits one piece of work that writes or sends: counts it, then checks the mode. While the
    /// mode is not `normal` the count is undone and the mode is returned as the refusal. The
    /// order (count first, check second) is what makes the barrier sound; see the module doc.
    ///
    /// # Errors
    /// The current mode when it is not [`Mode::Normal`].
    pub fn admit(&self) -> Result<InflightGuard, Mode> {
        let guard = self.inner.inflight.enter();
        match self.mode() {
            Mode::Normal => Ok(guard),
            other => Err(other),
        }
    }

    /// Admits one runner control-plane write (a thread teardown report, a recording completion):
    /// counted first, then checked. Unlike [`admit`](Self::admit) it is open while `moving` until
    /// the freeze closes internal admission, so the teardown reports of the suspended threads
    /// still arrive; after that it is refused and the drain waits for what was admitted (M2).
    ///
    /// # Errors
    /// The current mode when the write is not admitted.
    pub fn admit_internal(&self) -> Result<InflightGuard, Mode> {
        let guard = self.inner.inflight.enter();
        match self.mode() {
            Mode::Normal => Ok(guard),
            Mode::Moving if !self.internal_closed() => Ok(guard),
            other => Err(other),
        }
    }

    /// Reads the instance mode, stores it, registers or beats this process and acknowledges
    /// `moving` when nothing is in flight. Returns the snapshot.
    ///
    /// # Errors
    /// A database failure.
    pub async fn refresh(&self) -> Result<ModeSnapshot, RelocationError> {
        let inner = &self.inner;
        let cx = Ctx::system("relocation.mode", Arc::clone(&inner.clock));
        let mut tx = Tx::begin(&inner.db, SCHEMA, &cx).await?;
        let row = sqlx::query(
            "SELECT i.mode, i.moved_to, i.fallback_delete_at, i.commit_acked_at, \
                    a.state AS attempt_state, a.failed_step, a.started_at, a.internal_closed_at \
             FROM relocation.instance i \
             LEFT JOIN relocation.attempt a ON a.state NOT IN ('moved', 'cancelled', 'draft') \
             WHERE i.singleton",
        )
        .fetch_one(&mut *tx)
        .await?;
        let mode = Mode::parse(&row.try_get::<String, _>("mode")?).unwrap_or(Mode::Normal);
        let moved_to: Option<String> = row.try_get("moved_to")?;
        let fallback_delete_at = row
            .try_get::<Option<wrapt_core::time::Timestamp>, _>("fallback_delete_at")?
            .map(|t| t.to_string());
        let commit_acked = row
            .try_get::<Option<wrapt_core::time::Timestamp>, _>("commit_acked_at")?
            .is_some();
        let attempt_state: Option<String> = row.try_get("attempt_state")?;
        let failed_step: Option<String> = row.try_get("failed_step")?;
        let began: Option<wrapt_core::time::Timestamp> = row.try_get("started_at")?;
        let closed = mode == Mode::Moving
            && row
                .try_get::<Option<wrapt_core::time::Timestamp>, _>("internal_closed_at")?
                .is_some();
        let frozen = mode == Mode::Moving
            && match attempt_state.as_deref() {
                Some("exporting" | "uploading" | "restoring" | "ready") => true,
                Some("failed") => failed_step.as_deref() != Some("freezing"),
                _ => false,
            };
        // Store the mode before the counter is read: see the module doc.
        let previous = inner.mode.swap(mode_code(mode), Ordering::SeqCst);
        inner.frozen.store(frozen, Ordering::SeqCst);
        inner.internal_closed.store(closed, Ordering::SeqCst);
        *inner
            .moved_to
            .write()
            .unwrap_or_else(PoisonError::into_inner) = moved_to.clone();
        *inner
            .moved_extra
            .write()
            .unwrap_or_else(PoisonError::into_inner) = (fallback_delete_at.clone(), commit_acked);
        let quiet = mode == Mode::Moving && inner.inflight.count() == 0;
        sqlx::query(
            "INSERT INTO relocation.process \
                 (process_id, kind, started_at, heartbeat_at, mode_seen, quiet_at, closed_seen) \
             VALUES ($1, $2, now(), now(), $3, CASE WHEN $4 THEN now() END, $6) \
             ON CONFLICT (process_id) DO UPDATE SET \
                 heartbeat_at = now(), mode_seen = EXCLUDED.mode_seen, \
                 closed_seen = EXCLUDED.closed_seen, \
                 quiet_at = CASE WHEN NOT $4 THEN NULL \
                                 WHEN relocation.process.quiet_at >= $5 THEN relocation.process.quiet_at \
                                 ELSE now() END",
        )
        .bind(inner.process_id)
        .bind(ProcessKind::from_code(inner.kind.load(Ordering::SeqCst)).as_str())
        .bind(mode.as_str())
        .bind(quiet)
        .bind(began)
        .bind(closed)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        let snapshot = ModeSnapshot {
            mode,
            frozen,
            moved_to,
            fallback_delete_at,
            commit_acked,
        };
        if previous != mode_code(mode) || *inner.changes.borrow() != snapshot {
            inner.changes.send_replace(snapshot.clone());
        }
        Ok(snapshot)
    }

    /// Removes this process from `relocation.process` (a graceful stop).
    ///
    /// # Errors
    /// A database failure.
    pub async fn deregister(&self) -> Result<(), RelocationError> {
        let cx = Ctx::system("relocation.mode", Arc::clone(&self.inner.clock));
        let mut tx = Tx::begin(&self.inner.db, SCHEMA, &cx).await?;
        sqlx::query("DELETE FROM relocation.process WHERE process_id = $1")
            .bind(self.inner.process_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    /// Runs until `shutdown` resolves: refreshes every interval, when `relocation_mode` is
    /// notified and when the counter returns to zero while moving; deregisters on the way out.
    pub async fn run(&self, shutdown: impl Future<Output = ()> + Send) {
        let mut shutdown = std::pin::pin!(shutdown);
        let mut listener = self.listen().await;
        let mut ticker = tokio::time::interval(self.inner.interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if let Err(error) = self.refresh().await {
                tracing::warn!(%error, "the move mode could not be read");
            }
            tokio::select! {
                () = &mut shutdown => break,
                _ = ticker.tick() => {}
                () = self.inner.wake.notified() => {}
                () = self.inner.inflight.inner.idle.notified() => {}
                notified = recv(&mut listener) => {
                    if notified.is_err() {
                        listener = self.listen().await;
                    }
                }
            }
        }
        if let Err(error) = self.deregister().await {
            tracing::warn!(%error, "the move process row could not be removed");
        }
    }

    /// Asks `run` to read the mode now (the freeze and the cancel call it in their own process).
    pub fn nudge(&self) {
        self.inner.wake.notify_one();
    }

    /// A listener on its own one-connection pool, so the process's main pool (sized for its
    /// requests and workers) never loses a connection to a long-lived `LISTEN`.
    async fn listen(&self) -> Option<PgListener> {
        let options = (*self.inner.db.pool().connect_options()).clone();
        let pool = Db::pool_options(1, Duration::from_secs(10)).connect_lazy_with(options);
        let mut listener = PgListener::connect_with(&pool).await.ok()?;
        listener.listen(MODE_CHANNEL).await.ok()?;
        Some(listener)
    }
}

/// The next notification, or pending forever without a listener.
async fn recv(listener: &mut Option<PgListener>) -> Result<(), sqlx::Error> {
    match listener {
        Some(listener) => listener.recv().await.map(|_| ()),
        None => std::future::pending().await,
    }
}
