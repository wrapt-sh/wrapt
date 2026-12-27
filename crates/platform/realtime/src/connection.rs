//! The per-connection protocol (KR8 plan D8, D10, D11, D12): one WebSocket from `hello` to
//! the close.
//!
//! [`serve_connection`] runs a connection over a [`WsRead`] and a [`WsWrite`] (the HTTP adapter
//! maps axum's socket onto them; tests use [`crate::transport::memory`]). It is one future,
//! polled by the caller's task, made of
//!
//! * a **reader** that handles frames strictly in order: a frame's effects (registration in the
//!   hub, frames queued) are complete before the next frame is read, and every frame to the
//!   client goes through the connection's one FIFO queue, so a `pong` follows the effects of
//!   the frames before its `ping` (UI2 D26). The reader also owns the clocks: the `hello`
//!   deadline, the idle timeout, the token bucket, and re-authentication;
//! * a **writer** that pops the queue ([`ConnHandle::next`]) and writes text frames, sends a
//!   WebSocket ping every `ping_interval`, and writes the close.
//!
//! Dropping the future (or any end) disconnects the connection from the hub exactly once.
//!
//! **Control frames.** The reader hands WebSocket pongs to the writer through a one-slot
//! mailbox: a later ping replaces an unsent pong (RFC 6455 allows answering only the most
//! recent ping), so no queue grows behind a blocked writer. WebSocket pings and pongs from
//! the client are counted against their own token bucket (`inbound_per_second`, like text
//! frames) but never wait: a peer over the budget is closed with `1008`.
//!
//! **Closes.** `1008` for no `hello` in time, a frame before `hello` (after an `error
//! hello_required`), a frame over `max_inbound_bytes` (chosen over `1009` so that the close
//! codes stay the ones of the protocol schema) and for a user over the connection cap; `1003`
//! for a binary frame; `1001` for an idle connection; `4401` when re-authentication says the
//! session ended; `1013` when authentication or authorization is unavailable or too old;
//! `4008` when the hub reports a slow consumer. Protocol closes first write the frames
//! already queued (so the `error` that explains them arrives); closes that follow a
//! revocation, an idle timeout or a slow consumer do not write anything more.
//!
//! **Re-authentication (D11).** Every `reauth_interval` and whenever the hub's sweep signal
//! changes, the connection runs the authenticator again with its original credentials. The
//! time of the last success is kept; once it is older than `max_auth_age` the connection
//! closes with `1013`, whatever the authenticator answers (or does not answer) in between.
//! A new access fingerprint re-authorizes every subscription under the new principal and swaps
//! the principal in the hub in one step (`WsHub::swap_principal`). Because the reader handles
//! one thing at a time, a principal change never interleaves with an unfinished `hello`.

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use tokio::sync::Notify;
use tokio::time::{
    Instant, MissedTickBehavior, interval_at, sleep, sleep_until, timeout, timeout_at,
};
use wrapt_core::auth::{AuthError, Authenticated, Authenticator, Credentials};
use wrapt_core::principal::Principal;
use wrapt_core::time::Clock;

use crate::authorize::{AuthorizeMode, Decision, SubscriptionAuthorizer};
use crate::config::RealtimeConfig;
use crate::error::HubError;
use crate::hub::{ConnHandle, ConnId, Outbound, SubId, WsHub};
use crate::metrics::Metrics;
use crate::outbound::QueuedFrame;
use crate::protocol::{ClientFrame, CloseCode, ErrorCode, Resume, ServerFrame, SubSpec};
use crate::replay::{ReplayError, ReplayOutcome, Replayer};
use crate::stream_hub::StreamHub;
use crate::streams::ChannelTopic;
use crate::topic::Topic;
use crate::transport::{WsMessage, WsRead, WsWrite};

/// Completes a `hello`: replays what the client missed and releases the held frames.
/// [`Replayer`] is the production implementation.
pub trait Resumer: Send + Sync {
    /// See [`Replayer::finish_hello`].
    fn finish_hello<'a>(
        &'a self,
        conn: ConnId,
        subs: &'a [(SubId, Topic)],
        p: u64,
        resume: Option<u64>,
    ) -> BoxFuture<'a, Result<ReplayOutcome, ReplayError>>;
}

impl Resumer for Replayer {
    fn finish_hello<'a>(
        &'a self,
        conn: ConnId,
        subs: &'a [(SubId, Topic)],
        p: u64,
        resume: Option<u64>,
    ) -> BoxFuture<'a, Result<ReplayOutcome, ReplayError>> {
        Box::pin(Replayer::finish_hello(self, conn, subs, p, resume))
    }
}

/// Everything a connection needs besides its socket and its caller.
pub struct ConnectionContext {
    /// The hub the connection registers with.
    pub hub: Arc<WsHub>,
    /// Finishes each `hello`.
    pub resumer: Arc<dyn Resumer>,
    /// Decides subscriptions.
    pub authorizer: Arc<dyn SubscriptionAuthorizer>,
    /// Re-authenticates the connection's credentials.
    pub authenticator: Arc<dyn Authenticator>,
    /// Limits and timings (validated by the caller).
    pub config: RealtimeConfig,
    /// The wall clock (for the delivery-time metric).
    pub clock: Arc<dyn Clock>,
    /// The metrics to move.
    pub metrics: Arc<Metrics>,
    /// Delivers `channel:` subscriptions; without it they are never started (the authorizer
    /// decides whether they are accepted at all).
    pub streams: Option<StreamHub>,
}

impl std::fmt::Debug for ConnectionContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectionContext").finish_non_exhaustive()
    }
}

/// How a connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectionEnd {
    /// The client closed the socket, or it vanished.
    ClientClosed,
    /// The server closed it with this code.
    Closed(CloseCode),
    /// The user already held the most connections one user may; closed with `1008`.
    TooManyConnections,
    /// Writing to the socket failed.
    TransportFailed,
}

/// What the reader asks the writer to do.
enum Ctl {
    /// Write this message as it is (a WebSocket pong).
    Raw(WsMessage),
    /// Write the frames already queued, then close with this code.
    Graceful(CloseCode),
}

#[derive(Default)]
struct ControlState {
    pong: Option<Vec<u8>>,
    graceful: Option<CloseCode>,
}

/// The reader's requests to the writer, bounded by construction: at most one pending pong (a
/// later ping replaces an unsent one: RFC 6455 section 5.5.3 lets an endpoint answer only the
/// most recent ping) and at most one pending graceful close. There is no queue to grow.
#[derive(Default)]
struct Control {
    state: Mutex<ControlState>,
    wake: Notify,
}

impl Control {
    fn state(&self) -> std::sync::MutexGuard<'_, ControlState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set_pong(&self, payload: Vec<u8>) {
        self.state().pong = Some(payload);
        self.wake.notify_one();
    }

    fn set_graceful(&self, code: CloseCode) {
        self.state().graceful.get_or_insert(code);
        self.wake.notify_one();
    }

    /// The next request, a pong before a close.
    fn take(&self) -> Option<Ctl> {
        let mut state = self.state();
        if let Some(payload) = state.pong.take() {
            return Some(Ctl::Raw(WsMessage::Pong(payload)));
        }
        state.graceful.take().map(Ctl::Graceful)
    }
}

/// Why the reader stopped.
enum Exit {
    /// The client closed the socket or it failed.
    ClientGone,
    /// Close with this code.
    Close { code: CloseCode, graceful: bool },
    /// The hub is closing the connection (its queue overflowed); the writer reports the code.
    HubClosing,
}

type Flow = ControlFlow<Exit>;

const CONTINUE: Flow = ControlFlow::Continue(());

const fn close(code: CloseCode, graceful: bool) -> Flow {
    ControlFlow::Break(Exit::Close { code, graceful })
}

/// Disconnects from the hub when the connection ends, however it ends.
struct Registration<'a> {
    cx: &'a ConnectionContext,
    id: ConnId,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.cx.hub.disconnect(self.id);
        if let Some(streams) = &self.cx.streams {
            streams.disconnect(self.id);
        }
        self.cx.metrics.observe_hub(&self.cx.hub.stats());
    }
}

/// Serves one connection until it ends.
///
/// `caller` is the result of authenticating the upgrade and `credentials` what it was
/// authenticated with (kept for re-authentication, D11). The returned future is `Send` when
/// the transport halves are.
pub async fn serve_connection<R: WsRead, W: WsWrite>(
    cx: &ConnectionContext,
    caller: Authenticated,
    credentials: Credentials,
    read: R,
    mut write: W,
) -> ConnectionEnd {
    let Ok(handle) = cx.hub.try_connect(
        Arc::clone(&caller.principal),
        cx.config.limits.max_connections_per_user,
    ) else {
        write_close(&mut write, CloseCode::Policy, cx.config.timings.close_grace).await;
        return ConnectionEnd::TooManyConnections;
    };
    let _registration = Registration {
        cx,
        id: handle.id(),
    };
    cx.metrics.observe_hub(&cx.hub.stats());

    let control = Arc::new(Control::default());
    let writer = write_loop(cx, handle.clone(), write, Arc::clone(&control));
    let mut session = Session::new(
        cx,
        handle.clone(),
        Arc::clone(&control),
        credentials,
        &caller,
    );
    let reader = session.run(read);
    tokio::pin!(writer, reader);
    let grace = cx.config.timings.close_grace;
    tokio::select! {
        end = &mut writer => end,
        exit = &mut reader => match exit {
            Exit::ClientGone => ConnectionEnd::ClientClosed,
            Exit::Close { code, graceful } => {
                if graceful {
                    control.set_graceful(code);
                } else {
                    handle.request_close(code);
                }
                let _ = timeout(grace, &mut writer).await;
                ConnectionEnd::Closed(code)
            }
            Exit::HubClosing => {
                let end = timeout(grace, &mut writer).await;
                end.unwrap_or(ConnectionEnd::Closed(
                    handle.close_code().unwrap_or(CloseCode::SlowConsumer),
                ))
            }
        },
        // A close requested from outside (the hub's overflow, the drain, the sweep) is seen
        // here even while the writer is stuck inside a socket write and the reader is busy
        // answering pings. The writer gets `close_grace` to send the close frame; then the
        // connection ends and the transport is dropped.
        code = handle.closed() => {
            timeout(grace, &mut writer)
                .await
                .unwrap_or(ConnectionEnd::Closed(code))
        }
    }
}

async fn write_close<W: WsWrite>(write: &mut W, code: CloseCode, limit: Duration) {
    let close = async {
        let _ = write
            .send(WsMessage::Close(Some((
                code.code(),
                code.name().to_owned(),
            ))))
            .await;
        let _ = write.close().await;
    };
    let _ = timeout(limit, close).await;
}

/// One socket write, given up after `limit`: a peer that stopped reading must not hold the
/// connection by blocking its writer.
async fn send_within<W: WsWrite>(write: &mut W, message: WsMessage, limit: Duration) -> bool {
    matches!(timeout(limit, write.send(message)).await, Ok(Ok(())))
}

// ---- the writer -------------------------------------------------------------------------------

async fn write_loop<W: WsWrite>(
    cx: &ConnectionContext,
    handle: ConnHandle,
    mut write: W,
    control: Arc<Control>,
) -> ConnectionEnd {
    let ping = cx.config.timings.ping_interval;
    let limit = cx.config.timings.write_timeout;
    let mut pings = interval_at(Instant::now() + ping, ping);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            () = control.wake.notified() => {
                while let Some(request) = control.take() {
                    match request {
                        Ctl::Raw(message) => {
                            if !send_within(&mut write, message, limit).await {
                                return ConnectionEnd::TransportFailed;
                            }
                        }
                        Ctl::Graceful(code) => {
                            while let Some(frame) = handle.try_pop() {
                                if write_frame(cx, &handle, &mut write, &frame, limit)
                                    .await
                                    .is_err()
                                {
                                    return ConnectionEnd::TransportFailed;
                                }
                            }
                            write_close(&mut write, code, limit).await;
                            return ConnectionEnd::Closed(code);
                        }
                    }
                }
            },
            _ = pings.tick() => {
                if !send_within(&mut write, WsMessage::Ping(Vec::new()), limit).await {
                    return ConnectionEnd::TransportFailed;
                }
            }
            next = handle.next() => match next {
                Outbound::Frame(frame) => {
                    if write_frame(cx, &handle, &mut write, &frame, limit).await.is_err() {
                        return ConnectionEnd::TransportFailed;
                    }
                }
                Outbound::Close(code) => {
                    cx.metrics.observe_hub(&cx.hub.stats());
                    write_close(&mut write, code, limit).await;
                    return ConnectionEnd::Closed(code);
                }
            },
        }
    }
}

/// Writes one frame and samples the metrics that depend on writes.
async fn write_frame<W: WsWrite>(
    cx: &ConnectionContext,
    handle: &ConnHandle,
    write: &mut W,
    frame: &QueuedFrame,
    limit: Duration,
) -> Result<(), ()> {
    cx.metrics
        .observe_queue_bytes(handle.queue_bytes() + frame.bytes());
    if !send_within(write, WsMessage::Text(frame.text().to_owned()), limit).await {
        return Err(());
    }
    if let Some(item) = frame.item() {
        let seconds = cx
            .clock
            .now()
            .as_jiff()
            .duration_since(item.occurred_at.as_jiff())
            .as_secs_f64()
            .max(0.0);
        cx.metrics.observe_change_delivery_seconds(seconds);
    }
    Ok(())
}

// ---- the reader -------------------------------------------------------------------------------

/// A token bucket: `rate` frames a second, a burst of `rate`. Excess frames wait.
struct Bucket {
    rate: f64,
    tokens: f64,
    last: Instant,
}

impl Bucket {
    fn new(per_second: u32) -> Self {
        let rate = f64::from(per_second);
        Self {
            rate,
            tokens: rate,
            last: Instant::now(),
        }
    }

    /// Takes a token if there is one.
    fn try_acquire(&mut self) -> bool {
        let now = Instant::now();
        let earned = now.saturating_duration_since(self.last).as_secs_f64() * self.rate;
        self.tokens = (self.tokens + earned).min(self.rate);
        self.last = now;
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }

    async fn acquire(&mut self) {
        while !self.try_acquire() {
            sleep(Duration::from_secs_f64((1.0 - self.tokens) / self.rate)).await;
        }
    }
}

struct Session<'a> {
    cx: &'a ConnectionContext,
    handle: ConnHandle,
    control: Arc<Control>,
    credentials: Credentials,
    principal: Arc<Principal>,
    fingerprint: String,
    last_ok: Instant,
    subs: HashSet<SubId>,
    helloed: bool,
    bucket: Bucket,
    /// WebSocket pings and pongs, which never wait: over the budget the peer is closed.
    control_budget: Bucket,
}

/// The error a topic gets before any lookup, if any.
fn local_rejection(topic: &Topic, streams: bool) -> Option<ErrorCode> {
    match topic {
        Topic::Presence(_) => Some(ErrorCode::Unsupported),
        Topic::Channel { .. } if !streams => Some(ErrorCode::Unsupported),
        t if !t.ref_is_canonical() => Some(ErrorCode::InvalidTopic),
        _ => None,
    }
}

fn error_frame(sub: Option<&str>, code: ErrorCode, message: Option<String>) -> ServerFrame {
    ServerFrame::Error {
        sub: sub.map(str::to_owned),
        code,
        message,
    }
}

impl<'a> Session<'a> {
    fn new(
        cx: &'a ConnectionContext,
        handle: ConnHandle,
        control: Arc<Control>,
        credentials: Credentials,
        caller: &Authenticated,
    ) -> Self {
        Self {
            cx,
            handle,
            control,
            credentials,
            principal: Arc::clone(&caller.principal),
            fingerprint: caller.access_fingerprint.clone(),
            last_ok: Instant::now(),
            subs: HashSet::new(),
            helloed: false,
            bucket: Bucket::new(cx.config.limits.inbound_per_second),
            control_budget: Bucket::new(cx.config.limits.inbound_per_second),
        }
    }

    async fn run<R: WsRead>(&mut self, mut read: R) -> Exit {
        let t = self.cx.config.timings;
        let start = Instant::now();
        let hello_deadline = start + t.hello_timeout;
        let mut idle_deadline = start + t.idle_timeout;
        let mut reauth = interval_at(start + t.reauth_interval, t.reauth_interval);
        reauth.set_missed_tick_behavior(MissedTickBehavior::Delay);
        let mut sweep = self.cx.hub.sweep_signal();
        loop {
            let age_deadline = self.last_ok + t.max_auth_age;
            let flow = tokio::select! {
                biased;
                () = sleep_until(age_deadline) => close(CloseCode::TryAgainLater, false),
                () = sleep_until(idle_deadline) => close(CloseCode::GoingAway, false),
                () = sleep_until(hello_deadline), if !self.helloed => close(CloseCode::Policy, true),
                _ = reauth.tick() => self.reauth().await,
                changed = sweep.changed() => {
                    if changed.is_ok() { self.reauth().await } else { CONTINUE }
                },
                message = read.next() => match message {
                    None | Some(Err(_)) => ControlFlow::Break(Exit::ClientGone),
                    Some(Ok(message)) => {
                        idle_deadline = Instant::now() + t.idle_timeout;
                        self.on_message(message).await
                    }
                },
            };
            if let ControlFlow::Break(exit) = flow {
                return exit;
            }
        }
    }

    /// Queues one of the connection's own frames.
    fn push(&self, frame: ServerFrame) -> Flow {
        match self.handle.push_direct(QueuedFrame::plain(frame)) {
            Ok(()) => CONTINUE,
            Err(_) => ControlFlow::Break(Exit::HubClosing),
        }
    }

    async fn on_message(&mut self, message: WsMessage) -> Flow {
        match message {
            WsMessage::Text(text) => {
                if text.len() > self.cx.config.limits.max_inbound_bytes {
                    return close(CloseCode::Policy, true);
                }
                let deadline = self.last_ok + self.cx.config.timings.max_auth_age;
                let work = async {
                    self.bucket.acquire().await;
                    self.on_text(&text).await
                };
                match timeout_at(deadline, work).await {
                    Ok(flow) => flow,
                    Err(_) => close(CloseCode::TryAgainLater, false),
                }
            }
            WsMessage::Binary(_) => close(CloseCode::UnsupportedData, true),
            WsMessage::Ping(payload) => self.control_frame(|control| control.set_pong(payload)),
            WsMessage::Pong(_) => self.control_frame(|_| {}),
            WsMessage::Close(_) => ControlFlow::Break(Exit::ClientGone),
        }
    }

    /// Counts a WebSocket ping or pong against the control-frame budget, then runs `act`. A
    /// peer over the budget is closed with `1008` at once, without waiting for it to read
    /// anything (a flood of control frames is not a keepalive).
    fn control_frame(&mut self, act: impl FnOnce(&Control)) -> Flow {
        if !self.control_budget.try_acquire() {
            return close(CloseCode::Policy, false);
        }
        act(&self.control);
        CONTINUE
    }

    async fn on_text(&mut self, text: &str) -> Flow {
        let frame = serde_json::from_str::<ClientFrame>(text);
        if !self.helloed {
            return match frame {
                Ok(ClientFrame::Hello { resume, subs, .. }) => self.hello(subs, resume).await,
                _ => match self.push(error_frame(None, ErrorCode::HelloRequired, None)) {
                    ControlFlow::Continue(()) => close(CloseCode::Policy, true),
                    other @ ControlFlow::Break(_) => other,
                },
            };
        }
        match frame {
            Err(_) | Ok(ClientFrame::Hello { .. }) => {
                self.push(error_frame(None, ErrorCode::InvalidFrame, None))
            }
            Ok(ClientFrame::Sub { id, topic, from }) => self.sub(id, &topic, from).await,
            Ok(ClientFrame::Unsub { id }) => {
                if self.cx.hub.unsubscribe(self.handle.id(), &id) {
                    self.stop_stream(&id);
                    self.subs.remove(&id);
                    self.cx.metrics.observe_hub(&self.cx.hub.stats());
                }
                CONTINUE
            }
            Ok(ClientFrame::Presence { .. }) => CONTINUE,
            Ok(ClientFrame::Ping) => self.push(ServerFrame::Pong),
        }
    }

    /// `hello` (D8): check, authorize, register, answer, replay.
    async fn hello(&mut self, specs: Vec<SubSpec>, resume: Option<Resume>) -> Flow {
        let max = self.cx.config.limits.max_subscriptions;
        let mut errors: Vec<(usize, ServerFrame)> = Vec::new();
        // An id that appears more than once is rejected in every entry (one error per entry):
        // the client drops each id an error names, so none of them may stay registered.
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for spec in &specs {
            *counts.entry(spec.id.as_str()).or_default() += 1;
        }
        let duplicated: HashSet<String> = counts
            .into_iter()
            .filter(|(_, n)| *n > 1)
            .map(|(id, _)| id.to_owned())
            .collect();
        let mut candidates: Vec<(usize, SubId, Topic)> = Vec::new();
        let mut froms: HashMap<SubId, u64> = HashMap::new();
        for (index, spec) in specs.into_iter().enumerate() {
            let id = spec.id;
            if let Some(from) = spec.from {
                froms.insert(id.clone(), from);
            }
            if duplicated.contains(&id) {
                errors.push((
                    index,
                    error_frame(Some(&id), ErrorCode::DuplicateSubscription, None),
                ));
                continue;
            }
            if candidates.len() >= max {
                errors.push((
                    index,
                    error_frame(Some(&id), ErrorCode::TooManySubscriptions, None),
                ));
                continue;
            }
            match Topic::parse(&spec.topic) {
                Err(_) => {
                    errors.push((index, error_frame(Some(&id), ErrorCode::InvalidTopic, None)));
                }
                Ok(topic) => match local_rejection(&topic, self.cx.streams.is_some()) {
                    Some(code) => errors.push((index, error_frame(Some(&id), code, None))),
                    None => candidates.push((index, id, topic)),
                },
            }
        }
        let topics: Vec<(SubId, Topic)> = candidates
            .iter()
            .map(|(_, id, topic)| (id.clone(), topic.clone()))
            .collect();
        let decisions = if topics.is_empty() {
            Vec::new()
        } else {
            match self
                .cx
                .authorizer
                .authorize(&self.principal, &topics, AuthorizeMode::Subscribe)
                .await
            {
                Ok(decisions) if decisions.len() == topics.len() => decisions,
                _ => return close(CloseCode::TryAgainLater, false),
            }
        };
        let mut accepted: Vec<(SubId, Topic)> = Vec::new();
        for ((index, id, topic), decision) in candidates.into_iter().zip(decisions) {
            match decision {
                Decision::Allow => accepted.push((id, topic)),
                Decision::AllowAs(canonical) => accepted.push((id, canonical)),
                Decision::Reject { code, message } => {
                    errors.push((index, error_frame(Some(&id), code, message)));
                }
            }
        }
        errors.sort_by_key(|(index, _)| *index);

        let conn = self.handle.id();
        let p = match self.cx.hub.register_hello(conn, accepted.clone()) {
            Ok(p) => p,
            Err(HubError::UnknownConnection) => return ControlFlow::Break(Exit::HubClosing),
            Err(_) => return close(CloseCode::TryAgainLater, false),
        };
        self.helloed = true;
        self.subs.extend(accepted.iter().map(|(id, _)| id.clone()));
        // Errors, then the welcome: they go to the live queue ahead of whatever the hub holds
        // for the replay, which is released after them.
        for (_, frame) in errors {
            if let ControlFlow::Break(exit) = self.push(frame) {
                return ControlFlow::Break(exit);
            }
        }
        let welcome = ServerFrame::Welcome {
            session: conn.to_string(),
            server_version: self.cx.config.server_version.clone(),
            min_client_version: self.cx.config.min_client_version.clone(),
            feed_seq: p,
        };
        match self.cx.hub.welcome(conn, welcome) {
            Ok(()) => {
                for (id, topic) in &accepted {
                    self.start_stream(id, topic, froms.get(id).copied());
                }
            }
            Err(HubError::Overflow | HubError::UnknownConnection) => {
                return ControlFlow::Break(Exit::HubClosing);
            }
            Err(_) => return close(CloseCode::TryAgainLater, false),
        }
        let result = self
            .cx
            .resumer
            .finish_hello(conn, &accepted, p, resume.map(|r| r.feed_seq))
            .await;
        self.cx.metrics.observe_hub(&self.cx.hub.stats());
        match result {
            Ok(_) => CONTINUE,
            Err(ReplayError::Db(_)) => close(CloseCode::TryAgainLater, false),
            Err(ReplayError::Hub(_)) => ControlFlow::Break(Exit::HubClosing),
        }
    }

    /// `sub`: the same checks as `hello`, for one topic.
    async fn sub(&mut self, id: SubId, topic: &str, from: Option<u64>) -> Flow {
        if self.subs.contains(&id) {
            // The client drops every subscription an error names, so the earlier one goes too.
            self.cx.hub.unsubscribe(self.handle.id(), &id);
            self.stop_stream(&id);
            self.subs.remove(&id);
            self.cx.metrics.observe_hub(&self.cx.hub.stats());
            return self.push(error_frame(
                Some(&id),
                ErrorCode::DuplicateSubscription,
                None,
            ));
        }
        if self.subs.len() >= self.cx.config.limits.max_subscriptions {
            return self.push(error_frame(
                Some(&id),
                ErrorCode::TooManySubscriptions,
                None,
            ));
        }
        let Ok(topic) = Topic::parse(topic) else {
            return self.push(error_frame(Some(&id), ErrorCode::InvalidTopic, None));
        };
        if let Some(code) = local_rejection(&topic, self.cx.streams.is_some()) {
            return self.push(error_frame(Some(&id), code, None));
        }
        let topics = [(id.clone(), topic.clone())];
        let decision = match self
            .cx
            .authorizer
            .authorize(&self.principal, &topics, AuthorizeMode::Subscribe)
            .await
        {
            Ok(mut decisions) if decisions.len() == 1 => decisions.remove(0),
            _ => return close(CloseCode::TryAgainLater, false),
        };
        match decision {
            Decision::Reject { code, message } => self.push(error_frame(Some(&id), code, message)),
            allowed @ (Decision::Allow | Decision::AllowAs(_)) => {
                let topic = match allowed {
                    Decision::AllowAs(canonical) => canonical,
                    _ => topic,
                };
                match self
                    .cx
                    .hub
                    .subscribe(self.handle.id(), id.clone(), topic.clone())
                {
                    Ok(()) => {
                        self.start_stream(&id, &topic, from);
                        self.subs.insert(id);
                        self.cx.metrics.observe_hub(&self.cx.hub.stats());
                        CONTINUE
                    }
                    Err(HubError::DuplicateSubscription) => self.push(error_frame(
                        Some(&id),
                        ErrorCode::DuplicateSubscription,
                        None,
                    )),
                    Err(HubError::TooManySubscriptions) => self.push(error_frame(
                        Some(&id),
                        ErrorCode::TooManySubscriptions,
                        None,
                    )),
                    Err(HubError::Unsupported) => {
                        self.push(error_frame(Some(&id), ErrorCode::Unsupported, None))
                    }
                    Err(HubError::NotCanonical) => {
                        self.push(error_frame(Some(&id), ErrorCode::InvalidTopic, None))
                    }
                    Err(_) => ControlFlow::Break(Exit::HubClosing),
                }
            }
        }
    }

    /// Starts delivering a channel subscription (no-op for other topics).
    fn start_stream(&self, id: &str, topic: &Topic, from: Option<u64>) {
        if let (Some(streams), Some(channel)) = (&self.cx.streams, ChannelTopic::from_topic(topic))
        {
            streams.subscribe(self.handle.id(), id, &channel, from);
        }
    }

    fn stop_stream(&self, id: &str) {
        if let Some(streams) = &self.cx.streams {
            streams.unsubscribe(self.handle.id(), id);
        }
    }

    /// Re-authenticates (D11), bounded by `max_auth_age` since the last success.
    async fn reauth(&mut self) -> Flow {
        let deadline = self.last_ok + self.cx.config.timings.max_auth_age;
        match timeout_at(deadline, self.reauth_inner()).await {
            Ok(flow) => flow,
            Err(_) => close(CloseCode::TryAgainLater, false),
        }
    }

    async fn reauth_inner(&mut self) -> Flow {
        let authenticated = match self.cx.authenticator.authenticate(&self.credentials).await {
            Ok(authenticated) => authenticated,
            Err(AuthError::Unauthenticated) => return close(CloseCode::AuthEnded, false),
            // Keep the connection; the deadline closes it when the last success gets too old.
            Err(AuthError::Unavailable) => return CONTINUE,
        };
        // The first-run gate (ADR-0109) keeps closing: a person who is pending onboarding has no
        // socket, whatever the fingerprint says.
        if authenticated.principal.onboarding_pending {
            return close(CloseCode::AuthEnded, false);
        }
        self.last_ok = Instant::now();
        if authenticated.access_fingerprint == self.fingerprint {
            return CONTINUE;
        }
        let conn = self.handle.id();
        if !self.helloed {
            // Nothing is subscribed and nothing was sent: adopt the principal quietly.
            if self
                .cx
                .hub
                .set_principal(conn, Arc::clone(&authenticated.principal))
                .is_err()
            {
                return ControlFlow::Break(Exit::HubClosing);
            }
            self.adopt(authenticated);
            return CONTINUE;
        }
        let current = self.cx.hub.subscriptions(conn);
        let mut refused: Vec<SubId> = Vec::new();
        if !current.is_empty() {
            let decisions = match self
                .cx
                .authorizer
                .authorize(
                    &authenticated.principal,
                    &current,
                    AuthorizeMode::Reauthorize,
                )
                .await
            {
                Ok(decisions) if decisions.len() == current.len() => decisions,
                _ => return close(CloseCode::TryAgainLater, false),
            };
            refused = current
                .iter()
                .zip(decisions)
                .filter(|(_, decision)| !decision.is_allowed())
                .map(|((id, _), _)| id.clone())
                .collect();
        }
        if self
            .cx
            .hub
            .swap_principal(conn, Arc::clone(&authenticated.principal), refused.clone())
            .is_err()
        {
            return ControlFlow::Break(Exit::HubClosing);
        }
        for id in &refused {
            self.stop_stream(id);
            self.subs.remove(id);
        }
        self.adopt(authenticated);
        self.cx.metrics.observe_hub(&self.cx.hub.stats());
        CONTINUE
    }

    fn adopt(&mut self, authenticated: Authenticated) {
        self.principal = authenticated.principal;
        self.fingerprint = authenticated.access_fingerprint;
    }
}

#[cfg(test)]
mod tests;
