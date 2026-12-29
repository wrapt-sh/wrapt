//! T11: the per-connection protocol over the in-memory transport, a scripted authenticator, a
//! fake subscription authorizer and a real hub. Time is paused: waits cost nothing and every
//! duration is exact.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use futures_util::Sink;
use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use uuid::Uuid;
use wrapt_core::auth::{
    AuthError, AuthFuture, Authenticated, Authenticator, Credentials, Listener,
};
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, Principal};
use wrapt_core::time::ManualClock;
use wrapt_events::AclSnapshot;

use super::*;
use crate::acl::testing::{member, with_classes};
use crate::authorize::{AuthorizeMode, AuthzError, Decision, SubscriptionAuthorizer};
use crate::config::RealtimeConfig;
use crate::feed::testing::item_with;
use crate::hub::{ActivityDelivery, ConnId, SubId, WsHub};
use crate::metrics::Metrics;
use crate::outbound::QueuedFrame;
use crate::protocol::{CloseCode, ErrorCode, ServerFrame, SystemBody, SystemKind};
use crate::registry::RealtimeRegistry;
use crate::registry::fixtures::registry;
use crate::replay::{ReplayError, ReplayOutcome};
use crate::topic::Topic;
use crate::transport::memory::{MemoryWrite, pair};
use crate::transport::{TransportError, WsMessage};

const START: u64 = 100;
const SECOND: Duration = Duration::from_secs(1);

// ---- the scripted authenticator -------------------------------------------------------------

#[derive(Clone)]
enum Answer {
    Ok {
        fingerprint: String,
        principal: Arc<Principal>,
    },
    Unauthenticated,
    Unavailable,
    /// Never answers.
    Hang,
}

fn ok(fingerprint: &str, principal: Principal) -> Answer {
    Answer::Ok {
        fingerprint: fingerprint.to_owned(),
        principal: Arc::new(principal),
    }
}

/// Answers by the clock: `current`, overridden by the last timeline entry whose offset (from
/// the creation of the authenticator) has passed.
struct ScriptedAuth {
    t0: Instant,
    current: Mutex<Answer>,
    timeline: Mutex<Vec<(Duration, Answer)>>,
    calls: AtomicUsize,
}

impl ScriptedAuth {
    fn new(first: Answer) -> Self {
        Self {
            t0: Instant::now(),
            current: Mutex::new(first),
            timeline: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        }
    }

    fn set(&self, answer: Answer) {
        *self.current.lock().unwrap() = answer;
    }

    /// From `offset` after creation on, answers `answer`.
    fn at(&self, offset: Duration, answer: Answer) {
        let mut t = self.timeline.lock().unwrap();
        t.push((offset, answer));
        t.sort_by_key(|(o, _)| *o);
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Relaxed)
    }

    fn answer(&self) -> Answer {
        let elapsed = Instant::now() - self.t0;
        let timeline = self.timeline.lock().unwrap();
        timeline
            .iter()
            .rev()
            .find(|(o, _)| *o <= elapsed)
            .map_or_else(|| self.current.lock().unwrap().clone(), |(_, a)| a.clone())
    }
}

impl Authenticator for ScriptedAuth {
    fn authenticate<'a>(&'a self, _credentials: &'a Credentials) -> AuthFuture<'a> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::Relaxed);
            match self.answer() {
                Answer::Ok {
                    fingerprint,
                    principal,
                } => Ok(authenticated(&fingerprint, principal)),
                Answer::Unauthenticated => Err(AuthError::Unauthenticated),
                Answer::Unavailable => Err(AuthError::Unavailable),
                Answer::Hang => std::future::pending().await,
            }
        })
    }
}

fn authenticated(fingerprint: &str, principal: Arc<Principal>) -> Authenticated {
    Authenticated {
        principal,
        credential_id: Uuid::nil(),
        access_fingerprint: fingerprint.to_owned(),
        csrf_token: None,
    }
}

fn credentials() -> Credentials {
    Credentials {
        listener: Listener::Public,
        sandbox: None,
        session: Some("sess-FICTIONAL-1".to_owned()),
        authorization: None,
        client_ip: None,
    }
}

// ---- the fake subscription authorizer --------------------------------------------------------

type Rule = Arc<dyn Fn(&Principal, &Topic, AuthorizeMode) -> Decision + Send + Sync>;

struct FakeAuthz {
    rule: Mutex<Rule>,
    calls: Mutex<Vec<(AuthorizeMode, Vec<String>)>>,
    unavailable: AtomicBool,
    delay: Mutex<Duration>,
    /// While set, `Reauthorize` calls wait for a notification.
    reauth_gate: Mutex<Option<Arc<Notify>>>,
}

fn reject(code: ErrorCode) -> Decision {
    Decision::Reject {
        code,
        message: None,
    }
}

impl FakeAuthz {
    fn new() -> Self {
        Self {
            rule: Mutex::new(Arc::new(|_, topic, _| match topic {
                Topic::Entity(r) if r.to_string() == "WG-666" => reject(ErrorCode::Forbidden),
                Topic::Collection(name) if name == "nope" => reject(ErrorCode::InvalidTopic),
                _ => Decision::Allow,
            })),
            calls: Mutex::new(Vec::new()),
            unavailable: AtomicBool::new(false),
            delay: Mutex::new(Duration::ZERO),
            reauth_gate: Mutex::new(None),
        }
    }

    fn rule(
        &self,
        rule: impl Fn(&Principal, &Topic, AuthorizeMode) -> Decision + Send + Sync + 'static,
    ) {
        *self.rule.lock().unwrap() = Arc::new(rule);
    }

    fn calls(&self) -> Vec<(AuthorizeMode, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}

impl SubscriptionAuthorizer for FakeAuthz {
    fn authorize<'a>(
        &'a self,
        principal: &'a Principal,
        topics: &'a [(SubId, Topic)],
        mode: AuthorizeMode,
    ) -> BoxFuture<'a, Result<Vec<Decision>, AuthzError>> {
        Box::pin(async move {
            self.calls
                .lock()
                .unwrap()
                .push((mode, topics.iter().map(|(i, _)| i.clone()).collect()));
            let gate = self.reauth_gate.lock().unwrap().clone();
            if let (AuthorizeMode::Reauthorize, Some(gate)) = (mode, gate) {
                gate.notified().await;
            }
            let delay = *self.delay.lock().unwrap();
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            if self.unavailable.load(Ordering::Relaxed) {
                return Err(AuthzError::Unavailable("the database is down".to_owned()));
            }
            let rule = Arc::clone(&self.rule.lock().unwrap());
            Ok(topics
                .iter()
                .map(|(_, t)| rule(principal, t, mode))
                .collect())
        })
    }
}

// ---- the fake resumer -------------------------------------------------------------------------

type Hook = Box<dyn Fn(&WsHub) + Send + Sync>;

struct FakeResumer {
    hub: Arc<WsHub>,
    replay: Mutex<Vec<QueuedFrame>>,
    /// Runs after the replay is "read" and before it is handed to the hub.
    during: Mutex<Option<Hook>>,
    gate: Mutex<Option<Arc<Notify>>>,
    fail: AtomicBool,
    calls: Mutex<Vec<(u64, Option<u64>)>>,
}

impl Resumer for FakeResumer {
    fn finish_hello<'a>(
        &'a self,
        conn: ConnId,
        _subs: &'a [(SubId, Topic)],
        p: u64,
        resume: Option<u64>,
    ) -> BoxFuture<'a, Result<ReplayOutcome, ReplayError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push((p, resume));
            let gate = self.gate.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            if self.fail.load(Ordering::Relaxed) {
                return Err(ReplayError::Db(wrapt_events::EventsError::UnknownType(
                    "db down".to_owned(),
                )));
            }
            if let Some(hook) = self.during.lock().unwrap().as_ref() {
                hook(&self.hub);
            }
            let frames = std::mem::take(&mut *self.replay.lock().unwrap());
            let n = frames.len();
            self.hub.finish_replay(conn, frames)?;
            Ok(ReplayOutcome::Replayed(n))
        })
    }
}

// ---- a sink the test can stop reading ---------------------------------------------------------

#[derive(Default)]
struct GateShared {
    open: AtomicBool,
    waker: Mutex<Option<Waker>>,
}

struct Gate(Arc<GateShared>);

impl Gate {
    fn close(&self) {
        self.0.open.store(false, Ordering::SeqCst);
    }

    fn open(&self) {
        self.0.open.store(true, Ordering::SeqCst);
        if let Some(w) = self.0.waker.lock().unwrap().take() {
            w.wake();
        }
    }
}

struct GatedWrite {
    inner: MemoryWrite,
    gate: Arc<GateShared>,
}

impl Sink<WsMessage> for GatedWrite {
    type Error = TransportError;

    fn poll_ready(
        self: std::pin::Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        if self.gate.open.load(Ordering::SeqCst) {
            Poll::Ready(Ok(()))
        } else {
            *self.gate.waker.lock().unwrap() = Some(cx.waker().clone());
            Poll::Pending
        }
    }

    fn start_send(mut self: std::pin::Pin<&mut Self>, item: WsMessage) -> Result<(), Self::Error> {
        std::pin::Pin::new(&mut self.inner).start_send(item)
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(
        self: std::pin::Pin<&mut Self>,
        _: &mut Context<'_>,
    ) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }
}

// ---- the rig and the client -------------------------------------------------------------------

struct Rig {
    hub: Arc<WsHub>,
    reg: Arc<RealtimeRegistry>,
    authn: Arc<ScriptedAuth>,
    authz: Arc<FakeAuthz>,
    resumer: Arc<FakeResumer>,
    metrics: Arc<Metrics>,
    clock: Arc<ManualClock>,
    cx: Arc<ConnectionContext>,
}

impl Rig {
    fn new() -> Self {
        Self::with(|_| {})
    }

    fn with(tune: impl FnOnce(&mut RealtimeConfig)) -> Self {
        Self::with_principal(None, tune)
    }

    fn with_principal(
        principal: Option<Principal>,
        tune: impl FnOnce(&mut RealtimeConfig),
    ) -> Self {
        let mut config = RealtimeConfig {
            server_version: "2026.10.23+test".to_owned(),
            min_client_version: "2026.10.01".to_owned(),
            ..RealtimeConfig::default()
        };
        tune(&mut config);
        let user = UserId::new();
        let principal = principal.unwrap_or_else(|| member(user));
        let reg = Arc::new(registry());
        let hub = Arc::new(WsHub::new(Arc::clone(&reg), config.hub_config(), START));
        let authn = Arc::new(ScriptedAuth::new(ok("fp-1", principal)));
        let authz = Arc::new(FakeAuthz::new());
        let resumer = Arc::new(FakeResumer {
            hub: Arc::clone(&hub),
            replay: Mutex::new(Vec::new()),
            during: Mutex::new(None),
            gate: Mutex::new(None),
            fail: AtomicBool::new(false),
            calls: Mutex::new(Vec::new()),
        });
        let metrics = Arc::new(Metrics::default());
        let clock = wrapt_testkit::manual_clock();
        let cx = Arc::new(ConnectionContext {
            hub: Arc::clone(&hub),
            resumer: Arc::clone(&resumer) as Arc<dyn Resumer>,
            authorizer: Arc::clone(&authz) as Arc<dyn SubscriptionAuthorizer>,
            authenticator: Arc::clone(&authn) as Arc<dyn Authenticator>,
            config,
            clock: Arc::clone(&clock) as Arc<dyn wrapt_core::time::Clock>,
            metrics: Arc::clone(&metrics),
            streams: None,
        });
        Self {
            hub,
            reg,
            authn,
            authz,
            resumer,
            metrics,
            clock,
            cx,
        }
    }

    /// Connects as the rig's own user, as the authenticator currently answers.
    fn connect(&self) -> Client {
        let Answer::Ok {
            fingerprint,
            principal,
        } = self.authn.answer()
        else {
            panic!("the authenticator does not answer Ok");
        };
        self.connect_as(authenticated(&fingerprint, principal))
    }

    fn connect_as(&self, caller: Authenticated) -> Client {
        let (read, write, client) = pair();
        let gate = Arc::new(GateShared::default());
        gate.open.store(true, Ordering::SeqCst);
        let write = GatedWrite {
            inner: write,
            gate: Arc::clone(&gate),
        };
        let cx = Arc::clone(&self.cx);
        let task =
            tokio::spawn(
                async move { serve_connection(&cx, caller, credentials(), read, write).await },
            );
        Client {
            tx: client.tx,
            rx: client.rx,
            task,
            gate: Gate(gate),
            t0: Instant::now(),
            inbox: VecDeque::new(),
        }
    }

    fn item(
        &self,
        seq: u64,
        event_type: &str,
        subject: &str,
        acl: AclSnapshot,
    ) -> Arc<crate::feed::FeedItem> {
        item_with(&self.reg, seq, event_type, subject, Value::Null, acl)
    }

    fn upd(&self, seq: u64, subject: &str) -> Arc<crate::feed::FeedItem> {
        self.item(seq, "fx.widget.updated", subject, AclSnapshot::org())
    }

    fn revenue(&self) -> AclSnapshot {
        AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            data_class: Some("revenue".to_owned()),
            ..AclSnapshot::org()
        }
    }

    fn conn_ids(&self) -> usize {
        self.hub.stats().connections
    }
}

struct Client {
    tx: mpsc::UnboundedSender<Result<WsMessage, TransportError>>,
    rx: mpsc::UnboundedReceiver<WsMessage>,
    task: JoinHandle<ConnectionEnd>,
    gate: Gate,
    t0: Instant,
    inbox: VecDeque<WsMessage>,
}

impl Client {
    fn send(&self, frame: &Value) {
        self.send_text(&frame.to_string());
    }

    fn send_text(&self, text: &str) {
        self.tx.send(Ok(WsMessage::Text(text.to_owned()))).unwrap();
    }

    fn send_msg(&self, msg: WsMessage) {
        self.tx.send(Ok(msg)).unwrap();
    }

    fn hello(&self, subs: &[(&str, &str)], resume: Option<u64>) {
        let subs: Vec<Value> = subs
            .iter()
            .map(|(id, topic)| json!({"id": id, "topic": topic}))
            .collect();
        let mut v = json!({"t": "hello", "client": "web/test", "subs": subs});
        if let Some(r) = resume {
            v["resume"] = json!({"feed_seq": r});
        }
        self.send(&v);
    }

    fn sub(&self, id: &str, topic: &str) {
        self.send(&json!({"t": "sub", "id": id, "topic": topic}));
    }

    fn ping(&self) {
        self.send(&json!({"t": "ping"}));
    }

    /// The next message, whatever it is.
    async fn msg(&mut self) -> WsMessage {
        if let Some(m) = self.inbox.pop_front() {
            return m;
        }
        tokio::time::timeout(Duration::from_secs(600), self.rx.recv())
            .await
            .expect("a message arrives")
            .expect("the connection is still writing")
    }

    /// The next protocol frame (WebSocket pings are skipped).
    async fn frame(&mut self) -> ServerFrame {
        loop {
            match self.msg().await {
                WsMessage::Text(t) => return serde_json::from_str(&t).expect("a server frame"),
                WsMessage::Ping(_) | WsMessage::Pong(_) => {}
                other => panic!("expected a frame, got {other:?}"),
            }
        }
    }

    async fn frames(&mut self, n: usize) -> Vec<String> {
        let mut out = Vec::new();
        for _ in 0..n {
            out.push(d(&self.frame().await));
        }
        out
    }

    /// Everything that has arrived by now (after letting the connection run).
    async fn settled(&mut self) -> Vec<String> {
        tokio::time::sleep(Duration::from_millis(1)).await;
        let mut out = Vec::new();
        while let Ok(m) = self.rx.try_recv() {
            if let WsMessage::Text(t) = &m {
                out.push(d(&serde_json::from_str(t).expect("frame")));
            }
        }
        out
    }

    /// The close code and the time since connecting; skips frames and pings before it.
    async fn close(&mut self) -> (u16, Duration) {
        loop {
            if let WsMessage::Close(c) = self.msg().await {
                return (c.expect("a close code").0, self.t0.elapsed());
            }
        }
    }

    async fn end(self) -> ConnectionEnd {
        tokio::time::timeout(Duration::from_secs(600), self.task)
            .await
            .expect("the connection ends")
            .expect("the task does not panic")
    }

    /// Welcome, after a `hello` without subscriptions.
    async fn hello_ok(&mut self) {
        self.hello(&[], None);
        assert!(self.frames(1).await[0].starts_with("welcome"));
    }
}

/// A frame in one line.
fn d(f: &ServerFrame) -> String {
    match f {
        ServerFrame::Welcome {
            feed_seq,
            server_version,
            min_client_version,
            ..
        } => {
            format!("welcome {feed_seq} {server_version} {min_client_version}")
        }
        ServerFrame::Change(c) => format!(
            "change {} #{} [{}]",
            c.reference,
            c.feed_seq,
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
        ServerFrame::Error { sub, code, .. } => {
            format!("error {} {}", sub.as_deref().unwrap_or("-"), code.as_str())
        }
        ServerFrame::Pong => "pong".to_owned(),
        other => format!("{other:?}"),
    }
}

fn session_of(frame: &ServerFrame) -> ConnId {
    match frame {
        ServerFrame::Welcome { session, .. } => {
            ConnId::from_uuid(session.parse().expect("the session is a UUID"))
        }
        other => panic!("not a welcome: {other:?}"),
    }
}

// ---- hello ------------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn welcome_carries_the_connection_id_the_versions_and_the_position() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello(&[("a", "entity:WG-1")], None);
    let welcome = c.frame().await;
    assert_eq!(d(&welcome), "welcome 100 2026.10.23+test 2026.10.01");
    let conn = session_of(&welcome);
    assert_eq!(conn.as_uuid().get_version_num(), 7);
    assert_eq!(
        rig.hub.subscriptions(conn),
        vec![("a".to_owned(), Topic::parse("entity:WG-1").unwrap())],
        "the session is the id the hub knows the connection by"
    );
    assert_eq!(
        rig.resumer.calls.lock().unwrap().clone(),
        vec![(START, None)]
    );
}

#[tokio::test(start_paused = true)]
async fn rejected_subscriptions_are_answered_in_request_order_before_the_welcome() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello(
        &[
            ("a", "entity:WG-1"),
            ("b", "entity:WG-666"),
            ("c", "bogus:topic"),
            ("d", "collection:nope"),
            ("e", "channel:thread:TH-1/output"),
            ("f", "user:me"),
        ],
        None,
    );
    assert_eq!(
        c.frames(5).await,
        [
            "error b forbidden",
            "error c invalid_topic",
            "error d invalid_topic",
            "error e unsupported",
            "welcome 100 2026.10.23+test 2026.10.01",
        ]
    );
    let accepted = rig.authz.calls();
    assert_eq!(accepted.len(), 1, "one batch for the whole hello");
    assert_eq!(accepted[0].0, AuthorizeMode::Subscribe);
}

#[tokio::test(start_paused = true)]
async fn the_wire_order_is_errors_then_welcome_then_replay_then_held() {
    let rig = Rig::new();
    *rig.resumer.replay.lock().unwrap() = vec![QueuedFrame::change(
        rig.upd(START, "WG-1"),
        vec!["a".to_owned()],
    )];
    // an event dispatched while the replay is being prepared is held behind it
    let held = rig.upd(START + 1, "WG-1");
    *rig.resumer.during.lock().unwrap() = Some(Box::new(move |hub| hub.dispatch(&held)));
    let mut c = rig.connect();
    c.hello(
        &[("a", "entity:WG-1"), ("b", "entity:WG-666")],
        Some(START - 5),
    );
    assert_eq!(
        c.frames(4).await,
        [
            "error b forbidden",
            "welcome 100 2026.10.23+test 2026.10.01",
            "change WG-1 #100 [a]",
            "change WG-1 #101 [a]",
        ]
    );
    assert_eq!(
        rig.resumer.calls.lock().unwrap().clone(),
        vec![(START, Some(START - 5))]
    );
}

#[tokio::test(start_paused = true)]
async fn system_state_follows_errors_and_welcome_before_replay_and_held_changes() {
    let rig = Rig::new();
    let maintenance = SystemBody::Maintenance {
        read_only: true,
        message: Some("Scheduled maintenance".to_owned()),
    };
    let release = SystemBody::Release {
        server_version: "2026.10.24+b".to_owned(),
        min_client_version: "2026.10.01".to_owned(),
    };
    rig.hub
        .set_system(SystemKind::Release, Some(release.clone()));
    rig.hub
        .set_system(SystemKind::Maintenance, Some(maintenance.clone()));
    *rig.resumer.replay.lock().expect("replay") = vec![QueuedFrame::change(
        rig.upd(START, "WG-1"),
        vec!["a".to_owned()],
    )];
    let held = rig.upd(START + 1, "WG-1");
    *rig.resumer.during.lock().expect("replay hook") =
        Some(Box::new(move |hub| hub.dispatch(&held)));
    let mut c = rig.connect();
    c.hello(
        &[("a", "entity:WG-1"), ("b", "entity:WG-666")],
        Some(START - 5),
    );
    assert_eq!(d(&c.frame().await), "error b forbidden");
    assert_eq!(
        d(&c.frame().await),
        "welcome 100 2026.10.23+test 2026.10.01"
    );
    assert_eq!(c.frame().await, ServerFrame::System(maintenance));
    assert_eq!(c.frame().await, ServerFrame::System(release));
    assert_eq!(
        c.frames(2).await,
        ["change WG-1 #100 [a]", "change WG-1 #101 [a]"]
    );
}

#[tokio::test(start_paused = true)]
async fn hello_checks_duplicates_and_the_subscription_cap_locally() {
    let rig = Rig::with(|c| c.limits.max_subscriptions = 3);
    let mut c = rig.connect();
    c.hello(
        &[
            ("a", "entity:WG-1"),
            ("a", "entity:WG-2"),
            ("b", "entity:WG-2"),
            ("c", "entity:WG-3"),
            ("d", "entity:WG-4"),
            ("e", "entity:WG-5"),
        ],
        None,
    );
    assert_eq!(
        c.frames(4).await,
        [
            "error a duplicate_subscription",
            "error a duplicate_subscription",
            "error e too_many_subscriptions",
            "welcome 100 2026.10.23+test 2026.10.01",
        ]
    );
    assert_eq!(
        rig.authz.calls()[0].1,
        ["b", "c", "d"],
        "only the candidates are authorized"
    );
}

#[tokio::test(start_paused = true)]
async fn the_two_hundred_first_subscription_of_a_hello_is_refused() {
    let rig = Rig::new();
    let mut c = rig.connect();
    let ids: Vec<(String, String)> = (0..201)
        .map(|i| (format!("s{i}"), format!("entity:WG-{}", i + 1)))
        .collect();
    let subs: Vec<(&str, &str)> = ids.iter().map(|(a, b)| (a.as_str(), b.as_str())).collect();
    c.hello(&subs, None);
    assert_eq!(
        c.frames(2).await,
        [
            "error s200 too_many_subscriptions",
            "welcome 100 2026.10.23+test 2026.10.01"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_second_hello_is_an_invalid_frame_and_the_connection_continues() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    c.hello(&[("a", "entity:WG-1")], None);
    c.ping();
    assert_eq!(c.frames(2).await, ["error - invalid_frame", "pong"]);
    assert_eq!(rig.hub.stats().subscriptions, 0);
}

// ---- sub, unsub, ping -------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn sub_frames_are_handled_in_order_and_their_effects_precede_the_pong() {
    let rig = Rig::new();
    *rig.authz.delay.lock().unwrap() = Duration::from_millis(30);
    let mut c = rig.connect();
    c.hello_ok().await;
    c.sub("s1", "entity:WG-1");
    c.sub("s2", "collection:widgets");
    c.sub("s3", "entity:WG-666");
    c.sub("s4", "entity:WG-1");
    c.ping();
    // all five frames are in the connection's inbox before the first is handled
    assert_eq!(c.frames(2).await, ["error s3 forbidden", "pong"]);
    assert_eq!(
        rig.hub.stats().subscriptions,
        3,
        "the effects are complete at the pong"
    );
    // a change dispatched after the pong reaches all of them
    rig.hub.dispatch(&rig.upd(START + 1, "WG-1"));
    assert_eq!(c.frames(1).await, ["change WG-1 #101 [s1,s2,s4]"]);
}

#[tokio::test(start_paused = true)]
async fn a_duplicate_id_in_hello_rejects_every_entry_with_that_id() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello(
        &[
            ("a", "entity:WG-1"),
            ("b", "entity:WG-3"),
            ("a", "entity:WG-2"),
        ],
        None,
    );
    assert_eq!(
        c.frames(3).await,
        [
            "error a duplicate_subscription",
            "error a duplicate_subscription",
            "welcome 100 2026.10.23+test 2026.10.01",
        ],
        "one error per entry, in request order"
    );
    assert_eq!(rig.hub.stats().subscriptions, 1, "only b is registered");
    assert_eq!(
        rig.authz.calls()[0].1,
        ["b"],
        "the duplicated id is not even authorized"
    );
    rig.hub.dispatch(&rig.upd(START + 1, "WG-1"));
    c.ping();
    assert_eq!(
        c.frames(1).await,
        ["pong"],
        "no change for the rejected ids"
    );
}

#[tokio::test(start_paused = true)]
async fn a_duplicate_sub_removes_the_earlier_subscription_and_reports_the_error() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    c.sub("a", "entity:WG-1");
    c.ping();
    assert_eq!(c.frames(1).await, ["pong"]);
    assert_eq!(rig.hub.stats().subscriptions, 1);
    c.sub("a", "entity:WG-2");
    c.ping();
    assert_eq!(
        c.frames(2).await,
        ["error a duplicate_subscription", "pong"]
    );
    assert_eq!(
        rig.hub.stats().subscriptions,
        0,
        "the client drops the id on the error, so the server does too"
    );
    rig.hub.dispatch(&rig.upd(START + 1, "WG-1"));
    c.ping();
    assert_eq!(
        c.frames(1).await,
        ["pong"],
        "the old topic is not delivered"
    );
}

#[tokio::test(start_paused = true)]
async fn the_error_of_a_sub_is_enqueued_before_the_next_frame_is_handled() {
    let rig = Rig::with(|c| c.limits.max_subscriptions = 2);
    let mut c = rig.connect();
    c.hello_ok().await;
    c.sub("a", "entity:WG-1");
    c.sub("a", "entity:WG-2");
    c.sub("b", "bogus:topic");
    c.sub("e", "channel:thread:TH-1/output");
    c.sub("c", "entity:WG-2");
    c.sub("d", "entity:WG-3");
    c.sub("f", "entity:WG-4");
    c.ping();
    assert_eq!(
        c.frames(5).await,
        [
            "error a duplicate_subscription",
            "error b invalid_topic",
            "error e unsupported",
            "error f too_many_subscriptions",
            "pong",
        ]
    );
    assert_eq!(rig.hub.stats().subscriptions, 2);
}

#[tokio::test(start_paused = true)]
async fn the_two_hundred_first_sub_is_refused() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    for i in 0..201 {
        c.sub(&format!("s{i}"), &format!("entity:WG-{}", i + 1));
    }
    c.ping();
    assert_eq!(
        c.frames(2).await,
        ["error s200 too_many_subscriptions", "pong"]
    );
    assert_eq!(rig.hub.stats().subscriptions, 200);
}

#[tokio::test(start_paused = true)]
async fn unsub_of_an_unknown_id_is_ignored_and_unsub_stops_delivery() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello(&[("a", "entity:WG-1"), ("b", "collection:widgets")], None);
    c.frames(1).await;
    c.send(&json!({"t": "unsub", "id": "nope"}));
    c.ping();
    assert_eq!(c.frames(1).await, ["pong"], "no error for an unknown id");
    c.send(&json!({"t": "unsub", "id": "a"}));
    c.ping();
    assert_eq!(c.frames(1).await, ["pong"]);
    rig.hub.dispatch(&rig.upd(START + 1, "WG-1"));
    assert_eq!(c.frames(1).await, ["change WG-1 #101 [b]"]);
    // a dropped id can be used again
    c.sub("a", "entity:WG-2");
    c.ping();
    assert_eq!(c.frames(1).await, ["pong"]);
    assert_eq!(rig.hub.stats().subscriptions, 2);
}

#[tokio::test(start_paused = true)]
async fn presence_frames_are_ignored_and_ping_answers_pong() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    c.send(&json!({"t": "presence", "location": "T-1", "state": "viewing"}));
    c.ping();
    assert_eq!(c.frames(1).await, ["pong"]);
    assert!(c.settled().await.is_empty());
}

// ---- frame errors and limits -----------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn unknown_types_and_bad_json_are_invalid_frames_and_the_connection_continues() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    c.send(&json!({"t": "dance"}));
    c.send_text("this is not json");
    c.send_text(r#"{"t":"sub"}"#);
    c.ping();
    assert_eq!(
        c.frames(4).await,
        [
            "error - invalid_frame",
            "error - invalid_frame",
            "error - invalid_frame",
            "pong"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_binary_frame_closes_1003() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    c.send_msg(WsMessage::Binary(vec![1, 2, 3]));
    assert_eq!(c.close().await.0, 1003);
    assert_eq!(
        c.end().await,
        ConnectionEnd::Closed(CloseCode::UnsupportedData)
    );
    assert_eq!(rig.conn_ids(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_binary_frame_before_hello_closes_1003() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.send_msg(WsMessage::Binary(vec![0]));
    assert_eq!(c.close().await.0, 1003);
}

#[tokio::test(start_paused = true)]
async fn a_frame_over_the_inbound_limit_closes_1008() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    // 65 KiB of valid JSON is still too big
    let big = format!(r#"{{"t":"ping","pad":"{}"}}"#, "x".repeat(65 * 1024));
    assert!(big.len() > 64 * 1024);
    c.send_text(&big);
    assert_eq!(c.close().await.0, 1008);
    assert_eq!(c.end().await, ConnectionEnd::Closed(CloseCode::Policy));
}

#[tokio::test(start_paused = true)]
async fn a_frame_of_exactly_the_inbound_limit_is_handled() {
    let rig = Rig::with(|c| c.limits.max_inbound_bytes = 64);
    let mut c = rig.connect();
    let base = r#"{"t":"hello","client":"","subs":[]}"#.len();
    let fits = format!(
        r#"{{"t":"hello","client":"{}","subs":[]}}"#,
        "x".repeat(64 - base)
    );
    assert_eq!(fits.len(), 64);
    c.send_text(&fits);
    assert!(c.frames(1).await[0].starts_with("welcome"));
}

#[tokio::test(start_paused = true)]
async fn excess_inbound_frames_wait_and_none_is_dropped() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    let start = Instant::now();
    for _ in 0..40 {
        c.ping();
    }
    let mut at = Vec::new();
    for _ in 0..40 {
        assert_eq!(c.frames(1).await, ["pong"]);
        at.push(start.elapsed());
    }
    assert!(
        at[0] < Duration::from_millis(10),
        "the first burst goes through: {:?}",
        at[0]
    );
    let last = at[39];
    assert!(
        last >= Duration::from_millis(900) && last <= Duration::from_millis(1100),
        "20 frames a second: the 40th pong at about 1 s, got {last:?}"
    );
    assert!(c.settled().await.is_empty(), "exactly 40 pongs");
}

// ---- before hello -----------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_frame_before_hello_is_hello_required_and_closes_1008() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.ping();
    assert_eq!(c.frames(1).await, ["error - hello_required"]);
    assert_eq!(c.close().await.0, 1008);
    assert_eq!(c.end().await, ConnectionEnd::Closed(CloseCode::Policy));
    assert_eq!(rig.conn_ids(), 0);
}

#[tokio::test(start_paused = true)]
async fn garbage_before_hello_is_hello_required_too() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.send_text("{");
    assert_eq!(c.frames(1).await, ["error - hello_required"]);
    assert_eq!(c.close().await.0, 1008);
}

#[tokio::test(start_paused = true)]
async fn no_hello_within_the_timeout_closes_1008() {
    let rig = Rig::with(|c| c.timings.hello_timeout = Duration::from_millis(300));
    let mut c = rig.connect();
    let (code, at) = c.close().await;
    assert_eq!(code, 1008);
    assert!(
        at >= Duration::from_millis(300) && at < Duration::from_millis(350),
        "{at:?}"
    );
    assert_eq!(c.end().await, ConnectionEnd::Closed(CloseCode::Policy));
    assert_eq!(rig.conn_ids(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_hello_in_time_cancels_the_hello_timeout() {
    let rig = Rig::with(|c| c.timings.hello_timeout = Duration::from_millis(300));
    let mut c = rig.connect();
    tokio::time::sleep(Duration::from_millis(200)).await;
    c.hello_ok().await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert_eq!(rig.conn_ids(), 1);
}

// ---- transient failures ------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_transient_authorizer_failure_closes_1013_for_a_hello_and_for_a_sub() {
    let rig = Rig::new();
    rig.authz.unavailable.store(true, Ordering::Relaxed);
    let mut c = rig.connect();
    c.hello(&[("a", "entity:WG-1")], None);
    assert_eq!(c.close().await.0, 1013);
    assert_eq!(
        c.end().await,
        ConnectionEnd::Closed(CloseCode::TryAgainLater)
    );
    assert_eq!(rig.conn_ids(), 0);

    rig.authz.unavailable.store(false, Ordering::Relaxed);
    let mut c = rig.connect();
    c.hello_ok().await;
    rig.authz.unavailable.store(true, Ordering::Relaxed);
    c.sub("a", "entity:WG-1");
    assert_eq!(c.close().await.0, 1013);
    assert_eq!(rig.conn_ids(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_database_failure_during_the_resume_closes_1013() {
    let rig = Rig::new();
    rig.resumer.fail.store(true, Ordering::Relaxed);
    let mut c = rig.connect();
    c.hello(&[("a", "entity:WG-1")], Some(5));
    assert_eq!(c.close().await.0, 1013);
    assert_eq!(
        c.end().await,
        ConnectionEnd::Closed(CloseCode::TryAgainLater)
    );
    assert_eq!(rig.conn_ids(), 0);
}

// ---- keepalive --------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_websocket_ping_is_sent_every_interval_and_silence_closes_1001() {
    let rig = Rig::with(|c| {
        c.timings.ping_interval = SECOND;
        c.timings.idle_timeout = Duration::from_millis(4500);
    });
    let mut c = rig.connect();
    c.hello_ok().await;
    let mut pings = Vec::new();
    let close_at = loop {
        match c.msg().await {
            WsMessage::Ping(_) => pings.push(c.t0.elapsed()),
            WsMessage::Close(Some((code, _))) => {
                assert_eq!(code, 1001);
                break c.t0.elapsed();
            }
            other => panic!("unexpected {other:?}"),
        }
    };
    assert_eq!(pings.len(), 4, "pings at 1, 2, 3 and 4 s: {pings:?}");
    for (i, at) in pings.iter().enumerate() {
        let want = SECOND * (u32::try_from(i).unwrap() + 1);
        assert!(
            *at >= want && *at < want + Duration::from_millis(50),
            "{at:?} vs {want:?}"
        );
    }
    assert!(
        close_at >= Duration::from_millis(4500) && close_at < Duration::from_millis(4600),
        "{close_at:?}"
    );
    assert_eq!(c.end().await, ConnectionEnd::Closed(CloseCode::GoingAway));
    assert_eq!(rig.conn_ids(), 0);
}

#[tokio::test(start_paused = true)]
async fn any_frame_from_the_client_resets_the_idle_timer() {
    let rig = Rig::with(|c| {
        c.timings.ping_interval = SECOND;
        c.timings.idle_timeout = Duration::from_secs(3);
    });
    let mut c = rig.connect();
    c.hello_ok().await;
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_secs(2)).await;
        c.send_msg(WsMessage::Pong(vec![]));
    }
    assert_eq!(
        rig.conn_ids(),
        1,
        "ten seconds with a pong every two: still open"
    );
    let (code, at) = c.close().await;
    assert_eq!(code, 1001);
    assert!(
        at >= Duration::from_secs(13) && at < Duration::from_millis(13_100),
        "{at:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_websocket_ping_from_the_client_is_answered_with_its_payload() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    c.send_msg(WsMessage::Ping(vec![9, 8]));
    assert_eq!(c.msg().await, WsMessage::Pong(vec![9, 8]));
}

#[tokio::test(start_paused = true)]
async fn the_client_closing_or_vanishing_ends_the_connection_and_frees_its_subscriptions() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello(&[("a", "entity:WG-1")], None);
    c.frames(1).await;
    assert_eq!(rig.hub.stats().subscriptions, 1);
    c.send_msg(WsMessage::Close(Some((1000, String::new()))));
    assert_eq!(c.end().await, ConnectionEnd::ClientClosed);
    assert_eq!(
        rig.hub.stats(),
        crate::hub::HubStats {
            connections: 0,
            subscriptions: 0,
            slow_consumer_closes: 0
        }
    );
    // the stream ending, and a transport error
    let c = rig.connect();
    c.hello(&[("a", "entity:WG-1")], None);
    tokio::time::sleep(Duration::from_millis(5)).await;
    let Client { tx, task, .. } = c;
    drop(tx);
    assert_eq!(task.await.unwrap(), ConnectionEnd::ClientClosed);
    assert_eq!(rig.hub.stats().connections, 0);

    let c = rig.connect();
    c.tx.send(Err(TransportError("reset".to_owned()))).unwrap();
    assert_eq!(c.end().await, ConnectionEnd::ClientClosed);
    assert_eq!(rig.hub.stats().connections, 0);
}

// ---- the per-user cap -------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_user_cap_closes_the_next_connection_1008_right_after_start() {
    let rig = Rig::with(|c| c.limits.max_connections_per_user = 2);
    let mut a = rig.connect();
    let mut b = rig.connect();
    a.hello_ok().await;
    b.hello_ok().await;
    let mut third = rig.connect();
    let (code, at) = third.close().await;
    assert_eq!(code, 1008);
    assert!(at < Duration::from_millis(10));
    assert_eq!(third.end().await, ConnectionEnd::TooManyConnections);
    assert_eq!(rig.conn_ids(), 2);
    // another user is not affected
    let other = authenticated("fp-x", Arc::new(member(UserId::new())));
    let mut o = rig.connect_as(other);
    o.hello_ok().await;
    // a slot frees up when one goes away
    drop(a.tx);
    assert_eq!(a.task.await.unwrap(), ConnectionEnd::ClientClosed);
    let mut again = rig.connect();
    again.hello_ok().await;
}

// ---- revocation -------------------------------------------------------------------------------

fn revocation_rig() -> Rig {
    Rig::with(|c| {
        c.timings.reauth_interval = SECOND;
        c.timings.max_auth_age = Duration::from_secs(3);
        c.timings.credential_cache_ttl = Duration::from_secs(2);
        c.timings.ping_interval = Duration::from_secs(20);
        c.timings.idle_timeout = Duration::from_secs(60);
    })
}

#[tokio::test(start_paused = true)]
async fn the_configuration_refuses_a_revocation_bound_over_sixty_seconds() {
    let rig = revocation_rig();
    assert_eq!(rig.cx.config.validate(), Ok(()));
    let mut c = rig.cx.config.clone();
    c.timings.max_auth_age = Duration::from_secs(31);
    c.timings.credential_cache_ttl = Duration::from_secs(30);
    assert!(c.validate().is_err());
}

#[tokio::test(start_paused = true)]
async fn the_connection_re_authenticates_with_its_original_credentials_every_interval() {
    let rig = revocation_rig();
    let mut c = rig.connect();
    c.hello_ok().await;
    tokio::time::sleep(Duration::from_millis(5500)).await;
    assert_eq!(rig.authn.calls(), 5, "at 1, 2, 3, 4 and 5 s");
    assert_eq!(rig.conn_ids(), 1);
}

#[tokio::test(start_paused = true)]
async fn unauthenticated_at_a_recheck_closes_4401_at_the_first_check_after_the_revocation() {
    let rig = revocation_rig();
    let mut c = rig.connect();
    c.hello_ok().await;
    rig.authn
        .at(Duration::from_millis(2500), Answer::Unauthenticated);
    let (code, at) = c.close().await;
    assert_eq!(code, 4401);
    assert!(
        at >= Duration::from_secs(3) && at < Duration::from_millis(3050),
        "{at:?}"
    );
    assert_eq!(c.end().await, ConnectionEnd::Closed(CloseCode::AuthEnded));
    assert_eq!(rig.conn_ids(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_principal_that_is_pending_onboarding_is_closed_4401_at_the_first_recheck() {
    let (user, principal) = rich();
    let rig = principal_change_rig(principal);
    let mut c = rig.connect();
    c.hello_ok().await;
    // The first-run gate (ADR-0109) holds the person: the same session now resolves to a
    // pending principal, even with an unchanged fingerprint.
    rig.authn
        .set(ok("fp-1", member(user).with_onboarding_pending(true)));
    let (code, at) = c.close().await;
    assert_eq!(code, 4401);
    assert!(at <= Duration::from_millis(1100), "{at:?}");
    assert_eq!(c.end().await, ConnectionEnd::Closed(CloseCode::AuthEnded));
}

#[tokio::test(start_paused = true)]
async fn a_revoked_connection_never_writes_the_frames_queued_behind_the_one_in_flight() {
    let rig = revocation_rig();
    let mut c = rig.connect();
    c.hello(&[("a", "collection:widgets")], None);
    c.frames(1).await;
    c.gate.close();
    c.ping();
    tokio::time::sleep(Duration::from_millis(10)).await; // the pong is stuck in the writer
    for seq in 0..5 {
        rig.hub.dispatch(&rig.upd(START + 1 + seq, "WG-1"));
    }
    rig.authn.set(Answer::Unauthenticated);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    c.gate.open();
    let mut texts = 0;
    loop {
        match c.msg().await {
            WsMessage::Text(_) => texts += 1,
            WsMessage::Close(Some((4401, _))) => break,
            other => panic!("{other:?}"),
        }
    }
    assert_eq!(
        texts, 1,
        "only the frame already in the writer's hands (the pong)"
    );
}

#[tokio::test(start_paused = true)]
async fn unavailable_keeps_the_connection_until_max_auth_age_after_the_last_success() {
    let rig = revocation_rig();
    let mut c = rig.connect();
    c.hello_ok().await;
    // the check at 1 s succeeds; every later one is unavailable
    rig.authn
        .at(Duration::from_millis(1500), Answer::Unavailable);
    tokio::time::sleep(Duration::from_millis(3900)).await;
    assert_eq!(rig.conn_ids(), 1, "last success at 1 s, so open until 4 s");
    let (code, at) = c.close().await;
    assert_eq!(code, 1013);
    assert!(
        at >= Duration::from_secs(4) && at < Duration::from_millis(4050),
        "{at:?}"
    );
    assert_eq!(
        c.end().await,
        ConnectionEnd::Closed(CloseCode::TryAgainLater)
    );
    assert_eq!(rig.conn_ids(), 0);
}

#[tokio::test(start_paused = true)]
async fn an_authenticator_that_never_answers_is_cut_off_at_max_auth_age_by_the_timer() {
    let rig = revocation_rig();
    let mut c = rig.connect();
    c.hello_ok().await;
    rig.authn.at(Duration::from_millis(500), Answer::Hang);
    let (code, at) = c.close().await;
    assert_eq!(code, 1013);
    assert!(
        at >= Duration::from_secs(3) && at < Duration::from_millis(3050),
        "{at:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn a_stale_cache_after_a_revocation_still_closes_within_max_auth_age_plus_ttl() {
    let rig = revocation_rig();
    let mut c = rig.connect();
    c.hello_ok().await;
    let revoked = Duration::from_millis(2500);
    let ttl = Duration::from_secs(2);
    // the credential cache keeps answering "authenticated" for the ttl after the revocation
    rig.authn.at(revoked + ttl, Answer::Unauthenticated);
    let (code, at) = c.close().await;
    assert_eq!(code, 4401);
    assert!(at >= revoked + ttl, "not before the cache turned: {at:?}");
    assert!(
        at <= revoked + Duration::from_secs(3) + ttl,
        "within max_auth_age + ttl of the revocation: {at:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn an_identity_sweep_re_authenticates_at_once() {
    let rig = Rig::new(); // re-authenticates every 10 s
    let mut c = rig.connect();
    c.hello_ok().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before = rig.authn.calls();
    rig.authn.set(Answer::Unauthenticated);
    rig.hub.dispatch(&rig.item(
        START + 1,
        "identity.session.revoked",
        "WG-1",
        AclSnapshot::org(),
    ));
    let (code, at) = c.close().await;
    assert_eq!(code, 4401);
    assert!(at < Duration::from_millis(200), "{at:?}");
    assert_eq!(rig.authn.calls(), before + 1);
}

#[tokio::test(start_paused = true)]
async fn the_same_fingerprint_changes_nothing_and_asks_the_authorizer_nothing() {
    let rig = revocation_rig();
    let mut c = rig.connect();
    c.hello(&[("a", "entity:WG-1")], None);
    c.frames(1).await;
    tokio::time::sleep(Duration::from_millis(3500)).await;
    assert_eq!(rig.authz.calls().len(), 1, "only the hello");
    assert!(c.settled().await.is_empty());
}

// ---- a changed principal ----------------------------------------------------------------------

/// The user holds every data class; `entity:` subscriptions need the revenue class.
fn rich() -> (UserId, Principal) {
    let user = UserId::new();
    (user, with_classes(member(user), DataClassSet::ALL))
}

fn needs_revenue(p: &Principal, t: &Topic, _mode: AuthorizeMode) -> Decision {
    match t {
        Topic::Entity(_) if !p.data_classes.iter().any(|c| c == DataClass::Revenue) => {
            reject(ErrorCode::Forbidden)
        }
        _ => Decision::Allow,
    }
}

fn principal_change_rig(principal: Principal) -> Rig {
    let rig = Rig::with_principal(Some(principal), |c| {
        c.timings.reauth_interval = SECOND;
        c.timings.max_auth_age = Duration::from_secs(10);
        c.timings.credential_cache_ttl = Duration::from_secs(2);
        c.timings.ping_interval = Duration::from_secs(20);
        c.timings.idle_timeout = Duration::from_secs(60);
    });
    rig.authz.rule(needs_revenue);
    rig
}

fn activity(id: &str, subject: &str, acl: AclSnapshot) -> ActivityDelivery {
    ActivityDelivery {
        related_ids: Vec::new(),
        related_modules: Vec::new(),
        id: id.to_owned(),
        subject: subject.parse().unwrap(),
        kind: "activity.entry.created".to_owned(),
        notable: true,
        acl,
        subject_id: uuid::Uuid::now_v7(),
    }
}

#[tokio::test(start_paused = true)]
async fn a_lost_data_class_removes_queued_frames_before_anything_else_is_written() {
    let (user, principal) = rich();
    let rig = principal_change_rig(principal);
    let mut c = rig.connect();
    c.hello(
        &[
            ("s1", "collection:widgets"),
            ("s2", "entity:WG-1"),
            ("s3", "activity:home"),
            ("s4", "user:me"),
        ],
        None,
    );
    c.frames(1).await;
    // the client stops reading; one frame is stuck in the writer's hands
    c.gate.close();
    c.ping();
    tokio::time::sleep(Duration::from_millis(10)).await;
    rig.hub
        .dispatch(&rig.item(START + 1, "fx.widget.updated", "WG-1", rig.revenue()));
    rig.hub.dispatch(&rig.upd(START + 2, "WG-2"));
    rig.hub
        .deliver_activity(&activity("n1", "WG-1", rig.revenue()));
    rig.hub
        .deliver_activity(&activity("n2", "WG-2", AclSnapshot::org()));
    // the user loses the class
    rig.authn.set(ok("fp-2", member(user)));
    tokio::time::sleep(Duration::from_millis(1200)).await;
    c.gate.open();
    assert_eq!(
        c.frames(6).await,
        [
            "pong",
            "change WG-2 #102 [s1]",
            "notify s3 activity.entry.created WG-2",
            "error s2 forbidden",
            "resync graph_changed *",
            "notify s4 identity.grant.changed -",
        ]
    );
    // nothing of the lost class is enqueued after the swap
    rig.hub
        .dispatch(&rig.item(START + 3, "fx.widget.updated", "WG-1", rig.revenue()));
    rig.hub.dispatch(&rig.upd(START + 4, "WG-1"));
    assert_eq!(c.frames(1).await, ["change WG-1 #104 [s1]"]);
    let last = rig.authz.calls().pop().unwrap();
    assert_eq!(last.0, AuthorizeMode::Reauthorize);
    assert_eq!(last.1, ["s1", "s2", "s3", "s4"]);
}

#[tokio::test(start_paused = true)]
async fn a_dispatch_during_the_swap_is_rechecked_and_none_follows_it_unchecked() {
    let (user, principal) = rich();
    let rig = principal_change_rig(principal);
    let gate = Arc::new(Notify::new());
    *rig.authz.reauth_gate.lock().unwrap() = Some(Arc::clone(&gate));
    let mut c = rig.connect();
    c.hello(&[("s1", "collection:widgets"), ("s2", "entity:WG-1")], None);
    c.frames(1).await;
    c.gate.close();
    c.ping();
    tokio::time::sleep(Duration::from_millis(10)).await;
    rig.authn.set(ok("fp-2", member(user)));
    tokio::time::sleep(Duration::from_millis(1100)).await;
    // the connection is inside the re-authorization; the old principal is still the hub's
    assert_eq!(
        rig.authz.calls().last().unwrap().0,
        AuthorizeMode::Reauthorize
    );
    rig.hub
        .dispatch(&rig.item(START + 1, "fx.widget.updated", "WG-1", rig.revenue()));
    rig.hub.dispatch(&rig.upd(START + 2, "WG-2"));
    gate.notify_one();
    tokio::time::sleep(Duration::from_millis(10)).await;
    rig.hub
        .dispatch(&rig.item(START + 3, "fx.widget.updated", "WG-1", rig.revenue()));
    c.gate.open();
    assert_eq!(
        c.frames(4).await,
        [
            "pong",
            "change WG-2 #102 [s1]",
            "error s2 forbidden",
            "resync graph_changed *"
        ]
    );
    assert!(c.settled().await.is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_principal_change_waits_for_an_unfinished_hello_and_rechecks_the_held_frames() {
    let (user, principal) = rich();
    let rig = principal_change_rig(principal);
    let resume_gate = Arc::new(Notify::new());
    *rig.resumer.gate.lock().unwrap() = Some(Arc::clone(&resume_gate));
    let mut c = rig.connect();
    c.gate.close(); // the welcome stays in the writer's hands
    c.hello(
        &[("s1", "collection:widgets"), ("s2", "entity:WG-1")],
        Some(START - 3),
    );
    tokio::time::sleep(Duration::from_millis(10)).await;
    let conn = rig.hub.connection_ids()[0];
    // held while the replay is prepared
    rig.hub
        .dispatch(&rig.item(START + 1, "fx.widget.updated", "WG-1", rig.revenue()));
    rig.hub.dispatch(&rig.upd(START + 2, "WG-2"));
    rig.authn.set(ok("fp-2", member(user)));
    tokio::time::sleep(Duration::from_millis(2500)).await;
    assert!(
        rig.hub
            .principal(conn)
            .unwrap()
            .data_classes
            .iter()
            .any(|c| c == DataClass::Revenue),
        "the change waits: it never interleaves with an unfinished hello"
    );
    resume_gate.notify_one();
    tokio::time::sleep(Duration::from_millis(10)).await;
    c.gate.open();
    assert_eq!(
        c.frames(4).await,
        [
            "welcome 100 2026.10.23+test 2026.10.01",
            "change WG-2 #102 [s1]",
            "error s2 forbidden",
            "resync graph_changed *",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_principal_change_before_hello_is_adopted_quietly() {
    let (user, principal) = rich();
    let rig = principal_change_rig(principal);
    let mut c = rig.connect();
    tokio::time::sleep(Duration::from_millis(100)).await;
    rig.authn.set(ok("fp-2", member(user)));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(c.settled().await.is_empty(), "no resync before the welcome");
    c.hello(&[("s1", "entity:WG-1")], None);
    assert_eq!(
        c.frames(2).await,
        [
            "error s1 forbidden",
            "welcome 100 2026.10.23+test 2026.10.01"
        ],
        "the hello is judged under the new principal"
    );
}

#[tokio::test(start_paused = true)]
async fn a_transient_authorizer_failure_while_re_authorizing_closes_1013() {
    let (user, principal) = rich();
    let rig = principal_change_rig(principal);
    let mut c = rig.connect();
    c.hello(&[("s1", "collection:widgets")], None);
    c.frames(1).await;
    rig.authz.unavailable.store(true, Ordering::Relaxed);
    rig.authn.set(ok("fp-2", member(user)));
    let (code, _) = c.close().await;
    assert_eq!(code, 1013);
}

// ---- overflow ---------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_queue_overflow_closes_4008_and_is_counted() {
    let rig = Rig::with(|c| c.limits.queue_frames = 3);
    let mut c = rig.connect();
    c.hello(&[("s1", "collection:widgets")], None);
    c.frames(1).await;
    c.gate.close();
    c.ping();
    tokio::time::sleep(Duration::from_millis(10)).await;
    for i in 0..10 {
        rig.hub
            .dispatch(&rig.upd(START + 1 + i, &format!("WG-{}", i + 1)));
    }
    assert_eq!(rig.hub.stats().slow_consumer_closes, 1);
    c.gate.open();
    let code = loop {
        match c.msg().await {
            WsMessage::Close(Some((code, _))) => break code,
            WsMessage::Text(_) => {}
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(code, 4008);
    assert_eq!(
        c.end().await,
        ConnectionEnd::Closed(CloseCode::SlowConsumer)
    );
    assert_eq!(rig.metrics.snapshot().ws_slow_consumer_closes_total, 1);
    assert_eq!(rig.conn_ids(), 0);
}

/// The connection must be over within `within` (paused time), whatever the peer does.
async fn ends_within(c: &mut Client, within: Duration) -> ConnectionEnd {
    tokio::time::timeout(within, &mut c.task)
        .await
        .expect("the connection ended within the deadline")
        .expect("the task does not panic")
}

/// Hello, then a ping whose pong the closed gate holds in the writer's hands: the writer is
/// blocked inside a socket write for good.
async fn blocked_writer(rig: &Rig) -> Client {
    let mut c = rig.connect();
    c.hello(&[("s1", "collection:widgets")], None);
    c.frames(1).await;
    c.gate.close();
    c.send_msg(WsMessage::Ping(vec![1]));
    tokio::time::sleep(Duration::from_millis(10)).await;
    c
}

#[tokio::test(start_paused = true)]
async fn a_queue_overflow_ends_the_connection_although_the_writer_stays_blocked() {
    let rig = Rig::with(|c| c.limits.queue_frames = 3);
    let mut c = blocked_writer(&rig).await;
    for i in 0..10 {
        rig.hub
            .dispatch(&rig.upd(START + 1 + i, &format!("WG-{}", i + 1)));
    }
    assert_eq!(rig.hub.stats().slow_consumer_closes, 1);
    let end = ends_within(&mut c, Duration::from_secs(30)).await;
    assert_eq!(end, ConnectionEnd::Closed(CloseCode::SlowConsumer));
    assert_eq!(rig.conn_ids(), 0, "the hub no longer lists the connection");
}

#[tokio::test(start_paused = true)]
async fn a_close_requested_by_the_hub_ends_the_connection_although_the_writer_stays_blocked() {
    let rig = Rig::new();
    let mut c = blocked_writer(&rig).await;
    let conn = rig.hub.connection_ids()[0];
    // What the drain does at the end of its grace.
    assert!(rig.hub.close_connection(conn, CloseCode::Restart));
    let end = ends_within(&mut c, Duration::from_secs(30)).await;
    assert_eq!(end, ConnectionEnd::Closed(CloseCode::Restart));
    assert_eq!(rig.conn_ids(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_keeps_pinging_does_not_keep_a_connection_with_a_blocked_writer_alive() {
    let rig = Rig::new();
    let c = blocked_writer(&rig).await;
    let mut ended = false;
    for _ in 0..300 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if c.task.is_finished() {
            ended = true;
            break;
        }
        let _ = c.tx.send(Ok(WsMessage::Ping(vec![2])));
    }
    assert!(
        ended,
        "30 s of pings kept a connection with a blocked writer"
    );
    assert_eq!(rig.conn_ids(), 0);
}

// ---- control frames ---------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn a_ping_flood_against_a_blocked_writer_keeps_one_pending_pong_the_latest() {
    // A budget big enough that the flood is not the thing under test.
    let rig = Rig::with(|c| c.limits.inbound_per_second = 1_000);
    let mut c = blocked_writer(&rig).await; // the pong for payload [1] is in the writer's hands
    for i in 0..500_u16 {
        c.send_msg(WsMessage::Ping(i.to_be_bytes().to_vec()));
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
    c.gate.open();
    tokio::time::sleep(Duration::from_millis(10)).await;
    let mut pongs = Vec::new();
    while let Ok(m) = c.rx.try_recv() {
        if let WsMessage::Pong(payload) = m {
            pongs.push(payload);
        }
    }
    assert_eq!(
        pongs,
        vec![vec![1], 499_u16.to_be_bytes().to_vec()],
        "the pong in flight, then only the answer to the latest ping"
    );
}

#[tokio::test(start_paused = true)]
async fn control_frames_count_against_an_ingress_limit_and_a_flood_closes_1008() {
    let rig = Rig::new(); // 20 frames a second
    let mut c = blocked_writer(&rig).await;
    for i in 0..5_000_u16 {
        let _ = c.tx.send(Ok(WsMessage::Ping(i.to_be_bytes().to_vec())));
    }
    let end = ends_within(&mut c, Duration::from_secs(30)).await;
    assert_eq!(end, ConnectionEnd::Closed(CloseCode::Policy));
    assert_eq!(rig.conn_ids(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_normal_keepalive_still_gets_every_pong() {
    let rig = Rig::new();
    let mut c = rig.connect();
    c.hello_ok().await;
    for i in 0..12_u8 {
        tokio::time::sleep(Duration::from_secs(5)).await;
        c.send_msg(WsMessage::Ping(vec![i]));
        loop {
            match c.msg().await {
                WsMessage::Pong(payload) => {
                    assert_eq!(payload, vec![i]);
                    break;
                }
                WsMessage::Ping(_) => {}
                other => panic!("{other:?}"),
            }
        }
        c.send_msg(WsMessage::Pong(vec![]));
    }
    assert_eq!(rig.conn_ids(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_hello_whose_replay_overflows_the_queue_closes_4008() {
    let rig = Rig::with(|c| c.limits.queue_frames = 3);
    *rig.resumer.replay.lock().unwrap() = (0..10)
        .map(|i| {
            QueuedFrame::change(
                rig.upd(START - 10 + i, &format!("WG-{}", i + 1)),
                vec!["a".to_owned()],
            )
        })
        .collect();
    // the fake resumer hands the hub more frames than fit
    let mut c = rig.connect();
    c.hello(&[("a", "entity:WG-1")], Some(1));
    let code = loop {
        match c.msg().await {
            WsMessage::Close(Some((code, _))) => break code,
            WsMessage::Text(_) => {}
            other => panic!("{other:?}"),
        }
    };
    assert_eq!(code, 4008);
    assert_eq!(rig.metrics.snapshot().ws_slow_consumer_closes_total, 1);
}

// ---- metrics ----------------------------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn the_connection_moves_the_gauges_and_the_summaries() {
    let rig = Rig::new();
    assert_eq!(rig.metrics.snapshot().ws_connections, 0);
    let mut a = rig.connect();
    let mut b = rig.connect();
    a.hello(&[("s1", "collection:widgets"), ("s2", "entity:WG-1")], None);
    b.hello(&[("s1", "collection:widgets")], None);
    a.frames(1).await;
    b.frames(1).await;
    let s = rig.metrics.snapshot();
    assert_eq!((s.ws_connections, s.ws_subscriptions), (2, 3));
    a.sub("s3", "user:me");
    a.ping();
    a.frames(1).await;
    assert_eq!(rig.metrics.snapshot().ws_subscriptions, 4);
    a.send(&json!({"t": "unsub", "id": "s3"}));
    a.ping();
    a.frames(1).await;
    assert_eq!(rig.metrics.snapshot().ws_subscriptions, 3);

    // a change frame's delivery time: the event's occurred_at to the write
    let item = rig.upd(START + 1, "WG-1");
    rig.clock.set(wrapt_core::Timestamp::from_jiff(
        item.occurred_at.as_jiff() + jiff::SignedDuration::from_millis(2500),
    ));
    let before = rig.metrics.snapshot().ws_outbound_queue_bytes.count;
    rig.hub.dispatch(&item);
    a.frames(1).await;
    b.frames(1).await;
    let s = rig.metrics.snapshot();
    assert_eq!(s.realtime_change_delivery_seconds.count, 2);
    assert!(
        (s.realtime_change_delivery_seconds.sum - 5.0).abs() < 1e-6,
        "{s:?}"
    );
    assert!((s.realtime_change_delivery_seconds.max - 2.5).abs() < 1e-6);
    assert!(
        s.ws_outbound_queue_bytes.count >= before + 2,
        "sampled at each write"
    );
    assert!(s.ws_outbound_queue_bytes.max > 0.0);

    drop(a.tx);
    drop(b.tx);
    let _ = a.task.await;
    let _ = b.task.await;
    let s = rig.metrics.snapshot();
    assert_eq!((s.ws_connections, s.ws_subscriptions), (0, 0));
}
