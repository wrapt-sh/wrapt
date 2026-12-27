//! Telling runners that Wrapt moved (OV4g). A moved server does not build
//! the application: it has a database pool, the seat key from its configuration and a clock.
//! This file is everything it needs from the threads crate.
//!
//! * the **notifier** ([`MovedNotifier`]): while it has [`MovedFacts`] (the app supplies them
//!   only once the new server acknowledged the commit), it dials each machine of a confirmed
//!   `wrapt_dials` pairing as the hub's dialer does, answers `moved` and records
//!   `moved_acked_at` only when the runner acknowledged with the same address. A machine that
//!   did not acknowledge (a lost answer, a dropped link, a crash before it persisted) is dialed
//!   again with a back-off;
//! * the **acceptor** ([`MovedAcceptor::serve_upgraded`]): the moved server's
//!   `GET /api/internal/runner-link/v1` hands each upgraded connection of a runner that still
//!   dials here to it; it answers `moved` the same way;
//! * [`outstanding_handoffs`]: how many confirmed pairings have not acknowledged yet, which the
//!   deletion of the moved database waits on.
//!
//! Pending pairings are never told (they get the "unknown" refusal); a recently ended one gets
//! the usual ended answer, once. Nothing here logs or audits key material.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sqlx::Row as _;
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::{Instant, sleep, timeout};
use uuid::Uuid;
use wrapt_core::time::SystemClock;
use wrapt_core::{Clock, Ctx, Timestamp};
use wrapt_db::{Db, RetryPolicy, retry_tx};
use wrapt_runner_link::moved::{MovedOutcome, wrapt_answer_moved};
use wrapt_runner_link::{
    EndedState, HANDSHAKE_TIMEOUT, LinkIo, PairingCheck, PeerKey, Preface, client_config,
    server_config_any_ed25519, tls_accept, tls_connect,
};
pub use wrapt_runner_link::{MovedDirection, MovedNotice};

use super::dial::{CONNECT_TIMEOUT, dial_target};
use super::store::TELL_WINDOW_MICROS;
use crate::SCHEMA;
use crate::runner::link_key::{LinkKeyError, WraptLinkKey, load_or_create_with};
use crate::seats::SeatSecrets;
use crate::service::Failure;

/// What the moved server has: the database, the seat sealing of `[threads] seat_key` (it opens
/// Wrapt's link key) and a clock.
#[derive(Clone)]
pub struct MovedEnv {
    /// The application pool.
    pub db: Db,
    /// The seat sealing built from `[threads] seat_key`.
    pub seats: Arc<dyn SeatSecrets>,
    /// The clock that stamps acknowledgements.
    pub clock: Arc<dyn Clock>,
}

/// What runners are told: where Wrapt is now and which way they work from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MovedFacts {
    /// The new Wrapt's origin (`https`, or `http` on loopback).
    pub to: String,
    /// `runner_dials` for a server, `wrapt_dials` for a computer.
    pub direction: MovedDirection,
    /// The origin's certificate comes from a local authority (a home network).
    pub local_certificate: bool,
}

impl MovedFacts {
    fn notice(&self) -> MovedNotice {
        MovedNotice {
            to: self.to.clone(),
            direction: self.direction,
            local_certificate: self.local_certificate,
        }
    }
}

/// The retry schedule of the notifier. The defaults are the plan's (30 s up to 10 minutes);
/// tests use milliseconds.
#[derive(Debug, Clone, Copy)]
pub struct MovedTiming {
    /// The wait after a first failed attempt; it doubles after each failure.
    pub base: Duration,
    /// The longest wait between two attempts at one machine.
    pub cap: Duration,
    /// How often the notifier looks for pairings to tell.
    pub scan: Duration,
}

impl Default for MovedTiming {
    fn default() -> Self {
        Self {
            base: Duration::from_secs(30),
            cap: Duration::from_secs(600),
            scan: Duration::from_secs(5),
        }
    }
}

/// Why the notifier cannot start.
#[derive(Debug, thiserror::Error)]
pub enum MovedError {
    /// Wrapt's link key is not usable: the seat key is not set or does not open it.
    #[error("{0}")]
    LinkKey(#[from] LinkKeyError),
    /// The database failed.
    #[error("the pairings could not be read")]
    Database,
}

struct Inner {
    env: MovedEnv,
    key: WraptLinkKey,
    server: Option<Arc<rustls::ServerConfig>>,
    timing: MovedTiming,
    facts: watch::Sender<Option<MovedFacts>>,
    stop: watch::Sender<bool>,
    attempts: AtomicU64,
}

/// Starts the notifier.
pub struct MovedNotifier;

impl MovedNotifier {
    /// Loads Wrapt's link key and starts the notifier, which tells nothing until
    /// [`MovedHandle::set_facts`] gives it facts.
    ///
    /// # Errors
    /// [`MovedError::LinkKey`] when the key cannot be used.
    pub async fn start(env: MovedEnv, timing: MovedTiming) -> Result<MovedHandle, MovedError> {
        let key = load_or_create_with(&env.db, &env.seats, &env.clock).await?;
        let server = match server_config_any_ed25519(key.key()) {
            Ok(config) => Some(config),
            Err(error) => {
                tracing::error!(%error, "the moved server cannot accept runner connections");
                None
            }
        };
        let inner = Arc::new(Inner {
            env,
            key,
            server,
            timing,
            facts: watch::channel(None).0,
            stop: watch::channel(false).0,
            attempts: AtomicU64::new(0),
        });
        let task = tokio::spawn(run(inner.clone()));
        Ok(MovedHandle {
            inner,
            task: Mutex::new(Some(task)),
        })
    }
}

/// The running notifier. Keep it for the process lifetime and call [`stop`](Self::stop) at
/// shutdown.
pub struct MovedHandle {
    inner: Arc<Inner>,
    task: Mutex<Option<JoinHandle<()>>>,
}

impl MovedHandle {
    /// Gives the notifier the facts to tell (`Some`, once the commit is acknowledged) or takes
    /// them back (`None`). Facts whose origin a runner may not follow are refused and count as
    /// `None`.
    pub fn set_facts(&self, facts: Option<MovedFacts>) {
        let facts = facts.filter(|f| {
            let valid = f.notice().origin_is_valid();
            if !valid {
                tracing::warn!("the moved address is not an origin runners may follow");
            }
            valid
        });
        self.inner.facts.send_replace(facts);
    }

    /// The acceptor for runners that dial this server; clone it into the route's state.
    #[must_use]
    pub fn acceptor(&self) -> MovedAcceptor {
        MovedAcceptor(self.inner.clone())
    }

    /// How many dials the notifier started.
    #[must_use]
    pub fn attempts(&self) -> u64 {
        self.inner.attempts.load(Ordering::SeqCst)
    }

    /// Stops the notifier.
    pub async fn stop(self) {
        self.inner.stop.send_replace(true);
        let task = self
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        if let Some(mut task) = task
            && timeout(Duration::from_secs(5), &mut task).await.is_err()
        {
            task.abort();
        }
    }
}

impl Drop for MovedHandle {
    fn drop(&mut self) {
        self.inner.stop.send_replace(true);
        if let Some(task) = self
            .task
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        {
            task.abort();
        }
    }
}

fn system(env: &MovedEnv) -> Ctx {
    Ctx::system("threads.moved", env.clock.clone())
}

// ----------------------------------------------------------------------------------- notifier

/// One machine: its address and key, and the confirmed pairings that name them.
#[derive(Clone, PartialEq, Eq, Hash)]
struct GroupKey {
    address: String,
    key: String,
}

struct Group {
    key: GroupKey,
    ids: HashSet<Uuid>,
}

struct Wait {
    next: Instant,
    delay: Duration,
}

/// The confirmed `wrapt_dials` pairings that have not acknowledged, grouped by machine.
async fn pending_groups(env: &MovedEnv) -> Result<Vec<Group>, Failure> {
    let cx = system(env);
    let rows = retry_tx(&env.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT id, link_address, public_key FROM threads.runner_pairing
                 WHERE link_direction = 'wrapt_dials' AND link_address IS NOT NULL
                   AND state = 'confirmed' AND moved_acked_at IS NULL
                 ORDER BY created_at",
            )
            .fetch_all(&mut **tx)
            .await?;
            rows.iter()
                .map(|r| {
                    Ok::<_, sqlx::Error>((
                        r.try_get::<Uuid, _>("id")?,
                        r.try_get::<String, _>("link_address")?,
                        r.try_get::<String, _>("public_key")?,
                    ))
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(Failure::from)
        })
    })
    .await?;
    let mut groups: Vec<Group> = Vec::new();
    for (id, address, key) in rows {
        let key = GroupKey { address, key };
        match groups.iter_mut().find(|g| g.key == key) {
            Some(group) => {
                group.ids.insert(id);
            }
            None => groups.push(Group {
                key,
                ids: HashSet::from([id]),
            }),
        }
    }
    Ok(groups)
}

/// Records the acknowledgement of the machine at (`direction`, `address`, `key`): every
/// confirmed pairing of it that has not acknowledged yet. The address matters for a machine
/// Wrapt dials only.
async fn record_ack(
    env: &MovedEnv,
    direction: &'static str,
    address: Option<&str>,
    key: &str,
    to: &str,
) -> Result<(), Failure> {
    let cx = system(env);
    let (address, key, to, now) = (
        address.map(str::to_owned),
        key.to_owned(),
        to.to_owned(),
        env.clock.now(),
    );
    retry_tx(&env.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let (address, key, to) = (address.clone(), key.clone(), to.clone());
        Box::pin(async move {
            sqlx::query(
                "UPDATE threads.runner_pairing SET moved_acked_at = $5, moved_to = $4
                 WHERE link_direction = $1 AND public_key = $3 AND state = 'confirmed'
                   AND moved_acked_at IS NULL
                   AND ($2::text IS NULL OR link_address = $2)",
            )
            .bind(direction)
            .bind(address)
            .bind(key)
            .bind(to)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            Ok::<_, Failure>(())
        })
    })
    .await
}

/// One dial. Returns whether the machine acknowledged.
async fn tell(inner: &Inner, group: &Group, facts: &MovedFacts) -> bool {
    inner.attempts.fetch_add(1, Ordering::SeqCst);
    let Ok(peer) = PeerKey::from_openssh(&group.key.key) else {
        return false;
    };
    let Ok(config) = client_config(inner.key.key(), peer.clone()) else {
        return false;
    };
    let target = dial_target(&group.key.address);
    let Ok(Ok(tcp)) = timeout(CONNECT_TIMEOUT, TcpStream::connect(&target)).await else {
        return false;
    };
    let _ = tcp.set_nodelay(true);
    let Ok(tls) = tls_connect(tcp, config, HANDSHAKE_TIMEOUT).await else {
        return false;
    };
    let ids = group.ids.clone();
    let check = move |preface: Preface, _peer: PeerKey| async move {
        // The key is proven by the handshake; the machine must name one of its own pairings.
        if preface
            .pairing
            .parse::<Uuid>()
            .is_ok_and(|id| ids.contains(&id))
        {
            PairingCheck::Confirmed
        } else {
            PairingCheck::Unknown
        }
    };
    match wrapt_answer_moved(tls, peer, facts.notice(), check).await {
        Ok(MovedOutcome::Acked { .. }) => {
            match record_ack(
                &inner.env,
                "wrapt_dials",
                Some(&group.key.address),
                &group.key.key,
                &facts.to,
            )
            .await
            {
                Ok(()) => true,
                Err(error) => {
                    tracing::warn!(?error, "recording a runner's acknowledgement failed");
                    false
                }
            }
        }
        _ => false,
    }
}

async fn run(inner: Arc<Inner>) {
    let mut stop = inner.stop.subscribe();
    let mut facts_rx = inner.facts.subscribe();
    let mut waits: HashMap<GroupKey, Wait> = HashMap::new();
    let mut last: Option<MovedFacts> = None;
    loop {
        if *stop.borrow() {
            return;
        }
        let facts = facts_rx.borrow_and_update().clone();
        if facts != last {
            waits.clear();
            last.clone_from(&facts);
        }
        if let Some(facts) = facts {
            match pending_groups(&inner.env).await {
                Ok(groups) => {
                    waits.retain(|key, _| groups.iter().any(|g| &g.key == key));
                    let now = Instant::now();
                    let mut set = JoinSet::new();
                    for group in groups {
                        if waits.get(&group.key).is_some_and(|w| w.next > now) {
                            continue;
                        }
                        let (inner, facts) = (inner.clone(), facts.clone());
                        set.spawn(async move {
                            let acknowledged = tell(&inner, &group, &facts).await;
                            (group.key, acknowledged)
                        });
                    }
                    let results = tokio::select! {
                        results = collect(&mut set) => results,
                        _ = stop.changed() => return,
                    };
                    for (key, acknowledged) in results {
                        if acknowledged {
                            waits.remove(&key);
                            continue;
                        }
                        let delay = waits
                            .get(&key)
                            .map_or(inner.timing.base, |w| (w.delay * 2).min(inner.timing.cap));
                        waits.insert(
                            key,
                            Wait {
                                next: Instant::now() + delay,
                                delay,
                            },
                        );
                    }
                }
                Err(error) => tracing::warn!(?error, "reading the pairings to tell failed"),
            }
        }
        tokio::select! {
            () = sleep(inner.timing.scan) => {}
            _ = facts_rx.changed() => {}
            _ = stop.changed() => {}
        }
    }
}

async fn collect(set: &mut JoinSet<(GroupKey, bool)>) -> Vec<(GroupKey, bool)> {
    let mut out = Vec::new();
    while let Some(done) = set.join_next().await {
        if let Ok(done) = done {
            out.push(done);
        }
    }
    out
}

// ----------------------------------------------------------------------------------- acceptor

/// The moved server's side for runners that dial it.
#[derive(Clone)]
pub struct MovedAcceptor(Arc<Inner>);

impl MovedAcceptor {
    /// Serves one runner over the upgraded connection `io`: TLS with Wrapt's link key, the key
    /// must belong to some `runner_dials` pairing (else the connection is closed with no
    /// answer), then the preface and the `moved` answer. Without facts nothing is answered.
    pub async fn serve_upgraded<IO>(&self, io: IO)
    where
        IO: LinkIo + 'static,
    {
        let inner = &self.0;
        let Some(facts) = inner.facts.borrow().clone() else {
            return;
        };
        let Some(config) = inner.server.clone() else {
            return;
        };
        let Ok((tls, peer)) = tls_accept(io, config).await else {
            return;
        };
        let line = peer.to_openssh();
        match any_runner_dials(&inner.env, &line).await {
            Ok(true) => {}
            // No pairing of this key dials Wrapt (or the database failed): nothing is written.
            _ => return,
        }
        let (env, ended) = (inner.env.clone(), Arc::new(Mutex::new(None::<Uuid>)));
        let check = {
            let ended = ended.clone();
            move |preface: Preface, peer: PeerKey| async move {
                let (check, row) = judge_runner_dials(&env, &preface, &peer).await;
                if matches!(check, PairingCheck::Ended(_)) {
                    *ended
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = row;
                }
                check
            }
        };
        match wrapt_answer_moved(tls, peer, facts.notice(), check).await {
            Ok(MovedOutcome::Acked { .. }) => {
                if let Err(error) =
                    record_ack(&inner.env, "runner_dials", None, &line, &facts.to).await
                {
                    tracing::warn!(?error, "recording a runner's acknowledgement failed");
                }
            }
            Ok(MovedOutcome::Ended { .. }) => {
                let id = ended
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .take();
                if let Some(id) = id
                    && let Err(error) = mark_told(&inner.env, id).await
                {
                    tracing::warn!(?error, "marking an ended pairing as told failed");
                }
            }
            _ => {}
        }
    }
}

async fn any_runner_dials(env: &MovedEnv, line: &str) -> Result<bool, Failure> {
    let cx = system(env);
    let line = line.to_owned();
    retry_tx(&env.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        let line = line.clone();
        Box::pin(async move {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM threads.runner_pairing
                 WHERE link_direction = 'runner_dials' AND public_key = $1)",
            )
            .bind(line)
            .fetch_one(&mut **tx)
            .await?;
            Ok::<_, Failure>(found)
        })
    })
    .await
}

/// The verdict on the pairing a runner that dials names: confirmed pairings are told `moved`;
/// a recently ended one that was not told yet gets the ended answer; anything else, a pending
/// pairing included, is unknown.
async fn judge_runner_dials(
    env: &MovedEnv,
    preface: &Preface,
    peer: &PeerKey,
) -> (PairingCheck, Option<Uuid>) {
    let Ok(id) = preface.pairing.parse::<Uuid>() else {
        return (PairingCheck::Unknown, None);
    };
    let cx = system(env);
    let row = retry_tx(&env.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let row = sqlx::query(
                "SELECT state, link_direction, public_key, ended_at, end_told_at
                 FROM threads.runner_pairing WHERE id = $1",
            )
            .bind(id)
            .fetch_optional(&mut **tx)
            .await?;
            row.map(|r| {
                Ok::<_, sqlx::Error>((
                    r.try_get::<String, _>("state")?,
                    r.try_get::<Option<String>, _>("link_direction")?,
                    r.try_get::<String, _>("public_key")?,
                    r.try_get::<Option<Timestamp>, _>("ended_at")?,
                    r.try_get::<Option<Timestamp>, _>("end_told_at")?,
                ))
            })
            .transpose()
            .map_err(Failure::from)
        })
    })
    .await;
    let Ok(Some((state, direction, key, ended_at, told_at))) = row else {
        return (PairingCheck::Unknown, None);
    };
    if direction.as_deref() != Some("runner_dials")
        || PeerKey::from_openssh(&key).ok().as_ref() != Some(peer)
    {
        return (PairingCheck::Unknown, None);
    }
    let now = env.clock.now().as_microsecond();
    let tellable = told_at.is_none()
        && ended_at.is_some_and(|t| t.as_microsecond() >= now.saturating_sub(TELL_WINDOW_MICROS));
    match state.as_str() {
        "confirmed" => (PairingCheck::Confirmed, Some(id)),
        "cancelled" if tellable => (PairingCheck::Ended(EndedState::Cancelled), Some(id)),
        "replaced" if tellable => (PairingCheck::Ended(EndedState::Replaced), Some(id)),
        _ => (PairingCheck::Unknown, None),
    }
}

async fn mark_told(env: &MovedEnv, id: Uuid) -> Result<(), Failure> {
    let cx = system(env);
    let now = env.clock.now();
    retry_tx(&env.db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            sqlx::query(
                "UPDATE threads.runner_pairing SET end_told_at = $2
                 WHERE id = $1 AND end_told_at IS NULL AND state IN ('cancelled', 'replaced')",
            )
            .bind(id)
            .bind(now)
            .execute(&mut **tx)
            .await?;
            Ok::<_, Failure>(())
        })
    })
    .await
}

// ----------------------------------------------------------------------------- the deletion hold

/// How many confirmed pairings with a link direction have not acknowledged that Wrapt moved.
/// The deletion of the moved database waits on this (plan D5).
///
/// # Errors
/// [`MovedError::Database`] when the count cannot be read.
pub async fn outstanding_handoffs(db: &Db) -> Result<u64, MovedError> {
    let cx = Ctx::system("threads.moved", Arc::new(SystemClock));
    let count: i64 = retry_tx(db, SCHEMA, &cx, &RetryPolicy::default(), |tx| {
        Box::pin(async move {
            let n: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM threads.runner_pairing
                 WHERE state = 'confirmed' AND link_direction IS NOT NULL
                   AND moved_acked_at IS NULL",
            )
            .fetch_one(&mut **tx)
            .await?;
            Ok::<_, Failure>(n)
        })
    })
    .await
    .map_err(|error| {
        tracing::warn!(
            ?error,
            "counting the unacknowledged runner hand-offs failed"
        );
        MovedError::Database
    })?;
    Ok(u64::try_from(count).unwrap_or(0))
}
