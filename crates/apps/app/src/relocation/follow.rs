//! Runners follow the move (OV4g): what the moved server does so the paired
//! runners learn where Wrapt went. The moved server does not build the application, so this is
//! the threads crate's small moved notifier ([`wrapt_threads::runner::link::moved`]) wired to the
//! relocation marker:
//!
//! * a watcher reads the marker every few seconds. Until the new server acknowledged the commit
//!   (`commit_acked_at`) the notifier has no facts and tells nothing, because a `move reopen`
//!   could still take Wrapt back; once it did, the notifier tells each runner `moved {to,
//!   direction}`, the direction being what the target stated in its `hello` (a missing answer is
//!   `wrapt_dials`);
//! * the moved router's `GET /api/internal/runner-link/v1` hands the runners that still dial this
//!   server to the same notifier's acceptor;
//! * [`Follow::stop`] ends both before the fallback deletion empties the database, and the
//!   watcher never starts the notifier on a marker whose fallback was deleted, so no fresh link
//!   key is ever created on an emptied instance.
//!
//! Without `[threads] seat_key` the link key cannot be opened: the moved server logs one line and
//! tells nobody (the runner keeps its old address and is paired again by hand).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::extract::Request;
use axum::response::Response;
use tokio_util::sync::CancellationToken;
use wrapt_core::time::Clock;
use wrapt_db::Db;
use wrapt_relocation::source::{Attempts, MovedMarker};
use wrapt_threads::runner::link::moved::{
    MovedAcceptor, MovedDirection, MovedEnv, MovedFacts, MovedHandle, MovedNotifier, MovedTiming,
    outstanding_handoffs,
};
use wrapt_threads::runner::link::moved_route::upgrade_to_acceptor;
use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets};

/// How often the watcher reads the marker.
pub const WATCH_INTERVAL: Duration = Duration::from_secs(5);

/// Whether the move reached the new server as a home network target. The attempt records how the move reached the target (`via`): a home network target is the one
/// whose certificate has no public chain, so runners accept the new origin's outer certificate
/// without one (the link's inner pinned key still decides, OV4g plan D2).
pub async fn attempt_is_home_network(attempts: &Attempts, attempt: uuid::Uuid) -> bool {
    attempts
        .get(attempt)
        .await
        .ok()
        .flatten()
        .is_some_and(|row| row.via_or_https() == wrapt_relocation_api::Via::HomeNetwork)
}

/// Whether the new server's certificate comes from a local authority (a home network, plan D2).
async fn certificate_is_local(attempts: &Attempts, marker: &MovedMarker) -> bool {
    attempt_is_home_network(attempts, marker.attempt).await
}

struct Shared {
    seats: Option<Arc<dyn SeatSecrets>>,
    timing: MovedTiming,
    poll: Duration,
    handle: tokio::sync::Mutex<Option<MovedHandle>>,
    acceptor: Mutex<Option<MovedAcceptor>>,
    stopped: AtomicBool,
    warned: AtomicBool,
}

/// The moved server's runner follow: cheap to clone, shared by the watcher, the upgrade route
/// and the retention that stops it.
#[derive(Clone)]
pub struct Follow(Arc<Shared>);

impl std::fmt::Debug for Follow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Follow").finish_non_exhaustive()
    }
}

impl Follow {
    /// A follow over the seat sealing of `[threads] seat_key` (`None`: not configured).
    #[must_use]
    pub fn new(seats: Option<Arc<dyn SeatSecrets>>, timing: MovedTiming, poll: Duration) -> Self {
        Self(Arc::new(Shared {
            seats,
            timing,
            poll,
            handle: tokio::sync::Mutex::new(None),
            acceptor: Mutex::new(None),
            stopped: AtomicBool::new(false),
            warned: AtomicBool::new(false),
        }))
    }

    /// A follow from the server's configuration, with the plan's retry schedule.
    #[must_use]
    pub fn from_config(config: &crate::config::AppConfig) -> Self {
        let seats = config
            .threads
            .seat_key_bytes()
            .ok()
            .flatten()
            .map(|key| Arc::new(AesSeatSecrets::new(Some(key))) as Arc<dyn SeatSecrets>);
        Self::new(seats, MovedTiming::default(), WATCH_INTERVAL)
    }

    /// The acceptor for the upgrade route; `None` before the notifier started and after it
    /// stopped.
    #[must_use]
    pub fn acceptor(&self) -> Option<MovedAcceptor> {
        self.0
            .acceptor
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Handles `GET /api/internal/runner-link/v1`: the upgrade goes to the acceptor. `None` when
    /// there is no acceptor (not started, or stopped before the deletion): the caller answers
    /// the ordinary 410, which no runner reads as a `moved` notice.
    #[must_use]
    pub fn route(&self, request: Request) -> Option<Response> {
        self.acceptor()
            .map(|acceptor| upgrade_to_acceptor(acceptor, request))
    }

    /// How many dials the notifier started (tests).
    pub async fn attempts(&self) -> u64 {
        self.0
            .handle
            .lock()
            .await
            .as_ref()
            .map_or(0, MovedHandle::attempts)
    }

    /// Stops the notifier and the route, for good: the watcher does not start it again.
    pub async fn stop(&self) {
        self.0.stopped.store(true, Ordering::SeqCst);
        *self
            .0
            .acceptor
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        let handle = self.0.handle.lock().await.take();
        if let Some(handle) = handle {
            handle.stop().await;
        }
    }

    /// Starts the watcher; it runs until `token` is cancelled or [`stop`](Self::stop) is called.
    pub fn start(
        &self,
        attempts: Attempts,
        db: Db,
        clock: Arc<dyn Clock>,
        token: CancellationToken,
    ) {
        let this = self.clone();
        tokio::spawn(async move {
            this.watch(attempts, db, clock, token).await;
        });
    }

    async fn watch(
        &self,
        attempts: Attempts,
        db: Db,
        clock: Arc<dyn Clock>,
        token: CancellationToken,
    ) {
        loop {
            if self.0.stopped.load(Ordering::SeqCst) {
                return;
            }
            match attempts.marker().await {
                Ok(Some(marker)) if marker.fallback_deleted_at.is_some() => {
                    self.stop().await;
                    return;
                }
                Ok(Some(marker)) => self.tick(&attempts, &db, &clock, &marker).await,
                Ok(None) => {}
                Err(error) => {
                    tracing::debug!(%error, "the runner follow could not read the marker");
                }
            }
            tokio::select! {
                () = token.cancelled() => {
                    self.stop().await;
                    return;
                }
                () = tokio::time::sleep(self.0.poll) => {}
            }
        }
    }

    async fn tick(
        &self,
        attempts: &Attempts,
        db: &Db,
        clock: &Arc<dyn Clock>,
        marker: &MovedMarker,
    ) {
        let running = self.0.handle.lock().await.is_some();
        if !running && !self.start_notifier(db, clock).await {
            return;
        }
        let facts = if marker.commit_acked_at.is_some() {
            match direction_of(attempts, marker).await {
                Some(direction) => Some(MovedFacts {
                    to: marker.moved_to.clone(),
                    direction,
                    local_certificate: certificate_is_local(attempts, marker).await,
                }),
                None => None,
            }
        } else {
            None
        };
        if let Some(handle) = self.0.handle.lock().await.as_ref() {
            handle.set_facts(facts);
        }
    }

    /// Starts the notifier when there is a runner to tell. Returns whether it runs.
    async fn start_notifier(&self, db: &Db, clock: &Arc<dyn Clock>) -> bool {
        if self.0.stopped.load(Ordering::SeqCst) {
            return false;
        }
        let Some(seats) = self.0.seats.clone() else {
            if !self.0.warned.swap(true, Ordering::SeqCst) {
                tracing::info!(
                    "the moved server tells no runner that Wrapt moved: [threads] seat_key is not set"
                );
            }
            return false;
        };
        // Nothing to hand off, nothing to start (and no link key to create).
        if !matches!(outstanding_handoffs(db).await, Ok(n) if n > 0) {
            return false;
        }
        let env = MovedEnv {
            db: db.clone(),
            seats,
            clock: clock.clone(),
        };
        match MovedNotifier::start(env, self.0.timing).await {
            Ok(handle) => {
                *self
                    .0
                    .acceptor
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(handle.acceptor());
                let mut slot = self.0.handle.lock().await;
                if self.0.stopped.load(Ordering::SeqCst) {
                    drop(slot);
                    handle.stop().await;
                    return false;
                }
                *slot = Some(handle);
                true
            }
            Err(error) => {
                if !self.0.warned.swap(true, Ordering::SeqCst) {
                    tracing::warn!(%error, "the moved server cannot tell runners that Wrapt moved");
                }
                false
            }
        }
    }
}

/// The direction the target stated in `hello`; a target that did not say is `wrapt_dials`.
async fn direction_of(attempts: &Attempts, marker: &MovedMarker) -> Option<MovedDirection> {
    let facts = match attempts.facts(marker.attempt).await {
        Ok(facts) => facts,
        Err(error) => {
            tracing::debug!(%error, "the runner follow could not read the target's facts");
            return None;
        }
    };
    let dials = facts
        .and_then(|f| f.runner_links)
        .is_some_and(|links| links.runners_dial());
    Some(if dials {
        MovedDirection::RunnerDials
    } else {
        MovedDirection::WraptDials
    })
}
