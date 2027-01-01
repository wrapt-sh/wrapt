//! The hub: connections, subscription indexes and fan-out (KR8 plan D7, D8, D9, D11, D15).
//!
//! [`WsHub`] is the in-memory core of the realtime layer. One lock guards the position (the
//! highest dispatched `feed_seq`) and the subscription indexes, so a subscription registered at
//! position `P` receives every event above `P` and none at or below it. Nothing under the lock
//! does I/O or awaits. Each connection owns an [`OutboundQueue`] (behind its own mutex, always
//! taken after the hub's) and a [`ConnHandle`] that the connection's writer task awaits on.
//!
//! The hub never touches the database: the tailer (T9) feeds it items through
//! [`WsHub::dispatch`] and [`WsHub::dispatch_gap`], the broadcaster (T12) calls
//! [`WsHub::deliver_user`], [`WsHub::deliver_activity`] and [`WsHub::discontinuity`], and the
//! connection task (T11) registers subscriptions, finishes replays and swaps principals.
//! What a given item does for a given connection is [`derive_frames`], shared with the replay.
//!
//! A connection whose queue overflows is marked dead: the hub stops delivering to it and its
//! handle reports [`CloseCode::SlowConsumer`] (4008); the connection task closes the socket
//! and calls [`WsHub::disconnect`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::{Notify, watch};
use tokio::time::Instant;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Principal;
use wrapt_core::refs::Ref;
use wrapt_events::AclSnapshot;

use crate::acl::{Endpoint, VisInputs, can_see_content};
use crate::derive::{ConnView, derive_frames};
use crate::error::HubError;
use crate::feed::FeedItem;
use crate::outbound::{OutboundQueue, Overflow, QueueLimits, QueuedFrame};
use crate::protocol::{CloseCode, ErrorCode, ResyncReason, ServerFrame, SystemBody, SystemKind};
use crate::registry::RealtimeRegistry;
use crate::topic::Topic;

/// A subscription id, chosen by the client.
pub type SubId = String;

/// The kind of the `notify` frame that tells a connection its identity inputs changed (D11).
pub const GRANT_CHANGED_KIND: &str = "identity.grant.changed";

/// Told about each `identity.*` feed item before the re-authentication sweep it triggers
/// (ADR-0009, KR10b D15), so the sweep reads fresh credentials: identity's credential cache is
/// evicted at once only in the process that made a change, and a change made by another process
/// (the worker, another server) would otherwise be read from the cache for up to its TTL.
///
/// Called by the hub, under its lock, once per item (also when the sweep itself is held back by
/// the once-per-interval rule): it must be quick and must not block or call back into the hub.
pub trait IdentityHook: Send + Sync {
    /// An `identity.*` event arrived: `event_type` (`identity.user.role_changed`) and the
    /// canonical text of its subject (`user:<id>`, `group:<id>`, `identity:agents`).
    fn evict(&self, event_type: &str, subject: &str);
}

/// The hook of a hub, if any (a newtype so the hub can stay `Debug`).
#[derive(Clone, Default)]
pub(crate) struct HookSlot(pub(crate) Option<Arc<dyn IdentityHook>>);

impl fmt::Debug for HookSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() { "Some(..)" } else { "None" })
    }
}

/// The id of a connection (a UUIDv7); the `session` of its `welcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ConnId(Uuid);

impl ConnId {
    /// A new connection id.
    #[must_use]
    pub fn new() -> Self {
        Self(Uuid::now_v7())
    }

    /// The id for a given UUID (the `session` of a `welcome`, in tests).
    #[cfg(test)]
    pub(crate) const fn from_uuid(uuid: Uuid) -> Self {
        Self(uuid)
    }

    /// The underlying UUID.
    #[must_use]
    pub const fn as_uuid(&self) -> Uuid {
        self.0
    }
}

impl Default for ConnId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for ConnId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0.hyphenated(), f)
    }
}

/// The hub's tunables (`Limits` and `Timings` of the plan's section 5).
#[derive(Debug, Clone, Copy)]
pub struct HubConfig {
    /// The outbound queue of every connection.
    pub queue: QueueLimits,
    /// The most active subscriptions one connection may hold.
    pub max_subscriptions: usize,
    /// The shortest time between two re-authentication sweeps.
    pub sweep_interval: Duration,
}

impl Default for HubConfig {
    fn default() -> Self {
        Self {
            queue: QueueLimits::default(),
            max_subscriptions: crate::protocol::MAX_SUBSCRIPTIONS,
            sweep_interval: Duration::from_secs(1),
        }
    }
}

/// A notification for one user's `user:me` subscriptions (content-free beyond these fields).
///
/// `reference` and `id` reach a connection only when the notice carries the ref's visibility
/// snapshot (`acl`) and the connection's current principal may see the ref (D15); every other
/// connection gets the notice kind-only, which makes the client refetch its (REST-scoped) inbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserNotice {
    /// What happened (`inbox.item.created`).
    pub kind: String,
    /// The entity concerned.
    pub reference: Option<String>,
    /// The item concerned.
    pub id: Option<String>,
    /// The visibility snapshot of `reference`; without it the notice is kind-only everywhere.
    pub acl: Option<AclSnapshot>,
    /// The entity id of `reference`, which a resource-limited agent's grant is matched
    /// against. Without it such an agent gets the kind-only frame.
    pub entity_id: Option<Uuid>,
}

impl UserNotice {
    /// A kind-only notice.
    #[must_use]
    pub fn new(kind: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            reference: None,
            id: None,
            acl: None,
            entity_id: None,
        }
    }

    /// Adds the entity id of the referenced entity.
    #[must_use]
    pub const fn with_entity_id(mut self, entity_id: Uuid) -> Self {
        self.entity_id = Some(entity_id);
        self
    }

    /// Names the entity (`reference`) and item (`id`) concerned, with the entity's visibility
    /// snapshot, which the hub checks per connection.
    #[must_use]
    pub fn about(
        mut self,
        reference: impl Into<String>,
        id: impl Into<String>,
        acl: AclSnapshot,
    ) -> Self {
        self.reference = Some(reference.into());
        self.id = Some(id.into());
        self.acl = Some(acl);
        self
    }
}

/// A notification that an activity entry was written, judged by the entry's own snapshot (D15).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActivityDelivery {
    /// The entry id.
    pub id: String,
    /// The entry's subject.
    pub subject: Ref,
    /// The `notify` kind (`activity.entry.created` or `activity.entry.updated`).
    pub kind: String,
    /// Whether the entry is notable (goes to `activity:home` too).
    pub notable: bool,
    /// The visibility snapshot of the event that produced the entry.
    pub acl: AclSnapshot,
    /// The entity id of the subject; the nil id (unknown) hides the entry from agents whose
    /// grant has a resource limit.
    pub subject_id: Uuid,
    /// The entry's other entities (a link's other endpoint, a merge's winner).
    pub related_ids: Vec<Uuid>,
    /// The current owning module of related entities, by id, as the guard read it from their
    /// ACL rows; each related entity is checked with its own module and resource limit. A
    /// related id without a module (the unguarded path) is judged with module `""`: unreadable
    /// for scoped principals.
    pub related_modules: Vec<(Uuid, String)>,
}

/// What a connection's writer gets next.
#[derive(Debug)]
pub enum Outbound {
    /// A frame to write.
    Frame(Box<QueuedFrame>),
    /// The hub wants the connection closed with this code.
    Close(CloseCode),
}

/// Counters for the metrics (T14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HubStats {
    /// Registered connections.
    pub connections: usize,
    /// Active subscriptions of all connections.
    pub subscriptions: usize,
    /// Connections closed because their queue overflowed.
    pub slow_consumer_closes: u64,
}

/// What a connection shares with the hub.
#[derive(Debug)]
struct ConnShared {
    id: ConnId,
    user_id: UserId,
    queue: Mutex<OutboundQueue>,
    waker: Arc<Notify>,
    /// Woken when a close is requested, for [`ConnHandle::closed`] (a separate `Notify`: the
    /// writer's `next` consumes `waker`'s permits).
    closed: Notify,
    close: Mutex<Option<CloseCode>>,
    slow_closes: Arc<AtomicU64>,
}

impl ConnShared {
    fn queue(&self) -> MutexGuard<'_, OutboundQueue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Asks the writer to close the connection; the first code wins.
    fn set_close(&self, code: CloseCode) {
        {
            let mut close = self.close.lock().unwrap_or_else(PoisonError::into_inner);
            if close.is_some() {
                return;
            }
            *close = Some(code);
        }
        if code == CloseCode::SlowConsumer {
            self.slow_closes.fetch_add(1, Ordering::Relaxed);
        }
        self.waker.notify_one();
        self.closed.notify_one();
    }

    fn close_code(&self) -> Option<CloseCode> {
        *self.close.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The connection task's handle on its queue. Cheap to clone.
#[derive(Debug, Clone)]
pub struct ConnHandle {
    shared: Arc<ConnShared>,
}

impl ConnHandle {
    /// The connection id.
    #[must_use]
    pub fn id(&self) -> ConnId {
        self.shared.id
    }

    /// The user the connection belongs to.
    #[must_use]
    pub fn user_id(&self) -> UserId {
        self.shared.user_id
    }

    /// Queues one of the connection's own frames (`error`, `welcome`, `pong`, `reconnect`)
    /// ahead of any frame held for a replay. On overflow the connection is marked for closing
    /// with 4008.
    ///
    /// # Errors
    /// [`Overflow`] when the queue cannot take the frame.
    pub fn push_direct(&self, frame: QueuedFrame) -> Result<(), Overflow> {
        let result = self.shared.queue().push_direct(frame, Instant::now());
        if result.is_err() {
            self.shared.set_close(CloseCode::SlowConsumer);
        }
        result
    }

    /// Asks the writer to close the connection at once, before any queued frame is written
    /// (a revoked session, a lost keepalive). The first code wins; a later request is ignored.
    pub fn request_close(&self, code: CloseCode) {
        self.shared.set_close(code);
    }

    /// The next frame, if one is queued.
    #[must_use]
    pub fn try_pop(&self) -> Option<QueuedFrame> {
        self.shared.queue().pop()
    }

    /// Every queued frame, in order.
    #[must_use]
    pub fn drain(&self) -> Vec<QueuedFrame> {
        let mut queue = self.shared.queue();
        std::iter::from_fn(|| queue.pop()).collect()
    }

    /// The next thing the writer must do: write a frame, or close. Waits for either. A close
    /// request wins over queued frames.
    pub async fn next(&self) -> Outbound {
        loop {
            if let Some(code) = self.shared.close_code() {
                return Outbound::Close(code);
            }
            if let Some(frame) = self.try_pop() {
                return Outbound::Frame(Box::new(frame));
            }
            self.shared.waker.notified().await;
        }
    }

    /// Resolves when a close has been requested (by the hub or by the connection itself),
    /// whatever the writer is doing. Unlike [`next`](Self::next) it consumes nothing.
    pub async fn closed(&self) -> CloseCode {
        loop {
            if let Some(code) = self.shared.close_code() {
                return code;
            }
            self.shared.closed.notified().await;
        }
    }

    /// Why the hub wants the connection closed, if it does.
    #[must_use]
    pub fn close_code(&self) -> Option<CloseCode> {
        self.shared.close_code()
    }

    /// The bytes of text queued and held (for the `ws_outbound_queue_bytes` metric).
    #[must_use]
    pub fn queue_bytes(&self) -> usize {
        self.shared.queue().bytes()
    }

    /// The number of frames queued and held.
    #[must_use]
    pub fn queue_len(&self) -> usize {
        self.shared.queue().len()
    }
}

/// What the hub indexes subscriptions by.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Entity(Ref),
    Collection(String),
    Links(Ref),
    Activity(Ref),
    ActivityHome,
    User(UserId),
    Project(String),
}

fn key_of(topic: &Topic, user: UserId) -> Option<Key> {
    Some(match topic {
        Topic::Entity(r) => Key::Entity(r.clone()),
        Topic::Collection(name) => Key::Collection(name.clone()),
        Topic::Links(r) => Key::Links(r.clone()),
        Topic::Activity(r) => Key::Activity(r.clone()),
        Topic::ActivityHome => Key::ActivityHome,
        Topic::UserMe => Key::User(user),
        Topic::Project(key) => Key::Project(key.clone()),
        // Channel subscriptions are delivered by the stream hub, not by the index.
        Topic::Presence(_) | Topic::Channel { .. } => return None,
    })
}

/// What a holding connection records (D8 "Live ACL changes during replay assembly", D7 gap).
#[derive(Debug, Default)]
struct HoldState {
    /// The newest `acl_changed` snapshot dispatched to the connection, per ref.
    acl: HashMap<Ref, VisInputs>,
    /// A feed gap discarded the replay being assembled.
    discarded: bool,
}

#[derive(Debug)]
struct ConnState {
    shared: Arc<ConnShared>,
    principal: Arc<Principal>,
    subs: HashMap<SubId, Topic>,
    hold: Option<HoldState>,
    /// The welcome and retained system state have been queued; system updates may follow.
    welcomed: bool,
    /// The queue overflowed; nothing more is delivered.
    dead: bool,
}

impl ConnState {
    /// Queues a frame on the live queue, ahead of held replay frames.
    fn push_direct(&mut self, frame: ServerFrame, now: Instant) -> Result<(), HubError> {
        if self.dead {
            return Err(HubError::Overflow);
        }
        let result = self
            .shared
            .queue()
            .push_direct(QueuedFrame::plain(frame), now);
        if result.is_err() {
            self.kill();
            return Err(HubError::Overflow);
        }
        Ok(())
    }

    /// Queues `frames` after purging `purge`; marks the connection dead on overflow.
    fn deliver(&mut self, purge: &[(Ref, Uuid)], frames: Vec<QueuedFrame>, now: Instant) {
        if self.dead {
            return;
        }
        let overflowed = {
            let mut queue = self.shared.queue();
            for (reference, id) in purge {
                queue.purge_entity(reference, *id);
            }
            frames
                .into_iter()
                .any(|frame| queue.push(frame, now).is_err())
        };
        if overflowed {
            self.kill();
        }
    }

    fn kill(&mut self) {
        self.dead = true;
        self.shared.set_close(CloseCode::SlowConsumer);
    }

    /// The ids of the subscriptions whose topic satisfies `pred`, sorted.
    fn subs_where(&self, pred: impl Fn(&Topic) -> bool) -> Vec<SubId> {
        let mut ids: Vec<SubId> = self
            .subs
            .iter()
            .filter(|(_, t)| pred(t))
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort_unstable();
        ids
    }
}

#[derive(Debug)]
struct Inner {
    position: u64,
    conns: BTreeMap<ConnId, ConnState>,
    maintenance: Option<SystemBody>,
    release: Option<SystemBody>,
    moving: Option<SystemBody>,
    index: HashMap<Key, BTreeSet<ConnId>>,
    last_sweep: Option<Instant>,
    sweep_pending: bool,
}

/// The subscription registry and fan-out. See the module documentation.
#[derive(Debug)]
pub struct WsHub {
    registry: Arc<RealtimeRegistry>,
    config: HubConfig,
    inner: Mutex<Inner>,
    sweeps: watch::Sender<u64>,
    slow_closes: Arc<AtomicU64>,
    identity_hook: HookSlot,
    subject_hook: SubjectHookSlot,
}

type SubjectHook = Arc<dyn Fn(&str) + Send + Sync>;

#[derive(Default)]
struct SubjectHookSlot(Mutex<Option<SubjectHook>>);

impl fmt::Debug for SubjectHookSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SubjectHookSlot")
    }
}

impl WsHub {
    /// A hub whose position (the highest `feed_seq` dispatched) starts at `position`: the feed
    /// head the tailer starts at.
    #[must_use]
    pub fn new(registry: Arc<RealtimeRegistry>, config: HubConfig, position: u64) -> Self {
        Self {
            registry,
            config,
            inner: Mutex::new(Inner {
                position,
                conns: BTreeMap::new(),
                maintenance: None,
                release: None,
                moving: None,
                index: HashMap::new(),
                last_sweep: None,
                sweep_pending: false,
            }),
            sweeps: watch::channel(0).0,
            slow_closes: Arc::new(AtomicU64::new(0)),
            identity_hook: HookSlot::default(),
            subject_hook: SubjectHookSlot::default(),
        }
    }

    /// This hub, calling `hook` for every `identity.*` item before the sweep it triggers.
    #[must_use]
    pub fn with_identity_hook(mut self, hook: Arc<dyn IdentityHook>) -> Self {
        self.identity_hook = HookSlot(Some(hook));
        self
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The collection registry the hub was built with.
    #[must_use]
    pub fn registry(&self) -> Arc<RealtimeRegistry> {
        Arc::clone(&self.registry)
    }

    /// The highest `feed_seq` dispatched.
    #[must_use]
    pub fn position(&self) -> u64 {
        self.lock().position
    }

    /// Raises the position to `position` (the feed head the tailer starts at); never lowers it.
    pub fn advance_to(&self, position: u64) {
        let mut g = self.lock();
        g.position = g.position.max(position);
    }

    /// Registers a connection for `principal`, with no subscriptions.
    #[must_use]
    pub fn connect(&self, principal: Arc<Principal>) -> ConnHandle {
        self.register(principal, None)
            .unwrap_or_else(|_| unreachable!("no limit was given"))
    }

    /// Registers a connection like [`connect`](Self::connect), unless the principal's user
    /// already holds `max_per_user` connections on this hub (checked under the hub's lock, so
    /// concurrent upgrades cannot exceed it).
    ///
    /// # Errors
    /// [`HubError::TooManyConnections`]; nothing is registered.
    pub fn try_connect(
        &self,
        principal: Arc<Principal>,
        max_per_user: usize,
    ) -> Result<ConnHandle, HubError> {
        self.register(principal, Some(max_per_user))
    }

    fn register(
        &self,
        principal: Arc<Principal>,
        max_per_user: Option<usize>,
    ) -> Result<ConnHandle, HubError> {
        let queue = OutboundQueue::new(self.config.queue);
        let shared = Arc::new(ConnShared {
            id: ConnId::new(),
            user_id: principal.user_id,
            waker: queue.waker(),
            closed: Notify::new(),
            queue: Mutex::new(queue),
            close: Mutex::new(None),
            slow_closes: Arc::clone(&self.slow_closes),
        });
        let mut g = self.lock();
        if let Some(max) = max_per_user
            && g.conns
                .values()
                .filter(|c| c.shared.user_id == shared.user_id)
                .count()
                >= max
        {
            return Err(HubError::TooManyConnections);
        }
        g.conns.insert(
            shared.id,
            ConnState {
                shared: Arc::clone(&shared),
                principal,
                subs: HashMap::new(),
                hold: None,
                welcomed: false,
                dead: false,
            },
        );
        Ok(ConnHandle { shared })
    }

    /// Removes a connection and its subscriptions.
    pub fn disconnect(&self, conn: ConnId) {
        let mut g = self.lock();
        let Inner { conns, index, .. } = &mut *g;
        if let Some(state) = conns.remove(&conn) {
            let user = state.shared.user_id;
            for topic in state.subs.values() {
                if let Some(key) = key_of(topic, user) {
                    unindex(index, &key, conn);
                }
            }
        }
    }

    /// Registers the subscriptions a `hello` was granted, puts the connection in holding mode
    /// and returns the position `P`: every event above `P` reaches the connection (held until
    /// [`finish_replay`](Self::finish_replay)), none at or below it.
    ///
    /// Nothing is registered when any subscription is refused.
    ///
    /// # Errors
    /// [`HubError`] for an unknown connection, a duplicate id (within the list or with an
    /// active subscription), too many subscriptions, an unsupported topic or an anchored ref.
    pub fn register_hello(
        &self,
        conn: ConnId,
        accepted: Vec<(SubId, Topic)>,
    ) -> Result<u64, HubError> {
        let mut g = self.lock();
        let Inner {
            conns,
            index,
            position,
            ..
        } = &mut *g;
        let state = conns.get_mut(&conn).ok_or(HubError::UnknownConnection)?;
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for (id, topic) in &accepted {
            check_topic(topic)?;
            if state.subs.contains_key(id) || !seen.insert(id) {
                return Err(HubError::DuplicateSubscription);
            }
        }
        if state.subs.len() + accepted.len() > self.config.max_subscriptions {
            return Err(HubError::TooManySubscriptions);
        }
        for (id, topic) in accepted {
            add_sub(state, index, id, topic);
        }
        state.hold = Some(HoldState::default());
        state.shared.queue().hold();
        Ok(*position)
    }

    /// Queues `welcome`, then the current maintenance and release bodies in that order, on
    /// the live queue even during replay. Publishing system state takes the same lock, so
    /// updates follow the welcome and cannot overtake the retained state.
    ///
    /// # Errors
    /// [`HubError::UnknownConnection`], or [`HubError::Overflow`] when a frame does not fit
    /// (the connection is marked for closing with 4008).
    pub fn welcome(&self, conn: ConnId, welcome: ServerFrame) -> Result<(), HubError> {
        let mut g = self.lock();
        let Inner {
            conns,
            maintenance,
            release,
            moving,
            ..
        } = &mut *g;
        let state = conns.get_mut(&conn).ok_or(HubError::UnknownConnection)?;
        let now = Instant::now();
        state.push_direct(welcome, now)?;
        for body in [maintenance.as_ref(), release.as_ref(), moving.as_ref()]
            .into_iter()
            .flatten()
        {
            state.push_direct(ServerFrame::System(body.clone()), now)?;
        }
        state.welcomed = true;
        Ok(())
    }

    /// Retains `body` for `kind` and sends it to every welcomed, live connection. `None`
    /// clears only that kind and queues nothing. Frames bypass any replay in progress.
    /// A connection whose queue overflows is marked for closing with 4008.
    ///
    /// A body of another kind is a programming error: debug builds assert, release builds
    /// ignore it without changing the retained state or sending any frame.
    pub fn set_system(&self, kind: SystemKind, body: Option<SystemBody>) {
        if let Some(body) = &body {
            let matches = body.kind() == kind;
            debug_assert!(matches, "system body must match the retained kind");
            if !matches {
                return;
            }
        }
        let mut g = self.lock();
        let Inner {
            conns,
            maintenance,
            release,
            moving,
            ..
        } = &mut *g;
        let retained = match kind {
            SystemKind::Maintenance => maintenance,
            SystemKind::Release => release,
            SystemKind::Move => moving,
        };
        *retained = body;
        if let Some(body) = retained {
            let now = Instant::now();
            for state in conns.values_mut().filter(|s| s.welcomed && !s.dead) {
                let _ = state.push_direct(ServerFrame::System(body.clone()), now);
            }
        }
    }

    /// Ends holding: re-judges each frame of `replay` against the ACL snapshots recorded while
    /// the connection was holding and drops the hidden ones (a replay discarded by a feed gap
    /// is dropped whole), then releases the replay followed by the held frames, and the
    /// connection goes live.
    ///
    /// # Errors
    /// [`HubError::UnknownConnection`], or [`HubError::Overflow`] when the frames do not fit
    /// (the connection is marked for closing with 4008).
    pub fn finish_replay(&self, conn: ConnId, replay: Vec<QueuedFrame>) -> Result<(), HubError> {
        let mut g = self.lock();
        let state = g.conns.get_mut(&conn).ok_or(HubError::UnknownConnection)?;
        let frames = match state.hold.take() {
            None => replay,
            Some(hold) if hold.discarded => Vec::new(),
            Some(hold) => replay
                .into_iter()
                .filter(|frame| {
                    !frame.refs().any(|r| {
                        hold.acl
                            .get(r)
                            .is_some_and(|ov| !can_see_content(&state.principal, ov))
                    })
                })
                .collect(),
        };
        let released = state.shared.queue().release(frames, Instant::now());
        if released.is_err() {
            state.kill();
            return Err(HubError::Overflow);
        }
        Ok(())
    }

    /// Registers one subscription on a live connection (no replay).
    ///
    /// # Errors
    /// [`HubError`], as for [`register_hello`](Self::register_hello).
    pub fn subscribe(&self, conn: ConnId, id: SubId, topic: Topic) -> Result<(), HubError> {
        let mut g = self.lock();
        let Inner { conns, index, .. } = &mut *g;
        let state = conns.get_mut(&conn).ok_or(HubError::UnknownConnection)?;
        check_topic(&topic)?;
        if state.subs.contains_key(&id) {
            return Err(HubError::DuplicateSubscription);
        }
        if state.subs.len() >= self.config.max_subscriptions {
            return Err(HubError::TooManySubscriptions);
        }
        add_sub(state, index, id, topic);
        Ok(())
    }

    /// Drops a subscription and removes it from queued frames. `false` when it was not
    /// registered (ignored).
    pub fn unsubscribe(&self, conn: ConnId, id: &str) -> bool {
        let mut g = self.lock();
        let Inner { conns, index, .. } = &mut *g;
        let Some(state) = conns.get_mut(&conn) else {
            return false;
        };
        remove_sub(state, index, conn, id)
    }

    /// The ids of the registered connections.
    #[must_use]
    pub fn connection_ids(&self) -> Vec<ConnId> {
        self.lock().conns.keys().copied().collect()
    }

    /// Queues one of the server's own frames (a `reconnect`) on one connection, as
    /// [`ConnHandle::push_direct`] does. `false` when the connection is gone or its queue
    /// overflowed (it is then being closed with 4008).
    pub fn push_to(&self, conn: ConnId, frame: QueuedFrame) -> bool {
        let shared = self.lock().conns.get(&conn).map(|s| Arc::clone(&s.shared));
        shared.is_some_and(|shared| {
            let result = shared.queue().push_direct(frame, Instant::now());
            if result.is_err() {
                shared.set_close(CloseCode::SlowConsumer);
            }
            result.is_ok()
        })
    }

    /// Whether the connection's outbound queue is at most half full (frames and bytes), so a
    /// replay may push more; `None` when the connection is gone.
    #[must_use]
    pub fn has_stream_room(&self, conn: ConnId) -> Option<bool> {
        let shared = self
            .lock()
            .conns
            .get(&conn)
            .map(|s| Arc::clone(&s.shared))?;
        let room = shared.queue().at_most_half();
        Some(room)
    }

    /// Asks one connection's writer to close it with `code` at once (the first code wins).
    /// `false` when the connection is gone.
    pub fn close_connection(&self, conn: ConnId, code: CloseCode) -> bool {
        let shared = self.lock().conns.get(&conn).map(|s| Arc::clone(&s.shared));
        shared.is_some_and(|shared| {
            shared.set_close(code);
            true
        })
    }

    /// The connection's active subscriptions, sorted by id.
    #[must_use]
    pub fn subscriptions(&self, conn: ConnId) -> Vec<(SubId, Topic)> {
        let g = self.lock();
        let mut subs: Vec<(SubId, Topic)> = g
            .conns
            .get(&conn)
            .map(|s| s.subs.iter().map(|(i, t)| (i.clone(), t.clone())).collect())
            .unwrap_or_default();
        subs.sort_by(|a, b| a.0.cmp(&b.0));
        subs
    }

    /// The principal the hub currently filters the connection's frames with.
    #[must_use]
    pub fn principal(&self, conn: ConnId) -> Option<Arc<Principal>> {
        self.lock()
            .conns
            .get(&conn)
            .map(|s| Arc::clone(&s.principal))
    }

    /// Counters for the metrics.
    #[must_use]
    pub fn stats(&self) -> HubStats {
        let g = self.lock();
        HubStats {
            connections: g.conns.len(),
            subscriptions: g.conns.values().map(|s| s.subs.len()).sum(),
            slow_consumer_closes: self.slow_closes.load(Ordering::Relaxed),
        }
    }

    /// Fans one feed item out (D9). The tailer calls it once per item, in `feed_seq` order,
    /// after pushing the item into the ring. An item at or below the position is ignored.
    ///
    /// Sets the position, then, for every connection the item concerns, applies the rules of
    /// [`derive_frames`]: one `change` frame listing all matching subscriptions, the
    /// reconciliation frames before it, the purges first. `identity.*` items only trigger the
    /// re-authentication sweep (at most once per `sweep_interval`) and are never fanned out.
    pub fn dispatch(&self, item: &Arc<FeedItem>) {
        if self.dispatch_inner(item) {
            let hook = self
                .subject_hook
                .0
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone();
            if let Some(hook) = hook {
                hook(&item.subject_text);
            }
        }
    }

    /// Calls `hook` with the subject of every non-identity feed item after it was dispatched
    /// (the stream hub re-authorizes the channels of that ref). The hook must be quick and
    /// must not call back into the hub.
    pub fn set_subject_hook(&self, hook: Arc<dyn Fn(&str) + Send + Sync>) {
        *self
            .subject_hook
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(hook);
    }

    /// Returns whether the item was new and is not an identity item.
    fn dispatch_inner(&self, item: &Arc<FeedItem>) -> bool {
        let now = Instant::now();
        let mut g = self.lock();
        if item.feed_seq <= g.position {
            return false;
        }
        g.position = item.feed_seq;
        if item.is_identity() {
            if let Some(hook) = &self.identity_hook.0 {
                hook.evict(&item.event_type, &item.subject_text);
            }
            self.note_identity(&mut g, now);
            return false;
        }
        let everyone = item.is_acl_changed()
            || item.is_link()
            || matches!(
                item.op,
                crate::protocol::ChangeOp::Merged
                    | crate::protocol::ChangeOp::Deleted
                    | crate::protocol::ChangeOp::Restored
            );
        let targets: Vec<ConnId> = if everyone {
            g.conns.keys().copied().collect()
        } else {
            let mut set = BTreeSet::new();
            if let Some(c) = g.index.get(&Key::Entity(item.subject.clone())) {
                set.extend(c.iter().copied());
            }
            if let Some(name) = &item.collection
                && let Some(c) = g.index.get(&Key::Collection(name.to_string()))
            {
                set.extend(c.iter().copied());
            }
            if item.is_projects_event()
                && let Some(c) = g.index.get(&Key::Project(item.subject_id.to_string()))
            {
                set.extend(c.iter().copied());
            }
            set.into_iter().collect()
        };
        for id in targets {
            if let Some(state) = g.conns.get_mut(&id) {
                dispatch_to(state, item, now);
            }
        }
        true
    }

    /// A gap in the feed (D7): an event may have been removed before it was read, possibly an
    /// ACL change. For every connection: purges every queued and held `change` and `notify`
    /// frame, discards any replay being assembled and enqueues one unscoped
    /// `resync graph_changed`.
    pub fn dispatch_gap(&self) {
        self.dispatch_gap_at(0);
    }

    /// [`dispatch_gap`](Self::dispatch_gap) for a feed row that was skipped (removed or
    /// undecodable) at `feed_seq`: in the same step under the lock the position moves to
    /// `feed_seq` (never lower), so a client resuming from below it no longer finds `R == P`.
    pub fn dispatch_gap_at(&self, feed_seq: u64) {
        let now = Instant::now();
        let mut g = self.lock();
        g.position = g.position.max(feed_seq);
        for state in g.conns.values_mut() {
            if state.dead {
                continue;
            }
            state.shared.queue().purge_changes_and_notifies();
            if let Some(hold) = &mut state.hold {
                hold.discarded = true;
            }
            state.deliver(
                &[],
                vec![QueuedFrame::resync(None, ResyncReason::GraphChanged)],
                now,
            );
        }
    }

    /// Delivers a `user` notice to the user's `user:me` subscriptions (D15).
    pub fn deliver_user(&self, user_id: UserId, notice: &UserNotice) {
        let now = Instant::now();
        let vis = match (&notice.acl, notice.reference.as_deref()) {
            (Some(acl), Some(reference)) => reference.parse::<Ref>().ok().map(|r| {
                let vis = VisInputs::new(acl.clone(), self.registry.module_str(&r));
                match notice.entity_id {
                    Some(id) => vis.with_id(id),
                    None => vis,
                }
            }),
            _ => None,
        };
        let mut g = self.lock();
        let targets: Vec<ConnId> = g
            .index
            .get(&Key::User(user_id))
            .map(|c| c.iter().copied().collect())
            .unwrap_or_default();
        for id in targets {
            let Some(state) = g.conns.get_mut(&id) else {
                continue;
            };
            let full = vis
                .as_ref()
                .filter(|v| can_see_content(&state.principal, v));
            let frames = state
                .subs_where(|t| matches!(t, Topic::UserMe))
                .into_iter()
                .map(|sub| match full {
                    Some(v) => QueuedFrame::user_notify(
                        sub,
                        notice.kind.clone(),
                        notice.reference.clone(),
                        notice.id.clone(),
                        Some(v.clone()),
                    ),
                    None => QueuedFrame::user_notify(sub, notice.kind.clone(), None, None, None),
                })
                .collect();
            state.deliver(&[], frames, now);
        }
    }

    /// Delivers an activity notice to `activity:<subject>` subscriptions and, when notable, to
    /// `activity:home`, to every connection whose *current* principal may see the entry under
    /// the entry's *own* snapshot and the subject's owning module (D15).
    pub fn deliver_activity(&self, notice: &ActivityDelivery) {
        let now = Instant::now();
        let vis = VisInputs::new(
            notice.acl.clone(),
            self.registry.module_str(&notice.subject),
        )
        .with_id(notice.subject_id)
        .with_related(notice.related_ids.iter().map(|id| {
            Endpoint {
                module: notice
                    .related_modules
                    .iter()
                    .find(|(m, _)| m == id)
                    .map_or("", |(_, name)| self.registry.module_name(name)),
                id: *id,
            }
        }));
        let mut g = self.lock();
        let mut targets: BTreeSet<ConnId> = BTreeSet::new();
        if let Some(c) = g.index.get(&Key::Activity(notice.subject.clone())) {
            targets.extend(c.iter().copied());
        }
        if notice.notable
            && let Some(c) = g.index.get(&Key::ActivityHome)
        {
            targets.extend(c.iter().copied());
        }
        for id in targets {
            let Some(state) = g.conns.get_mut(&id) else {
                continue;
            };
            if !can_see_content(&state.principal, &vis) {
                continue;
            }
            let frames = state
                .subs_where(|t| match t {
                    Topic::Activity(r) => *r == notice.subject,
                    Topic::ActivityHome => notice.notable,
                    _ => false,
                })
                .into_iter()
                .map(|sub| {
                    QueuedFrame::activity_notify(
                        sub,
                        notice.kind.clone(),
                        notice.subject.clone(),
                        Some(notice.id.clone()),
                        vis.clone(),
                    )
                })
                .collect();
            state.deliver(&[], frames, now);
        }
    }

    /// The broadcaster lost messages (D13): every connection gets one
    /// `resync {subs: <its user:me and activity:* subscriptions>, reason: notify_lost}`, and
    /// nothing when it holds none.
    pub fn discontinuity(&self) {
        let now = Instant::now();
        let mut g = self.lock();
        for state in g.conns.values_mut() {
            let subs = state.subs_where(|t| {
                matches!(t, Topic::UserMe | Topic::ActivityHome | Topic::Activity(_))
            });
            if !subs.is_empty() {
                state.deliver(
                    &[],
                    vec![QueuedFrame::resync(Some(subs), ResyncReason::NotifyLost)],
                    now,
                );
            }
        }
    }

    /// Replaces the principal the hub filters a connection's frames with (D11), in one step
    /// under the lock: rechecks every queued and held frame against `principal` and removes
    /// the ones it may no longer see, drops `refused` subscriptions (and their frames),
    /// enqueues `error forbidden` for each of them, one unscoped `resync graph_changed`, and
    /// `notify {kind: "identity.grant.changed"}` on each `user:me` subscription. No frame
    /// judged under the old principal can be enqueued after this returns.
    ///
    /// # Errors
    /// [`HubError::UnknownConnection`].
    pub fn swap_principal(
        &self,
        conn: ConnId,
        principal: Arc<Principal>,
        refused: Vec<SubId>,
    ) -> Result<(), HubError> {
        let now = Instant::now();
        let mut g = self.lock();
        let Inner { conns, index, .. } = &mut *g;
        let state = conns.get_mut(&conn).ok_or(HubError::UnknownConnection)?;
        state.principal = principal;
        state
            .shared
            .queue()
            .recheck(|v| can_see_content(&state.principal, v));
        let mut frames = Vec::new();
        for id in refused {
            if remove_sub(state, index, conn, &id) {
                frames.push(QueuedFrame::plain(ServerFrame::Error {
                    sub: Some(id),
                    code: ErrorCode::Forbidden,
                    message: None,
                }));
            }
        }
        frames.push(QueuedFrame::resync(None, ResyncReason::GraphChanged));
        frames.extend(
            state
                .subs_where(|t| matches!(t, Topic::UserMe))
                .into_iter()
                .map(|sub| {
                    QueuedFrame::user_notify(sub, GRANT_CHANGED_KIND.to_owned(), None, None, None)
                }),
        );
        state.deliver(&[], frames, now);
        Ok(())
    }

    /// Replaces the principal of a connection that has no subscriptions and nothing queued
    /// yet (a principal change before `hello`): no frame is enqueued.
    ///
    /// # Errors
    /// [`HubError::UnknownConnection`].
    pub fn set_principal(&self, conn: ConnId, principal: Arc<Principal>) -> Result<(), HubError> {
        let mut g = self.lock();
        let state = g.conns.get_mut(&conn).ok_or(HubError::UnknownConnection)?;
        state.principal = principal;
        state
            .shared
            .queue()
            .recheck(|v| can_see_content(&state.principal, v));
        Ok(())
    }

    /// Periodic housekeeping, called about once a second by the tailer's loop: closes
    /// connections whose queue has been full for too long and runs a re-authentication sweep
    /// held back by the once-per-interval rule.
    pub fn tick(&self) {
        let now = Instant::now();
        let mut g = self.lock();
        for state in g.conns.values_mut() {
            if !state.dead && state.shared.queue().tick(now).is_err() {
                state.kill();
            }
        }
        if g.sweep_pending {
            self.note_identity(&mut g, now);
        }
    }

    /// A counter that increases whenever every connection should re-authenticate (an
    /// `identity.*` item arrived), at most once per `sweep_interval`. Connection tasks await
    /// `changed()` on it.
    #[must_use]
    pub fn sweep_signal(&self) -> watch::Receiver<u64> {
        self.sweeps.subscribe()
    }

    fn note_identity(&self, g: &mut Inner, now: Instant) {
        let due = g
            .last_sweep
            .is_none_or(|at| now.saturating_duration_since(at) >= self.config.sweep_interval);
        if due {
            g.last_sweep = Some(now);
            g.sweep_pending = false;
            self.sweeps.send_modify(|n| *n += 1);
        } else {
            g.sweep_pending = true;
        }
    }
}

fn check_topic(topic: &Topic) -> Result<(), HubError> {
    match topic {
        Topic::Presence(_) => Err(HubError::Unsupported),
        t if !t.ref_is_canonical() => Err(HubError::NotCanonical),
        _ => Ok(()),
    }
}

fn add_sub(
    state: &mut ConnState,
    index: &mut HashMap<Key, BTreeSet<ConnId>>,
    id: SubId,
    topic: Topic,
) {
    if let Some(key) = key_of(&topic, state.shared.user_id) {
        index.entry(key).or_default().insert(state.shared.id);
    }
    state.subs.insert(id, topic);
}

fn remove_sub(
    state: &mut ConnState,
    index: &mut HashMap<Key, BTreeSet<ConnId>>,
    conn: ConnId,
    id: &str,
) -> bool {
    let Some(topic) = state.subs.remove(id) else {
        return false;
    };
    if let Some(key) = key_of(&topic, state.shared.user_id) {
        let still = state
            .subs
            .values()
            .any(|t| key_of(t, state.shared.user_id).as_ref() == Some(&key));
        if !still {
            unindex(index, &key, conn);
        }
    }
    state.shared.queue().drop_sub(id);
    true
}

fn unindex(index: &mut HashMap<Key, BTreeSet<ConnId>>, key: &Key, conn: ConnId) {
    if let Some(set) = index.get_mut(key) {
        set.remove(&conn);
        if set.is_empty() {
            index.remove(key);
        }
    }
}

fn dispatch_to(state: &mut ConnState, item: &Arc<FeedItem>, now: Instant) {
    if state.dead {
        return;
    }
    if item.is_acl_changed()
        && let Some(hold) = &mut state.hold
    {
        hold.acl.insert(item.subject.clone(), item.vis.clone());
    }
    let derived = derive_frames(
        item,
        &ConnView {
            principal: &state.principal,
            subs: &state.subs,
            acl_overrides: None,
        },
    );
    state.deliver(&derived.purge, derived.frames, now);
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;
    use std::sync::Arc;
    use std::time::Duration;

    use proptest::prelude::*;
    use serde_json::{Value, json};
    use uuid::Uuid;
    use wrapt_core::id::UserId;
    use wrapt_core::principal::{DataClass, DataClassSet, Principal};
    use wrapt_core::refs::Ref;
    use wrapt_events::AclSnapshot;

    use super::*;
    use crate::acl::testing::{guest, limited_agent, member, widgets_token, with_classes};
    use crate::derive::{ConnView, derive_frames};
    use crate::feed::FeedItem;
    use crate::feed::testing::{id_of, item_with};
    use crate::outbound::{QueueLimits, QueuedFrame};
    use crate::protocol::{CloseCode, ServerFrame, SystemBody, SystemKind};
    use crate::registry::RealtimeRegistry;
    use crate::registry::fixtures::{GADGETS, WIDGETS, registry};
    use crate::topic::Topic;

    const START: u64 = 100;

    struct Env {
        hub: WsHub,
        reg: Arc<RealtimeRegistry>,
    }

    fn env() -> Env {
        env_with(HubConfig::default())
    }

    fn env_with(config: HubConfig) -> Env {
        let reg = Arc::new(registry());
        Env {
            hub: WsHub::new(Arc::clone(&reg), config, START),
            reg,
        }
    }

    impl Env {
        fn conn(&self, p: Principal) -> ConnHandle {
            self.hub.connect(Arc::new(p))
        }

        fn sub(&self, c: &ConnHandle, subs: &[(&str, &str)]) {
            for (id, topic) in subs {
                self.hub
                    .subscribe(
                        c.id(),
                        (*id).to_owned(),
                        Topic::parse(topic).expect("topic"),
                    )
                    .expect("subscribes");
            }
        }

        fn hello(&self, c: &ConnHandle, subs: &[(&str, &str)]) -> u64 {
            let accepted = subs
                .iter()
                .map(|(id, t)| ((*id).to_owned(), Topic::parse(t).expect("topic")))
                .collect();
            self.hub
                .register_hello(c.id(), accepted)
                .expect("registers")
        }

        fn item(
            &self,
            seq: u64,
            event_type: &str,
            subject: &str,
            payload: Value,
            acl: AclSnapshot,
        ) -> Arc<FeedItem> {
            item_with(&self.reg, seq, event_type, subject, payload, acl)
        }

        fn upd(&self, seq: u64, subject: &str) -> Arc<FeedItem> {
            self.item(
                seq,
                "fx.widget.updated",
                subject,
                Value::Null,
                AclSnapshot::org(),
            )
        }

        fn upd_acl(&self, seq: u64, subject: &str, acl: AclSnapshot) -> Arc<FeedItem> {
            self.item(seq, "fx.widget.updated", subject, Value::Null, acl)
        }

        fn acl_changed(&self, seq: u64, subject: &str, acl: AclSnapshot) -> Arc<FeedItem> {
            self.item(seq, "graph.entity.acl_changed", subject, json!({}), acl)
        }

        fn link(
            &self,
            seq: u64,
            kind: &str,
            from: &str,
            to: &str,
            acl: AclSnapshot,
        ) -> Arc<FeedItem> {
            self.item(
                seq,
                kind,
                from,
                json!({"link_id": Uuid::now_v7(), "kind": "relates_to", "source": "user",
                       "from": {"id": id_of(from), "ref": from},
                       "to": {"id": id_of(to), "ref": to}}),
                acl,
            )
        }

        fn merged(&self, seq: u64, loser: &str, winner: &str, acl: AclSnapshot) -> Arc<FeedItem> {
            self.item(
                seq,
                "graph.entity.merged",
                loser,
                json!({"loser": {"id": id_of(loser), "ref": loser},
                       "winner": {"id": id_of(winner), "ref": winner}}),
                acl,
            )
        }
    }

    /// A frame in one line.
    fn d(f: &QueuedFrame) -> String {
        match f.frame() {
            ServerFrame::Change(c) => format!(
                "change {} #{} {} [{}]",
                c.reference,
                c.feed_seq,
                serde_json::to_value(c.op)
                    .expect("op")
                    .as_str()
                    .expect("str"),
                c.subs.join(",")
            ),
            ServerFrame::Resync { subs, reason } => format!(
                "resync {} {}",
                reason.as_str(),
                subs.as_ref()
                    .map_or("*".to_owned(), |s| format!("[{}]", s.join(",")))
            ),
            ServerFrame::Notify {
                sub,
                kind,
                reference,
                ..
            } => {
                format!(
                    "notify {sub} {kind} {}",
                    reference.as_deref().unwrap_or("-")
                )
            }
            ServerFrame::Error { sub, code, .. } => format!(
                "error {} {}",
                sub.as_deref().unwrap_or("-"),
                serde_json::to_value(code)
                    .expect("code")
                    .as_str()
                    .expect("str")
            ),
            ServerFrame::Pong => "pong".to_owned(),
            other => format!("{other:?}"),
        }
    }

    fn out(c: &ConnHandle) -> Vec<String> {
        c.drain().iter().map(d).collect()
    }

    fn only(acl_user: &UserId) -> AclSnapshot {
        AclSnapshot::restricted(vec![acl_user.as_uuid()])
    }

    fn r(s: &str) -> Ref {
        Ref::from_str(s).expect("ref")
    }

    // ---- system state ---------------------------------------------------------------------

    fn welcome(c: &ConnHandle) -> ServerFrame {
        ServerFrame::Welcome {
            session: c.id().to_string(),
            server_version: "2026.10.24+a".to_owned(),
            min_client_version: "2026.10.01".to_owned(),
            feed_seq: START,
        }
    }

    fn maintenance(read_only: bool) -> SystemBody {
        SystemBody::Maintenance {
            read_only,
            message: read_only.then(|| "Scheduled maintenance".to_owned()),
        }
    }

    fn release(version: &str) -> SystemBody {
        SystemBody::Release {
            server_version: version.to_owned(),
            min_client_version: "2026.10.01".to_owned(),
        }
    }

    fn frames(c: &ConnHandle) -> Vec<ServerFrame> {
        c.drain().iter().map(|f| f.frame().clone()).collect()
    }

    #[test]
    fn system_body_kinds_match_their_variants() {
        assert_eq!(maintenance(true).kind(), SystemKind::Maintenance);
        assert_eq!(release("2026.10.24+b").kind(), SystemKind::Release);
    }

    #[test]
    fn system_updates_reach_welcomed_connections() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        let b = e.conn(member(UserId::new()));
        for c in [&a, &b] {
            e.hub.welcome(c.id(), welcome(c)).expect("welcome fits");
            assert_eq!(frames(c), [welcome(c)]);
        }

        let body = maintenance(true);
        e.hub.set_system(body.kind(), Some(body.clone()));
        for c in [&a, &b] {
            assert_eq!(frames(c), [ServerFrame::System(body.clone())]);
            assert_eq!(c.close_code(), None);
        }
    }

    #[test]
    fn system_state_waits_for_welcome_and_bypasses_replay() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        let release = release("2026.10.24+b");
        let maintenance = maintenance(true);
        e.hub.set_system(release.kind(), Some(release.clone()));
        e.hub
            .set_system(maintenance.kind(), Some(maintenance.clone()));
        assert!(frames(&a).is_empty(), "nothing before welcome");

        e.hello(&a, &[("s", "entity:WG-1")]);
        e.hub.dispatch(&e.upd(START + 1, "WG-1"));
        e.hub.welcome(a.id(), welcome(&a)).expect("welcome fits");
        assert_eq!(
            frames(&a),
            [
                welcome(&a),
                ServerFrame::System(maintenance),
                ServerFrame::System(release),
            ],
            "retained state is live, in kind order, while feed frames are held"
        );

        let ended = self::maintenance(false);
        e.hub.set_system(ended.kind(), Some(ended.clone()));
        assert_eq!(frames(&a), [ServerFrame::System(ended)]);
        e.hub.finish_replay(a.id(), vec![]).expect("replay fits");
        assert_eq!(out(&a), ["change WG-1 #101 updated [s]"]);
    }

    #[test]
    fn system_update_between_registration_and_welcome_replaces_old_state() {
        let e = env();
        e.hub
            .set_system(SystemKind::Release, Some(release("2026.10.24+b")));
        let a = e.conn(member(UserId::new()));
        e.hello(&a, &[]);
        let latest = release("2026.10.24+c");
        e.hub.set_system(latest.kind(), Some(latest.clone()));
        assert!(frames(&a).is_empty());

        e.hub.welcome(a.id(), welcome(&a)).expect("welcome fits");
        assert_eq!(frames(&a), [welcome(&a), ServerFrame::System(latest)]);
    }

    #[test]
    fn system_update_after_welcome_follows_retained_state() {
        let e = env();
        let old = release("2026.10.24+b");
        e.hub.set_system(old.kind(), Some(old.clone()));
        let a = e.conn(member(UserId::new()));
        e.hello(&a, &[]);
        e.hub.welcome(a.id(), welcome(&a)).expect("welcome fits");
        let latest = release("2026.10.24+c");
        e.hub.set_system(latest.kind(), Some(latest.clone()));
        assert_eq!(
            frames(&a),
            [
                welcome(&a),
                ServerFrame::System(old),
                ServerFrame::System(latest),
            ]
        );
    }

    #[test]
    fn system_state_keeps_the_latest_body_of_each_kind() {
        let e = env();
        for body in [
            maintenance(true),
            release("2026.10.24+b"),
            maintenance(false),
            release("2026.10.24+c"),
        ] {
            e.hub.set_system(body.kind(), Some(body));
        }
        let a = e.conn(member(UserId::new()));
        e.hub.welcome(a.id(), welcome(&a)).expect("welcome fits");
        assert_eq!(
            frames(&a),
            [
                welcome(&a),
                ServerFrame::System(maintenance(false)),
                ServerFrame::System(release("2026.10.24+c")),
            ]
        );
    }

    #[test]
    fn system_clear_is_silent_and_removes_only_that_kind() {
        for (cleared, retained) in [
            (SystemKind::Maintenance, release("2026.10.24+b")),
            (SystemKind::Release, maintenance(true)),
        ] {
            let e = env();
            for body in [maintenance(true), release("2026.10.24+b")] {
                e.hub.set_system(body.kind(), Some(body));
            }
            let a = e.conn(member(UserId::new()));
            e.hub.welcome(a.id(), welcome(&a)).expect("welcome fits");
            assert_eq!(frames(&a).len(), 3);

            e.hub.set_system(cleared, None);
            assert!(frames(&a).is_empty(), "clearing publishes nothing");
            let b = e.conn(member(UserId::new()));
            e.hub.welcome(b.id(), welcome(&b)).expect("welcome fits");
            assert_eq!(
                frames(&b),
                [welcome(&b), ServerFrame::System(retained.clone())]
            );

            e.hub.set_system(retained.kind(), None);
            assert!(frames(&a).is_empty());
            assert!(frames(&b).is_empty());
            let c = e.conn(member(UserId::new()));
            e.hub.welcome(c.id(), welcome(&c)).expect("welcome fits");
            assert_eq!(frames(&c), [welcome(&c)]);
        }
    }

    #[test]
    fn system_update_closes_full_queues_and_keeps_other_connections_live() {
        let e = env_with(HubConfig {
            queue: QueueLimits {
                frames: 1,
                ..QueueLimits::default()
            },
            ..HubConfig::default()
        });
        let a = e.conn(member(UserId::new()));
        let b = e.conn(member(UserId::new()));
        for c in [&a, &b] {
            e.hub.welcome(c.id(), welcome(c)).expect("welcome fits");
            assert_eq!(frames(c), [welcome(c)]);
        }
        a.push_direct(QueuedFrame::plain(ServerFrame::Pong))
            .expect("queue filled");
        e.hub
            .set_system(SystemKind::Maintenance, Some(maintenance(true)));
        assert_eq!(a.close_code(), Some(CloseCode::SlowConsumer));
        assert_eq!(e.hub.stats().slow_consumer_closes, 1);
        assert_eq!(frames(&a), [ServerFrame::Pong]);
        assert_eq!(frames(&b), [ServerFrame::System(maintenance(true))]);

        e.hub
            .set_system(SystemKind::Maintenance, Some(maintenance(false)));
        assert!(
            frames(&a).is_empty(),
            "dead connections receive nothing more"
        );
        assert_eq!(frames(&b), [ServerFrame::System(maintenance(false))]);
        assert_eq!(b.close_code(), None);
        assert_eq!(e.hub.stats().slow_consumer_closes, 1);
    }

    #[test]
    fn system_welcome_closes_a_full_queue() {
        let e = env_with(HubConfig {
            queue: QueueLimits {
                frames: 1,
                ..QueueLimits::default()
            },
            ..HubConfig::default()
        });
        let a = e.conn(member(UserId::new()));
        e.hello(&a, &[]);
        a.push_direct(QueuedFrame::plain(ServerFrame::Pong))
            .expect("queue filled");
        assert_eq!(e.hub.welcome(a.id(), welcome(&a)), Err(HubError::Overflow));
        assert_eq!(a.close_code(), Some(CloseCode::SlowConsumer));
        assert_eq!(e.hub.stats().slow_consumer_closes, 1);
        assert_eq!(frames(&a), [ServerFrame::Pong]);
    }

    #[test]
    fn system_welcome_closes_when_retained_state_does_not_fit() {
        for capacity in [1, 2] {
            let e = env_with(HubConfig {
                queue: QueueLimits {
                    frames: capacity,
                    ..QueueLimits::default()
                },
                ..HubConfig::default()
            });
            for body in [maintenance(true), release("2026.10.24+b")] {
                e.hub.set_system(body.kind(), Some(body));
            }
            let a = e.conn(member(UserId::new()));
            e.hello(&a, &[]);
            assert_eq!(e.hub.welcome(a.id(), welcome(&a)), Err(HubError::Overflow));
            assert_eq!(a.close_code(), Some(CloseCode::SlowConsumer));
            assert_eq!(e.hub.stats().slow_consumer_closes, 1);
            let mut expected = vec![welcome(&a)];
            if capacity == 2 {
                expected.push(ServerFrame::System(maintenance(true)));
            }
            assert_eq!(frames(&a), expected);
        }
    }

    #[test]
    fn system_welcome_rejects_unknown_connections() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.hub.disconnect(a.id());
        assert_eq!(
            e.hub.welcome(a.id(), welcome(&a)),
            Err(HubError::UnknownConnection)
        );
        assert!(frames(&a).is_empty());
    }

    #[test]
    fn system_kind_mismatch_leaves_state_unchanged() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.hub.welcome(a.id(), welcome(&a)).expect("welcome fits");
        assert_eq!(frames(&a), [welcome(&a)]);
        for body in [maintenance(true), release("2026.10.24+b")] {
            e.hub.set_system(body.kind(), Some(body));
        }
        assert_eq!(frames(&a).len(), 2);
        for (kind, wrong_body) in [
            (SystemKind::Release, maintenance(false)),
            (SystemKind::Maintenance, release("2026.10.24+c")),
        ] {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                e.hub.set_system(kind, Some(wrong_body));
            }));
            assert_eq!(result.is_err(), cfg!(debug_assertions));
        }
        assert!(frames(&a).is_empty());
        let b = e.conn(member(UserId::new()));
        e.hub.welcome(b.id(), welcome(&b)).expect("welcome fits");
        assert_eq!(
            frames(&b),
            [
                welcome(&b),
                ServerFrame::System(maintenance(true)),
                ServerFrame::System(release("2026.10.24+b")),
            ]
        );
    }

    // ---- matching -------------------------------------------------------------------------

    #[test]
    fn one_change_frame_per_connection_lists_every_matching_sub() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        let b = e.conn(member(UserId::new()));
        e.sub(
            &a,
            &[
                ("s1", "entity:WG-1"),
                ("s2", "collection:widgets"),
                ("s3", "entity:WG-1"),
                ("s4", "collection:gadgets"),
                ("s5", "entity:WG-2"),
                ("s6", "user:me"),
                ("s7", "activity:home"),
                ("s8", "activity:WG-1"),
            ],
        );
        e.sub(&b, &[("x", "entity:WG-1")]);
        e.hub.dispatch(&e.upd(101, "WG-1"));
        assert_eq!(out(&a), ["change WG-1 #101 updated [s1,s2,s3]"]);
        assert_eq!(out(&b), ["change WG-1 #101 updated [x]"]);
        assert_eq!(e.hub.position(), 101);
    }

    #[test]
    fn collections_match_by_registered_prefix_and_child_kind() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.sub(
            &a,
            &[
                ("w", "collection:widgets"),
                ("p", "collection:widget-parts"),
                ("g", "collection:gadgets"),
            ],
        );
        e.hub.dispatch(&e.upd(101, "WG-1"));
        e.hub.dispatch(&e.upd(102, "WG-1/part-2"));
        e.hub.dispatch(&e.upd(103, "GD-4"));
        e.hub.dispatch(&e.upd(104, "ZZ-1"));
        assert_eq!(
            out(&a),
            [
                "change WG-1 #101 updated [w]",
                "change WG-1/part-2 #102 updated [p]",
                "change GD-4 #103 updated [g]",
            ]
        );
    }

    #[test]
    fn links_match_subject_or_other_ref_and_never_reach_entity_or_collection_subs_as_changes() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.sub(
            &a,
            &[
                ("e", "entity:WG-1"),
                ("l1", "links:WG-1"),
                ("l2", "links:WG-2"),
                ("l3", "links:WG-3"),
                ("e2", "entity:WG-2"),
            ],
        );
        e.hub.dispatch(&e.link(
            101,
            "graph.link.created",
            "WG-1",
            "WG-2",
            AclSnapshot::org(),
        ));
        e.hub.dispatch(&e.link(
            102,
            "graph.link.deleted",
            "WG-4",
            "WG-1",
            AclSnapshot::org(),
        ));
        assert_eq!(
            out(&a),
            [
                "change WG-1 #101 created [l1,l2]",
                "change WG-4 #102 deleted [l1]"
            ]
        );
    }

    #[test]
    fn registration_at_p_then_dispatch_of_p_and_p_plus_1_delivers_only_p_plus_1() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        let p = e.hello(&a, &[("s", "entity:WG-1")]);
        assert_eq!(p, START);
        e.hub.dispatch(&e.upd(START, "WG-1"));
        e.hub.dispatch(&e.upd(START + 1, "WG-1"));
        e.hub.finish_replay(a.id(), vec![]).expect("releases");
        assert_eq!(out(&a), ["change WG-1 #101 updated [s]"]);
    }

    #[test]
    fn unsub_stops_delivery_at_once_and_removes_queued_frames() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.sub(&a, &[("s1", "entity:WG-1"), ("s2", "collection:widgets")]);
        e.hub.dispatch(&e.upd(101, "WG-1"));
        assert!(e.hub.unsubscribe(a.id(), "s1"));
        assert!(!e.hub.unsubscribe(a.id(), "s1"), "unknown id: ignored");
        e.hub.dispatch(&e.upd(102, "WG-1"));
        assert_eq!(
            out(&a),
            [
                "change WG-1 #101 updated [s2]",
                "change WG-1 #102 updated [s2]"
            ]
        );
        assert!(e.hub.unsubscribe(a.id(), "s2"));
        e.hub.dispatch(&e.upd(103, "WG-1"));
        assert!(out(&a).is_empty());
    }

    #[test]
    fn subscription_rules_are_enforced() {
        let e = env_with(HubConfig {
            max_subscriptions: 2,
            ..HubConfig::default()
        });
        let a = e.conn(member(UserId::new()));
        let sub = |id: &str, t: &str| {
            e.hub
                .subscribe(a.id(), id.to_owned(), Topic::parse(t).expect("topic"))
        };
        assert_eq!(sub("a", "entity:WG-1"), Ok(()));
        assert_eq!(
            sub("a", "entity:WG-2"),
            Err(HubError::DuplicateSubscription)
        );
        assert_eq!(sub("b", "presence:WG-1"), Err(HubError::Unsupported));
        assert_eq!(sub("b", "entity:WG-1#sec"), Err(HubError::NotCanonical));
        assert_eq!(sub("b", "user:me"), Ok(()));
        assert_eq!(
            sub("c", "activity:home"),
            Err(HubError::TooManySubscriptions)
        );
        assert_eq!(
            e.hub
                .register_hello(a.id(), vec![("x".into(), Topic::UserMe)]),
            Err(HubError::TooManySubscriptions),
            "hello adds to the 2 held"
        );
        e.hub.disconnect(a.id());
        assert_eq!(sub("z", "user:me"), Err(HubError::UnknownConnection));
    }

    #[test]
    fn channel_subscriptions_are_registered_and_receive_no_feed_changes() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        assert_eq!(
            e.hub.subscribe(
                a.id(),
                "ch".to_owned(),
                Topic::parse("channel:thread:TH-1/output").expect("topic")
            ),
            Ok(())
        );
        assert_eq!(e.hub.subscriptions(a.id()).len(), 1);
        e.hub.dispatch(&e.upd(104, "WG-1"));
        assert!(out(&a).is_empty());
        assert!(e.hub.unsubscribe(a.id(), "ch"));
    }

    #[test]
    fn the_subject_hook_sees_each_new_non_identity_item_once() {
        let e = env();
        let seen = Arc::new(Mutex::new(Vec::<String>::new()));
        let sink = Arc::clone(&seen);
        e.hub.set_subject_hook(Arc::new(move |s| {
            sink.lock().expect("lock").push(s.to_owned());
        }));
        let item = e.upd(110, "WG-9");
        e.hub.dispatch(&item);
        e.hub.dispatch(&item); // already dispatched
        assert_eq!(*seen.lock().expect("lock"), ["WG-9"]);
    }

    // ---- visibility -----------------------------------------------------------------------

    #[test]
    fn org_restricted_and_data_class_rules() {
        let e = env();
        let u1 = UserId::new();
        let m = e.conn(member(u1));
        let other = e.conn(member(UserId::new()));
        let g = e.conn(guest(UserId::new()));
        let holder = e.conn(with_classes(
            member(UserId::new()),
            [DataClass::Revenue].into_iter().collect::<DataClassSet>(),
        ));
        let sys = e.conn(Principal::system());
        for c in [&m, &other, &g, &holder, &sys] {
            e.sub(c, &[("s", "collection:widgets")]);
        }
        // org: not for a guest
        e.hub.dispatch(&e.upd(101, "WG-1"));
        assert_eq!(out(&g), Vec::<String>::new());
        assert_eq!(out(&m).len(), 1);
        for c in [&other, &holder, &sys] {
            assert_eq!(out(c).len(), 1);
        }
        // restricted: only the listed
        e.hub.dispatch(&e.upd_acl(102, "WG-1", only(&u1)));
        assert_eq!(out(&m).len(), 1);
        assert!(out(&other).is_empty() && out(&g).is_empty() && out(&holder).is_empty());
        assert_eq!(out(&sys).len(), 1);
        // data class
        let revenue = AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            data_class: Some("revenue".to_owned()),
            ..AclSnapshot::org()
        };
        e.hub.dispatch(&e.upd_acl(103, "WG-1", revenue));
        assert!(out(&m).is_empty() && out(&other).is_empty());
        assert_eq!(out(&holder).len(), 1);
        assert_eq!(out(&sys).len(), 1);
        // an unknown class is invisible to everyone but the system principal
        let unknown = AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            data_class: Some("no.such.class".to_owned()),
            ..AclSnapshot::org()
        };
        e.hub.dispatch(&e.upd_acl(104, "WG-1", unknown));
        for c in [&m, &other, &g, &holder] {
            assert!(out(c).is_empty());
        }
        assert_eq!(out(&sys).len(), 1);
    }

    #[test]
    fn a_scoped_token_does_not_see_across_modules() {
        let e = env();
        let t = e.conn(widgets_token(UserId::new()));
        let m = e.conn(member(UserId::new()));
        for c in [&t, &m] {
            e.sub(c, &[("l", "links:WG-1")]);
        }
        let org = AclSnapshot::org;
        // widget to widget: both receive it
        e.hub
            .dispatch(&e.link(101, "graph.link.created", "WG-1", "WG-2", org()));
        assert_eq!(out(&t), ["change WG-1 #101 created [l]"]);
        assert_eq!(out(&m), ["change WG-1 #101 created [l]"]);
        // widget to gadget: the token gets no change frame (only the content-free resync that
        // names its own subscription), the member gets it
        e.hub
            .dispatch(&e.link(102, "graph.link.created", "WG-1", "GD-1", org()));
        assert_eq!(out(&t), ["resync graph_changed [l]"]);
        assert_eq!(out(&m), ["change WG-1 #102 created [l]"]);
        // a merge of a widget into a gadget
        let te = e.conn(widgets_token(UserId::new()));
        let me = e.conn(member(UserId::new()));
        for c in [&te, &me] {
            e.sub(c, &[("e", "entity:WG-1")]);
        }
        e.hub.dispatch(&e.merged(103, "WG-1", "GD-1", org()));
        assert_eq!(out(&te), ["resync graph_changed *"]);
        assert_eq!(
            out(&me),
            ["resync graph_changed *", "change WG-1 #103 merged [e]"]
        );
        // a merge of a widget into a widget
        e.hub.dispatch(&e.merged(104, "WG-1", "WG-2", org()));
        assert_eq!(
            out(&te),
            ["resync graph_changed *", "change WG-1 #104 merged [e]"]
        );
    }

    // ---- agent resource limits (ADR-0012) -----------------------------------------------------

    #[test]
    fn an_agent_with_a_resource_limit_sees_only_the_listed_entities() {
        use crate::acl::testing::limited_agent;
        let e = env();
        // Widgets: only WG-1. Gadgets: only GD-9, so GD-1 is limited out.
        let agent = e.conn(limited_agent(
            UserId::new(),
            &[("tasks", "WG-1"), ("notes", "GD-9")],
        ));
        let member = e.conn(member(UserId::new()));
        for c in [&agent, &member] {
            e.sub(
                c,
                &[
                    ("w", "collection:widgets"),
                    ("l", "links:WG-1"),
                    ("a1", "activity:WG-1"),
                    ("a2", "activity:WG-2"),
                ],
            );
        }
        e.hub.dispatch(&e.upd(101, "WG-1"));
        e.hub.dispatch(&e.upd(102, "WG-2"));
        e.hub.dispatch(&e.link(
            103,
            "graph.link.created",
            "WG-1",
            "GD-1",
            AclSnapshot::org(),
        ));
        e.hub.dispatch(&e.link(
            104,
            "graph.link.created",
            "WG-1",
            "GD-9",
            AclSnapshot::org(),
        ));
        e.hub
            .deliver_activity(&notice("n1", "WG-1", false, AclSnapshot::org()));
        e.hub
            .deliver_activity(&notice("n2", "WG-2", false, AclSnapshot::org()));
        let seen = out(&agent);
        assert!(
            seen.iter().any(|l| l.starts_with("change WG-1 #101")),
            "{seen:?}"
        );
        assert!(
            !seen.iter().any(|l| l.contains("WG-2")),
            "an unlisted widget stays hidden: {seen:?}"
        );
        assert!(
            !seen.iter().any(|l| l.contains("#103")),
            "a link to an unlisted gadget stays hidden: {seen:?}"
        );
        assert!(
            seen.iter().any(|l| l.contains("#104")),
            "a link to the listed gadget is visible: {seen:?}"
        );
        assert!(
            seen.iter()
                .any(|l| l == "notify a1 activity.entry.created WG-1"),
            "{seen:?}"
        );
        // The unlimited member sees all of it.
        let all = out(&member);
        assert!(all.iter().any(|l| l.contains("WG-2 #102")), "{all:?}");
        assert!(all.iter().any(|l| l.contains("#103")), "{all:?}");
        assert!(all.iter().any(|l| l.contains("notify a2")), "{all:?}");
    }

    #[test]
    fn unknown_ids_are_hidden_from_resource_limited_agents_only() {
        use crate::acl::testing::limited_agent;
        let e = env();
        let agent = e.conn(limited_agent(UserId::new(), &[("tasks", "WG-1")]));
        let member = e.conn(member(UserId::new()));
        for c in [&agent, &member] {
            e.sub(c, &[("l", "links:WG-1"), ("a", "activity:WG-1")]);
        }
        // A link whose payload names no id for the other endpoint, and an activity notice
        // from an older peer (no subject id).
        let item = e.item(
            101,
            "graph.link.created",
            "WG-1",
            json!({"from": {"ref": "WG-1"}, "to": {"ref": "WG-2"}}),
            AclSnapshot::org(),
        );
        e.hub.dispatch(&item);
        let mut n = notice("n1", "WG-1", false, AclSnapshot::org());
        n.subject_id = Uuid::nil();
        e.hub.deliver_activity(&n);
        // A link the agent may not see costs it a resync of the subscription, never the change.
        assert_eq!(out(&agent), ["resync graph_changed [l]"]);
        assert_eq!(
            out(&member),
            [
                "change WG-1 #101 created [l]",
                "notify a activity.entry.created WG-1"
            ]
        );
    }

    #[test]
    fn a_user_notice_naming_an_unlisted_entity_is_kind_only_for_a_limited_agent() {
        use crate::acl::testing::limited_agent;
        let e = env();
        let user = UserId::new();
        let agent = e.conn(limited_agent(user, &[("tasks", "WG-1")]));
        let open = e.conn(member(user));
        for c in [&agent, &open] {
            e.sub(c, &[("u", "user:me")]);
        }
        let about = |reference: &str| {
            UserNotice::new("inbox.item.created")
                .about(reference, "i1", AclSnapshot::org())
                .with_entity_id(id_of(reference))
        };
        e.hub.deliver_user(user, &about("WG-1"));
        e.hub.deliver_user(user, &about("WG-2"));
        // without the entity id the agent gets the kind only
        e.hub.deliver_user(
            user,
            &UserNotice::new("inbox.item.created").about("WG-1", "i1", AclSnapshot::org()),
        );
        assert_eq!(
            out(&agent),
            [
                "notify u inbox.item.created WG-1",
                "notify u inbox.item.created -",
                "notify u inbox.item.created -"
            ]
        );
        assert_eq!(
            out(&open),
            [
                "notify u inbox.item.created WG-1",
                "notify u inbox.item.created WG-2",
                "notify u inbox.item.created WG-1"
            ]
        );
    }

    // ---- reconciliation ---------------------------------------------------------------------

    fn notice(id: &str, subject: &str, notable: bool, acl: AclSnapshot) -> ActivityDelivery {
        ActivityDelivery {
            related_ids: Vec::new(),
            related_modules: Vec::new(),
            id: id.to_owned(),
            subject: r(subject),
            kind: "activity.entry.created".to_owned(),
            notable,
            acl,
            subject_id: id_of(subject),
        }
    }

    /// `n` also names the entity `related` (owned by `module`), as the guard fills it.
    fn naming(mut n: ActivityDelivery, related: &str, module: &str) -> ActivityDelivery {
        n.related_ids.push(id_of(related));
        n.related_modules.push((id_of(related), module.to_owned()));
        n
    }

    #[test]
    fn an_activity_notice_needs_the_module_and_resource_limit_of_every_named_entity() {
        let e = env();
        let user = UserId::new();
        let pat = e.conn(widgets_token(user));
        let excluding = e.conn(limited_agent(user, &[(WIDGETS, "WG-1"), (GADGETS, "GD-9")]));
        let including = e.conn(limited_agent(user, &[(WIDGETS, "WG-1"), (GADGETS, "GD-1")]));
        let open = e.conn(member(user));
        for c in [&pat, &excluding, &including, &open] {
            e.sub(c, &[("h", "activity:home"), ("w", "activity:WG-1")]);
        }
        let about_gadget = naming(
            notice("n1", "WG-1", true, AclSnapshot::org()),
            "GD-1",
            GADGETS,
        );
        e.hub.deliver_activity(&about_gadget);
        assert!(out(&pat).is_empty(), "no scope for the named gadget");
        assert!(out(&excluding).is_empty(), "the limit excludes the gadget");
        let expected = [
            "notify h activity.entry.created WG-1",
            "notify w activity.entry.created WG-1",
        ];
        assert_eq!(out(&including), expected);
        assert_eq!(out(&open), expected);
        // not notable: the entity's own subscription only
        e.hub.deliver_activity(&naming(
            notice("n2", "WG-1", false, AclSnapshot::org()),
            "GD-1",
            GADGETS,
        ));
        assert!(out(&pat).is_empty() && out(&excluding).is_empty());
        assert_eq!(out(&open), ["notify w activity.entry.created WG-1"]);
        // a named entity without a known module is unreadable for scoped principals
        let mut unknown = notice("n3", "WG-1", false, AclSnapshot::org());
        unknown.related_ids.push(id_of("GD-1"));
        e.hub.deliver_activity(&unknown);
        assert!(out(&pat).is_empty() && out(&excluding).is_empty());
    }

    #[test]
    fn an_acl_change_of_a_named_entity_purges_queued_notices_that_name_it() {
        let e = env();
        let owner = UserId::new();
        let a = e.conn(member(UserId::new()));
        e.sub(&a, &[("w1", "activity:WG-1"), ("w2", "activity:WG-2")]);
        e.hub.deliver_activity(&naming(
            notice("n1", "WG-1", false, AclSnapshot::org()),
            "GD-1",
            GADGETS,
        ));
        e.hub.deliver_activity(&naming(
            notice("n2", "WG-2", false, AclSnapshot::org()),
            "GD-2",
            GADGETS,
        ));
        e.hub.dispatch(&e.acl_changed(101, "GD-1", only(&owner)));
        assert_eq!(
            out(&a),
            [
                "notify w2 activity.entry.created WG-2",
                "resync graph_changed *"
            ],
            "the notice naming GD-1 is gone, the other stays"
        );
    }

    #[test]
    fn an_acl_change_of_a_named_entity_purges_held_notices_that_name_it() {
        let e = env();
        let owner = UserId::new();
        let a = e.conn(member(UserId::new()));
        assert_eq!(
            e.hello(&a, &[("w1", "activity:WG-1"), ("w2", "activity:WG-2")]),
            START
        );
        e.hub.deliver_activity(&naming(
            notice("n1", "WG-1", false, AclSnapshot::org()),
            "GD-1",
            GADGETS,
        ));
        e.hub.deliver_activity(&naming(
            notice("n2", "WG-2", false, AclSnapshot::org()),
            "GD-2",
            GADGETS,
        ));
        e.hub.dispatch(&e.acl_changed(101, "GD-1", only(&owner)));
        e.hub.finish_replay(a.id(), Vec::new()).expect("releases");
        assert_eq!(
            out(&a),
            [
                "notify w2 activity.entry.created WG-2",
                "resync graph_changed *"
            ]
        );
    }

    #[test]
    fn a_swap_that_loses_a_named_entitys_module_removes_the_queued_notice() {
        let e = env();
        let user = UserId::new();
        let a = e.conn(member(user));
        e.sub(&a, &[("w", "activity:WG-1")]);
        e.hub.deliver_activity(&naming(
            notice("n1", "WG-1", false, AclSnapshot::org()),
            "GD-1",
            GADGETS,
        ));
        e.hub
            .swap_principal(a.id(), Arc::new(widgets_token(user)), vec![])
            .expect("swaps");
        assert_eq!(out(&a), ["resync graph_changed *"]);
    }

    #[test]
    fn an_acl_change_that_hides_the_ref_purges_and_resyncs_scoped_then_unscoped() {
        let e = env();
        let owner = UserId::new();
        let a = e.conn(member(UserId::new()));
        let b = e.conn(member(UserId::new()));
        e.sub(
            &a,
            &[
                ("s1", "entity:WG-1"),
                ("s2", "collection:widgets"),
                ("s3", "activity:WG-1"),
            ],
        );
        e.sub(&b, &[("c", "collection:widgets")]);
        e.hub.dispatch(&e.upd(101, "WG-1"));
        e.hub.dispatch(&e.upd(102, "WG-2"));
        e.hub
            .deliver_activity(&notice("n1", "WG-1", false, AclSnapshot::org()));
        e.hub.dispatch(&e.link(
            103,
            "graph.link.created",
            "WG-2",
            "WG-1",
            AclSnapshot::org(),
        ));
        e.hub.dispatch(&e.acl_changed(104, "WG-1", only(&owner)));
        // `a` can no longer see WG-1: the queued frames about it are gone, only its entity
        // subscription is named in the quarantine, then one unscoped resync
        assert_eq!(
            out(&a),
            [
                "change WG-2 #102 updated [s2]",
                "resync graph_changed [s2]",
                "resync acl_changed [s1]",
                "resync graph_changed *",
            ]
        );
        // `b` holds no entity subscription: no scoped resync
        assert_eq!(
            out(&b),
            [
                "change WG-2 #102 updated [c]",
                "resync graph_changed [c]",
                "resync graph_changed *",
            ]
        );
    }

    #[test]
    fn an_acl_change_that_leaves_the_ref_visible_only_resyncs_unscoped() {
        let e = env();
        let owner = UserId::new();
        let a = e.conn(member(UserId::new()));
        e.sub(
            &a,
            &[
                ("s1", "entity:WG-1"),
                ("s2", "collection:widgets"),
                ("s3", "activity:WG-1"),
            ],
        );
        e.hub.dispatch(&e.upd(101, "WG-1"));
        e.hub
            .deliver_activity(&notice("n1", "WG-1", false, AclSnapshot::org()));
        e.hub
            .dispatch(&e.acl_changed(102, "WG-1", AclSnapshot::org()));
        assert_eq!(
            out(&a),
            [
                "change WG-1 #101 updated [s1,s2]",
                "notify s3 activity.entry.created WG-1",
                "resync graph_changed *",
            ],
            "nothing is purged, no change frame, no forbidden"
        );
        // the subscriptions stay: a later item under a restrictive snapshot is not delivered,
        // one under a snapshot that admits the viewer is, on the same subscriptions
        e.hub.dispatch(&e.acl_changed(103, "WG-1", only(&owner)));
        let _ = out(&a);
        e.hub.dispatch(&e.upd_acl(104, "WG-1", only(&owner)));
        assert!(out(&a).is_empty());
        e.hub.dispatch(&e.upd(105, "WG-1"));
        assert_eq!(out(&a), ["change WG-1 #105 updated [s1,s2]"]);
    }

    #[test]
    fn no_unscoped_acl_changed_resync_is_ever_produced() {
        let e = env();
        let owner = UserId::new();
        let a = e.conn(member(UserId::new()));
        e.sub(&a, &[("s1", "entity:WG-1")]);
        for (n, acl) in [only(&owner), AclSnapshot::org(), only(&owner)]
            .into_iter()
            .enumerate()
        {
            e.hub.dispatch(&e.acl_changed(101 + n as u64, "WG-1", acl));
        }
        let frames = out(&a);
        assert!(
            !frames.iter().any(|f| f == "resync acl_changed *"),
            "{frames:?}"
        );
        assert!(
            !frames
                .iter()
                .any(|f| f.starts_with("change") || f.starts_with("error"))
        );
    }

    #[test]
    fn holding_buffers_frames_and_the_purge_reaches_the_held_ones() {
        let e = env();
        let owner = UserId::new();
        let a = e.conn(member(UserId::new()));
        assert_eq!(
            e.hello(&a, &[("s1", "entity:WG-1"), ("s2", "collection:widgets")]),
            START
        );
        a.push_direct(QueuedFrame::plain(ServerFrame::Pong))
            .expect("direct");
        e.hub.dispatch(&e.upd(101, "WG-1"));
        e.hub.dispatch(&e.upd(102, "WG-2"));
        assert_eq!(out(&a), ["pong"], "only direct frames flow while holding");
        e.hub.dispatch(&e.acl_changed(103, "WG-1", only(&owner)));
        let replay = vec![
            QueuedFrame::change(e.upd(90, "WG-1"), vec!["s1".into(), "s2".into()]),
            QueuedFrame::change(e.upd(91, "WG-2"), vec!["s2".into()]),
        ];
        e.hub.finish_replay(a.id(), replay).expect("releases");
        // the replayed WG-1 frame is re-judged against the snapshot recorded while holding;
        // the held WG-1 frame was purged; replay comes before held
        assert_eq!(
            out(&a),
            [
                "change WG-2 #91 updated [s2]",
                "change WG-2 #102 updated [s2]",
                "resync acl_changed [s1]",
                "resync graph_changed *",
            ]
        );
        e.hub.dispatch(&e.upd(104, "WG-2"));
        assert_eq!(
            out(&a),
            ["change WG-2 #104 updated [s2]"],
            "live after the release"
        );
    }

    #[test]
    fn a_replay_discarded_by_a_feed_gap_is_dropped() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.hello(&a, &[("s", "collection:widgets")]);
        e.hub.dispatch(&e.upd(101, "WG-1"));
        e.hub.dispatch_gap();
        e.hub
            .finish_replay(
                a.id(),
                vec![QueuedFrame::change(e.upd(90, "WG-1"), vec!["s".into()])],
            )
            .expect("releases");
        assert_eq!(out(&a), ["resync graph_changed *"]);
        e.hub.dispatch(&e.upd(102, "WG-1"));
        assert_eq!(out(&a), ["change WG-1 #102 updated [s]"]);
    }

    #[test]
    fn a_feed_gap_purges_queued_changes_and_notifies_everywhere() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.sub(
            &a,
            &[
                ("s", "collection:widgets"),
                ("u", "user:me"),
                ("h", "activity:home"),
            ],
        );
        e.hub.dispatch(&e.upd(101, "WG-1"));
        e.hub
            .deliver_user(a.user_id(), &UserNotice::new("inbox.item.created"));
        e.hub
            .deliver_activity(&notice("n", "WG-1", true, AclSnapshot::org()));
        a.push_direct(QueuedFrame::plain(ServerFrame::Pong))
            .expect("fits");
        e.hub.dispatch_gap();
        assert_eq!(out(&a), ["pong", "resync graph_changed *"]);
    }

    #[test]
    fn a_visible_merge_resyncs_then_sends_the_merged_change_and_a_hidden_merge_names_no_winner() {
        let e = env();
        let owner = UserId::new();
        let viewer = e.conn(member(UserId::new()));
        let owner_conn = e.conn(member(owner));
        for c in [&viewer, &owner_conn] {
            e.sub(
                c,
                &[
                    ("e", "entity:WG-1"),
                    ("c", "collection:widgets"),
                    ("l", "links:WG-1"),
                ],
            );
        }
        e.hub
            .dispatch(&e.merged(101, "WG-1", "WG-2", AclSnapshot::org()));
        for c in [&viewer, &owner_conn] {
            assert_eq!(
                out(c),
                ["resync graph_changed *", "change WG-1 #101 merged [c,e]"]
            );
        }
        // the merge snapshot (a conjunction with a restricted winner) hides it from the viewer
        e.hub.dispatch(&e.merged(102, "WG-1", "WG-3", only(&owner)));
        assert_eq!(out(&viewer), ["resync graph_changed *"]);
        let seen = out(&owner_conn);
        assert_eq!(
            seen,
            ["resync graph_changed *", "change WG-1 #102 merged [c,e]"]
        );
        // no frame of the viewer names the winner
        e.hub.dispatch(&e.merged(103, "WG-1", "WG-9", only(&owner)));
        let texts: Vec<String> = viewer.drain().iter().map(|f| f.text().to_owned()).collect();
        assert!(!texts.iter().any(|t| t.contains("WG-9")), "{texts:?}");
    }

    #[test]
    fn deletes_and_restores_resync_before_the_change_for_viewers_who_see_the_entity_exist() {
        let e = env();
        let owner = UserId::new();
        let viewer = e.conn(member(UserId::new()));
        let stranger = e.conn(member(UserId::new()));
        let classless = e.conn(member(UserId::new()));
        for c in [&viewer, &stranger, &classless] {
            e.sub(c, &[("e", "entity:WG-1"), ("l", "links:WG-1")]);
        }
        for (seq, ty) in [(101, "fx.widget.deleted"), (102, "fx.widget.restored")] {
            let op = ty.rsplit('.').next().expect("verb");
            e.hub
                .dispatch(&e.item(seq, ty, "WG-1", Value::Null, AclSnapshot::org()));
            assert_eq!(
                out(&viewer),
                [
                    "resync graph_changed *".to_owned(),
                    format!("change WG-1 #{seq} {op} [e]")
                ]
            );
            let _ = out(&stranger);
            let _ = out(&classless);
        }
        // restricted to the owner: the others cannot see it exist, so they get nothing
        e.hub
            .dispatch(&e.item(103, "fx.widget.deleted", "WG-1", Value::Null, only(&owner)));
        assert!(out(&viewer).is_empty() && out(&stranger).is_empty());
        // a data class the viewer lacks: it exists for them, its content is hidden
        let classed = AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            data_class: Some("revenue".to_owned()),
            ..AclSnapshot::org()
        };
        e.hub
            .dispatch(&e.item(104, "fx.widget.restored", "WG-1", Value::Null, classed));
        assert_eq!(out(&classless), ["resync graph_changed *"]);
    }

    #[test]
    fn hidden_links_still_resync_the_subscriptions_the_viewer_holds() {
        let e = env();
        let u = UserId::new();
        let hidden = AclSnapshot::conjunction(&AclSnapshot::org(), &only(&u));
        let a = e.conn(member(u));
        e.sub(
            &a,
            &[
                ("c1", "collection:widgets"),
                ("c2", "collection:gadgets"),
                ("l1", "links:WG-1"),
                ("l2", "links:GD-1"),
                ("e", "entity:WG-1"),
            ],
        );
        let bare = e.conn(member(UserId::new()));
        e.sub(&bare, &[("e", "entity:WG-1")]);
        e.hub
            .dispatch(&e.link(101, "graph.link.created", "WG-1", "GD-1", hidden));
        assert_eq!(
            out(&a),
            ["resync graph_changed [c1,c2,l1,l2]"],
            "and no link change frame"
        );
        assert!(out(&bare).is_empty(), "nothing to name, nothing sent");
    }

    #[test]
    fn a_visible_link_resyncs_the_collections_before_its_change_frame() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.sub(
            &a,
            &[
                ("c1", "collection:widgets"),
                ("c2", "collection:gadgets"),
                ("l1", "links:WG-1"),
                ("l2", "links:GD-1"),
            ],
        );
        e.hub.dispatch(&e.link(
            101,
            "graph.link.created",
            "WG-1",
            "GD-1",
            AclSnapshot::org(),
        ));
        assert_eq!(
            out(&a),
            [
                "resync graph_changed [c1,c2]",
                "change WG-1 #101 created [l1,l2]"
            ]
        );
        // an identical resync that is still queued is not queued twice
        e.hub.dispatch(&e.link(
            102,
            "graph.link.created",
            "WG-1",
            "GD-1",
            AclSnapshot::org(),
        ));
        e.hub.dispatch(&e.link(
            103,
            "graph.link.deleted",
            "WG-1",
            "GD-1",
            AclSnapshot::org(),
        ));
        assert_eq!(
            out(&a),
            [
                "resync graph_changed [c1,c2]",
                "change WG-1 #102 created [l1,l2]",
                "change WG-1 #103 deleted [l1,l2]",
            ]
        );
    }

    // ---- principal swap, notices, loss ---------------------------------------------------------

    #[test]
    fn a_swapped_principal_rechecks_queued_frames_and_refuses_subscriptions() {
        let e = env();
        let user = UserId::new();
        let rich = with_classes(member(user), DataClassSet::ALL);
        let a = e.conn(rich);
        e.sub(
            &a,
            &[
                ("s1", "collection:widgets"),
                ("s2", "entity:WG-1"),
                ("s3", "activity:home"),
                ("s4", "user:me"),
            ],
        );
        let revenue = AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            data_class: Some("revenue".to_owned()),
            ..AclSnapshot::org()
        };
        e.hub.dispatch(&e.upd_acl(101, "WG-1", revenue.clone()));
        e.hub.dispatch(&e.upd(102, "WG-2"));
        e.hub
            .deliver_activity(&notice("n1", "WG-1", true, revenue.clone()));
        e.hub
            .deliver_activity(&notice("n2", "WG-2", true, AclSnapshot::org()));
        e.hub
            .swap_principal(a.id(), Arc::new(member(user)), vec!["s2".to_owned()])
            .expect("swaps");
        assert_eq!(
            out(&a),
            [
                "change WG-2 #102 updated [s1]",
                "notify s3 activity.entry.created WG-2",
                "error s2 forbidden",
                "resync graph_changed *",
                "notify s4 identity.grant.changed -",
            ]
        );
        // later items are judged with the new principal, and the refused sub is gone
        e.hub.dispatch(&e.upd_acl(103, "WG-1", revenue));
        assert!(out(&a).is_empty());
        e.hub.dispatch(&e.upd(104, "WG-1"));
        assert_eq!(out(&a), ["change WG-1 #104 updated [s1]"]);
    }

    #[test]
    fn a_swap_rechecks_held_frames_too() {
        let e = env();
        let user = UserId::new();
        let a = e.conn(with_classes(member(user), DataClassSet::ALL));
        e.hello(&a, &[("s", "collection:widgets")]);
        let revenue = AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            data_class: Some("revenue".to_owned()),
            ..AclSnapshot::org()
        };
        e.hub.dispatch(&e.upd_acl(101, "WG-1", revenue));
        e.hub.dispatch(&e.upd(102, "WG-2"));
        e.hub
            .swap_principal(a.id(), Arc::new(member(user)), vec![])
            .expect("swaps");
        e.hub.finish_replay(a.id(), vec![]).expect("releases");
        assert_eq!(
            out(&a),
            ["change WG-2 #102 updated [s]", "resync graph_changed *"]
        );
    }

    #[test]
    fn user_notices_reach_only_that_users_user_me_subscriptions() {
        let e = env();
        let u1 = UserId::new();
        let a1 = e.conn(member(u1));
        let a2 = e.conn(member(u1));
        let b = e.conn(member(UserId::new()));
        e.sub(&a1, &[("u", "user:me"), ("x", "entity:WG-1")]);
        e.sub(&a2, &[("u2", "user:me"), ("u3", "user:me")]);
        e.sub(&b, &[("u", "user:me")]);
        e.hub.deliver_user(
            u1,
            &UserNotice::new("inbox.item.created").about("WG-1", "i1", AclSnapshot::org()),
        );
        assert_eq!(out(&a1), ["notify u inbox.item.created WG-1"]);
        assert_eq!(
            out(&a2),
            [
                "notify u2 inbox.item.created WG-1",
                "notify u3 inbox.item.created WG-1"
            ]
        );
        assert!(out(&b).is_empty());
    }

    #[test]
    fn a_user_notice_without_an_acl_is_kind_only_for_every_connection() {
        let e = env();
        let user = UserId::new();
        let open = e.conn(member(user));
        let scoped = e.conn(widgets_token(user));
        e.sub(&open, &[("u", "user:me")]);
        e.sub(&scoped, &[("u", "user:me")]);
        e.hub.deliver_user(
            user,
            &UserNotice {
                kind: "inbox.item.created".into(),
                reference: Some("GD-1".into()),
                id: Some("i1".into()),
                acl: None,
                entity_id: None,
            },
        );
        assert_eq!(out(&open), ["notify u inbox.item.created -"]);
        assert_eq!(out(&scoped), ["notify u inbox.item.created -"]);
    }

    #[test]
    fn a_user_notice_names_its_ref_only_to_connections_that_may_see_it() {
        let e = env();
        let user = UserId::new();
        let open = e.conn(member(user));
        let scoped = e.conn(widgets_token(user));
        e.sub(&open, &[("u", "user:me")]);
        e.sub(&scoped, &[("u", "user:me")]);
        // GD-1 belongs to the module the token cannot read; WG-1 to the one it can
        e.hub.deliver_user(
            user,
            &UserNotice::new("inbox.item.created").about("GD-1", "i1", AclSnapshot::org()),
        );
        assert_eq!(out(&open), ["notify u inbox.item.created GD-1"]);
        assert_eq!(out(&scoped), ["notify u inbox.item.created -"]);
        e.hub.deliver_user(
            user,
            &UserNotice::new("inbox.item.created").about("WG-1", "i2", AclSnapshot::org()),
        );
        assert_eq!(out(&open), ["notify u inbox.item.created WG-1"]);
        assert_eq!(out(&scoped), ["notify u inbox.item.created WG-1"]);
    }

    #[test]
    fn a_swap_that_narrows_scopes_downgrades_a_queued_user_notice_to_kind_only() {
        let e = env();
        let user = UserId::new();
        let a = e.conn(member(user));
        e.sub(&a, &[("u", "user:me")]);
        e.hub.deliver_user(
            user,
            &UserNotice::new("inbox.item.created").about("GD-1", "i1", AclSnapshot::org()),
        );
        e.hub
            .swap_principal(a.id(), Arc::new(widgets_token(user)), vec![])
            .expect("swaps");
        assert_eq!(
            out(&a),
            [
                "notify u inbox.item.created -",
                "resync graph_changed *",
                "notify u identity.grant.changed -"
            ]
        );
    }

    #[test]
    fn activity_notices_are_judged_by_the_entrys_own_snapshot_and_the_current_principal() {
        let e = env();
        let owner = UserId::new();
        let a = e.conn(member(UserId::new()));
        let o = e.conn(member(owner));
        let t = e.conn(widgets_token(UserId::new()));
        let gt = e.conn(widgets_token(UserId::new()));
        for c in [&a, &o, &t, &gt] {
            e.sub(
                c,
                &[
                    ("h", "activity:home"),
                    ("w", "activity:WG-1"),
                    ("g", "activity:GD-1"),
                ],
            );
        }
        // not notable: only the entity's own subscription
        e.hub
            .deliver_activity(&notice("n1", "WG-1", false, AclSnapshot::org()));
        assert_eq!(out(&a), ["notify w activity.entry.created WG-1"]);
        // notable: the home subscription too
        e.hub
            .deliver_activity(&notice("n2", "WG-1", true, AclSnapshot::org()));
        assert_eq!(
            out(&a),
            [
                "notify h activity.entry.created WG-1",
                "notify w activity.entry.created WG-1"
            ]
        );
        // a restricted entry is not sent to others
        e.hub
            .deliver_activity(&notice("n3", "WG-1", true, only(&owner)));
        assert!(out(&a).is_empty());
        assert_eq!(out(&o).len(), 1 + 2 + 2, "the owner got all three entries");
        // a token without the subject module's read scope does not receive it
        e.hub
            .deliver_activity(&notice("n4", "GD-1", true, AclSnapshot::org()));
        assert_eq!(
            out(&a),
            [
                "notify g activity.entry.created GD-1",
                "notify h activity.entry.created GD-1"
            ]
        );
        assert_eq!(
            out(&t),
            [
                "notify w activity.entry.created WG-1",
                "notify h activity.entry.created WG-1",
                "notify w activity.entry.created WG-1",
            ],
            "the widgets token got the two widget entries it may see and not the gadget one"
        );
        let _ = out(&gt);
    }

    #[test]
    fn a_discontinuity_names_exactly_the_user_and_activity_subscriptions() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        let b = e.conn(member(UserId::new()));
        e.sub(
            &a,
            &[
                ("s1", "user:me"),
                ("s2", "activity:home"),
                ("s3", "activity:WG-1"),
                ("s4", "entity:WG-1"),
                ("s5", "collection:widgets"),
            ],
        );
        e.sub(&b, &[("s4", "entity:WG-1")]);
        e.hub.discontinuity();
        assert_eq!(out(&a), ["resync notify_lost [s1,s2,s3]"]);
        assert!(
            out(&b).is_empty(),
            "nothing to a connection without such subscriptions"
        );
        e.hub.discontinuity();
        e.hub.discontinuity();
        assert_eq!(
            out(&a),
            ["resync notify_lost [s1,s2,s3]"],
            "identical resyncs are not queued twice"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn identity_items_sweep_at_most_once_per_second_and_are_never_fanned_out() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.sub(&a, &[("s", "collection:widgets"), ("e", "entity:ZZ-1")]);
        let rx = e.hub.sweep_signal();
        assert_eq!(*rx.borrow(), 0);
        let ident = |seq| {
            e.item(
                seq,
                "identity.session.revoked",
                "ZZ-1",
                Value::Null,
                AclSnapshot::org(),
            )
        };
        e.hub.dispatch(&ident(101));
        assert_eq!(*rx.borrow(), 1, "the first one sweeps at once");
        e.hub.dispatch(&ident(102));
        e.hub.dispatch(&ident(103));
        assert_eq!(*rx.borrow(), 1, "within the second: no more sweeps yet");
        e.hub.tick();
        assert_eq!(*rx.borrow(), 1);
        tokio::time::advance(Duration::from_millis(1_001)).await;
        e.hub.tick();
        assert_eq!(
            *rx.borrow(),
            2,
            "the held-back sweeps run once, a second later"
        );
        e.hub.tick();
        assert_eq!(*rx.borrow(), 2);
        tokio::time::advance(Duration::from_secs(5)).await;
        e.hub.dispatch(&ident(104));
        assert_eq!(*rx.borrow(), 3);
        assert!(out(&a).is_empty(), "never fanned out");
        assert_eq!(e.hub.position(), 104, "but they advance the position");
    }

    /// Records each call with the number of sweeps signalled so far.
    struct Recording {
        sweeps: watch::Receiver<u64>,
        calls: std::sync::Mutex<Vec<(String, String, u64)>>,
    }

    impl IdentityHook for Recording {
        fn evict(&self, event_type: &str, subject: &str) {
            let seen = *self.sweeps.borrow();
            self.calls
                .lock()
                .unwrap()
                .push((event_type.to_owned(), subject.to_owned(), seen));
        }
    }

    fn hooked() -> (Env, Arc<Recording>) {
        let reg = Arc::new(registry());
        let hub = WsHub::new(Arc::clone(&reg), HubConfig::default(), START);
        let hook = Arc::new(Recording {
            sweeps: hub.sweep_signal(),
            calls: std::sync::Mutex::default(),
        });
        let hub = hub.with_identity_hook(hook.clone());
        (Env { hub, reg }, hook)
    }

    #[tokio::test(start_paused = true)]
    async fn the_identity_hook_runs_once_per_identity_item_and_before_its_sweep() {
        let (e, hook) = hooked();
        let rx = e.hub.sweep_signal();
        let ident = |seq, kind: &str, subject: &str| {
            e.item(seq, kind, subject, Value::Null, AclSnapshot::org())
        };
        e.hub
            .dispatch(&ident(101, "identity.user.role_changed", "ZZ-1"));
        assert_eq!(*rx.borrow(), 1, "the item swept");
        // Two more within the second: the sweep is held back, but each still evicts, before the
        // sweep that follows it.
        e.hub
            .dispatch(&ident(102, "identity.grant.changed", "ZZ-2"));
        e.hub
            .dispatch(&ident(103, "identity.agents.frozen", "ZZ-3"));
        assert_eq!(*rx.borrow(), 1);
        tokio::time::advance(Duration::from_millis(1_001)).await;
        e.hub.tick();
        assert_eq!(*rx.borrow(), 2);

        let calls = hook.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [
                (
                    "identity.user.role_changed".to_owned(),
                    "ZZ-1".to_owned(),
                    0
                ),
                ("identity.grant.changed".to_owned(), "ZZ-2".to_owned(), 1),
                ("identity.agents.frozen".to_owned(), "ZZ-3".to_owned(), 1),
            ],
            "one call per item; the first saw no sweep yet, the others came before the held-back one"
        );

        // Items that are not identity items, and items at or below the position, never call it.
        e.hub.dispatch(&e.upd(104, "WG-1"));
        e.hub
            .dispatch(&ident(103, "identity.user.provisioned", "ZZ-4"));
        assert_eq!(hook.calls.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_queue_that_overflows_closes_the_connection_with_4008_and_others_are_unaffected() {
        let e = env_with(HubConfig {
            queue: QueueLimits {
                frames: 3,
                ..QueueLimits::default()
            },
            ..HubConfig::default()
        });
        let slow = e.conn(member(UserId::new()));
        let fast = e.conn(member(UserId::new()));
        e.sub(&slow, &[("s", "collection:widgets")]);
        e.sub(&fast, &[("s", "collection:widgets")]);
        for n in 1..=4 {
            e.hub.dispatch(&e.upd(100 + n, &format!("WG-{n}")));
            let _ = out(&fast);
        }
        assert_eq!(slow.close_code(), Some(CloseCode::SlowConsumer));
        assert_eq!(fast.close_code(), None);
        assert!(matches!(
            slow.next().await,
            Outbound::Close(CloseCode::SlowConsumer)
        ));
        assert_eq!(e.hub.stats().slow_consumer_closes, 1);
        e.hub.dispatch(&e.upd(105, "WG-5"));
        assert_eq!(out(&fast).len(), 1);
        assert_eq!(e.hub.stats().slow_consumer_closes, 1, "counted once");
    }

    #[tokio::test]
    async fn the_writer_is_woken_by_a_dispatch() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        e.sub(&a, &[("s", "collection:widgets")]);
        let waiter = tokio::spawn({
            let a = a.clone();
            async move { a.next().await }
        });
        tokio::task::yield_now().await;
        e.hub.dispatch(&e.upd(101, "WG-1"));
        let got = tokio::time::timeout(Duration::from_secs(1), waiter)
            .await
            .expect("woken")
            .expect("joins");
        assert!(matches!(got, Outbound::Frame(f) if d(&f) == "change WG-1 #101 updated [s]"));
    }

    #[test]
    fn the_tick_closes_a_queue_that_stays_full() {
        let e = env_with(HubConfig {
            queue: QueueLimits {
                frames: 2,
                full_close: Duration::from_millis(0),
                ..QueueLimits::default()
            },
            ..HubConfig::default()
        });
        let a = e.conn(member(UserId::new()));
        e.sub(&a, &[("s", "collection:widgets")]);
        e.hub.dispatch(&e.upd(101, "WG-1"));
        e.hub.dispatch(&e.upd(102, "WG-2"));
        assert_eq!(a.close_code(), None);
        std::thread::sleep(Duration::from_millis(5));
        e.hub.tick();
        assert_eq!(a.close_code(), Some(CloseCode::SlowConsumer));
    }

    // ---- the ordering property --------------------------------------------------------------------

    #[derive(Debug, Clone)]
    enum Step {
        Update(usize),
        Link(usize, usize),
        Hide(usize),
        Open(usize),
        Delete(usize),
        Restore(usize),
        Merge(usize, usize),
    }

    const REFS: [&str; 4] = ["WG-1", "WG-2", "GD-1", "GD-2"];

    fn step() -> impl Strategy<Value = Step> {
        prop_oneof![
            4 => (0usize..4).prop_map(Step::Update),
            3 => (0usize..4, 0usize..4).prop_map(|(a, b)| Step::Link(a, b)),
            2 => (0usize..4).prop_map(Step::Hide),
            2 => (0usize..4).prop_map(Step::Open),
            1 => (0usize..4).prop_map(Step::Delete),
            1 => (0usize..4).prop_map(Step::Restore),
            1 => (0usize..4, 0usize..4).prop_map(|(a, b)| Step::Merge(a, b)),
        ]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(200))]

        #[test]
        fn every_resync_of_item_n_is_popped_before_any_change_with_feed_seq_at_least_n(
            steps in prop::collection::vec((step(), any::<bool>()), 1..30)
        ) {
            let owner = UserId::new();
            let e = env_with(HubConfig {
                queue: QueueLimits { frames: 40, ..QueueLimits::default() },
                ..HubConfig::default()
            });
            let principal = Arc::new(member(UserId::new()));
            let c = e.hub.connect(Arc::clone(&principal));
            let table: Vec<(&str, &str)> = vec![
                ("e1", "entity:WG-1"), ("e2", "entity:WG-2"), ("e3", "entity:GD-1"),
                ("c1", "collection:widgets"), ("c2", "collection:gadgets"),
                ("l1", "links:WG-1"), ("l2", "links:GD-1"),
            ];
            e.sub(&c, &table);
            let subs: std::collections::HashMap<String, Topic> = table
                .iter()
                .map(|(i, t)| ((*i).to_owned(), Topic::parse(t).expect("topic")))
                .collect();
            let view = ConnView { principal: &principal, subs: &subs, acl_overrides: None };
            let mut log: Vec<QueuedFrame> = Vec::new();
            let mut at: Vec<(u64, usize, Vec<QueuedFrame>)> = Vec::new();
            for (n, (st, pop)) in steps.iter().enumerate() {
                let seq = START + 1 + n as u64;
                let org = AclSnapshot::org();
                let item = match st {
                    Step::Update(i) => e.upd(seq, REFS[*i]),
                    Step::Link(a, b) => e.link(seq, "graph.link.created", REFS[*a], REFS[*b], org),
                    Step::Hide(i) => e.acl_changed(seq, REFS[*i], only(&owner)),
                    Step::Open(i) => e.acl_changed(seq, REFS[*i], org),
                    Step::Delete(i) => e.item(seq, "fx.widget.deleted", REFS[*i], Value::Null, org),
                    Step::Restore(i) => e.item(seq, "fx.widget.restored", REFS[*i], Value::Null, org),
                    Step::Merge(a, b) => e.merged(seq, REFS[*a], REFS[*b], org),
                };
                let derived: Vec<QueuedFrame> = derive_frames(&item, &view)
                    .frames
                    .into_iter()
                    .filter(|f| matches!(f.frame(), ServerFrame::Resync { .. }))
                    .collect();
                at.push((seq, log.len(), derived));
                e.hub.dispatch(&item);
                if *pop {
                    log.extend(c.try_pop());
                }
            }
            prop_assume!(c.close_code().is_none());
            log.extend(c.drain());
            for (seq, from, resyncs) in &at {
                let first_change = log.iter().position(|f| f.feed_seq().is_some_and(|s| s >= *seq));
                for rs in resyncs {
                    let idx = log
                        .iter()
                        .enumerate()
                        .position(|(i, f)| i >= *from && f.frame() == rs.frame());
                    prop_assert!(idx.is_some(), "resync {} of item {} was never popped", d(rs), seq);
                    if let (Some(i), Some(c)) = (idx, first_change) {
                        prop_assert!(i < c, "resync {} of item {} popped after a change with seq >= it", d(rs), seq);
                    }
                }
            }
            // and the changes themselves stay in feed_seq order
            let seqs: Vec<u64> = log.iter().filter_map(QueuedFrame::feed_seq).collect();
            prop_assert!(seqs.windows(2).all(|w| w[0] < w[1]), "{:?}", seqs);
        }
    }

    // ---- connection support (T11) -----------------------------------------------------------

    #[test]
    fn the_per_user_connection_cap_is_checked_atomically_with_the_connect() {
        let e = env();
        let user = UserId::new();
        let first = e.hub.try_connect(Arc::new(member(user)), 2).expect("first");
        let _second = e
            .hub
            .try_connect(Arc::new(member(user)), 2)
            .expect("second");
        assert_eq!(
            e.hub.try_connect(Arc::new(member(user)), 2).err(),
            Some(HubError::TooManyConnections)
        );
        assert!(
            e.hub
                .try_connect(Arc::new(member(UserId::new())), 2)
                .is_ok(),
            "another user is unaffected"
        );
        assert_eq!(
            e.hub.stats().connections,
            3,
            "the refused one is not registered"
        );
        e.hub.disconnect(first.id());
        assert!(
            e.hub.try_connect(Arc::new(member(user)), 2).is_ok(),
            "a slot frees on disconnect"
        );
    }

    #[tokio::test]
    async fn a_requested_close_wins_over_queued_frames_and_the_first_code_wins() {
        let e = env();
        let a = e.conn(member(UserId::new()));
        a.push_direct(QueuedFrame::plain(ServerFrame::Pong))
            .expect("pushes");
        a.request_close(CloseCode::AuthEnded);
        a.request_close(CloseCode::TryAgainLater);
        assert_eq!(a.close_code(), Some(CloseCode::AuthEnded));
        assert!(matches!(
            a.next().await,
            Outbound::Close(CloseCode::AuthEnded)
        ));
        assert_eq!(e.hub.stats().slow_consumer_closes, 0);
        let b = e.conn(member(UserId::new()));
        b.request_close(CloseCode::SlowConsumer);
        assert_eq!(e.hub.stats().slow_consumer_closes, 1);
    }

    #[test]
    fn set_principal_swaps_the_filter_without_enqueuing_anything() {
        let e = env();
        let user = UserId::new();
        let a = e.conn(guest(user));
        e.sub(&a, &[("s", "collection:widgets")]);
        e.hub.dispatch(&e.upd(101, "WG-1"));
        assert!(out(&a).is_empty(), "a guest does not see org events");
        e.hub
            .set_principal(a.id(), Arc::new(member(user)))
            .expect("sets");
        assert!(out(&a).is_empty(), "no resync or other frame");
        e.hub.dispatch(&e.upd(102, "WG-1"));
        assert_eq!(out(&a), ["change WG-1 #102 updated [s]"]);
        e.hub.disconnect(a.id());
        assert_eq!(
            e.hub.set_principal(a.id(), Arc::new(member(user))),
            Err(HubError::UnknownConnection)
        );
    }
}
