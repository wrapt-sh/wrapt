//! The collaboration socket (plan D8, D9, ADR-0032 Decision 5): a module mounts [`routes`] at its
//! own path (Notes: `/api/v1/collab`; Boards: `/api/v1/boards/collab`).
//!
//! A process that does not lead answers the upgrade with `503` and `Retry-After`. One task per
//! WebSocket. It authenticates after the upgrade with the realtime layer's [`AuthSession`]
//! (close 4401 or 1013), then serves the frames of [`crate::wire`]:
//!
//! * `join` asks again who the caller is (rights taken away a moment ago open nothing; without an
//!   answer the document is closed with `capacity`, and the client tries it again later), then
//!   authorizes the document through [`CollabAuthority::verdicts`] (one consistent read)
//!   and joins the document's actor; `joined`, the server's SyncStep1 and the other sessions'
//!   awareness states follow, and the actor's messages for the session are held until then.
//! * Sync frames go to the actor. Over 60 per second the socket **stops reading** (nothing is
//!   dropped; 10 s of continuous throttling closes with 1008). An undecodable frame from a
//!   writable session ends that note's session with `closed{resync}`; a read-only session's
//!   frames are dropped by the actor.
//! * Awareness frames are relayed only when each state's `user.id` is the session's user and the
//!   frame is at most 8 KB; over 10 per second they are dropped.
//! * Every re-authentication tick (10 s), on a nudge for the user, on a notice of the authority's
//!   channel and on an event of its in-process bus the principal is re-checked and every joined
//!   document is re-authorized in one batch. While that runs the socket neither reads nor writes,
//!   and the queued messages of a document the session lost are discarded, never delivered. A
//!   leadership loss closes the socket with 1012; the authenticator or the database being
//!   unavailable beyond the authentication age bound closes it with 1013.
//!
//! Document contents and awareness states are never logged.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::FromRequestParts;
use axum::extract::State;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::sync::{broadcast, mpsc, watch};
use tokio::time::{Instant, MissedTickBehavior, interval_at, sleep_until, timeout};
use uuid::Uuid;
use wrapt_core::auth::{Authenticator, Credentials};
use wrapt_core::id::UserId;
use wrapt_core::principal::Principal;
use wrapt_realtime::RealtimeConfig;
use wrapt_realtime::handshake::{AuthSession, Recheck, RecheckBus, RecheckTarget, credentials};

use crate::actor::{DocHandle, JoinInfo};
use crate::authority::{AccessEvent, DocAccess, Verdict};
use crate::leader::{CollabRuntime, LeaderState};
use crate::registry::OpenError;
use crate::session::{
    Backlog, ClosedReason, Inbound, ReadOnlyReason, SessionHandle, SessionId, SessionOut, SyncOut,
};
use crate::wire::{self, ClientControl, FrameKind};

/// What the socket needs from the platform besides the runtime: the authentication of its
/// credentials (ADR-0005's lifecycle), the realtime layer's configuration (the app origin, the
/// session cookie name and the timings the socket shares with `/api/v1/ws`), the bus on which the
/// server's identity hook asks the sockets of a user to re-authenticate, and the eviction of the
/// leader's cached principal of a user. The composition root builds it.
#[derive(Clone)]
pub struct SocketDeps {
    /// Authenticates the credentials of a socket; the composition root passes identity.
    pub authenticator: Arc<dyn Authenticator>,
    /// The realtime layer's configuration.
    pub realtime: RealtimeConfig,
    /// Asks the sockets of a user to re-authenticate now.
    pub recheck: RecheckBus,
    /// Drops the leader's cached principal of a user (identity's `evict_cached_user`), so the
    /// re-authentication after an access change sees the new state.
    pub evict_cached_user: Arc<dyn Fn(UserId) + Send + Sync>,
}

impl std::fmt::Debug for SocketDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SocketDeps").finish_non_exhaustive()
    }
}

#[derive(Clone)]
struct SocketState {
    runtime: CollabRuntime,
    socket: Arc<SocketDeps>,
}

/// The route `GET <path>` for `runtime` (the protocol is in [`wire`]). A standby answers `503`
/// with `Retry-After`. The module merges the router into its own at the path it chooses.
pub fn routes(runtime: CollabRuntime, socket: SocketDeps, path: &str) -> Router {
    Router::new()
        .route(path, get(upgrade))
        .with_state(SocketState {
            runtime,
            socket: Arc::new(socket),
        })
}

/// How long a close frame may take to leave a healthy socket.
const CLOSE_PATIENCE: Duration = Duration::from_secs(1);
/// How long a slow consumer's close frame (4008) waits for the client to read.
const SLOW_CONSUMER_PATIENCE: Duration = Duration::from_secs(30);

/// The most notes one socket may have joined or be joining.
const MAX_NOTES: usize = 64;

/// The upgrade handler: checks the leader, the `Origin` and the credentials, upgrades, and runs
/// the connection.
async fn upgrade(State(state): State<SocketState>, mut parts: Parts) -> Response {
    let SocketState { runtime, socket } = state;
    if !runtime.is_leader() {
        return runtime.standby_response();
    }
    let credentials = match credentials(&parts, &socket.realtime) {
        Ok(credentials) => credentials,
        Err(status) => return status.into_response(),
    };
    let ws = match WebSocketUpgrade::from_request_parts(&mut parts, &()).await {
        Ok(ws) => ws,
        Err(rejection) => return rejection.into_response(),
    };
    let limit = runtime
        .config()
        .max_first_sync_bytes
        .saturating_add(1024 * 1024);
    ws.max_message_size(limit)
        .max_frame_size(limit)
        .on_upgrade(move |ws| serve(runtime, socket, ws, credentials))
}

type Sink = SplitSink<WebSocket, Message>;

/// Why the connection ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    /// Close with this WebSocket code.
    Close(u16),
    /// The peer is gone; nothing to say.
    Gone,
}

type Res<T = ()> = Result<T, End>;

async fn close(sink: &mut Sink, code: u16, patience: Duration) {
    let frame = CloseFrame {
        code,
        reason: close_reason(code).into(),
    };
    let _ = timeout(patience, sink.send(Message::Close(Some(frame)))).await;
    let _ = timeout(Duration::from_millis(200), sink.close()).await;
}

fn close_reason(code: u16) -> &'static str {
    match code {
        4401 => "authentication ended",
        1013 => "try again later",
        1012 => "leader change",
        1008 => "policy",
        1003 => "unsupported data",
        1001 => "idle",
        4008 => "slow consumer",
        _ => "closed",
    }
}

async fn serve(
    runtime: CollabRuntime,
    socket: Arc<SocketDeps>,
    ws: WebSocket,
    credentials: Credentials,
) {
    let (mut sink, stream) = ws.split();
    let auth = match AuthSession::start(
        Arc::clone(&socket.authenticator),
        credentials,
        &socket.realtime.timings,
    )
    .await
    {
        Ok(auth) => auth,
        Err(end) => {
            close(&mut sink, end.close_code().code(), CLOSE_PATIENCE).await;
            return;
        }
    };
    let Some(epoch) = runtime.held_epoch() else {
        close(&mut sink, 1012, CLOSE_PATIENCE).await;
        return;
    };
    let mut conn = Conn::new(runtime, socket, auth, epoch);
    let end = conn.run(&mut sink, stream).await;
    conn.leave_all().await;
    match end {
        // A client that does not read gets its close frame whenever it starts reading again,
        // for a while: the socket is held by a task that holds no database connection.
        End::Close(code @ 4008) => {
            tokio::spawn(async move {
                close(&mut sink, code, SLOW_CONSUMER_PATIENCE).await;
            });
        }
        End::Close(code) => close(&mut sink, code, CLOSE_PATIENCE).await,
        End::Gone => {}
    }
}

/// A token bucket: `rate` tokens per second up to `cap`.
#[derive(Debug)]
struct Bucket {
    tokens: f64,
    cap: f64,
    rate: f64,
    last: Instant,
}

impl Bucket {
    fn new(per_second: u32, now: Instant) -> Self {
        let rate = f64::from(per_second.max(1));
        Self {
            tokens: rate,
            cap: rate,
            rate,
            last: now,
        }
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.rate).min(self.cap);
        self.last = now;
    }

    /// Takes one token; false (and nothing taken) when there is none.
    fn try_take(&mut self, now: Instant) -> bool {
        self.refill(now);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    /// Takes one token even when it makes the balance negative (a frame that was read).
    fn take(&mut self, now: Instant) {
        self.refill(now);
        self.tokens -= 1.0;
    }

    /// When a token will be available.
    fn ready_at(&self, now: Instant) -> Option<Instant> {
        (self.tokens < 1.0)
            .then(|| now + Duration::from_secs_f64(((1.0 - self.tokens) / self.rate).max(0.001)))
    }

    fn full(&self) -> bool {
        self.tokens >= self.cap
    }
}

/// A note this socket has joined.
struct Joined {
    handle: DocHandle,
    session: SessionId,
    tag: u64,
    role: String,
    scope: Option<Uuid>,
    /// Why the session is read-only because of permissions (role, scopes, switch).
    block: Option<ReadOnlyReason>,
    /// The document is over its hard limit.
    too_large: bool,
    /// The awareness clients this session announced for the note.
    clients: HashSet<u64>,
}

impl Joined {
    fn read_only(&self) -> bool {
        self.block.is_some() || self.too_large
    }
}

/// A join in progress: the actor's messages wait until `joined` is sent.
struct Joining {
    tag: u64,
    /// The socket's access generation when the join started.
    generation: u64,
    held: Vec<SessionOut>,
}

enum JoinOutcome {
    Joined {
        handle: DocHandle,
        session: SessionId,
        info: JoinInfo,
        access: DocAccess,
        block: Option<ReadOnlyReason>,
    },
    Closed(ClosedReason),
    Socket(u16),
}

struct JoinDone {
    note: Uuid,
    tag: u64,
    outcome: JoinOutcome,
}

enum Data {
    In(Option<Result<Message, axum::Error>>),
    Out(Option<(u64, usize, SessionOut)>),
    Tick,
}

struct Conn {
    rt: CollabRuntime,
    socket: Arc<SocketDeps>,
    auth: AuthSession,
    user: Uuid,
    epoch: i64,
    out_tx: mpsc::UnboundedSender<(u64, usize, SessionOut)>,
    out_rx: mpsc::UnboundedReceiver<(u64, usize, SessionOut)>,
    backlog: Arc<Backlog>,
    done_tx: mpsc::UnboundedSender<JoinDone>,
    done_rx: mpsc::UnboundedReceiver<JoinDone>,
    joined: HashMap<Uuid, Joined>,
    joining: HashMap<Uuid, Joining>,
    by_tag: HashMap<u64, Uuid>,
    next_tag: u64,
    sync_bucket: Bucket,
    aware_bucket: Bucket,
    blocked_until: Option<Instant>,
    throttle_since: Option<Instant>,
    last_rx: Instant,
    last_eval_ok: Instant,
    /// Counts the access re-evaluations of this socket; a pending join compares it with the
    /// value it started with, so no join consumes another join's need to be re-authorized.
    access_generation: u64,
}

impl Conn {
    fn new(rt: CollabRuntime, socket: Arc<SocketDeps>, auth: AuthSession, epoch: i64) -> Self {
        let now = Instant::now();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        let user = auth.current().principal.user_id.as_uuid();
        let sync_bucket = Bucket::new(rt.config().sync_per_second, now);
        let aware_bucket = Bucket::new(rt.config().awareness_per_second, now);
        let backlog = Backlog::new(rt.config().out_queue_frames, rt.config().out_queue_bytes);
        Self {
            rt,
            socket,
            auth,
            user,
            epoch,
            out_tx,
            out_rx,
            backlog,
            done_tx,
            done_rx,
            joined: HashMap::new(),
            joining: HashMap::new(),
            by_tag: HashMap::new(),
            next_tag: 1,
            sync_bucket,
            aware_bucket,
            blocked_until: None,
            throttle_since: None,
            last_rx: now,
            last_eval_ok: now,
            access_generation: 0,
        }
    }

    fn principal(&self) -> Arc<Principal> {
        Arc::clone(&self.auth.current().principal)
    }

    fn hold_outbound(&self) -> bool {
        self.rt
            .config()
            .hooks
            .as_ref()
            .is_some_and(|h| h.hold_outbound(self.user))
    }

    async fn run(&mut self, sink: &mut Sink, mut stream: SplitStream<WebSocket>) -> End {
        match self.run_inner(sink, &mut stream).await {
            Ok(()) => End::Gone,
            Err(end) => end,
        }
    }

    async fn run_inner(&mut self, sink: &mut Sink, stream: &mut SplitStream<WebSocket>) -> Res {
        let mut ticker = self.auth.ticker();
        let mut leader: watch::Receiver<LeaderState> = self.rt.watch();
        let mut access_rx: broadcast::Receiver<AccessEvent> = self.rt.subscribe_access();
        let mut recheck_rx = self.socket.recheck.subscribe();
        // The authority's in-process bus of role changes, besides its notification channel.
        let mut bus_rx = self.rt.deps().authority.subscribe();
        let ping_every = self.rt.config().ping_interval;
        let mut ping = interval_at(Instant::now() + ping_every, ping_every);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        if *leader.borrow_and_update() != (LeaderState::Leader { epoch: self.epoch }) {
            return Err(End::Close(1012));
        }
        loop {
            let auth_deadline = self.auth.deadline();
            let idle_deadline = self.last_rx + self.rt.config().idle_timeout;
            let blocked_until = self.blocked_until;
            let can_read = blocked_until.is_none();
            let backlog = Arc::clone(&self.backlog);
            let held = self.hold_outbound();
            // With test hooks installed the hold flag is looked at every few milliseconds.
            let watch_hooks = self.rt.config().hooks.is_some();
            tokio::select! {
                biased;
                changed = leader.changed() => {
                    let leading = changed.is_ok()
                        && *leader.borrow_and_update() == (LeaderState::Leader { epoch: self.epoch });
                    if !leading {
                        return Err(End::Close(1012));
                    }
                }
                () = backlog.overflow() => return Err(End::Close(4008)),
                () = sleep_until(auth_deadline) => {
                    return Err(End::Close(wrapt_realtime::handshake::AuthEnd::Expired.close_code().code()));
                }
                _ = ticker.tick() => self.recheck(sink).await?,
                target = recheck_rx.recv() => {
                    let hit = match target {
                        Ok(RecheckTarget::User(user)) => user == self.user,
                        Ok(RecheckTarget::All) | Err(broadcast::error::RecvError::Lagged(_)) => true,
                        Err(broadcast::error::RecvError::Closed) => false,
                    };
                    if hit {
                        self.recheck(sink).await?;
                    }
                }
                event = access_rx.recv() => {
                    let event = match event {
                        Ok(event) => event,
                        Err(broadcast::error::RecvError::Lagged(_)) => AccessEvent::All,
                        Err(broadcast::error::RecvError::Closed) => continue,
                    };
                    self.on_access(sink, event).await?;
                }
                event = async {
                    match bus_rx.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => {
                    let event = match event {
                        Ok(event) => event,
                        Err(broadcast::error::RecvError::Lagged(_)) => AccessEvent::All,
                        Err(broadcast::error::RecvError::Closed) => {
                            bus_rx = None;
                            continue;
                        }
                    };
                    self.on_access(sink, event).await?;
                }
                Some(done) = self.done_rx.recv() => self.finish_join(sink, done).await?,
                _ = ping.tick() => self.write(sink, Message::Ping(Vec::new().into())).await?,
                () = sleep_until(idle_deadline) => return Err(End::Close(1001)),
                () = async {
                    match blocked_until {
                        Some(at) => sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => self.unblock()?,
                data = async {
                    tokio::select! {
                        message = stream.next(), if can_read => Data::In(message),
                        out = self.out_rx.recv(), if !held => Data::Out(out),
                        () = tokio::time::sleep(Duration::from_millis(10)), if watch_hooks => Data::Tick,
                        else => std::future::pending::<Data>().await,
                    }
                } => match data {
                    Data::In(Some(Ok(message))) => self.on_message(sink, message).await?,
                    Data::In(_) => return Err(End::Gone),
                    Data::Out(Some((tag, size, out))) => {
                        self.backlog.release(size);
                        self.on_out(sink, tag, out).await?;
                    }
                    Data::Out(None) | Data::Tick => {}
                },
            }
        }
    }

    // ------------------------------------------------------------------ writing

    async fn write(&self, sink: &mut Sink, message: Message) -> Res {
        let limit = self.socket.realtime.timings.write_timeout;
        tokio::select! {
            written = timeout(limit, sink.send(message)) => match written {
                Ok(Ok(())) => Ok(()),
                Ok(Err(_)) => Err(End::Gone),
                // The client does not read: a slow consumer.
                Err(_) => Err(End::Close(4008)),
            },
            () = self.backlog.overflow() => Err(End::Close(4008)),
        }
    }

    async fn send_binary(&self, sink: &mut Sink, bytes: Vec<u8>) -> Res {
        self.write(sink, Message::Binary(bytes.into())).await
    }

    async fn send_control(&self, sink: &mut Sink, note: Uuid, message: &Value) -> Res {
        self.send_binary(sink, wire::control_frame(note, message))
            .await
    }

    async fn send_joined(&self, sink: &mut Sink, note: Uuid) -> Res {
        let Some(j) = self.joined.get(&note) else {
            return Ok(());
        };
        let message = wire::joined(&j.role, j.read_only(), j.handle.doc_seq());
        self.send_control(sink, note, &message).await
    }

    // ------------------------------------------------------------------ reading

    async fn on_message(&mut self, sink: &mut Sink, message: Message) -> Res {
        self.last_rx = Instant::now();
        match message {
            Message::Text(_) => Err(End::Close(1003)),
            Message::Binary(bytes) => self.on_binary(sink, &bytes).await,
            Message::Ping(_) | Message::Pong(_) => Ok(()),
            Message::Close(_) => Err(End::Gone),
        }
    }

    async fn on_binary(&mut self, sink: &mut Sink, bytes: &[u8]) -> Res {
        let frame = wire::parse_frame(bytes).map_err(|_| End::Close(1003))?;
        match frame.kind {
            FrameKind::Sync => self.on_sync(sink, frame.note, frame.payload).await,
            FrameKind::Awareness => self.on_awareness(frame.note, frame.payload).await,
            FrameKind::Control => match wire::parse_control(frame.payload) {
                Ok(ClientControl::Join) => self.start_join(sink, frame.note).await,
                Ok(ClientControl::Leave) => self.leave(frame.note).await,
                Ok(ClientControl::Unknown) => Ok(()),
                Err(_) => {
                    self.send_control(sink, frame.note, &wire::error("bad_control"))
                        .await
                }
            },
        }
    }

    fn unblock(&mut self) -> Res {
        let now = Instant::now();
        self.blocked_until = None;
        if let Some(since) = self.throttle_since
            && now.saturating_duration_since(since) >= self.rt.config().throttle_close_after
        {
            return Err(End::Close(1008));
        }
        Ok(())
    }

    async fn on_sync(&mut self, sink: &mut Sink, note: Uuid, payload: &[u8]) -> Res {
        let now = Instant::now();
        self.sync_bucket.refill(now);
        if self.sync_bucket.full() {
            // A calm moment: the throttling is no longer continuous.
            self.throttle_since = None;
        }
        self.sync_bucket.take(now);
        if let Some(at) = self.sync_bucket.ready_at(now) {
            // Over the rate: stop reading until a token is back (nothing is dropped).
            self.blocked_until = Some(at);
            self.throttle_since.get_or_insert(now);
        }
        let Some(j) = self.joined.get(&note) else {
            return self
                .send_control(sink, note, &wire::error("not_joined"))
                .await;
        };
        let (handle, session, read_only) = (j.handle.clone(), j.session, j.read_only());
        match wire::decode_sync(payload) {
            Ok(inbound) => {
                // The move's barrier: an update is admitted and held until the actor has it, or
                // the socket closes with 1013 while the instance is moving.
                let Ok(_hold) = self.rt.admit_update() else {
                    return Err(End::Close(1013));
                };
                // A gone actor means the socket is being closed; the message is moot.
                let _ = handle.inbound(session, inbound).await;
                Ok(())
            }
            Err(_) if read_only => {
                tracing::debug!(%note, "a read-only session's malformed sync frame was dropped");
                Ok(())
            }
            Err(_) => self.resync(sink, note).await,
        }
    }

    /// Ends the session on `note` with `closed{resync}`: the client rejoins and resynchronizes.
    async fn resync(&mut self, sink: &mut Sink, note: Uuid) -> Res {
        self.drop_note(note).await;
        self.send_control(sink, note, &wire::closed(ClosedReason::Resync))
            .await
    }

    async fn on_awareness(&mut self, note: Uuid, payload: &[u8]) -> Res {
        let now = Instant::now();
        if !self.aware_bucket.try_take(now) {
            return Ok(());
        }
        if payload.len() > self.rt.config().awareness_max_bytes {
            tracing::debug!(%note, "an oversized awareness frame was dropped");
            return Ok(());
        }
        let Some(j) = self.joined.get_mut(&note) else {
            return Ok(());
        };
        let Ok(entries) = wire::decode_awareness(payload) else {
            return Ok(());
        };
        let user = self.user;
        let mut accepted = Vec::with_capacity(entries.len());
        for entry in entries {
            if entry.json == "null" {
                // A client may remove only the states it announced.
                if j.clients.remove(&entry.client) {
                    accepted.push(entry);
                }
            } else if state_belongs_to(&entry.json, user) {
                j.clients.insert(entry.client);
                accepted.push(entry);
            } else {
                tracing::debug!(%note, "an awareness state for another user was dropped");
            }
        }
        if !accepted.is_empty() {
            let (handle, session) = (j.handle.clone(), j.session);
            let _ = handle.inbound(session, Inbound::Awareness(accepted)).await;
        }
        Ok(())
    }

    // ------------------------------------------------------------------ joining

    async fn start_join(&mut self, sink: &mut Sink, note: Uuid) -> Res {
        if note.is_nil() {
            return self
                .send_control(sink, note, &wire::error("bad_note"))
                .await;
        }
        if self.joined.contains_key(&note) || self.joining.contains_key(&note) {
            return Ok(());
        }
        if self.joined.len() + self.joining.len() >= MAX_NOTES {
            return self
                .send_control(sink, note, &wire::error("too_many_notes"))
                .await;
        }
        // The last check may be seconds old, and a document nobody has open yet gets no notice of
        // a change either: whoever opens one is asked for again.
        (self.socket.evict_cached_user)(UserId::from_uuid(self.user));
        match self.auth.recheck().await {
            Err(end) => return Err(End::Close(end.close_code().code())),
            Ok(Recheck::Unavailable) => {
                return self
                    .send_control(sink, note, &wire::closed(ClosedReason::Capacity))
                    .await;
            }
            Ok(Recheck::Changed) => {
                self.access_generation += 1;
                self.reevaluate(sink).await?;
            }
            Ok(Recheck::Unchanged) => {}
        }
        let tag = self.next_tag;
        self.next_tag += 1;
        self.by_tag.insert(tag, note);
        self.joining.insert(
            note,
            Joining {
                tag,
                generation: self.access_generation,
                held: Vec::new(),
            },
        );
        let (session, mut rx) = SessionHandle::channel_with(self.user, Arc::clone(&self.backlog));
        let out = self.out_tx.clone();
        tokio::spawn(async move {
            while let Some(message) = rx.recv().await {
                let size = message.approx_bytes();
                if out.send((tag, size, message)).is_err() {
                    break;
                }
            }
        });
        let rt = self.rt.clone();
        let principal = self.principal();
        let done = self.done_tx.clone();
        tokio::spawn(async move {
            let outcome = authorize_and_join(&rt, &principal, note, session).await;
            let _ = done.send(JoinDone { note, tag, outcome });
        });
        Ok(())
    }

    async fn finish_join(&mut self, sink: &mut Sink, done: JoinDone) -> Res {
        let JoinDone { note, tag, outcome } = done;
        let current = self.joining.get(&note).is_some_and(|j| j.tag == tag);
        if !current {
            // The client left (or the socket moved on) while the join ran.
            if let JoinOutcome::Joined {
                handle, session, ..
            } = outcome
            {
                let _ = handle.leave(session).await;
            }
            return Ok(());
        }
        let Some(joining) = self.joining.remove(&note) else {
            return Ok(());
        };
        match outcome {
            JoinOutcome::Socket(code) => Err(End::Close(code)),
            JoinOutcome::Closed(reason) => {
                self.by_tag.remove(&tag);
                self.send_control(sink, note, &wire::closed(reason)).await
            }
            JoinOutcome::Joined {
                handle,
                session,
                info,
                mut access,
                mut block,
            } => {
                if joining.generation != self.access_generation {
                    // Access was re-evaluated while this join ran; its verdict may predate
                    // that, so it is decided again before anything is sent.
                    let principal = self.principal();
                    let authority = &self.rt.deps().authority;
                    let fresh = authority.verdicts(&principal, &[note]).await;
                    match fresh.as_ref().map(|v| v.get(&note)) {
                        Ok(Some(Verdict::Open(now))) => {
                            access = now.clone();
                            let fresh_block =
                                block_of(authority.enabled(&principal), now.may_write);
                            match (block, fresh_block) {
                                (None, Some(reason)) => {
                                    let _ = handle.set_read_only(session, reason).await;
                                }
                                (Some(_), None) => {
                                    let _ = handle.set_writable(session, true).await;
                                }
                                _ => {}
                            }
                            block = fresh_block;
                        }
                        Ok(other) => {
                            let reason = match other {
                                Some(Verdict::Closed(reason)) => *reason,
                                _ => ClosedReason::NotFound,
                            };
                            let _ = handle.leave(session).await;
                            self.by_tag.remove(&tag);
                            return self.send_control(sink, note, &wire::closed(reason)).await;
                        }
                        Err(_) => {
                            let _ = handle.leave(session).await;
                            return Err(End::Close(1013));
                        }
                    }
                }
                let too_large = info.read_only == Some(ReadOnlyReason::TooLarge);
                self.joined.insert(
                    note,
                    Joined {
                        handle,
                        session,
                        tag,
                        role: access.role,
                        scope: access.scope,
                        block,
                        too_large,
                        clients: HashSet::new(),
                    },
                );
                self.send_joined(sink, note).await?;
                self.send_binary(
                    sink,
                    wire::encode_frame(
                        FrameKind::Sync,
                        note,
                        &wire::encode_sync(&SyncOut::Step1(info.state_vector)),
                    ),
                )
                .await?;
                if !info.awareness.is_empty() {
                    self.send_binary(
                        sink,
                        wire::encode_frame(
                            FrameKind::Awareness,
                            note,
                            &wire::encode_awareness(&info.awareness),
                        ),
                    )
                    .await?;
                }
                let reason = if too_large {
                    Some(ReadOnlyReason::TooLarge)
                } else {
                    block
                };
                if let Some(reason) = reason {
                    self.send_control(sink, note, &wire::read_only(reason))
                        .await?;
                }
                for out in joining.held {
                    self.deliver(sink, note, out).await?;
                }
                Ok(())
            }
        }
    }

    async fn leave(&mut self, note: Uuid) -> Res {
        self.drop_note(note).await;
        Ok(())
    }

    /// Forgets `note` (joined or joining) and tells its actor. Queued messages for it are
    /// discarded from now on.
    async fn drop_note(&mut self, note: Uuid) {
        if let Some(joining) = self.joining.remove(&note) {
            self.by_tag.remove(&joining.tag);
        }
        if let Some(j) = self.joined.remove(&note) {
            self.by_tag.remove(&j.tag);
            let _ = j.handle.leave(j.session).await;
        }
    }

    async fn leave_all(&mut self) {
        let notes: Vec<Uuid> = self.joined.keys().copied().collect();
        for note in notes {
            self.drop_note(note).await;
        }
    }

    // ------------------------------------------------------------------ the actor's messages

    async fn on_out(&mut self, sink: &mut Sink, tag: u64, out: SessionOut) -> Res {
        let Some(&note) = self.by_tag.get(&tag) else {
            // A note the session left or lost: its queued messages are never delivered.
            return Ok(());
        };
        if let Some(joining) = self.joining.get_mut(&note)
            && joining.tag == tag
        {
            joining.held.push(out);
            return Ok(());
        }
        if self.joined.get(&note).is_some_and(|j| j.tag == tag) {
            self.deliver(sink, note, out).await
        } else {
            Ok(())
        }
    }

    async fn deliver(&mut self, sink: &mut Sink, note: Uuid, out: SessionOut) -> Res {
        match out {
            SessionOut::Sync { message, .. } => {
                let payload = wire::encode_sync(&message);
                self.send_binary(sink, wire::encode_frame(FrameKind::Sync, note, &payload))
                    .await
            }
            SessionOut::Awareness { entries, .. } => {
                let payload = wire::encode_awareness(&entries);
                self.send_binary(
                    sink,
                    wire::encode_frame(FrameKind::Awareness, note, &payload),
                )
                .await
            }
            SessionOut::Persisted { upto, .. } => {
                self.send_control(sink, note, &wire::persisted(upto)).await
            }
            SessionOut::ReadOnly { reason, .. } => {
                if reason == ReadOnlyReason::TooLarge
                    && let Some(j) = self.joined.get_mut(&note)
                {
                    j.too_large = true;
                }
                self.send_control(sink, note, &wire::read_only(reason))
                    .await
            }
            SessionOut::Warning { .. } => self.send_control(sink, note, &wire::warning()).await,
            SessionOut::Closed { reason, .. } => {
                if let Some(j) = self.joined.remove(&note) {
                    self.by_tag.remove(&j.tag);
                }
                self.send_control(sink, note, &wire::closed(reason)).await
            }
            SessionOut::CloseSocket { code } => Err(End::Close(code)),
        }
    }

    // ------------------------------------------------------------------ re-evaluation

    async fn on_access(&mut self, sink: &mut Sink, event: AccessEvent) -> Res {
        let pending = !self.joining.is_empty();
        let affected = match event {
            AccessEvent::All => !self.joined.is_empty() || pending,
            // A document without a scope is affected by every scope event.
            AccessEvent::Scope(scope) => {
                self.joined
                    .values()
                    .any(|j| j.scope.is_none_or(|s| s == scope))
                    || pending
            }
            AccessEvent::Doc(doc) => self.joined.contains_key(&doc) || pending,
        };
        if !affected {
            return Ok(());
        }
        // The leader's cached principal of this user may predate the change.
        (self.socket.evict_cached_user)(UserId::from_uuid(self.user));
        self.recheck(sink).await
    }

    /// Re-authenticates, then re-authorizes every joined note with the fresh principal.
    async fn recheck(&mut self, sink: &mut Sink) -> Res {
        self.access_generation += 1;
        if let Err(end) = self.auth.recheck().await {
            return Err(End::Close(end.close_code().code()));
        }
        self.reevaluate(sink).await
    }

    async fn reevaluate(&mut self, sink: &mut Sink) -> Res {
        if self.joined.is_empty() {
            self.last_eval_ok = Instant::now();
            return Ok(());
        }
        let notes: Vec<Uuid> = self.joined.keys().copied().collect();
        let principal = self.principal();
        let authority = Arc::clone(&self.rt.deps().authority);
        let Ok(verdicts) = authority.verdicts(&principal, &notes).await else {
            // The check cannot run: keep the session, but not beyond the authentication age
            // bound (ADR-0005).
            let age = Instant::now().saturating_duration_since(self.last_eval_ok);
            if age >= self.socket.realtime.timings.max_auth_age {
                return Err(End::Close(1013));
            }
            return Ok(());
        };
        self.last_eval_ok = Instant::now();
        let enabled = authority.enabled(&principal);
        for note in notes {
            let verdict = verdicts
                .get(&note)
                .cloned()
                .unwrap_or(Verdict::Closed(ClosedReason::NotFound));
            match verdict {
                Verdict::Closed(reason) => {
                    self.drop_note(note).await;
                    self.send_control(sink, note, &wire::closed(reason)).await?;
                }
                Verdict::Open(access) => {
                    self.apply_access(sink, note, access, enabled).await?;
                }
            }
        }
        Ok(())
    }

    async fn apply_access(
        &mut self,
        sink: &mut Sink,
        note: Uuid,
        access: DocAccess,
        enabled: bool,
    ) -> Res {
        let block = block_of(enabled, access.may_write);
        let Some(j) = self.joined.get_mut(&note) else {
            return Ok(());
        };
        let changed = j.role != access.role || j.block != block;
        j.role = access.role;
        j.scope = access.scope;
        let (handle, session) = (j.handle.clone(), j.session);
        let previous = std::mem::replace(&mut j.block, block);
        match (previous, block) {
            (None, Some(reason)) => {
                // Read-only before the next frame of this session is accepted.
                let _ = handle.set_read_only(session, reason).await;
            }
            (Some(_), None) => {
                let _ = handle.set_writable(session, true).await;
            }
            _ => {}
        }
        if changed {
            self.send_joined(sink, note).await?;
        }
        Ok(())
    }
}

/// Why a session without write permission is read-only: the module switch first, else role or
/// scopes.
fn block_of(enabled: bool, may_write: bool) -> Option<ReadOnlyReason> {
    if !enabled {
        Some(ReadOnlyReason::Disabled)
    } else if may_write {
        None
    } else {
        Some(ReadOnlyReason::Role)
    }
}

/// Whether the awareness state's `user.id` is `user`.
fn state_belongs_to(json: &str, user: Uuid) -> bool {
    serde_json::from_str::<Value>(json)
        .ok()
        .and_then(|v| {
            v.get("user")?
                .get("id")?
                .as_str()
                .and_then(|id| Uuid::parse_str(id).ok())
        })
        .is_some_and(|id| id == user)
}

async fn authorize_and_join(
    rt: &CollabRuntime,
    principal: &Principal,
    note: Uuid,
    session: SessionHandle,
) -> JoinOutcome {
    let authority = &rt.deps().authority;
    let verdicts = authority.verdicts(principal, &[note]).await;
    let access = match verdicts {
        Err(_) => return JoinOutcome::Socket(1013),
        Ok(verdicts) => match verdicts.get(&note) {
            Some(Verdict::Open(access)) => access.clone(),
            // Unreadable, trashed or missing: indistinguishable (D9).
            _ => return JoinOutcome::Closed(ClosedReason::NotFound),
        },
    };
    if let Some(hooks) = &rt.config().hooks {
        hooks.before_join(note, principal.user_id.as_uuid()).await;
    }
    let block = block_of(authority.enabled(principal), access.may_write);
    let session_id = session.id;
    match rt.registry().join(note, session, block.is_none()).await {
        Ok((handle, info)) => JoinOutcome::Joined {
            handle,
            session: session_id,
            info,
            access,
            block,
        },
        Err(OpenError::NotFound) => JoinOutcome::Closed(ClosedReason::NotFound),
        Err(OpenError::Capacity) => JoinOutcome::Closed(ClosedReason::Capacity),
        Err(OpenError::NotLeader) => JoinOutcome::Socket(1012),
        Err(OpenError::Unavailable) => JoinOutcome::Socket(1013),
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn awareness_states_must_name_the_session_user() {
        let user = Uuid::now_v7();
        let json = format!(r#"{{"user":{{"id":"{user}","name":"Fictional"}},"cursor":1}}"#);
        assert!(state_belongs_to(&json, user));
        assert!(!state_belongs_to(&json, Uuid::now_v7()));
        assert!(!state_belongs_to("{}", user));
        assert!(!state_belongs_to("not json", user));
        assert!(!state_belongs_to(r#"{"user":{"id":7}}"#, user));
    }

    #[tokio::test(start_paused = true)]
    async fn the_bucket_refills_over_time_and_reports_when_a_token_is_back() {
        let start = Instant::now();
        let mut bucket = Bucket::new(10, start);
        for _ in 0..10 {
            assert!(bucket.try_take(start));
        }
        assert!(!bucket.try_take(start));
        assert!(bucket.ready_at(start).is_some());
        let later = start + Duration::from_millis(250);
        // 250 ms at 10 per second is two and a half tokens.
        assert!(bucket.try_take(later));
        assert!(bucket.try_take(later));
        assert!(!bucket.try_take(later));
        // A frame that was read takes a token even when none is left.
        bucket.take(later);
        assert!(bucket.ready_at(later).unwrap() > later);
        let much_later = start + Duration::from_secs(5);
        bucket.refill(much_later);
        assert!(bucket.full());
    }

    #[test]
    fn the_switch_outranks_the_role() {
        assert_eq!(block_of(false, true), Some(ReadOnlyReason::Disabled));
        assert_eq!(block_of(true, false), Some(ReadOnlyReason::Role));
        assert_eq!(block_of(true, true), None);
    }

    // ---- The socket's lifecycle over a real WebSocket, without a database -------------------
    //
    // These tests need no Postgres: a leader state is set directly and the document store is
    // never reached, except by the join test, whose load fails fast. Joined-session behaviour
    // (role downgrade, 4008, resync) needs documents and is part of the Postgres contract suite.

    use std::net::SocketAddr;
    use std::sync::Mutex;

    use axum::http::HeaderValue;
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    use tokio_tungstenite::tungstenite::protocol::Message as ClientMessage;
    use wrapt_core::auth::{AuthError, AuthFuture, Authenticated};
    use wrapt_core::principal::{PrincipalKind, Role};

    use crate::config::CollabConfig;
    use crate::testing::null_deps;

    const PATH: &str = "/api/v1/boards/collab";

    #[derive(Clone, Copy)]
    enum Mode {
        Valid,
        Revoked,
        Unavailable,
    }

    struct FakeAuth {
        mode: Mutex<Mode>,
        user: UserId,
    }

    impl FakeAuth {
        fn new(mode: Mode) -> Arc<Self> {
            Arc::new(Self {
                mode: Mutex::new(mode),
                user: UserId::new(),
            })
        }

        fn set(&self, mode: Mode) {
            *self.mode.lock().unwrap() = mode;
        }
    }

    impl Authenticator for FakeAuth {
        fn authenticate<'a>(&'a self, _: &'a Credentials) -> AuthFuture<'a> {
            let mode = *self.mode.lock().unwrap();
            let user = self.user;
            Box::pin(async move {
                match mode {
                    Mode::Valid => Ok(Authenticated {
                        principal: Arc::new(Principal::new(
                            user,
                            Role::Member,
                            PrincipalKind::Session,
                        )),
                        credential_id: Uuid::nil(),
                        access_fingerprint: "f".to_owned(),
                        csrf_token: None,
                    }),
                    Mode::Revoked => Err(AuthError::Unauthenticated),
                    Mode::Unavailable => Err(AuthError::Unavailable),
                }
            })
        }
    }

    struct Server {
        addr: SocketAddr,
        runtime: CollabRuntime,
        auth: Arc<FakeAuth>,
        recheck: RecheckBus,
    }

    async fn server(mode: Mode, leading: bool, timings: Option<wrapt_realtime::Timings>) -> Server {
        let runtime = CollabRuntime::with_config(null_deps(), CollabConfig::default());
        if leading {
            runtime.fence().lead(1);
        }
        let auth = FakeAuth::new(mode);
        let recheck = RecheckBus::new();
        let mut realtime = RealtimeConfig::default();
        if let Some(timings) = timings {
            realtime.timings = timings;
        }
        let deps = SocketDeps {
            authenticator: auth.clone(),
            realtime,
            recheck: recheck.clone(),
            evict_cached_user: Arc::new(|_| {}),
        };
        let app = routes(runtime.clone(), deps, PATH);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Server {
            addr,
            runtime,
            auth,
            recheck,
        }
    }

    type Client = tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >;

    async fn connect(
        addr: SocketAddr,
        path: &str,
    ) -> Result<Client, tokio_tungstenite::tungstenite::Error> {
        let request = format!("ws://{addr}{path}").into_client_request().unwrap();
        tokio_tungstenite::connect_async(request)
            .await
            .map(|(ws, _)| ws)
    }

    /// The close code of the server's close frame (waits at most 5 s).
    async fn close_code(ws: &mut Client) -> u16 {
        let wait = async {
            loop {
                match ws.next().await {
                    Some(Ok(ClientMessage::Close(Some(frame)))) => return u16::from(frame.code),
                    Some(Ok(ClientMessage::Close(None))) => return 1005,
                    Some(Ok(_)) => {}
                    Some(Err(error)) => panic!("the socket failed: {error}"),
                    None => panic!("the socket ended without a close frame"),
                }
            }
        };
        timeout(Duration::from_secs(5), wait)
            .await
            .expect("a close frame arrives")
    }

    fn http_status(error: tokio_tungstenite::tungstenite::Error) -> (u16, Option<String>) {
        match error {
            tokio_tungstenite::tungstenite::Error::Http(response) => (
                response.status().as_u16(),
                response
                    .headers()
                    .get("retry-after")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_owned),
            ),
            other => panic!("expected an HTTP refusal, got {other}"),
        }
    }

    #[tokio::test]
    async fn a_standby_answers_503_with_retry_after_before_the_upgrade() {
        let server = server(Mode::Valid, false, None).await;
        let error = connect(server.addr, PATH).await.map(|_| ()).unwrap_err();
        assert_eq!(http_status(error), (503, Some("1".to_owned())));
    }

    #[tokio::test]
    async fn the_route_exists_only_at_the_path_the_module_mounts_it() {
        let server = server(Mode::Valid, true, None).await;
        let error = connect(server.addr, "/api/v1/collab")
            .await
            .map(|_| ())
            .unwrap_err();
        assert_eq!(http_status(error).0, 404);
        assert!(connect(server.addr, PATH).await.is_ok());
    }

    #[tokio::test]
    async fn a_foreign_origin_is_refused_before_the_upgrade() {
        let server = server(Mode::Valid, true, None).await;
        let mut request = format!("ws://{}{PATH}", server.addr)
            .into_client_request()
            .unwrap();
        request
            .headers_mut()
            .insert("origin", HeaderValue::from_static("https://evil.example"));
        let error = tokio_tungstenite::connect_async(request)
            .await
            .map(|_| ())
            .unwrap_err();
        assert_eq!(http_status(error).0, 403);
    }

    #[tokio::test]
    async fn credentials_that_do_not_authenticate_close_with_4401() {
        let server = server(Mode::Revoked, true, None).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        assert_eq!(close_code(&mut ws).await, 4401);
    }

    #[tokio::test]
    async fn an_unavailable_authenticator_closes_with_1013() {
        let server = server(Mode::Unavailable, true, None).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        assert_eq!(close_code(&mut ws).await, 1013);
    }

    #[tokio::test]
    async fn losing_the_leadership_closes_open_sockets_with_1012() {
        let server = server(Mode::Valid, true, None).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        // The upgrade has completed; give the connection task a moment to authenticate.
        tokio::time::sleep(Duration::from_millis(100)).await;
        server.runtime.fence().lose(1);
        assert_eq!(close_code(&mut ws).await, 1012);
        // A new upgrade is refused until a leader is elected again.
        let error = connect(server.addr, PATH).await.map(|_| ()).unwrap_err();
        assert_eq!(http_status(error).0, 503);
    }

    #[tokio::test]
    async fn a_revoked_credential_ends_an_open_socket_at_the_nudge_with_4401() {
        let server = server(Mode::Valid, true, None).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        server.auth.set(Mode::Revoked);
        // Another user's nudge does not end it; the user's own does.
        server.recheck.notify(RecheckTarget::User(Uuid::now_v7()));
        server
            .recheck
            .notify(RecheckTarget::User(server.auth.user.as_uuid()));
        assert_eq!(close_code(&mut ws).await, 4401);
    }

    #[tokio::test]
    async fn the_periodic_re_authentication_ends_a_revoked_socket_with_4401() {
        let timings = wrapt_realtime::Timings {
            reauth_interval: Duration::from_millis(100),
            max_auth_age: Duration::from_secs(5),
            ..wrapt_realtime::Timings::default()
        };
        let server = server(Mode::Valid, true, Some(timings)).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        server.auth.set(Mode::Revoked);
        assert_eq!(close_code(&mut ws).await, 4401);
    }

    #[tokio::test]
    async fn an_authenticator_that_stays_unavailable_ends_the_socket_at_the_age_bound_with_1013() {
        let timings = wrapt_realtime::Timings {
            reauth_interval: Duration::from_millis(100),
            max_auth_age: Duration::from_millis(500),
            ..wrapt_realtime::Timings::default()
        };
        let server = server(Mode::Valid, true, Some(timings)).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        tokio::time::sleep(Duration::from_millis(50)).await;
        server.auth.set(Mode::Unavailable);
        assert_eq!(close_code(&mut ws).await, 1013);
    }

    #[tokio::test]
    async fn a_join_that_cannot_load_the_document_closes_the_socket_with_1013() {
        // The authority opens every document; the store is not there, so the load fails.
        let server = server(Mode::Valid, true, None).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        join(&mut ws, Uuid::now_v7()).await;
        assert_eq!(close_code(&mut ws).await, 1013);
    }

    async fn join(ws: &mut Client, note: Uuid) {
        let join = wire::control_frame(note, &serde_json::json!({"t": "join"}));
        ws.send(ClientMessage::Binary(join.into())).await.unwrap();
    }

    #[tokio::test]
    async fn a_join_asks_who_the_caller_is_now() {
        let server = server(Mode::Valid, true, None).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        server.auth.set(Mode::Revoked);
        // Nothing says that the caller changed, and the next tick is seconds away.
        join(&mut ws, Uuid::now_v7()).await;
        assert_eq!(close_code(&mut ws).await, 4401);
    }

    #[tokio::test]
    async fn a_join_opens_nothing_while_nobody_says_who_the_caller_is() {
        let server = server(Mode::Valid, true, None).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        server.auth.set(Mode::Unavailable);
        let note = Uuid::now_v7();
        join(&mut ws, note).await;
        let answer = timeout(Duration::from_secs(5), ws.next()).await.unwrap();
        let Some(Ok(ClientMessage::Binary(answer))) = answer else {
            panic!("the socket stays open: {answer:?}");
        };
        // The browser tries this document again later; the others on the socket stay open.
        let wanted = wire::control_frame(note, &wire::closed(ClosedReason::Capacity));
        assert_eq!(&answer[..], &wanted[..]);
        // With an answer the join goes on, here to a store that is not there.
        server.auth.set(Mode::Valid);
        join(&mut ws, note).await;
        assert_eq!(close_code(&mut ws).await, 1013);
    }

    #[tokio::test]
    async fn text_frames_close_the_socket_with_1003() {
        let server = server(Mode::Valid, true, None).await;
        let mut ws = connect(server.addr, PATH).await.unwrap();
        ws.send(ClientMessage::Text("hello".into())).await.unwrap();
        assert_eq!(close_code(&mut ws).await, 1003);
    }

    #[test]
    fn close_codes_have_reasons() {
        for (code, reason) in [
            (4401, "authentication ended"),
            (1013, "try again later"),
            (1012, "leader change"),
            (1008, "policy"),
            (4008, "slow consumer"),
        ] {
            assert_eq!(close_reason(code), reason);
        }
        assert_eq!(close_reason(4999), "closed");
    }
}
