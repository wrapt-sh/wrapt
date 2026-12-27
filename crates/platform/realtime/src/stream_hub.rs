//! The receiving side of channel streams (AG6a G1): which connection watches which channel,
//! ordered delivery, replay and head reconciliation.
//!
//! One task ("channel actor") owns each channel that has local subscribers, so everything for
//! one channel happens in order without locks: subscriptions, live chunks from the
//! broadcaster, the replay of a new subscription (live chunks that arrive meanwhile wait in the
//! actor's mailbox, which is the buffer of ADR-0005 "subscribe live first, then replay"), and
//! the reconciliation against [`StreamSource::head`] every [`StreamOptions::reconcile_interval`].
//!
//! A persisted subscription keeps `next`, the offset it expects. A live chunk below `next` is a
//! duplicate and dropped, at `next` it is delivered, above `next` it waits in `held` while the
//! source is asked for the missing range; the held chunks follow the replay. So delivery is
//! strictly in offset order, without duplicates, and a chunk that was committed but whose
//! notification never arrived is found by the head check.
//!
//! # Bounds
//!
//! Nothing here grows without limit, and the producer (the broadcaster's fan-in) never waits.
//!
//! * The data mailbox of a channel is bounded ([`StreamOptions::mailbox`]); `Sub`, `Unsub` and
//!   `Disconnect` use a separate ordered queue that is served first and is never dropped (each is
//!   caused by a client frame, so the connection limits bound its rate).
//! * A subscription keeps at most [`StreamOptions::held_per_sub`] chunks above a hole. Beyond that
//!   it drops them all and becomes *lossy* (holds nothing) until its replay next catches up
//!   with the source, which reads the dropped chunks again.
//! * Mailbox and held chunks together are capped by [`StreamOptions::buffered_total`]; each owns
//!   one budget slot that is freed when the chunk is dropped.
//! * When the mailbox is full or the budget is spent, the chunk is dropped and the channel
//!   enters *drop mode*: every later chunk is dropped too, until the actor has drained the
//!   mailbox and handled the loss. A persisted subscription is then replayed from its `next`;
//!   an ephemeral one gets one `gap` for the dropped offsets. So nothing admitted after a loss
//!   can overtake the repair, and nothing is lost silently.
//! * A feed change of the subject is a `Recheck` marker in the data mailbox itself (at most one
//!   queued), so a chunk queued after the change is never delivered before the re-check. A marker
//!   that does not fit is owed: the channel enters drop mode and the re-check runs before it
//!   leaves it. A broadcaster discontinuity is only a flag.
//! * The actor works in steps. Each turn serves control, then the data already queued, then takes
//!   one step that awaits at most one external call. The four kinds of step are taken in
//!   rotation, so a slow one cannot starve the others: the re-check of a subscription flagged
//!   by a feed change (one authorizer call), the retry of a suspended subscription (the same
//!   call; the tick asks for it), the head check the reconcile tick asked for, and, for one
//!   dirty subscription chosen round-robin, the head call that positions it or one replay page.
//!   Only a re-check after a feed change is a barrier: while any subscription waits for one, no
//!   data is delivered and that subscription gets no replay. A retry blocks nobody, since
//!   nothing is delivered to a suspended subscription. So a replay never holds the channel for
//!   more than one call, and control and live chunks are served between pages. A failed source call marks the subscription *stalled* until the next
//!   reconcile tick.
//! * A replay pushes a chunk only while the subscriber's outbound queue is at most half full
//!   ([`StreamOptions::replay_pace`]); otherwise the subscription is *paced*: the rest of the
//!   page is dropped, read again later from `next`, and a timer retries. So a replay larger than
//!   the queue arrives whole instead of overflowing it (live chunks still close a slow
//!   connection with 4008).
//! * The last value of ephemeral channels is remembered for at most `LAST_VALUES_CAP` channels.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::{Notify, mpsc, oneshot};
use tokio::time::{Instant, MissedTickBehavior, interval_at, timeout};
use wrapt_core::Ctx;
use wrapt_core::time::Clock;

use crate::authorize::AuthorizeMode;
use crate::hub::{ConnId, SubId, WsHub};
use crate::outbound::QueuedFrame;
use crate::protocol::{ErrorCode, ServerFrame};
use crate::streams::{
    ChannelTopic, Chunk, Payload, StreamError, StreamMode, StreamRegistry, StreamSource,
};

/// How many channels' last ephemeral value the hub remembers.
const LAST_VALUES_CAP: usize = 4_096;

/// Tuning of the receiving side.
#[derive(Debug, Clone, Copy)]
pub struct StreamOptions {
    /// How often a channel with subscribers compares what it delivered with the source's head.
    pub reconcile_interval: Duration,
    /// How many chunks one `replay` call asks for.
    pub replay_page: usize,
    /// How long one call to a source may take.
    pub source_timeout: Duration,
    /// Live chunks that may wait for one channel's actor.
    pub mailbox: usize,
    /// Chunks one persisted subscription keeps above a hole.
    pub held_per_sub: usize,
    /// Mailbox chunks plus held chunks, over all channels.
    pub buffered_total: usize,
    /// How long a paced replay waits before it tries again: a replay pushes only while the
    /// subscriber's outbound queue is at most half full.
    pub replay_pace: Duration,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            reconcile_interval: Duration::from_secs(2),
            replay_page: 500,
            source_timeout: Duration::from_secs(10),
            mailbox: 1_024,
            held_per_sub: 1_024,
            buffered_total: 8_192,
            replay_pace: Duration::from_millis(50),
        }
    }
}

enum Cmd {
    Sub {
        conn: ConnId,
        id: SubId,
        from: Option<u64>,
    },
    Unsub {
        conn: ConnId,
        id: SubId,
    },
    Disconnect(ConnId),
}

/// The count of chunks the hub buffers (mailboxes and held maps) against a total cap.
struct Budget {
    cap: usize,
    used: AtomicUsize,
}

impl Budget {
    fn new(cap: usize) -> Arc<Self> {
        Arc::new(Self {
            cap,
            used: AtomicUsize::new(0),
        })
    }

    /// One slot, or `None` while the cap is reached. Dropping the slot frees it.
    fn take(self: &Arc<Self>) -> Option<Slot> {
        self.used
            .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                (used < self.cap).then_some(used + 1)
            })
            .ok()
            .map(|_| Slot {
                budget: Arc::clone(self),
            })
    }

    fn used(&self) -> usize {
        self.used.load(Ordering::Acquire)
    }
}

/// One unit of the [`Budget`], released on drop.
struct Slot {
    budget: Arc<Budget>,
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.budget.used.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A chunk held above a hole; owns a budget slot.
struct HeldChunk {
    payload: Payload,
    _slot: Slot,
}

/// Offset-ordered chunks waiting above a hole.
type Held = BTreeMap<u64, HeldChunk>;

/// What travels in a channel's bounded data mailbox.
enum Item {
    Live {
        offset: u64,
        payload: Payload,
        slot: Slot,
    },
    /// The feed changed the subject this channel belongs to: authorize every subscription again.
    /// In band, so no chunk queued after the change is delivered before the re-check.
    Recheck,
    /// Answered when the actor dequeues it (see [`StreamHub::settle`]).
    Barrier(oneshot::Sender<()>),
}

/// The part of a channel the producers and its actor share, under one lock (taken after the hub's
/// state lock).
#[derive(Default)]
struct ChannelState {
    /// Every chunk is dropped until the actor has drained the mailbox and handled the loss.
    drop_mode: bool,
    /// The lowest and highest offset dropped in this episode.
    lost: Option<(u64, u64)>,
    /// An `Item::Recheck` is in the mailbox.
    recheck_queued: bool,
    /// A re-check could not be queued; the actor runs it before it leaves drop mode.
    recheck_owed: bool,
    /// The broadcaster may have dropped messages: persisted subscriptions check their head.
    check: bool,
}

impl ChannelState {
    fn enter_drop_mode(&mut self, key: &str) {
        if !self.drop_mode {
            self.drop_mode = true;
            tracing::warn!(channel = %key, "stream mailbox overflow: dropping chunks until it is handled");
        }
    }
}

struct ChannelShared {
    state: Mutex<ChannelState>,
    /// Wakes the actor for drop mode, an owed re-check or the check flag.
    wake: Notify,
}

/// What the hub keeps per channel with local subscribers.
#[derive(Clone)]
struct ChannelHandle {
    control: mpsc::UnboundedSender<Cmd>,
    data: mpsc::Sender<Item>,
    shared: Arc<ChannelShared>,
}

#[derive(Default)]
struct State {
    channels: HashMap<String, ChannelHandle>,
    /// Per connection: subscription id to channel key.
    by_conn: HashMap<ConnId, HashMap<SubId, String>>,
}

struct Last {
    at: i128,
    offset: u64,
    data: Value,
}

struct Inner {
    registry: Arc<StreamRegistry>,
    hub: Arc<WsHub>,
    clock: Arc<dyn Clock>,
    options: StreamOptions,
    budget: Arc<Budget>,
    state: Mutex<State>,
    last: Mutex<HashMap<String, Last>>,
}

/// Delivers channel chunks to the connections that subscribed. Cheap to clone.
#[derive(Clone)]
pub struct StreamHub {
    inner: Arc<Inner>,
}

impl std::fmt::Debug for StreamHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamHub").finish_non_exhaustive()
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl StreamHub {
    /// A stream hub over `hub`'s connections.
    #[must_use]
    pub fn new(
        registry: Arc<StreamRegistry>,
        hub: &Arc<WsHub>,
        clock: Arc<dyn Clock>,
        options: StreamOptions,
    ) -> Self {
        let this = Self {
            inner: Arc::new(Inner {
                registry,
                hub: Arc::clone(hub),
                clock,
                budget: Budget::new(options.buffered_total),
                options,
                state: Mutex::new(State::default()),
                last: Mutex::new(HashMap::new()),
            }),
        };
        let weak = Arc::downgrade(&this.inner);
        hub.set_subject_hook(Arc::new(move |subject| {
            if let Some(inner) = weak.upgrade() {
                StreamHub { inner }.subject_changed(subject);
            }
        }));
        this
    }

    /// The feed changed `subject` (a ref such as `TH-1`): every subscription to a channel of
    /// that ref is authorized again, so access withdrawn takes effect at once. Called by the
    /// hub for each dispatched feed item.
    pub fn subject_changed(&self, subject: &str) {
        let st = lock(&self.inner.state);
        for (key, h) in &st.channels {
            if !key
                .parse::<ChannelTopic>()
                .is_ok_and(|c| c.reference == subject)
            {
                continue;
            }
            let mut cs = lock(&h.shared.state);
            if cs.recheck_queued {
                continue; // the pending marker is ahead of everything queued after it
            }
            if cs.drop_mode || h.data.try_send(Item::Recheck).is_err() {
                cs.recheck_owed = true;
                cs.enter_drop_mode(key);
                h.shared.wake.notify_one();
            } else {
                cs.recheck_queued = true;
            }
        }
    }

    fn forget(&self, conn: ConnId, id: &str) {
        let mut st = lock(&self.inner.state);
        if let Some(m) = st.by_conn.get_mut(&conn) {
            m.remove(id);
        }
    }

    /// Starts delivering `channel` to subscription `id` of `conn`. `from` is the first offset
    /// wanted (inclusive) for a persisted stream; without it the subscription starts after the
    /// current head. The caller has registered the subscription in the hub and had the channel
    /// authorized. A channel that is not registered is ignored.
    pub fn subscribe(&self, conn: ConnId, id: &str, channel: &ChannelTopic, from: Option<u64>) {
        if self.inner.registry.get(channel).is_none() {
            return;
        }
        let key = channel.to_string();
        let mut st = lock(&self.inner.state);
        let tx = st
            .channels
            .entry(key.clone())
            .or_insert_with(|| self.spawn_actor(channel.clone(), key.clone()))
            .control
            .clone();
        st.by_conn
            .entry(conn)
            .or_default()
            .insert(id.to_owned(), key);
        let _ = tx.send(Cmd::Sub {
            conn,
            id: id.to_owned(),
            from,
        });
    }

    /// Stops delivering to subscription `id` of `conn`.
    pub fn unsubscribe(&self, conn: ConnId, id: &str) {
        let mut st = lock(&self.inner.state);
        let key = st.by_conn.get_mut(&conn).and_then(|m| m.remove(id));
        if let Some(tx) = key.and_then(|k| st.channels.get(&k).map(|h| h.control.clone())) {
            let _ = tx.send(Cmd::Unsub {
                conn,
                id: id.to_owned(),
            });
        }
    }

    /// Drops every subscription of a connection that ended.
    pub fn disconnect(&self, conn: ConnId) {
        let mut st = lock(&self.inner.state);
        let Some(subs) = st.by_conn.remove(&conn) else {
            return;
        };
        for key in subs.into_values().collect::<HashSet<_>>() {
            if let Some(h) = st.channels.get(&key) {
                let _ = h.control.send(Cmd::Disconnect(conn));
            }
        }
    }

    /// A chunk arrived from the broadcaster (this or another instance published it).
    pub fn on_chunk(&self, channel: &str, offset: u64, data: Option<Value>, len: Option<u64>) {
        let Ok(topic) = channel.parse::<ChannelTopic>() else {
            return;
        };
        let Some(spec) = self.inner.registry.get(&topic) else {
            return;
        };
        let Some(payload) = Payload::from_message(data, len) else {
            return;
        };
        if let (StreamMode::Ephemeral { keep_last, .. }, Payload::Data(v)) = (&spec.mode, &payload)
        {
            self.remember(channel, offset, v, *keep_last);
        }
        let st = lock(&self.inner.state);
        let Some(h) = st.channels.get(channel) else {
            return;
        };
        let mut cs = lock(&h.shared.state);
        let lost = |cs: &mut ChannelState| {
            cs.enter_drop_mode(channel);
            let (lo, hi) = cs.lost.unwrap_or((offset, offset));
            cs.lost = Some((lo.min(offset), hi.max(offset)));
            h.shared.wake.notify_one();
        };
        if cs.drop_mode {
            lost(&mut cs);
            return;
        }
        let Some(slot) = self.inner.budget.take() else {
            lost(&mut cs);
            return;
        };
        match h.data.try_send(Item::Live {
            offset,
            payload,
            slot,
        }) {
            Ok(()) => {}
            Err(mpsc::error::TrySendError::Full(_)) => lost(&mut cs),
            Err(mpsc::error::TrySendError::Closed(_)) => {}
        }
    }

    /// The broadcaster may have dropped messages: every persisted channel checks its head now.
    pub fn discontinuity(&self) {
        let st = lock(&self.inner.state);
        for h in st.channels.values() {
            lock(&h.shared.state).check = true;
            h.shared.wake.notify_one();
        }
    }

    /// How many chunks the hub holds in mailboxes and held maps now (for tests and metrics).
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.inner.budget.used()
    }

    /// Returns when the channel's actor has processed everything queued before the call (a
    /// barrier in its data mailbox, which may wait for room and bypasses drop mode). Returns at
    /// once when the channel has no actor. For tests.
    #[doc(hidden)]
    pub async fn settle(&self, channel: &str) {
        let data = lock(&self.inner.state)
            .channels
            .get(channel)
            .map(|h| h.data.clone());
        let Some(data) = data else {
            return;
        };
        let (tx, rx) = oneshot::channel();
        if data.send(Item::Barrier(tx)).await.is_ok() {
            let _ = rx.await;
        }
    }

    /// How many channels have a local subscriber (for tests and metrics).
    #[must_use]
    pub fn active_channels(&self) -> usize {
        lock(&self.inner.state).channels.len()
    }

    fn remember(&self, channel: &str, offset: u64, data: &Value, keep_last: Duration) {
        let now = self.inner.clock.now().as_nanosecond();
        remember_value(
            &mut lock(&self.inner.last),
            LAST_VALUES_CAP,
            now,
            (channel, offset, data, keep_last),
        );
    }

    fn last_value(&self, channel: &str, keep_last: Duration) -> Option<(u64, Value)> {
        let now = self.inner.clock.now().as_nanosecond();
        let keep = i128::try_from(keep_last.as_nanos()).unwrap_or(i128::MAX);
        let last = lock(&self.inner.last);
        last.get(channel)
            .filter(|l| now - l.at <= keep)
            .map(|l| (l.offset, l.data.clone()))
    }

    fn spawn_actor(&self, channel: ChannelTopic, key: String) -> ChannelHandle {
        let (control, ctl_rx) = mpsc::unbounded_channel();
        let (data, data_rx) = mpsc::channel(self.inner.options.mailbox.max(1));
        let shared = Arc::new(ChannelShared {
            state: Mutex::new(ChannelState::default()),
            wake: Notify::new(),
        });
        let actor = Actor {
            hub: self.clone(),
            channel,
            key,
            cx: Ctx::system("realtime.streams", Arc::clone(&self.inner.clock)),
            subs: Vec::new(),
            shared: Arc::clone(&shared),
            next_seq: 0,
            cursor: 0,
            head_due: false,
            turn: 0,
        };
        tokio::spawn(actor.run(ctl_rx, data_rx));
        ChannelHandle {
            control,
            data,
            shared,
        }
    }
}

/// Remembers the last value of an ephemeral channel, keeping at most `cap` channels: expired
/// ones go first, then the oldest when a new channel needs the room.
fn remember_value(
    last: &mut HashMap<String, Last>,
    cap: usize,
    now: i128,
    (channel, offset, data, keep_last): (&str, u64, &Value, Duration),
) {
    if last.len() >= cap {
        let keep = i128::try_from(keep_last.as_nanos()).unwrap_or(i128::MAX);
        last.retain(|_, l| now - l.at <= keep);
    }
    if !last.contains_key(channel) && last.len() >= cap {
        let oldest = last
            .iter()
            .min_by_key(|(_, l)| (l.at, l.offset))
            .map(|(k, _)| k.clone());
        if let Some(oldest) = oldest {
            last.remove(&oldest);
        }
    }
    let newer = last.get(channel).is_none_or(|l| offset > l.offset);
    if newer {
        last.insert(
            channel.to_owned(),
            Last {
                at: now,
                offset,
                data: data.clone(),
            },
        );
    }
}

struct Sub {
    /// Unique within the actor: tells a subscription from a later one with the same ids.
    seq: u64,
    conn: ConnId,
    id: SubId,
    /// The next offset expected; `None` until a head call positioned a subscription that
    /// asked for no `from`.
    next: Option<u64>,
    held: Held,
    /// A replay is owed (new subscription, a hole, or a failed attempt).
    dirty: bool,
    /// Ephemeral: the newest offset delivered.
    last: u64,
    gone: bool,
    /// The access re-check failed to decide: nothing is delivered until one succeeds.
    suspended: bool,
    /// The access must be checked again after a feed change: until it is, no data is delivered
    /// (to anyone) and this subscription gets no replay.
    recheck: bool,
    /// A suspended subscription is due for another try (set by the reconcile tick). It does not
    /// block the others' data, since nothing is delivered to a suspended subscription anyway.
    retry: bool,
    /// Persisted: it dropped its held chunks for lack of room and holds nothing until its
    /// replay catches up with the source.
    lossy: bool,
    /// The last source call for it failed: no replay until the next reconcile tick.
    stalled: bool,
    /// Its outbound queue was above half full: no replay until the pace timer fires.
    paced: bool,
}

impl Sub {
    /// Whether a replay step may serve it now.
    fn replayable(&self) -> bool {
        self.dirty && !self.gone && !self.suspended && !self.recheck && !self.stalled && !self.paced
    }
}

struct Actor {
    hub: StreamHub,
    channel: ChannelTopic,
    key: String,
    cx: Ctx,
    subs: Vec<Sub>,
    shared: Arc<ChannelShared>,
    /// The next value of `Sub::seq`.
    next_seq: u64,
    /// Where the round-robin over the replaying subscriptions goes on.
    cursor: usize,
    /// The reconcile tick asked for a head check; it runs as a step of its own.
    head_due: bool,
    /// Where the rotation over the kinds of step ([`Work`]) goes on.
    turn: usize,
}

/// The kinds of work a step may take, in rotation so that none starves another.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Work {
    /// The access of a subscription flagged by a feed change.
    Recheck,
    /// The access of a suspended subscription, due again at a tick.
    Retry,
    /// The head check the reconcile tick asked for.
    Head,
    /// One replay step for one dirty subscription.
    Replay,
}

const ROTATION: [Work; 4] = [Work::Recheck, Work::Retry, Work::Head, Work::Replay];

impl Actor {
    fn mode(&self) -> StreamMode {
        self.hub
            .inner
            .registry
            .get(&self.channel)
            .map(|s| s.mode.clone())
            .unwrap_or(StreamMode::Ephemeral {
                max_rate_per_sec: 1,
                keep_last: Duration::ZERO,
                merge: None,
            })
    }

    async fn run(mut self, mut ctl: mpsc::UnboundedReceiver<Cmd>, mut data: mpsc::Receiver<Item>) {
        let interval = self.hub.inner.options.reconcile_interval;
        let pace = self.hub.inner.options.replay_pace;
        let mailbox = self.hub.inner.options.mailbox.max(1);
        let shared = Arc::clone(&self.shared);
        let mut tick = interval_at(Instant::now() + interval, interval);
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let source = match self.mode() {
            StreamMode::Persisted(source) => Some(source),
            StreamMode::Ephemeral { .. } => None,
        };
        // When the paced subscriptions may try again.
        let mut pace_at: Option<Instant> = None;
        loop {
            let pending = self.recheck_pending();
            let runnable = self.step_runnable(source.is_some());
            tokio::select! {
                biased;
                cmd = ctl.recv() => match cmd {
                    None => return,
                    Some(cmd) => self.command(cmd),
                },
                item = data.recv(), if !pending => match item {
                    None => return,
                    Some(item) => self.item(item),
                },
                () = shared.wake.notified() => {}
                _ = tick.tick() => {
                    for s in &mut self.subs {
                        s.stalled = false;
                        if s.suspended { s.retry = true; }
                    }
                    self.head_due = source.is_some();
                }
                () = tokio::time::sleep_until(pace_at.unwrap_or_else(Instant::now)),
                    if pace_at.is_some() =>
                {
                    pace_at = None;
                    for s in &mut self.subs {
                        s.paced = false;
                    }
                }
                // Lowest priority: when nothing else is ready, take the next step at once.
                () = std::future::ready(()), if runnable => {}
            }
            // Control first, then the data that is already queued, in order. A dequeued re-check
            // marker stops the drain: nothing queued after it is delivered before the re-check.
            while let Ok(cmd) = ctl.try_recv() {
                self.command(cmd);
            }
            let mut taken = 0;
            while taken < mailbox && !self.recheck_pending() {
                let Ok(item) = data.try_recv() else { break };
                self.item(item);
                taken += 1;
            }
            self.take_owed_recheck(&data);
            self.handle_loss(&data);
            self.step(source.as_ref(), &mut ctl).await;
            if pace_at.is_none() && self.subs.iter().any(|s| s.paced) {
                pace_at = Some(Instant::now() + pace);
            }
            self.subs.retain(|s| !s.gone);
            if self.subs.is_empty() {
                let mut st = lock(&self.hub.inner.state);
                match ctl.try_recv() {
                    Ok(cmd) => {
                        drop(st);
                        self.command(cmd);
                    }
                    Err(_) => {
                        st.channels.remove(&self.key);
                        return;
                    }
                }
            }
        }
    }

    /// Whether a step has something to do now: a re-check is owed, a suspended subscription is
    /// due for a retry, a head check is due, or a subscription may replay.
    fn step_runnable(&self, persisted: bool) -> bool {
        ROTATION.iter().any(|w| self.runnable(*w, persisted))
    }

    fn runnable(&self, work: Work, persisted: bool) -> bool {
        match work {
            Work::Recheck => self.recheck_pending(),
            Work::Retry => self.subs.iter().any(|s| s.retry && !s.recheck && !s.gone),
            Work::Head => persisted && self.head_due,
            Work::Replay => persisted && self.subs.iter().any(Sub::replayable),
        }
    }

    /// One step of the actor's work, awaiting at most one external call (one authorizer call or
    /// one source call), so control and data are served between any two calls. The kinds of work
    /// are taken in rotation (the first runnable one after the one taken last), so a slow
    /// re-check, retry or head check cannot keep the others from running.
    async fn step(
        &mut self,
        source: Option<&Arc<dyn StreamSource>>,
        ctl: &mut mpsc::UnboundedReceiver<Cmd>,
    ) {
        let persisted = source.is_some();
        for k in 0..ROTATION.len() {
            let at = (self.turn + k) % ROTATION.len();
            let work = ROTATION[at];
            if !self.runnable(work, persisted) {
                continue;
            }
            self.turn = (at + 1) % ROTATION.len();
            match work {
                Work::Recheck => self.recheck_one().await,
                Work::Retry => self.retry_one().await,
                Work::Head | Work::Replay => {
                    let Some(source) = source else { return };
                    if work == Work::Head {
                        self.head_due = false;
                        self.check_head(source).await;
                    } else {
                        self.replay_one(source, ctl).await;
                    }
                }
            }
            return;
        }
    }

    /// Whether some subscription waits for its re-check after a feed change: while one does,
    /// no data is delivered.
    fn recheck_pending(&self) -> bool {
        self.subs.iter().any(|s| s.recheck)
    }

    fn command(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Sub { conn, id, from } => self.add_sub(conn, id, from),
            Cmd::Unsub { conn, id } => self.subs.retain(|s| !(s.conn == conn && s.id == id)),
            Cmd::Disconnect(conn) => self.subs.retain(|s| s.conn != conn),
        }
    }

    /// One entry of the data mailbox.
    fn item(&mut self, item: Item) {
        match item {
            Item::Live {
                offset,
                payload,
                slot,
            } => {
                drop(slot); // held chunks take their own
                self.live(offset, &payload);
            }
            Item::Recheck => {
                lock(&self.shared.state).recheck_queued = false;
                for s in &mut self.subs {
                    s.recheck = true;
                }
            }
            Item::Barrier(tx) => {
                let _ = tx.send(());
            }
        }
    }

    /// A re-check that could not be queued runs once the mailbox is drained: every chunk in it
    /// was queued before the change, and nothing was admitted after it (drop mode).
    fn take_owed_recheck(&mut self, data: &mpsc::Receiver<Item>) {
        if self.recheck_pending() {
            return;
        }
        {
            let mut cs = lock(&self.shared.state);
            if !(cs.drop_mode && cs.recheck_owed && data.is_empty()) {
                return;
            }
            cs.recheck_owed = false;
        }
        for s in &mut self.subs {
            s.recheck = true;
        }
    }

    /// Handles what was lost and the discontinuity flag. Leaves drop mode only when the mailbox
    /// is drained and no re-check is owed or pending; the lost range is applied then.
    fn handle_loss(&mut self, data: &mpsc::Receiver<Item>) {
        if self.recheck_pending() {
            return;
        }
        let lost = {
            let mut cs = lock(&self.shared.state);
            if std::mem::take(&mut cs.check) {
                for s in &mut self.subs {
                    s.dirty = true;
                }
            }
            if !cs.drop_mode || cs.recheck_owed || !data.is_empty() {
                return;
            }
            cs.drop_mode = false;
            cs.lost.take()
        };
        let Some((lowest, highest)) = lost else {
            return;
        };
        let persisted = matches!(self.mode(), StreamMode::Persisted(_));
        let mut subs = std::mem::take(&mut self.subs);
        for sub in &mut subs {
            if sub.gone {
                continue;
            }
            if persisted {
                sub.dirty = true;
            } else if !sub.suspended && highest > sub.last {
                self.send_gap(sub, lowest.max(sub.last + 1), highest);
                sub.last = highest;
            }
        }
        self.subs = subs;
    }

    fn add_sub(&mut self, conn: ConnId, id: SubId, from: Option<u64>) {
        let seq = self.next_seq;
        self.next_seq += 1;
        let mut sub = Sub {
            seq,
            conn,
            id,
            next: from,
            held: BTreeMap::new(),
            dirty: false,
            last: 0,
            gone: false,
            suspended: false,
            recheck: false,
            retry: false,
            lossy: false,
            stalled: false,
            paced: false,
        };
        match self.mode() {
            StreamMode::Persisted(_) => sub.dirty = true,
            StreamMode::Ephemeral { keep_last, .. } => {
                if let Some((offset, data)) = self.hub.last_value(&self.key, keep_last) {
                    sub.last = offset;
                    self.send(&mut sub, offset, &Payload::Data(data));
                }
            }
        }
        self.subs.push(sub);
    }

    /// Keeps `payload` above a hole, within the per-subscription cap and the total budget. When
    /// there is no room the subscription drops everything it holds and stays lossy (and dirty)
    /// until a replay catches up; the replay reads the dropped chunks again.
    fn hold(&self, sub: &mut Sub, offset: u64, payload: &Payload) {
        if sub.lossy {
            return;
        }
        let slot = if sub.held.len() >= self.hub.inner.options.held_per_sub {
            None
        } else {
            self.hub.inner.budget.take()
        };
        match slot {
            Some(_slot) => {
                sub.held.insert(
                    offset,
                    HeldChunk {
                        payload: payload.clone(),
                        _slot,
                    },
                );
            }
            None => {
                sub.held.clear();
                sub.lossy = true;
            }
        }
    }

    fn live(&mut self, offset: u64, payload: &Payload) {
        let persisted = matches!(self.mode(), StreamMode::Persisted(_));
        let mut subs = std::mem::take(&mut self.subs);
        for sub in &mut subs {
            if sub.gone {
                continue;
            }
            if sub.suspended {
                if persisted {
                    self.hold(sub, offset, payload);
                    sub.dirty = true;
                }
                continue;
            }
            if persisted {
                match sub.next {
                    None => self.hold(sub, offset, payload),
                    Some(next) if offset < next => {}
                    Some(next) if offset == next && sub.held.is_empty() && !sub.dirty => {
                        self.send(sub, offset, payload);
                        sub.next = Some(offset + 1);
                    }
                    Some(_) => {
                        self.hold(sub, offset, payload);
                        sub.dirty = true;
                    }
                }
            } else if offset > sub.last {
                sub.last = offset;
                self.send(sub, offset, payload);
            }
        }
        self.subs = subs;
    }

    /// Authorizes one flagged subscription again with the connection's current principal. A
    /// refusal ends the subscription with `forbidden`; an error suspends it until a check
    /// succeeds (it is retried at the next tick), so nothing is delivered unchecked.
    async fn recheck_one(&mut self) {
        let Some(i) = self.subs.iter().position(|s| s.recheck && !s.gone) else {
            for s in &mut self.subs {
                s.recheck = false;
            }
            return;
        };
        self.subs[i].recheck = false;
        self.authorize_one(i).await;
    }

    /// Tries the access of one suspended subscription again, with the result handling of a
    /// re-check. It is not a barrier: nothing is delivered to a suspended subscription, so the
    /// others go on meanwhile; the tick flags it again.
    async fn retry_one(&mut self) {
        let Some(i) = self
            .subs
            .iter()
            .position(|s| s.retry && !s.recheck && !s.gone)
        else {
            return;
        };
        self.subs[i].retry = false;
        self.authorize_one(i).await;
    }

    async fn authorize_one(&mut self, i: usize) {
        let Some(spec) = self.hub.inner.registry.get(&self.channel) else {
            for s in &mut self.subs {
                s.recheck = false;
            }
            return;
        };
        let Some(principal) = self.hub.inner.hub.principal(self.subs[i].conn) else {
            self.subs[i].gone = true;
            return;
        };
        let authorizer = Arc::clone(&spec.authorizer);
        let verdict = timeout(
            self.hub.inner.options.source_timeout,
            authorizer.authorize(&principal, &self.channel, AuthorizeMode::Reauthorize),
        )
        .await;
        // Nothing else touched `subs` during the call (control is served between steps).
        let sub = &mut self.subs[i];
        match verdict {
            Ok(Ok(true)) => {
                sub.retry = false;
                if sub.suspended {
                    sub.suspended = false;
                    sub.dirty = true;
                }
            }
            Ok(Ok(false)) => {
                sub.gone = true;
                sub.held.clear();
                self.hub.inner.hub.unsubscribe(sub.conn, &sub.id);
                self.hub.forget(sub.conn, &sub.id);
                let _ = self.hub.inner.hub.push_to(
                    sub.conn,
                    QueuedFrame::plain(ServerFrame::Error {
                        sub: Some(sub.id.clone()),
                        code: ErrorCode::Forbidden,
                        message: None,
                    }),
                );
            }
            Ok(Err(_)) | Err(_) => {
                sub.suspended = true;
            }
        }
    }

    /// Delivers one chunk; a connection that is gone drops the subscription.
    fn send(&self, sub: &mut Sub, offset: u64, payload: &Payload) {
        let data = payload.wire(&self.key, offset);
        let frame = QueuedFrame::plain(ServerFrame::Chunk {
            sub: sub.id.clone(),
            offset,
            data,
        });
        if !self.hub.inner.hub.push_to(sub.conn, frame) {
            sub.gone = true;
        }
    }

    fn send_gap(&self, sub: &mut Sub, from: u64, to: u64) {
        let frame = QueuedFrame::plain(ServerFrame::Gap {
            sub: sub.id.clone(),
            from,
            to,
        });
        if !self.hub.inner.hub.push_to(sub.conn, frame) {
            sub.gone = true;
        }
    }

    async fn call<T>(
        &self,
        fut: futures_util::future::BoxFuture<'_, Result<T, StreamError>>,
    ) -> Result<T, StreamError> {
        match timeout(self.hub.inner.options.source_timeout, fut).await {
            Ok(r) => r,
            Err(_) => Err(StreamError::Unavailable("the source timed out".to_owned())),
        }
    }

    /// Compares each positioned subscription with the source's head; one that is behind owes a
    /// replay.
    async fn check_head(&mut self, source: &Arc<dyn StreamSource>) {
        if self.subs.iter().all(|s| s.dirty) {
            return;
        }
        let head = self.call(source.head(&self.cx, &self.channel)).await;
        match head {
            Ok(head) => {
                for s in &mut self.subs {
                    if s.next.is_some_and(|n| n <= head) {
                        s.dirty = true;
                    }
                }
            }
            Err(e) => tracing::warn!(channel = %self.key, error = %e, "stream head check failed"),
        }
    }

    /// The next subscription to replay, round-robin.
    fn pick_replayable(&mut self) -> Option<usize> {
        let n = self.subs.len();
        for k in 0..n {
            let i = (self.cursor + k) % n;
            if self.subs[i].replayable() {
                self.cursor = i + 1;
                return Some(i);
            }
        }
        None
    }

    /// Whether `sub` may be given another chunk now: `None` when its connection is gone,
    /// `Some(false)` when its outbound queue is above half full.
    fn room(&self, sub: &Sub) -> Option<bool> {
        self.hub.inner.hub.has_stream_room(sub.conn)
    }

    /// One replay step for one dirty subscription: the head call that positions it, or one page
    /// of the source. Control that arrived during the call is served before its result is used.
    async fn replay_one(
        &mut self,
        source: &Arc<dyn StreamSource>,
        ctl: &mut mpsc::UnboundedReceiver<Cmd>,
    ) {
        let Some(i) = self.pick_replayable() else {
            return;
        };
        let (seq, next) = (self.subs[i].seq, self.subs[i].next);
        let limit = self.hub.inner.options.replay_page;
        let result = match next {
            None => Step::Head(self.call(source.head(&self.cx, &self.channel)).await),
            Some(next) => Step::Page(
                self.call(source.replay(&self.cx, &self.channel, next, limit))
                    .await,
            ),
        };
        while let Ok(cmd) = ctl.try_recv() {
            self.command(cmd);
        }
        // The subscription may have been removed during the call.
        let Some(i) = self.subs.iter().position(|s| s.seq == seq) else {
            return;
        };
        let mut subs = std::mem::take(&mut self.subs);
        self.apply_step(&mut subs[i], result, limit);
        self.subs = subs;
    }

    fn apply_step(&self, sub: &mut Sub, result: Step, limit: usize) {
        let page = match result {
            Step::Head(Ok(head)) => {
                sub.next = Some(head + 1);
                return;
            }
            Step::Head(Err(e)) => {
                tracing::warn!(channel = %self.key, error = %e, "stream head failed");
                sub.stalled = true;
                return;
            }
            Step::Page(page) => page,
        };
        match page {
            Ok(chunks) => {
                let full = chunks.len() >= limit;
                for Chunk { offset, data } in chunks {
                    if offset < sub.next.unwrap_or(0) {
                        continue;
                    }
                    if !self.may_push(sub) {
                        sub.held = sub.held.split_off(&sub.next.unwrap_or(0));
                        return;
                    }
                    self.send(sub, offset, &Payload::Data(data));
                    sub.next = Some(offset + 1);
                }
                sub.held = sub.held.split_off(&sub.next.unwrap_or(0));
                if full || sub.gone {
                    return; // stays dirty; its next turn reads the next page
                }
                // The replay covered everything the source has; the held chunks are above it.
                let next = sub.next.unwrap_or(0);
                let offsets: Vec<u64> = sub.held.range(next..).map(|(o, _)| *o).collect();
                for offset in offsets {
                    if !self.may_push(sub) {
                        return;
                    }
                    if let Some(chunk) = sub.held.remove(&offset) {
                        self.send(sub, offset, &chunk.payload);
                        sub.next = Some(offset + 1);
                    }
                }
                sub.held.clear();
                sub.dirty = false;
                sub.lossy = false;
            }
            Err(StreamError::NotServable { first_available })
                if first_available > sub.next.unwrap_or(0) =>
            {
                self.send_gap(sub, sub.next.unwrap_or(0), first_available - 1);
                sub.next = Some(first_available);
            }
            Err(e) => {
                tracing::warn!(channel = %self.key, error = %e, "stream replay failed");
                sub.stalled = true; // stays dirty; the next reconciliation retries
            }
        }
    }

    /// Whether a replay may push one more chunk to `sub`. A subscriber whose connection is gone
    /// is dropped; one whose outbound queue is above half full is paced.
    fn may_push(&self, sub: &mut Sub) -> bool {
        if sub.gone {
            return false;
        }
        match self.room(sub) {
            None => {
                sub.gone = true;
                false
            }
            Some(false) => {
                sub.paced = true;
                false
            }
            Some(true) => true,
        }
    }
}

/// The result of the one source call of a replay step.
enum Step {
    Head(Result<u64, StreamError>),
    Page(Result<Vec<Chunk>, StreamError>),
}
