//! Leader election and fencing (plan D6, ADR-0032 Decision 2).
//!
//! **Lock.** Every server process runs [`CollabRuntime::run`]. A standby holds a dedicated
//! connection (not from the pool) with TCP keepalive session settings and tries
//! `pg_try_advisory_lock` on it every `poll_interval`; the leader runs `SELECT 1` on that
//! connection every `heartbeat_interval` and steps down on any error. A crashed leader's session
//! ends at once; a partitioned one within about 11 s of keepalive. The lock key is
//! [`CollabStore::leader_lock_key`], so every module has its own lock.
//!
//! **Epoch and fence.** On acquiring, one transaction takes the next epoch
//! ([`CollabStore::take_epoch`]). Every write transaction of the leader begins with the epoch
//! check ([`CollabStore::current_epoch_shared`], a `FOR SHARE` read of the leader row) and aborts
//! unless it equals the held epoch ([`Fence::begin`]). The takeover's row lock waits for
//! in-flight fenced writes, so after a takeover no write of the old leader can commit.
//!
//! **Step down** (heartbeat error, fence mismatch, shutdown): the standby state is published, the
//! upgrade route answers `503`, every document actor is retired (sockets close with 1012) and a
//! [`StepDown`] is broadcast. A graceful shutdown saves and ends every document first, then
//! unlocks, and [`CollabRuntime::run`] says when something is not saved.

use std::ops::{Deref, DerefMut};
use std::sync::Arc;
use std::time::Duration;

use axum::http::StatusCode;
use axum::http::header::RETRY_AFTER;
use axum::response::{IntoResponse, Response};
use sqlx::{Connection, PgConnection};
use tokio::sync::{Notify, broadcast, watch};
use tokio::time::{MissedTickBehavior, interval_at, timeout};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_db::{Db, DbError, Tx};

use crate::authority::AccessEvent;
use crate::config::CollabConfig;
use crate::deps::CollabDeps;
use crate::error::{CollabError, NotSaved};
use crate::listen::{self, ListenSpec};
use crate::registry::{DocRegistry, Retire};
use crate::requests;
use crate::store::CollabStore;

const TRY_LOCK_SQL: &str = "SELECT pg_try_advisory_lock(hashtextextended($1, 0))";
/// How long a stop waits for what the module still writes by itself.
const LATE_WRITES: Duration = Duration::from_secs(2);
const UNLOCK_SQL: &str = "SELECT pg_advisory_unlock(hashtextextended($1, 0))";

/// Whether this process leads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaderState {
    /// Another process leads (or none does yet).
    Standby,
    /// This process leads with this epoch.
    Leader {
        /// The epoch of this leadership.
        epoch: i64,
    },
}

/// A leadership ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StepDown {
    /// The epoch that ended.
    pub epoch: i64,
}

/// Why a fenced transaction could not begin.
#[derive(Debug, thiserror::Error)]
pub enum FenceError {
    /// This process does not lead.
    #[error("this process is not the collaboration leader")]
    NotLeader,
    /// The leader row shows another epoch: a newer leader took over.
    #[error("the collaboration leadership was lost")]
    Lost,
    /// The database failed.
    #[error("database error: {0}")]
    Db(#[from] DbError),
    /// The store failed.
    #[error("store error: {0}")]
    Store(CollabError),
}

/// The leader's gate to the database: every write goes through [`Fence::begin`].
#[derive(Clone)]
pub struct Fence {
    db: Db,
    clock: Arc<dyn Clock>,
    store: Arc<dyn CollabStore>,
    state: Arc<watch::Sender<LeaderState>>,
}

impl std::fmt::Debug for Fence {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fence")
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

impl Fence {
    /// A fence in the standby state.
    #[must_use]
    pub fn new(db: Db, clock: Arc<dyn Clock>, store: Arc<dyn CollabStore>) -> Self {
        Self {
            db,
            clock,
            store,
            state: Arc::new(watch::channel(LeaderState::Standby).0),
        }
    }

    /// The current state.
    #[must_use]
    pub fn state(&self) -> LeaderState {
        *self.state.borrow()
    }

    /// The epoch this process holds, when it leads.
    #[must_use]
    pub fn held_epoch(&self) -> Option<i64> {
        match self.state() {
            LeaderState::Leader { epoch } => Some(epoch),
            LeaderState::Standby => None,
        }
    }

    /// The database handle (for readers that need the same pool).
    #[must_use]
    pub fn db(&self) -> &Db {
        &self.db
    }

    /// The clock.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// The module's store.
    #[must_use]
    pub fn store(&self) -> &Arc<dyn CollabStore> {
        &self.store
    }

    pub(crate) fn watch(&self) -> watch::Receiver<LeaderState> {
        self.state.subscribe()
    }

    /// Begins a write transaction as the module's role and checks the epoch. On a mismatch the
    /// transaction rolls back and this process stops leading.
    ///
    /// # Errors
    /// [`FenceError::NotLeader`], [`FenceError::Lost`] or the database's error.
    pub async fn begin(&self) -> Result<FencedTx, FenceError> {
        let component = format!("{}.collab", self.store.schema());
        let cx = Ctx::system(component, Arc::clone(&self.clock));
        self.begin_as(&cx).await
    }

    /// [`Fence::begin`] for a transaction whose actor is `cx`'s (an operation on behalf of a
    /// person or an agent: the events it emits name that actor).
    ///
    /// # Errors
    /// As for [`Fence::begin`].
    pub async fn begin_as(&self, cx: &Ctx) -> Result<FencedTx, FenceError> {
        let epoch = self.held_epoch().ok_or(FenceError::NotLeader)?;
        let mut tx = Tx::begin(&self.db, self.store.schema(), cx).await?;
        let current = match self.store.current_epoch_shared(&mut tx).await {
            Ok(current) => current,
            Err(error) => {
                let _ = tx.rollback().await;
                return Err(FenceError::Store(error));
            }
        };
        if current != Some(epoch) {
            let _ = tx.rollback().await;
            self.lose(epoch);
            return Err(FenceError::Lost);
        }
        Ok(FencedTx { tx, epoch })
    }

    /// Publishes that leadership `epoch` ended.
    pub(crate) fn lose(&self, epoch: i64) {
        self.state.send_if_modified(|state| {
            if *state == (LeaderState::Leader { epoch }) {
                *state = LeaderState::Standby;
                true
            } else {
                false
            }
        });
    }

    /// Publishes that this process leads with `epoch`. The election calls it after taking the
    /// epoch; tests call it to act as the leader.
    #[doc(hidden)]
    pub fn lead(&self, epoch: i64) {
        self.state.send_replace(LeaderState::Leader { epoch });
    }
}

/// A transaction that began with a successful epoch check. It dereferences to [`Tx`].
#[derive(Debug)]
pub struct FencedTx {
    tx: Tx,
    epoch: i64,
}

impl FencedTx {
    /// The epoch the check passed with.
    #[must_use]
    pub fn epoch(&self) -> i64 {
        self.epoch
    }

    /// Commits.
    ///
    /// # Errors
    /// The database's error; after it the outcome is uncertain.
    pub async fn commit(self) -> Result<(), DbError> {
        self.tx.commit().await
    }

    /// Rolls back.
    ///
    /// # Errors
    /// The database's error.
    pub async fn rollback(self) -> Result<(), DbError> {
        self.tx.rollback().await
    }
}

impl Deref for FencedTx {
    type Target = Tx;

    fn deref(&self) -> &Tx {
        &self.tx
    }
}

impl DerefMut for FencedTx {
    fn deref_mut(&mut self) -> &mut Tx {
        &mut self.tx
    }
}

struct Inner {
    deps: CollabDeps,
    config: CollabConfig,
    fence: Fence,
    registry: DocRegistry,
    stepped_down: broadcast::Sender<StepDown>,
    access: broadcast::Sender<AccessEvent>,
    wake: Arc<Notify>,
    instance: String,
    /// Admits a client's Yjs update and holds it until the actor has it (the move's admission
    /// barrier, OV4f D2 step 5).
    update_gate: std::sync::OnceLock<UpdateGate>,
}

/// What an admitted update holds until it was handed to the document actor.
pub type UpdateHold = Box<dyn std::any::Any + Send + Sync>;

/// Admits one client update: `Some(hold)` keeps it for the update's handling, `None` refuses it
/// and the socket closes with 1013 (the instance is moving).
pub type UpdateGate = Arc<dyn Fn() -> Option<UpdateHold> + Send + Sync>;

/// The collaboration runtime of one module in one server process (plan D6, D24; ADR-0101: each
/// module has its own runtime, lock, leader row and actors). Cheap to clone.
#[derive(Clone)]
pub struct CollabRuntime {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for CollabRuntime {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CollabRuntime")
            .field("state", &self.inner.fence.state())
            .finish_non_exhaustive()
    }
}

enum LeadEnd {
    Cancelled,
    Lost,
    Heartbeat,
}

impl CollabRuntime {
    /// A runtime over `deps` with the production configuration.
    #[must_use]
    pub fn new(deps: CollabDeps) -> Self {
        Self::with_config(deps, CollabConfig::default())
    }

    /// A runtime with `config`.
    #[must_use]
    pub fn with_config(deps: CollabDeps, config: CollabConfig) -> Self {
        let fence = Fence::new(
            deps.db.clone(),
            Arc::clone(&deps.clock),
            Arc::clone(&deps.store),
        );
        let registry = DocRegistry::new(fence.clone(), config.clone(), deps.clone());
        Self {
            inner: Arc::new(Inner {
                deps,
                config,
                fence,
                registry,
                stepped_down: broadcast::channel(16).0,
                access: broadcast::channel(256).0,
                wake: Arc::new(Notify::new()),
                instance: Uuid::now_v7().to_string(),
                update_gate: std::sync::OnceLock::new(),
            }),
        }
    }

    /// Installs the gate every client update passes (once; a second call is ignored).
    pub fn set_update_gate(&self, gate: UpdateGate) {
        let _ = self.inner.update_gate.set(gate);
    }

    /// Admits one update: `Ok(None)` without a gate, `Ok(Some(hold))` to keep while handling it,
    /// `Err(())` when the gate refuses.
    pub(crate) fn admit_update(&self) -> Result<Option<UpdateHold>, ()> {
        match self.inner.update_gate.get() {
            None => Ok(None),
            Some(gate) => gate().map(Some).ok_or(()),
        }
    }

    /// The `503` a process that does not lead answers an upgrade with.
    pub(crate) fn standby_response(&self) -> Response {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            [(RETRY_AFTER, self.inner.config.retry_after_secs.to_string())],
            "this process is not the collaboration leader; retry shortly",
        )
            .into_response()
    }

    /// A receiver of access-change notices (the authority's channel, and "everything" when the
    /// listener connects), for the sockets of this process.
    pub(crate) fn subscribe_access(&self) -> broadcast::Receiver<AccessEvent> {
        self.inner.access.subscribe()
    }

    /// Whether this process leads.
    #[must_use]
    pub fn is_leader(&self) -> bool {
        self.inner.fence.held_epoch().is_some()
    }

    /// The epoch this process holds, when it leads.
    #[must_use]
    pub fn held_epoch(&self) -> Option<i64> {
        self.inner.fence.held_epoch()
    }

    /// Follows the leader state.
    #[must_use]
    pub fn watch(&self) -> watch::Receiver<LeaderState> {
        self.inner.fence.watch()
    }

    /// A receiver of leadership ends, for the sockets' own cleanup.
    #[must_use]
    pub fn subscribe_stepped_down(&self) -> broadcast::Receiver<StepDown> {
        self.inner.stepped_down.subscribe()
    }

    /// The fence every leader write goes through.
    #[must_use]
    pub fn fence(&self) -> &Fence {
        &self.inner.fence
    }

    /// The document registry (only usable while leading).
    #[must_use]
    pub fn registry(&self) -> &DocRegistry {
        &self.inner.registry
    }

    /// The configuration.
    #[must_use]
    pub fn config(&self) -> &CollabConfig {
        &self.inner.config
    }

    /// The dependencies the runtime was built with.
    #[must_use]
    pub fn deps(&self) -> &CollabDeps {
        &self.inner.deps
    }

    /// Runs the election until `token` is cancelled: stand by, lead, step down, and again. On
    /// cancellation a leader saves and ends every document, closes the sockets, unlocks and
    /// returns. After that nothing of it writes.
    ///
    /// # Errors
    /// [`NotSaved`] when it cannot promise that.
    pub async fn run(&self, token: CancellationToken) -> Result<(), NotSaved> {
        let inner = &self.inner;
        if let Some(epoch) = inner.fence.held_epoch() {
            // An earlier run was aborted and left its documents open. They end before anything
            // else, so that they write no more.
            inner.fence.lose(epoch);
            inner.registry.retire_all(Retire::StepDown).await;
        }
        let mut unsaved = 0;
        while !token.is_cancelled() {
            let Some((mut conn, epoch)) = inner.wait_for_leadership(&token).await else {
                break;
            };
            let end = {
                // The listener and the request dispatcher serve this leadership only; they are
                // stopped and awaited before the lock is released, so `run` leaves nothing behind.
                let term = token.child_token();
                let listener = tokio::spawn(listen::run(
                    inner.deps.db.listener_pool().clone(),
                    ListenSpec {
                        access_channel: inner.deps.authority.access_channel().to_owned(),
                        request_channel: inner.deps.store.request_channel().to_owned(),
                        authority: Arc::clone(&inner.deps.authority),
                    },
                    inner.access.clone(),
                    Arc::clone(&inner.wake),
                    inner.config.hooks.clone(),
                    term.clone(),
                ));
                let dispatcher = tokio::spawn(requests::run(
                    self.clone(),
                    Arc::clone(&inner.wake),
                    term.clone(),
                ));
                let end = inner.lead(&token, &mut conn, epoch).await;
                term.cancel();
                for task in [listener, dispatcher] {
                    if timeout(Duration::from_secs(5), task).await.is_err() {
                        tracing::warn!("a collaboration task did not stop in time");
                    }
                }
                end
            };
            let graceful = matches!(end, LeadEnd::Cancelled);
            unsaved = inner.step_down(conn, epoch, graceful).await;
            if !graceful {
                // A short pause so a flapping database does not spin the loop.
                tokio::select! {
                    () = token.cancelled() => {}
                    () = tokio::time::sleep(inner.config.poll_interval) => {}
                }
            }
        }
        let late_writes = match &inner.config.hooks {
            Some(hooks) => timeout(LATE_WRITES, hooks.finish()).await.is_err(),
            None => false,
        };
        let documents = unsaved.max(inner.registry.drained().await);
        if documents > 0 || late_writes {
            return Err(NotSaved {
                documents,
                late_writes,
            });
        }
        Ok(())
    }
}

impl Inner {
    fn component(&self) -> String {
        format!("{}.collab", self.deps.store.schema())
    }

    async fn connect_lock(&self) -> Result<PgConnection, sqlx::Error> {
        let options = self.deps.db.pool().connect_options();
        let mut conn = PgConnection::connect_with(&options).await?;
        for setting in [
            "SET tcp_keepalives_idle = 5",
            "SET tcp_keepalives_interval = 2",
            "SET tcp_keepalives_count = 3",
        ] {
            if let Err(error) = sqlx::query(setting).execute(&mut conn).await {
                tracing::warn!(%error, setting, "the keepalive setting was refused");
            }
        }
        Ok(conn)
    }

    async fn sleep_or_cancel(&self, token: &CancellationToken) -> bool {
        tokio::select! {
            () = token.cancelled() => true,
            () = tokio::time::sleep(self.config.poll_interval) => false,
        }
    }

    /// Stands by until this process holds the lock and the new epoch; `None` on cancellation.
    async fn wait_for_leadership(&self, token: &CancellationToken) -> Option<(PgConnection, i64)> {
        let key = self.deps.store.leader_lock_key();
        let mut conn: Option<PgConnection> = None;
        loop {
            if token.is_cancelled() {
                return None;
            }
            if conn.is_none() {
                match self.connect_lock().await {
                    Ok(c) => conn = Some(c),
                    Err(error) => {
                        tracing::warn!(%error, "the collaboration lock connection cannot open");
                        if self.sleep_or_cancel(token).await {
                            return None;
                        }
                        continue;
                    }
                }
            }
            if let Some(c) = conn.as_mut() {
                let locked = sqlx::query_scalar::<_, bool>(TRY_LOCK_SQL)
                    .bind(&key)
                    .fetch_one(&mut *c)
                    .await;
                match locked {
                    Ok(true) => match self.take_epoch().await {
                        Ok(epoch) => {
                            self.fence.lead(epoch);
                            tracing::info!(epoch, "this process leads the collaboration");
                            return conn.map(|c| (c, epoch));
                        }
                        Err(error) => {
                            tracing::warn!(%error, "the collaboration epoch could not be taken");
                            // Dropping the connection releases the lock.
                            conn = None;
                        }
                    },
                    Ok(false) => {}
                    Err(error) => {
                        tracing::warn!(%error, "the collaboration lock attempt failed");
                        conn = None;
                    }
                }
            }
            if self.sleep_or_cancel(token).await {
                return None;
            }
        }
    }

    async fn take_epoch(&self) -> Result<i64, CollabError> {
        let cx = Ctx::system(self.component(), Arc::clone(&self.deps.clock));
        let mut tx = Tx::begin(&self.deps.db, self.deps.store.schema(), &cx).await?;
        let taken = self
            .deps
            .store
            .take_epoch(&mut tx, &self.instance, self.deps.clock.now())
            .await;
        match taken {
            Ok(epoch) => {
                tx.commit().await?;
                Ok(epoch)
            }
            Err(error) => {
                let _ = tx.rollback().await;
                Err(error)
            }
        }
    }

    async fn lead(
        &self,
        token: &CancellationToken,
        conn: &mut PgConnection,
        epoch: i64,
    ) -> LeadEnd {
        let mut state = self.fence.watch();
        let mut beat = interval_at(
            tokio::time::Instant::now() + self.config.heartbeat_interval,
            self.config.heartbeat_interval,
        );
        beat.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = token.cancelled() => return LeadEnd::Cancelled,
                () = async {
                    // The guard is not `Send`; it must not live in the select's output.
                    let _ = state.wait_for(|s| *s != (LeaderState::Leader { epoch })).await;
                } => {
                    return LeadEnd::Lost;
                }
                _ = beat.tick() => {
                    let ping = timeout(
                        self.config.heartbeat_timeout,
                        sqlx::query("SELECT 1").execute(&mut *conn),
                    )
                    .await;
                    if !matches!(ping, Ok(Ok(_))) {
                        tracing::warn!(epoch, "the collaboration heartbeat failed; stepping down");
                        return LeadEnd::Heartbeat;
                    }
                }
            }
        }
    }

    /// Ends the leadership. Answers how many documents a graceful end could not save.
    async fn step_down(&self, mut conn: PgConnection, epoch: i64, graceful: bool) -> usize {
        let mut unsaved = 0;
        if graceful {
            let patience = self.config.graceful_flush_timeout;
            unsaved = self.registry.drain(patience).await;
        }
        self.fence.lose(epoch);
        self.registry.retire_all(Retire::StepDown).await;
        self.registry.drained().await;
        let _ = self.stepped_down.send(StepDown { epoch });
        if graceful {
            let unlock = timeout(
                Duration::from_secs(2),
                sqlx::query(UNLOCK_SQL)
                    .bind(self.deps.store.leader_lock_key())
                    .execute(&mut conn),
            )
            .await;
            if !matches!(unlock, Ok(Ok(_))) {
                tracing::warn!("the collaboration lock could not be released; closing its session");
            }
        }
        // Closing the session releases the lock whatever happened above.
        let _ = timeout(Duration::from_secs(2), conn.close()).await;
        tracing::info!(
            epoch,
            graceful,
            "this process stopped leading the collaboration"
        );
        unsaved
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::null_deps;

    #[tokio::test]
    async fn a_standby_cannot_begin_a_fenced_transaction() {
        let deps = null_deps();
        let fence = Fence::new(deps.db, deps.clock, deps.store);
        assert_eq!(fence.state(), LeaderState::Standby);
        assert!(matches!(fence.begin().await, Err(FenceError::NotLeader)));
        fence.lead(3);
        assert_eq!(fence.held_epoch(), Some(3));
        // A stale epoch does not end a newer leadership.
        fence.lose(2);
        assert_eq!(fence.held_epoch(), Some(3));
        fence.lose(3);
        assert_eq!(fence.state(), LeaderState::Standby);
    }

    #[tokio::test]
    async fn a_leader_whose_database_fails_gets_a_database_error_not_a_lost_leadership() {
        let deps = null_deps();
        let fence = Fence::new(deps.db, deps.clock, deps.store);
        fence.lead(1);
        assert!(matches!(
            fence.begin().await,
            Err(FenceError::Db(_) | FenceError::Store(_))
        ));
        assert_eq!(fence.held_epoch(), Some(1));
    }

    #[tokio::test]
    async fn a_standby_runtime_answers_503_with_the_configured_retry_after() {
        let config = CollabConfig {
            retry_after_secs: 7,
            ..CollabConfig::default()
        };
        let runtime = CollabRuntime::with_config(null_deps(), config);
        assert!(!runtime.is_leader());
        assert_eq!(runtime.held_epoch(), None);
        let response = runtime.standby_response();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(response.headers()[RETRY_AFTER], "7");
    }

    #[tokio::test]
    async fn the_election_without_a_database_stays_standby_and_stops_when_cancelled() {
        let config = CollabConfig {
            poll_interval: Duration::from_millis(20),
            ..CollabConfig::default()
        };
        let runtime = CollabRuntime::with_config(null_deps(), config);
        let token = CancellationToken::new();
        let task = tokio::spawn({
            let runtime = runtime.clone();
            let token = token.clone();
            async move { runtime.run(token).await }
        });
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(!runtime.is_leader());
        token.cancel();
        let stopped = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the election stops")
            .unwrap();
        assert_eq!(stopped, Ok(()));
    }

    #[tokio::test]
    async fn a_lost_leadership_is_published_to_watchers_and_registry_refuses_documents() {
        let runtime = CollabRuntime::new(null_deps());
        let mut state = runtime.watch();
        runtime.fence().lead(4);
        state.changed().await.unwrap();
        assert_eq!(*state.borrow_and_update(), LeaderState::Leader { epoch: 4 });
        runtime.fence().lose(4);
        state.changed().await.unwrap();
        assert_eq!(*state.borrow_and_update(), LeaderState::Standby);
        assert!(matches!(
            runtime.registry().open(Uuid::now_v7()).await,
            Err(crate::registry::OpenError::NotLeader)
        ));
    }
}
