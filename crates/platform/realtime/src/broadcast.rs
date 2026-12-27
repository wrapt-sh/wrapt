//! The broadcaster (KR8 plan D13): `user` and `activity` messages between processes.
//!
//! `change` frames never travel here (each instance tails the feed). Messages are small JSON
//! documents, delivered at most once and in order per publisher; a lost connection, a lagging
//! receiver, a dropped message or an explicit `lost` message is reported as
//! [`Received::Discontinuity`], which the hub turns into `resync notify_lost` (D13).
//!
//! [`PgBroadcaster`] sends through Postgres `NOTIFY` on channel `rt`. Postgres collapses
//! identical payloads of one statement into one notification; every message only causes a
//! refetch, so that is harmless.

use std::collections::VecDeque;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use sqlx::postgres::PgListener;
use tokio::sync::{Notify, broadcast, watch};
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_db::Db;
use wrapt_events::AclSnapshot;

use crate::metrics::Metrics;

/// The Postgres notification channel.
pub const CHANNEL: &str = "rt";

/// The largest payload a message may have (Postgres allows 8,000 bytes).
pub const MAX_PAYLOAD_BYTES: usize = 7_500;

/// The `application_name` of the listener's connection by default.
pub const LISTENER_APPLICATION_NAME: &str = "wrapt-realtime-broadcast-listener";

/// A message between processes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k", rename_all = "snake_case")]
pub enum BroadcastMessage {
    /// A notice for one user's `user:me` subscriptions.
    User {
        /// Whose subscriptions.
        user_id: UserId,
        /// What happened.
        kind: String,
        /// The entity concerned.
        #[serde(rename = "ref", default, skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        /// The item concerned.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        /// The visibility snapshot of `ref`; without it the notice is kind-only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        acl: Option<AclSnapshot>,
        /// The entity id of `ref`, for agents whose grant has a resource limit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        entity_id: Option<Uuid>,
    },
    /// An activity entry was written.
    Activity {
        /// The entry id.
        id: String,
        /// The entry's subject.
        #[serde(rename = "ref")]
        reference: String,
        /// `activity.entry.created` or `activity.entry.updated`.
        kind: String,
        /// Whether the entry is notable.
        notable: bool,
        /// The entry's own visibility snapshot.
        acl: AclSnapshot,
        /// The entity id of the subject; absent (nil) hides the notice from agents whose
        /// grant has a resource limit.
        #[serde(default)]
        subject_id: Uuid,
        /// The entry's other entities (a link's other endpoint, a merge's winner); absent in a
        /// notice from an older instance.
        #[serde(default)]
        related_ids: Vec<Uuid>,
    },
    /// A chunk of a channel stream (ADR-0005): `data` inline, or only its `len` when it was too
    /// large to travel (clients then fetch it over the module's REST endpoint).
    Chunk {
        /// The channel topic (`channel:thread:TH-1/output`).
        channel: String,
        /// The offset of a persisted chunk; a clock-based, increasing number for an ephemeral
        /// one.
        offset: u64,
        /// The payload, unless it was too large.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        data: Option<serde_json::Value>,
        /// The payload's length when it was left out.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        len: Option<u64>,
    },
    /// Messages were dropped; receivers report a discontinuity.
    Lost {},
}

/// What a receiver yields.
#[derive(Debug, Clone, PartialEq)]
pub enum Received {
    /// A `user` or `activity` message.
    Message(Arc<BroadcastMessage>),
    /// Messages may have been lost; receivers repair by refetching.
    Discontinuity,
}

/// A stream of [`Received`].
#[derive(Debug)]
pub struct BroadcastReceiver {
    rx: broadcast::Receiver<Received>,
}

impl BroadcastReceiver {
    /// The next message, or a [`Received::Discontinuity`] when this receiver lagged behind the
    /// in-process fan-out. `None` when the broadcaster is gone.
    pub async fn recv(&mut self) -> Option<Received> {
        match self.rx.recv().await {
            Ok(r) => Some(r),
            Err(broadcast::error::RecvError::Lagged(_)) => Some(Received::Discontinuity),
            Err(broadcast::error::RecvError::Closed) => None,
        }
    }
}

/// Moves messages between processes (or tasks).
pub trait Broadcaster: Send + Sync {
    /// Queues a message. Never blocks and never fails; a message that cannot be sent is counted
    /// and reported as a discontinuity.
    fn publish(&self, message: BroadcastMessage);

    /// A new receiver of everything received from now on.
    fn subscribe(&self) -> BroadcastReceiver;

    /// Whether messages published by other processes reach this broadcaster's receivers. A
    /// notice published before this is true is lost, so the realtime router refuses upgrades
    /// (`503`) until it is: no client can have fetched data a lost notice would have refreshed.
    /// In-process broadcasters are always listening.
    fn is_listening(&self) -> bool {
        true
    }

    /// Resolves when [`is_listening`](Self::is_listening) is true.
    fn wait_listening(&self) -> BoxFuture<'_, ()> {
        Box::pin(async {})
    }
}

fn received(message: BroadcastMessage) -> Received {
    match message {
        BroadcastMessage::Lost {} => Received::Discontinuity,
        other => Received::Message(Arc::new(other)),
    }
}

/// In-memory broadcaster for tests and single-process use.
#[derive(Debug, Clone)]
pub struct LocalBroadcaster {
    tx: broadcast::Sender<Received>,
}

impl LocalBroadcaster {
    /// A broadcaster whose receivers may lag by up to `capacity` messages.
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            tx: broadcast::channel(capacity.max(1)).0,
        }
    }
}

impl Default for LocalBroadcaster {
    fn default() -> Self {
        Self::new(1024)
    }
}

impl Broadcaster for LocalBroadcaster {
    fn publish(&self, message: BroadcastMessage) {
        let _ = self.tx.send(received(message));
    }

    fn subscribe(&self) -> BroadcastReceiver {
        BroadcastReceiver {
            rx: self.tx.subscribe(),
        }
    }
}

// ------------------------------------------------------------------ postgres

/// Settings of a [`PgBroadcaster`].
#[derive(Debug, Clone)]
pub struct PgBroadcasterConfig {
    /// The notification channel (`rt`).
    pub channel: String,
    /// Messages published within this window go out in one statement (50 ms).
    pub window: Duration,
    /// Larger messages are dropped (7,500 bytes).
    pub max_payload: usize,
    /// The send buffer; the oldest message is dropped beyond it (10,000).
    pub buffer: usize,
    /// The first wait before retrying a failed batch; it doubles up to 2 s.
    pub retry_backoff: Duration,
    /// The wait before reconnecting the listener; it doubles on repeated failures up to 5 s.
    pub reconnect_backoff: Duration,
    /// The `application_name` of the listener's connection.
    pub listener_application_name: String,
    /// Where drops and the send rate are counted.
    pub metrics: Arc<Metrics>,
    /// Testing only: the listener does not make its first connection until this is `true`
    /// (a database that is slow to accept the first `LISTEN`).
    #[cfg(feature = "testing")]
    pub hold_first_listen: Option<watch::Receiver<bool>>,
}

impl PgBroadcasterConfig {
    /// The defaults with the batching window of `timings` (50 ms by default) and `metrics`
    /// (the ones the [`Realtime`](crate::Realtime) handle reports, see
    /// `RealtimeBuilder::metrics`).
    #[must_use]
    pub fn from_timings(timings: &crate::config::Timings, metrics: Arc<Metrics>) -> Self {
        Self {
            window: timings.broadcast_window,
            metrics,
            ..Self::default()
        }
    }
}

impl Default for PgBroadcasterConfig {
    fn default() -> Self {
        Self {
            channel: CHANNEL.to_owned(),
            window: Duration::from_millis(50),
            max_payload: MAX_PAYLOAD_BYTES,
            buffer: 10_000,
            retry_backoff: Duration::from_millis(200),
            reconnect_backoff: Duration::from_millis(200),
            listener_application_name: LISTENER_APPLICATION_NAME.to_owned(),
            metrics: Arc::new(Metrics::default()),
            #[cfg(feature = "testing")]
            hold_first_listen: None,
        }
    }
}

/// Sends one batch of payloads as notifications, in order.
pub trait BatchSink: Send + Sync + 'static {
    /// Sends `payloads`; an error means none may have been sent and the batch is retried.
    fn send<'a>(&'a self, payloads: Vec<String>) -> BoxFuture<'a, Result<(), sqlx::Error>>;
}

/// The Postgres sink: one `pg_notify` statement per batch on the pool, never inside a domain
/// transaction.
#[derive(Debug, Clone)]
pub struct PgSink {
    db: Db,
    channel: String,
}

impl PgSink {
    /// A sink notifying `channel` through `db`'s pool.
    #[must_use]
    pub fn new(db: &Db, channel: &str) -> Self {
        Self {
            db: db.clone(),
            channel: channel.to_owned(),
        }
    }
}

impl BatchSink for PgSink {
    fn send<'a>(&'a self, payloads: Vec<String>) -> BoxFuture<'a, Result<(), sqlx::Error>> {
        Box::pin(async move {
            // One statement: `SELECT pg_notify('rt', p) FROM unnest($1) AS p`, with the ordinal
            // so that the order of the array is the order of the notifications.
            sqlx::query(
                "SELECT pg_notify($2, n.p) FROM unnest($1::text[]) WITH ORDINALITY AS n(p, i) \
                 ORDER BY n.i",
            )
            .bind(payloads)
            .bind(&self.channel)
            .execute(self.db.pool())
            .await?;
            Ok(())
        })
    }
}

/// Why [`publish_now`] did not send.
#[derive(Debug, thiserror::Error)]
pub enum PublishError {
    /// A message is larger than [`MAX_PAYLOAD_BYTES`]; nothing was sent.
    #[error("broadcast message {index} is {len} bytes, over the limit of {MAX_PAYLOAD_BYTES}")]
    Oversized {
        /// Its position in the slice.
        index: usize,
        /// Its encoded length.
        len: usize,
    },
    /// A message could not be encoded; nothing was sent.
    #[error("broadcast message {index} could not be encoded: {message}")]
    Encode {
        /// Its position in the slice.
        index: usize,
        /// Why.
        message: String,
    },
    /// The database refused the statement; none of the messages may have been sent.
    #[error("the notification statement failed")]
    Database(#[from] sqlx::Error),
}

/// Sends `messages` to every broadcaster listening on [`CHANNEL`] and returns only after
/// Postgres has accepted them: one `pg_notify` statement on the pool (never inside a domain
/// transaction), in order, encoded as [`PgBroadcaster`] encodes them. For producers that must
/// not lose a notice when the process stops (a consumer that acknowledges after publishing);
/// delivery to listeners stays at most once, like every broadcast. A [`BroadcastMessage::Lost`]
/// is sent as any other message.
///
/// # Errors
/// [`PublishError::Oversized`] or [`PublishError::Encode`] before anything is sent;
/// [`PublishError::Database`] when the statement fails.
pub async fn publish_now(db: &Db, messages: &[BroadcastMessage]) -> Result<(), PublishError> {
    if messages.is_empty() {
        return Ok(());
    }
    let mut payloads = Vec::with_capacity(messages.len());
    for (index, message) in messages.iter().enumerate() {
        let text = serde_json::to_string(message).map_err(|e| PublishError::Encode {
            index,
            message: e.to_string(),
        })?;
        if text.len() > MAX_PAYLOAD_BYTES {
            return Err(PublishError::Oversized {
                index,
                len: text.len(),
            });
        }
        payloads.push(text);
    }
    PgSink::new(db, CHANNEL).send(payloads).await?;
    Ok(())
}

#[derive(Default)]
struct SendState {
    queue: VecDeque<String>,
    lost: bool,
}

struct Shared {
    state: Mutex<SendState>,
    wake: Notify,
    metrics: Arc<Metrics>,
    max_payload: usize,
    buffer: usize,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, SendState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn has_work(&self) -> bool {
        let s = self.lock();
        !s.queue.is_empty() || s.lost
    }

    /// Drops the oldest messages beyond the buffer; returns how many.
    fn trim(&self, s: &mut SendState) -> u64 {
        let mut dropped = 0;
        while s.queue.len() > self.buffer {
            s.queue.pop_front();
            dropped += 1;
        }
        if dropped > 0 {
            s.lost = true;
        }
        dropped
    }

    fn push(&self, message: &BroadcastMessage) {
        let text = match serde_json::to_string(message) {
            Ok(t) => t,
            Err(error) => {
                tracing::warn!(%error, "a broadcast message could not be serialized");
                return;
            }
        };
        let dropped = {
            let mut s = self.lock();
            if matches!(message, BroadcastMessage::Lost {}) {
                s.lost = true;
                0
            } else if text.len() > self.max_payload {
                s.lost = true;
                1
            } else {
                s.queue.push_back(text);
                self.trim(&mut s)
            }
        };
        if dropped > 0 {
            self.metrics.add_broadcast_dropped(dropped);
            tracing::warn!(dropped, "broadcast messages were dropped");
        }
        self.wake.notify_one();
    }

    /// Takes everything for one batch; a pending loss rides at the end.
    fn take(&self) -> (Vec<String>, bool) {
        let mut s = self.lock();
        (s.queue.drain(..).collect(), std::mem::take(&mut s.lost))
    }

    /// Puts a failed batch back in front of what arrived meanwhile.
    fn requeue(&self, messages: Vec<String>, lost: bool) {
        let dropped = {
            let mut s = self.lock();
            for m in messages.into_iter().rev() {
                s.queue.push_front(m);
            }
            s.lost |= lost;
            self.trim(&mut s)
        };
        if dropped > 0 {
            self.metrics.add_broadcast_dropped(dropped);
        }
    }
}

/// A [`Broadcaster`] over Postgres `LISTEN/NOTIFY`.
pub struct PgBroadcaster {
    shared: Arc<Shared>,
    events: broadcast::Sender<Received>,
    generation: Arc<watch::Sender<u64>>,
}

impl std::fmt::Debug for PgBroadcaster {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgBroadcaster").finish_non_exhaustive()
    }
}

const RECEIVER_CAPACITY: usize = 4096;
const RETRY_BACKOFF_MAX: Duration = Duration::from_secs(2);
const RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(5);
const FLUSH_TIMEOUT: Duration = Duration::from_secs(5);

impl PgBroadcaster {
    /// Starts the sender and the listener. The handle completes after `shutdown` resolved, the
    /// pending batch was flushed (one attempt) and both tasks ended.
    pub fn spawn(
        db: &Db,
        config: PgBroadcasterConfig,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> (Arc<Self>, JoinHandle<()>) {
        let sink = Arc::new(PgSink::new(db, &config.channel));
        Self::start(db, config, sink, shutdown)
    }

    /// As [`spawn`](Self::spawn) with another sink, for tests that count or fail statements.
    #[cfg(feature = "testing")]
    pub fn spawn_with_sink(
        db: &Db,
        config: PgBroadcasterConfig,
        sink: Arc<dyn BatchSink>,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> (Arc<Self>, JoinHandle<()>) {
        Self::start(db, config, sink, shutdown)
    }

    fn start(
        db: &Db,
        config: PgBroadcasterConfig,
        sink: Arc<dyn BatchSink>,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> (Arc<Self>, JoinHandle<()>) {
        let shared = Arc::new(Shared {
            state: Mutex::new(SendState::default()),
            wake: Notify::new(),
            metrics: Arc::clone(&config.metrics),
            max_payload: config.max_payload,
            buffer: config.buffer.max(1),
        });
        let events = broadcast::channel(RECEIVER_CAPACITY).0;
        let generation = Arc::new(watch::channel(0_u64).0);
        let this = Arc::new(Self {
            shared: Arc::clone(&shared),
            events: events.clone(),
            generation: Arc::clone(&generation),
        });
        let (stop_tx, stop_rx) = watch::channel(false);
        let sender = tokio::spawn(send_loop(
            shared,
            sink,
            config.window,
            config.retry_backoff,
            stop_rx.clone(),
        ));
        let listener = tokio::spawn(listen_loop(db.clone(), config, events, generation, stop_rx));
        let handle = tokio::spawn(async move {
            shutdown.await;
            let _ = stop_tx.send(true);
            let _ = sender.await;
            let _ = listener.await;
        });
        (this, handle)
    }

    /// Resolves once the listener holds a `LISTEN` (the first one, or any later one).
    pub async fn wait_listening(&self) {
        let mut rx = self.generation.subscribe();
        let _ = rx.wait_for(|g| *g > 0).await;
    }

    /// How many times a `LISTEN` has succeeded (1 after the first connection, +1 per
    /// reconnection).
    #[must_use]
    pub fn listen_generation(&self) -> u64 {
        *self.generation.borrow()
    }

    /// The metrics this broadcaster updates.
    #[must_use]
    pub fn metrics(&self) -> &Arc<Metrics> {
        &self.shared.metrics
    }
}

impl Broadcaster for PgBroadcaster {
    fn publish(&self, message: BroadcastMessage) {
        self.shared.push(&message);
    }

    fn subscribe(&self) -> BroadcastReceiver {
        BroadcastReceiver {
            rx: self.events.subscribe(),
        }
    }

    fn is_listening(&self) -> bool {
        self.listen_generation() > 0
    }

    fn wait_listening(&self) -> BoxFuture<'_, ()> {
        Box::pin(PgBroadcaster::wait_listening(self))
    }
}

fn lost_payload() -> String {
    serde_json::to_string(&BroadcastMessage::Lost {}).unwrap_or_else(|_| r#"{"k":"lost"}"#.into())
}

/// The messages per second over the last second.
#[derive(Default)]
struct Rate(VecDeque<(Instant, usize)>);

impl Rate {
    #[allow(clippy::cast_precision_loss)] // A few thousand at most.
    fn record(&mut self, now: Instant, count: usize) -> f64 {
        self.0.push_back((now, count));
        while let Some((t, _)) = self.0.front() {
            if now.duration_since(*t) > Duration::from_secs(1) {
                self.0.pop_front();
            } else {
                break;
            }
        }
        self.0.iter().map(|(_, n)| *n).sum::<usize>() as f64
    }
}

async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|v| *v).await;
}

async fn send_loop(
    shared: Arc<Shared>,
    sink: Arc<dyn BatchSink>,
    window: Duration,
    retry_backoff: Duration,
    mut stop: watch::Receiver<bool>,
) {
    let mut rate = Rate::default();
    let mut attempt = 0_u32;
    loop {
        while !shared.has_work() {
            tokio::select! {
                () = shared.wake.notified() => {}
                () = stopped(&mut stop) => return,
            }
        }
        if attempt == 0 {
            tokio::select! {
                () = tokio::time::sleep(window) => {}
                () = stopped(&mut stop) => {
                    flush(&shared, sink.as_ref()).await;
                    return;
                }
            }
        }
        let (messages, lost) = shared.take();
        let mut payloads = messages.clone();
        if lost {
            payloads.push(lost_payload());
        }
        if payloads.is_empty() {
            continue;
        }
        let count = messages.len();
        match sink.send(payloads).await {
            Ok(()) => {
                attempt = 0;
                let per_second = rate.record(Instant::now(), count);
                shared.metrics.set_notify_per_second(per_second);
            }
            Err(error) => {
                tracing::warn!(%error, "sending a broadcast batch failed; retrying");
                shared.requeue(messages, lost);
                let wait = retry_backoff
                    .saturating_mul(1_u32 << attempt.min(10))
                    .min(RETRY_BACKOFF_MAX);
                attempt = attempt.saturating_add(1);
                tokio::select! {
                    () = tokio::time::sleep(wait) => {}
                    () = stopped(&mut stop) => {
                        flush(&shared, sink.as_ref()).await;
                        return;
                    }
                }
            }
        }
    }
}

/// One last attempt to send what is pending, at shutdown.
async fn flush(shared: &Shared, sink: &dyn BatchSink) {
    let (messages, lost) = shared.take();
    let mut payloads = messages;
    if lost {
        payloads.push(lost_payload());
    }
    if payloads.is_empty() {
        return;
    }
    match tokio::time::timeout(FLUSH_TIMEOUT, sink.send(payloads)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => tracing::warn!(%error, "the final broadcast batch could not be sent"),
        Err(_) => tracing::warn!("the final broadcast batch timed out"),
    }
}

async fn connect(db: &Db, channel: &str, app: &str) -> Result<PgListener, sqlx::Error> {
    let mut listener = PgListener::connect_with(db.listener_pool()).await?;
    sqlx::query("SELECT set_config('application_name', $1, false)")
        .bind(app)
        .execute(&mut listener)
        .await?;
    listener.listen(channel).await?;
    Ok(listener)
}

fn deliver(events: &broadcast::Sender<Received>, payload: &str) {
    match serde_json::from_str::<BroadcastMessage>(payload) {
        Ok(message) => {
            let _ = events.send(received(message));
        }
        Err(error) => tracing::warn!(%error, "an unreadable broadcast message was ignored"),
    }
}

async fn listen_loop(
    db: Db,
    config: PgBroadcasterConfig,
    events: broadcast::Sender<Received>,
    generation: Arc<watch::Sender<u64>>,
    mut stop: watch::Receiver<bool>,
) {
    #[cfg(feature = "testing")]
    if let Some(mut gate) = config.hold_first_listen.clone() {
        tokio::select! {
            _ = gate.wait_for(|open| *open) => {}
            () = stopped(&mut stop) => return,
        }
    }
    let mut delay = Duration::ZERO;
    loop {
        if !delay.is_zero() {
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = stopped(&mut stop) => return,
            }
        }
        let connecting = connect(&db, &config.channel, &config.listener_application_name);
        let mut listener = tokio::select! {
            r = connecting => match r {
                Ok(l) => l,
                Err(error) => {
                    tracing::warn!(%error, "the broadcast listener could not connect");
                    delay = (if delay.is_zero() { config.reconnect_backoff } else { delay * 2 })
                        .min(RECONNECT_BACKOFF_MAX);
                    continue;
                }
            },
            () = stopped(&mut stop) => return,
        };
        // Whatever was sent while there was no LISTEN is gone: on a reconnection, the time the
        // previous connection was down; on the first connection, the time since this process
        // started (a subscriber that exists by now may have been told of something that a
        // notice published meanwhile would have changed). With no subscriber `send` fails,
        // which is harmless. The signal goes out before the generation (and so readiness)
        // moves.
        let _ = events.send(Received::Discontinuity);
        generation.send_modify(|g| *g += 1);
        delay = config.reconnect_backoff;
        loop {
            // `try_recv`, never `recv`: `recv` would reconnect silently and hide the loss.
            let next = tokio::select! {
                r = listener.try_recv() => r,
                () = stopped(&mut stop) => return,
            };
            match next {
                Ok(Some(n)) => {
                    deliver(&events, n.payload());
                    while let Some(n) = listener.next_buffered() {
                        deliver(&events, n.payload());
                    }
                }
                Ok(None) => {
                    tracing::warn!("the broadcast listener lost its connection");
                    break;
                }
                Err(error) => {
                    tracing::warn!(%error, "the broadcast listener failed");
                    break;
                }
            }
        }
    }
}
