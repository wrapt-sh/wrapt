//! Channel streams (AG6a G1, ADR-0005): registration per stream, replay then live, ephemeral
//! coalescing, pointers, head reconciliation. Everything runs over in-memory sockets and the
//! local broadcaster except the cross-instance test, which needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::BoxFuture;
use serde_json::{Value, json};
use support::{fixture_registry, member, world};
use tokio::sync::{mpsc, watch};
use wrapt_core::Ctx;
use wrapt_core::auth::{AuthFuture, Authenticated, Authenticator, Credentials, Listener};
use wrapt_core::principal::Principal;
use wrapt_core::time::Clock;
use wrapt_realtime::authorize::{AuthorizeMode, AuthzError, Decision, SubscriptionAuthorizer};
use wrapt_realtime::broadcast::{
    BroadcastMessage, Broadcaster, LocalBroadcaster, PgBroadcaster, PgBroadcasterConfig, Received,
};
use wrapt_realtime::connection::{ConnectionContext, Resumer, serve_connection};
use wrapt_realtime::hub::{ConnId, SubId, WsHub};
use wrapt_realtime::metrics::Metrics;
use wrapt_realtime::replay::{ReplayError, ReplayOutcome};
use wrapt_realtime::transport::WsMessage;
use wrapt_realtime::transport::memory::pair;
use wrapt_realtime::{
    ChannelAuthorizer, ChannelTopic, Chunk, RealtimeConfig, RealtimeRegistry, StreamError,
    StreamHub, StreamMode, StreamOptions, StreamRegistry, StreamSource, Streams, StreamsError,
    Topic, spawn_fan_in_with,
};
use wrapt_testkit::manual_clock;

// ---------------------------------------------------------------------------- fakes

/// A module's table: committed chunks, with switches for the failure cases.
#[derive(Default)]
struct Table {
    chunks: Mutex<BTreeMap<u64, Value>>,
    first_available: AtomicU64,
    fail: AtomicBool,
    /// While set, `replay` waits here before it reads (the test commits during the replay).
    hold: Mutex<Option<Arc<tokio::sync::Notify>>>,
    entered: AtomicBool,
    replay_calls: Mutex<Vec<u64>>,
    /// While set, each `replay` call takes one permit first (the test adds them one at a time).
    gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// While set, `head` never completes (the caller's timeout ends it).
    head_hang: AtomicBool,
    head_calls: AtomicU64,
}

impl Table {
    fn commit(&self, offset: u64, data: Value) {
        self.chunks.lock().unwrap().insert(offset, data);
    }
}

impl StreamSource for Table {
    fn replay<'a>(
        &'a self,
        _cx: &'a Ctx,
        _channel: &'a ChannelTopic,
        from: u64,
        limit: usize,
    ) -> BoxFuture<'a, Result<Vec<Chunk>, StreamError>> {
        Box::pin(async move {
            self.replay_calls.lock().unwrap().push(from);
            self.entered.store(true, Ordering::SeqCst);
            let gate = self.hold.lock().unwrap().clone();
            if let Some(gate) = gate {
                gate.notified().await;
            }
            let permits = self.gate.lock().unwrap().clone();
            if let Some(permits) = permits {
                permits
                    .acquire()
                    .await
                    .expect("the gate stays open")
                    .forget();
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err(StreamError::Unavailable("down".to_owned()));
            }
            let first = self.first_available.load(Ordering::SeqCst);
            if from < first {
                return Err(StreamError::NotServable {
                    first_available: first,
                });
            }
            Ok(self
                .chunks
                .lock()
                .unwrap()
                .range(from..)
                .take(limit)
                .map(|(o, d)| Chunk::new(*o, d.clone()))
                .collect())
        })
    }

    fn head<'a>(
        &'a self,
        _cx: &'a Ctx,
        _channel: &'a ChannelTopic,
    ) -> BoxFuture<'a, Result<u64, StreamError>> {
        Box::pin(async move {
            self.head_calls.fetch_add(1, Ordering::SeqCst);
            if self.head_hang.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err(StreamError::Unavailable("down".to_owned()));
            }
            Ok(self
                .chunks
                .lock()
                .unwrap()
                .keys()
                .next_back()
                .copied()
                .unwrap_or(0))
        })
    }
}

/// Allows everyone except the users it was told to refuse; can also fail to decide.
#[derive(Default)]
struct Switch {
    refused: Mutex<Vec<wrapt_core::id::UserId>>,
    broken: AtomicBool,
    /// Every call, by user.
    calls: Mutex<Vec<wrapt_core::id::UserId>>,
    /// While set, each call takes one permit first.
    gate: Mutex<Option<Arc<tokio::sync::Semaphore>>>,
    /// Users whose calls never complete (the caller's timeout ends them).
    hang: Mutex<Vec<wrapt_core::id::UserId>>,
}

impl ChannelAuthorizer for Switch {
    fn authorize<'a>(
        &'a self,
        principal: &'a Principal,
        _channel: &'a ChannelTopic,
        _mode: AuthorizeMode,
    ) -> BoxFuture<'a, Result<bool, AuthzError>> {
        Box::pin(async move {
            self.calls.lock().unwrap().push(principal.user_id);
            if self.hang.lock().unwrap().contains(&principal.user_id) {
                std::future::pending::<()>().await;
            }
            let permits = self.gate.lock().unwrap().clone();
            if let Some(permits) = permits {
                permits
                    .acquire()
                    .await
                    .expect("the gate stays open")
                    .forget();
            }
            if self.broken.load(Ordering::SeqCst) {
                return Err(AuthzError::Unavailable("down".to_owned()));
            }
            Ok(!self.refused.lock().unwrap().contains(&principal.user_id))
        })
    }
}

struct Allow(bool);

impl ChannelAuthorizer for Allow {
    fn authorize<'a>(
        &'a self,
        _principal: &'a Principal,
        _channel: &'a ChannelTopic,
        _mode: AuthorizeMode,
    ) -> BoxFuture<'a, Result<bool, AuthzError>> {
        let allowed = self.0;
        Box::pin(async move { Ok(allowed) })
    }
}

/// Allows every non-channel topic (the graph is not under test here).
struct AllowAll;

impl SubscriptionAuthorizer for AllowAll {
    fn authorize<'a>(
        &'a self,
        _principal: &'a Principal,
        topics: &'a [(SubId, Topic)],
        _mode: AuthorizeMode,
    ) -> BoxFuture<'a, Result<Vec<Decision>, AuthzError>> {
        Box::pin(async move { Ok(topics.iter().map(|_| Decision::Allow).collect()) })
    }
}

struct NoResume(Arc<WsHub>);

impl Resumer for NoResume {
    fn finish_hello<'a>(
        &'a self,
        conn: ConnId,
        _subs: &'a [(SubId, Topic)],
        _p: u64,
        _resume: Option<u64>,
    ) -> BoxFuture<'a, Result<ReplayOutcome, ReplayError>> {
        Box::pin(async move {
            self.0.finish_replay(conn, Vec::new())?;
            Ok(ReplayOutcome::NoResume)
        })
    }
}

struct Fixed(Authenticated);

impl Authenticator for Fixed {
    fn authenticate<'a>(&'a self, _: &'a Credentials) -> AuthFuture<'a> {
        let a = self.0.clone();
        Box::pin(async move { Ok(a) })
    }
}

// ---------------------------------------------------------------------------- the rig

const OUTPUT: &str = "channel:thread:TH-1/output";
const DELTA: &str = "channel:thread:TH-1/delta";

fn topic(text: &str) -> ChannelTopic {
    text.parse().unwrap()
}

/// One server instance: hub, stream hub, fan-in, a producer handle.
struct Instance {
    streams: Streams,
    hub: Arc<WsHub>,
    stream_hub: StreamHub,
    cx: Arc<ConnectionContext>,
    clock: Arc<wrapt_core::time::ManualClock>,
    _stop: watch::Sender<bool>,
}

struct Setup {
    table: Arc<Table>,
    refuse: bool,
    options: StreamOptions,
    config: RealtimeConfig,
    switch: Arc<Switch>,
    merge: Option<wrapt_realtime::EphemeralMerge>,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            table: Arc::new(Table::default()),
            refuse: false,
            options: StreamOptions {
                reconcile_interval: Duration::from_millis(60),
                replay_page: 3,
                source_timeout: Duration::from_secs(5),
                ..StreamOptions::default()
            },
            config: RealtimeConfig::default(),
            switch: Arc::new(Switch::default()),
            merge: None,
        }
    }
}

fn instance(setup: &Setup, broadcaster: &Arc<dyn Broadcaster>) -> Instance {
    let clock = manual_clock();
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let mut streams = StreamRegistry::new();
    let authorizer: Arc<dyn ChannelAuthorizer> = if setup.refuse {
        Arc::new(Allow(false))
    } else {
        setup.switch.clone()
    };
    streams
        .register(
            "thread",
            "output",
            StreamMode::Persisted(setup.table.clone()),
            authorizer.clone(),
        )
        .unwrap();
    streams
        .register(
            "thread",
            "delta",
            StreamMode::Ephemeral {
                max_rate_per_sec: 20,
                keep_last: Duration::from_secs(600),
                merge: setup.merge.clone(),
            },
            authorizer,
        )
        .unwrap();
    let streams = Arc::new(streams);
    let registry = Arc::new(RealtimeRegistry::new(&fixture_registry(), []).unwrap());
    let config = setup.config.clone();
    let hub = Arc::new(WsHub::new(registry, config.hub_config(), 0));
    let stream_hub = StreamHub::new(
        Arc::clone(&streams),
        &hub,
        Arc::clone(&dyn_clock),
        setup.options,
    );
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let _fan = spawn_fan_in_with(
        broadcaster.as_ref(),
        Arc::clone(&hub),
        Some(stream_hub.clone()),
        async move {
            let _ = stop_rx.wait_for(|s| *s).await;
        },
    );
    let authorizer =
        wrapt_realtime::StreamAuthorizer::new(Arc::new(AllowAll), Arc::clone(&streams));
    let cx = Arc::new(ConnectionContext {
        hub: Arc::clone(&hub),
        resumer: Arc::new(NoResume(Arc::clone(&hub))),
        authorizer: Arc::new(authorizer),
        authenticator: Arc::new(Fixed(caller(member("bob")))),
        config,
        clock: Arc::clone(&dyn_clock),
        metrics: Arc::new(Metrics::default()),
        streams: Some(stream_hub.clone()),
    });
    Instance {
        streams: Streams::new(streams, Arc::clone(broadcaster), dyn_clock),
        hub,
        stream_hub,
        cx,
        clock,
        _stop: stop_tx,
    }
}

fn local() -> Arc<dyn Broadcaster> {
    Arc::new(LocalBroadcaster::default())
}

fn caller(principal: Principal) -> Authenticated {
    Authenticated {
        principal: Arc::new(principal),
        credential_id: uuid::Uuid::nil(),
        access_fingerprint: "fp-1".to_owned(),
        csrf_token: None,
    }
}

struct Wire {
    tx: mpsc::UnboundedSender<Result<WsMessage, wrapt_realtime::transport::TransportError>>,
    rx: mpsc::UnboundedReceiver<WsMessage>,
}

impl Instance {
    fn connect(&self) -> Wire {
        self.connect_as("bob")
    }

    fn connect_as(&self, name: &str) -> Wire {
        let who = member(name);
        let cx = Arc::clone(&self.cx);
        let (read, write, client) = pair();
        tokio::spawn(async move {
            serve_connection(
                &cx,
                caller(who),
                Credentials {
                    listener: Listener::Public,
                    sandbox: None,
                    session: Some("sess-FICTIONAL".to_owned()),
                    authorization: None,
                    client_ip: None,
                },
                read,
                write,
            )
            .await
        });
        let wire = Wire {
            tx: client.tx,
            rx: client.rx,
        };
        wire.send(&json!({"t": "hello", "client": "web/test", "subs": []}));
        wire
    }
}

impl Wire {
    fn send(&self, v: &Value) {
        self.tx.send(Ok(WsMessage::Text(v.to_string()))).unwrap();
    }

    fn sub(&self, id: &str, topic: &str, from: Option<u64>) {
        let mut v = json!({"t": "sub", "id": id, "topic": topic});
        if let Some(from) = from {
            v["from"] = json!(from);
        }
        self.send(&v);
    }

    async fn next(&mut self) -> Value {
        loop {
            let m = tokio::time::timeout(Duration::from_secs(5), self.rx.recv())
                .await
                .expect("a frame in time")
                .expect("the socket is open");
            if let WsMessage::Text(t) = m {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["t"] != "welcome" {
                    return v;
                }
            }
        }
    }

    /// The next `n` frames as `chunk:<offset>` / `gap:<from>-<to>` / `error:<code>`.
    async fn lines(&mut self, n: usize) -> Vec<String> {
        let mut out = Vec::new();
        while out.len() < n {
            out.push(describe(&self.next().await));
        }
        out
    }

    /// Asserts nothing else arrives for `ms`.
    async fn quiet(&mut self, ms: u64) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        loop {
            match tokio::time::timeout_at(deadline, self.rx.recv()).await {
                Err(_) => return,
                Ok(Some(WsMessage::Text(t))) => {
                    let v: Value = serde_json::from_str(&t).unwrap();
                    assert_eq!(v["t"], "welcome", "unexpected frame {t}");
                }
                Ok(Some(_)) => {}
                Ok(None) => return,
            }
        }
    }
}

fn describe(v: &Value) -> String {
    match v["t"].as_str().unwrap() {
        "chunk" => format!("chunk:{}", v["offset"]),
        "gap" => format!("gap:{}-{}", v["from"], v["to"]),
        "error" => format!("error:{}", v["code"].as_str().unwrap()),
        other => other.to_owned(),
    }
}

fn text(n: u64) -> Value {
    json!({"text": format!("chunk {n}")})
}

async fn wait_until(mut ok: impl FnMut() -> bool) {
    let start = tokio::time::Instant::now();
    while !ok() {
        assert!(start.elapsed() < Duration::from_secs(5), "timed out");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

// ---------------------------------------------------------------------------- persisted

#[tokio::test]
async fn replay_then_live_has_no_duplicate_and_no_gap() {
    let setup = Setup::default();
    for n in 1..=5 {
        setup.table.commit(n, text(n));
    }
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s1", OUTPUT, Some(2));
    // replay pages of 3 (2,3,4 then 5), in order
    assert_eq!(
        c.lines(4).await,
        ["chunk:2", "chunk:3", "chunk:4", "chunk:5"]
    );
    for n in 6..=8 {
        setup.table.commit(n, text(n));
        i.streams.publish(&topic(OUTPUT), n, &text(n)).unwrap();
    }
    assert_eq!(c.lines(3).await, ["chunk:6", "chunk:7", "chunk:8"]);
    c.quiet(250).await;
}

#[tokio::test]
async fn a_live_chunk_published_during_the_replay_is_delivered_once() {
    let setup = Setup::default();
    for n in 1..=2 {
        setup.table.commit(n, text(n));
    }
    let gate = Arc::new(tokio::sync::Notify::new());
    *setup.table.hold.lock().unwrap() = Some(Arc::clone(&gate));
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s1", OUTPUT, Some(1));
    wait_until(|| setup.table.entered.load(Ordering::SeqCst)).await;
    // committed and published while the replay is in flight; the replay will also read it
    setup.table.commit(3, text(3));
    i.streams.publish(&topic(OUTPUT), 3, &text(3)).unwrap();
    tokio::time::sleep(Duration::from_millis(30)).await;
    *setup.table.hold.lock().unwrap() = None;
    gate.notify_waiters();
    assert_eq!(c.lines(3).await, ["chunk:1", "chunk:2", "chunk:3"]);
    c.quiet(250).await;
}

#[tokio::test]
async fn a_subscription_without_from_starts_after_the_head() {
    let setup = Setup::default();
    setup.table.commit(1, text(1));
    setup.table.commit(2, text(2));
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s1", OUTPUT, None);
    c.quiet(150).await;
    setup.table.commit(3, text(3));
    i.streams.publish(&topic(OUTPUT), 3, &text(3)).unwrap();
    assert_eq!(c.lines(1).await, ["chunk:3"]);
}

#[tokio::test]
async fn an_unregistered_kind_or_stream_is_unsupported_and_a_refusal_is_forbidden() {
    let setup = Setup::default();
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("a", "channel:loop-run:L-3/run-1/log", None);
    c.sub("b", "channel:thread:TH-1/nope", None);
    assert_eq!(c.lines(2).await, ["error:unsupported", "error:unsupported"]);

    let refused = Setup {
        refuse: true,
        ..Setup::default()
    };
    refused.table.commit(1, text(1));
    let i = instance(&refused, &local());
    let mut c = i.connect();
    c.sub("a", OUTPUT, Some(1));
    c.sub("b", DELTA, None);
    assert_eq!(c.lines(2).await, ["error:forbidden", "error:forbidden"]);
    i.streams.publish(&topic(OUTPUT), 2, &text(2)).unwrap();
    i.streams
        .publish_ephemeral(&topic(DELTA), json!({"t": "x"}))
        .unwrap();
    c.quiet(200).await;
}

#[tokio::test]
async fn a_range_the_source_cannot_serve_is_a_gap() {
    let setup = Setup::default();
    for n in 1..=12 {
        setup.table.commit(n, text(n));
    }
    setup.table.first_available.store(10, Ordering::SeqCst);
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s1", OUTPUT, Some(1));
    assert_eq!(
        c.lines(4).await,
        ["gap:1-9", "chunk:10", "chunk:11", "chunk:12"]
    );
}

#[tokio::test]
async fn a_chunk_over_7500_bytes_goes_out_as_a_pointer() {
    let setup = Setup::default();
    let big = json!({"text": "x".repeat(8_000)});
    setup.table.commit(1, text(1));
    setup.table.commit(2, big.clone());
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s1", OUTPUT, Some(1));
    let first = c.next().await;
    assert_eq!(first["data"], text(1));
    let second = c.next().await; // replayed
    assert_eq!(second["data"]["channel"], OUTPUT);
    assert_eq!(second["data"]["offset"], 2);
    assert!(second["data"]["len"].as_u64().unwrap() > 7_500);
    setup.table.commit(3, big);
    i.streams
        .publish(&topic(OUTPUT), 3, &json!({"text": "x".repeat(8_000)}))
        .unwrap();
    let live = c.next().await;
    assert_eq!(live["offset"], 3);
    assert_eq!(live["data"]["channel"], OUTPUT);
    assert_eq!(live["data"]["offset"], 3);
    assert!(live["data"]["len"].as_u64().unwrap() > 7_500);
}

// ---------------------------------------------------------------------------- reconciliation

#[tokio::test]
async fn a_commit_without_publish_reaches_the_subscriber_through_the_head_check() {
    let setup = Setup::default();
    setup.table.commit(1, text(1));
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s1", OUTPUT, Some(1));
    assert_eq!(c.lines(1).await, ["chunk:1"]);
    // committed, never published (a crash between commit and publish)
    setup.table.commit(2, text(2));
    assert_eq!(c.lines(1).await, ["chunk:2"]);
    c.quiet(250).await;
}

#[tokio::test]
async fn a_lost_final_notification_is_recovered() {
    let setup = Setup::default();
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s1", OUTPUT, Some(1));
    c.quiet(100).await;
    for n in 1..=3 {
        setup.table.commit(n, text(n));
    }
    // 1 and 2 are published; the notification of 3, the last one, is lost
    i.streams.publish(&topic(OUTPUT), 1, &text(1)).unwrap();
    i.streams.publish(&topic(OUTPUT), 2, &text(2)).unwrap();
    assert_eq!(c.lines(3).await, ["chunk:1", "chunk:2", "chunk:3"]);
    c.quiet(250).await;
}

#[tokio::test]
async fn chunks_are_delivered_in_offset_order_across_a_hole() {
    let setup = Setup::default();
    setup.table.commit(1, text(1));
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s1", OUTPUT, Some(1));
    assert_eq!(c.lines(1).await, ["chunk:1"]);
    // 2 and 3 are committed; only 3 is published and 4 follows
    for n in 2..=4 {
        setup.table.commit(n, text(n));
    }
    i.streams.publish(&topic(OUTPUT), 3, &text(3)).unwrap();
    i.streams.publish(&topic(OUTPUT), 4, &text(4)).unwrap();
    assert_eq!(c.lines(3).await, ["chunk:2", "chunk:3", "chunk:4"]);
    c.quiet(250).await;
}

#[tokio::test]
async fn a_source_that_fails_delays_the_chunks_and_loses_none() {
    let setup = Setup::default();
    setup.table.commit(1, text(1));
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s1", OUTPUT, Some(1));
    assert_eq!(c.lines(1).await, ["chunk:1"]);
    setup.table.fail.store(true, Ordering::SeqCst);
    setup.table.commit(2, text(2));
    setup.table.commit(3, text(3));
    i.streams.publish(&topic(OUTPUT), 3, &text(3)).unwrap();
    c.quiet(250).await;
    setup.table.fail.store(false, Ordering::SeqCst);
    assert_eq!(c.lines(2).await, ["chunk:2", "chunk:3"]);
}

// ---------------------------------------------------------------------------- ephemeral

#[tokio::test]
async fn ephemeral_chunks_are_coalesced_to_the_rate_and_the_last_value_survives() {
    let broadcaster: Arc<dyn Broadcaster> = local();
    let mut rx = broadcaster.subscribe();
    let setup = Setup::default();
    let i = instance(&setup, &broadcaster);
    for n in 0..100u64 {
        i.streams
            .publish_ephemeral(&topic(DELTA), json!({"n": n}))
            .unwrap();
        i.clock.advance(jiff::SignedDuration::from_millis(10));
        i.streams.flush_due();
    }
    i.clock.advance(jiff::SignedDuration::from_millis(60));
    i.streams.flush_due();
    let mut sent = Vec::new();
    while let Ok(Some(Received::Message(m))) =
        tokio::time::timeout(Duration::from_millis(50), rx.recv()).await
    {
        if let BroadcastMessage::Chunk { data, offset, .. } = &*m {
            sent.push((*offset, data.clone().unwrap()));
        }
    }
    // 1.06 s of publishing: at most 20 in the first second, plus the trailing flush
    assert!(sent.len() <= 22, "{} chunks", sent.len());
    assert!(sent.len() >= 20, "{} chunks", sent.len());
    assert_eq!(
        sent.last().unwrap().1,
        json!({"n": 99}),
        "the newest value is not lost"
    );
    assert!(sent.windows(2).all(|w| w[0].0 < w[1].0), "offsets increase");
    // within any one second there are at most 20 sends
    assert!(sent.len() - 1 <= 20 + 1);
}

#[tokio::test]
async fn a_late_subscriber_gets_the_last_value_within_ten_minutes_and_nothing_is_replayed() {
    let setup = Setup::default();
    let i = instance(&setup, &local());
    i.streams
        .publish_ephemeral(&topic(DELTA), json!({"n": 1}))
        .unwrap();
    i.clock.advance(jiff::SignedDuration::from_secs(1));
    i.streams
        .publish_ephemeral(&topic(DELTA), json!({"n": 2}))
        .unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    i.clock.advance(jiff::SignedDuration::from_secs(9 * 60));
    let mut c = i.connect();
    c.sub("d", DELTA, Some(0)); // `from` means nothing on an ephemeral stream
    let frame = c.next().await;
    assert_eq!(frame["t"], "chunk");
    assert_eq!(frame["data"], json!({"n": 2}));
    c.quiet(150).await; // only the last value, never the first

    i.clock.advance(jiff::SignedDuration::from_secs(2 * 60));
    let mut late = i.connect();
    late.sub("d", DELTA, None);
    late.quiet(200).await; // 11 minutes old: gone
}

#[tokio::test]
async fn one_kind_serves_a_persisted_and_an_ephemeral_stream_together() {
    let setup = Setup::default();
    setup.table.commit(1, text(1));
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("out", OUTPUT, Some(1));
    c.sub("delta", DELTA, None);
    assert_eq!(c.lines(1).await, ["chunk:1"]);
    i.streams
        .publish_ephemeral(&topic(DELTA), json!({"token": "Hel"}))
        .unwrap();
    let d = c.next().await;
    assert_eq!(
        (d["sub"].as_str(), &d["data"]),
        (Some("delta"), &json!({"token": "Hel"}))
    );
    setup.table.commit(2, text(2));
    i.streams.publish(&topic(OUTPUT), 2, &text(2)).unwrap();
    let o = c.next().await;
    assert_eq!(
        (o["sub"].as_str(), o["offset"].as_u64()),
        (Some("out"), Some(2))
    );
    // modes are not interchangeable
    assert!(matches!(
        i.streams.publish(&topic(DELTA), 3, &text(3)),
        Err(StreamsError::WrongMode(_))
    ));
    assert!(matches!(
        i.streams.publish_ephemeral(&topic(OUTPUT), text(3)),
        Err(StreamsError::WrongMode(_))
    ));
    // unsub and disconnect stop delivery and end the channel tasks
    c.send(&json!({"t": "unsub", "id": "out"}));
    c.send(&json!({"t": "unsub", "id": "delta"}));
    wait_until(|| i.stream_hub.active_channels() == 0).await;
    drop(c);
    assert_eq!(i.hub.stats().subscriptions, 0);
}

// ---------------------------------------------------------------------------- instances

#[tokio::test]
async fn a_chunk_published_on_one_instance_reaches_a_subscriber_on_another() {
    let w = world().await;
    let (b1, _t1) = PgBroadcaster::spawn(
        w.db(),
        PgBroadcasterConfig::default(),
        std::future::pending(),
    );
    let (b2, _t2) = PgBroadcaster::spawn(
        w.db(),
        PgBroadcasterConfig::default(),
        std::future::pending(),
    );
    b1.wait_listening().await;
    b2.wait_listening().await;
    let setup = Setup {
        options: StreamOptions {
            reconcile_interval: Duration::from_secs(3600), // only the notification can deliver
            ..Setup::default().options
        },
        ..Setup::default()
    };
    let b1: Arc<dyn Broadcaster> = b1;
    let b2: Arc<dyn Broadcaster> = b2;
    let one = instance(&setup, &b1);
    let two = instance(&setup, &b2);
    let mut c = two.connect();
    c.sub("s1", OUTPUT, None);
    c.quiet(200).await;
    setup.table.commit(1, text(1));
    one.streams
        .publish_now(w.db(), &topic(OUTPUT), 1, &text(1))
        .await
        .unwrap();
    assert_eq!(c.lines(1).await, ["chunk:1"]);
    // an ephemeral value too, and a pointer
    one.streams
        .publish_ephemeral(&topic(DELTA), json!({"token": "a"}))
        .unwrap();
    let mut d = two.connect();
    d.sub("d", DELTA, None);
    assert_eq!(d.next().await["data"], json!({"token": "a"}));
}

#[test]
fn the_registry_refuses_duplicates_bad_names_and_a_zero_rate() {
    use wrapt_realtime::streams::StreamRegistryError;
    let table = Arc::new(Table::default());
    let allow: Arc<dyn ChannelAuthorizer> = Arc::new(Allow(true));
    let mut r = StreamRegistry::new();
    r.register(
        "thread",
        "output",
        StreamMode::Persisted(table.clone()),
        allow.clone(),
    )
    .unwrap();
    // the same kind with another stream is fine, the same stream twice is not
    r.register(
        "thread",
        "log",
        StreamMode::Persisted(table.clone()),
        allow.clone(),
    )
    .unwrap();
    assert!(matches!(
        r.register(
            "thread",
            "output",
            StreamMode::Persisted(table.clone()),
            allow.clone()
        ),
        Err(StreamRegistryError::Duplicate { .. })
    ));
    assert!(matches!(
        r.register("a:b", "x", StreamMode::Persisted(table), allow.clone()),
        Err(StreamRegistryError::BadName(_))
    ));
    let zero = StreamMode::Ephemeral {
        max_rate_per_sec: 0,
        keep_last: Duration::from_secs(1),
        merge: None,
    };
    assert!(matches!(
        r.register("thread", "delta", zero, allow),
        Err(StreamRegistryError::ZeroRate { .. })
    ));
}

// ---------------------------------------------------------------------------- access

#[tokio::test]
async fn withdrawn_access_ends_the_subscription_with_forbidden_and_others_keep_receiving() {
    let setup = Setup::default();
    let i = instance(&setup, &local());
    let mut bob = i.connect_as("bob");
    let mut carol = i.connect_as("carol");
    bob.sub("b", OUTPUT, None);
    carol.sub("c", OUTPUT, None);
    bob.sub("bd", DELTA, None);
    bob.quiet(100).await;
    setup.table.commit(1, text(1));
    i.streams.publish(&topic(OUTPUT), 1, &text(1)).unwrap();
    assert_eq!(bob.lines(1).await, ["chunk:1"]);
    assert_eq!(carol.lines(1).await, ["chunk:1"]);

    // bob loses access; the next change event of TH-1 cuts his subscriptions (both streams)
    setup
        .switch
        .refused
        .lock()
        .unwrap()
        .push(support::user_id("bob"));
    i.stream_hub.subject_changed("TH-1");
    let mut got = bob.lines(2).await;
    got.sort();
    assert_eq!(got, ["error:forbidden", "error:forbidden"]);
    setup.table.commit(2, text(2));
    i.streams.publish(&topic(OUTPUT), 2, &text(2)).unwrap();
    i.streams
        .publish_ephemeral(&topic(DELTA), json!({"t": 1}))
        .unwrap();
    bob.quiet(250).await;
    assert_eq!(carol.lines(1).await, ["chunk:2"]);
    // another ref's change leaves everyone alone
    i.stream_hub.subject_changed("TH-2");
    carol.quiet(150).await;
}

#[tokio::test]
async fn an_authorizer_error_holds_delivery_and_resumes_on_success() {
    let setup = Setup::default();
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("s", OUTPUT, None);
    c.quiet(100).await;
    setup.switch.broken.store(true, Ordering::SeqCst);
    i.stream_hub.subject_changed("TH-1");
    tokio::time::sleep(Duration::from_millis(50)).await;
    for n in 1..=2 {
        setup.table.commit(n, text(n));
        i.streams.publish(&topic(OUTPUT), n, &text(n)).unwrap();
    }
    c.quiet(300).await; // nothing leaks while the check cannot decide
    setup.switch.broken.store(false, Ordering::SeqCst);
    assert_eq!(c.lines(2).await, ["chunk:1", "chunk:2"]);

    // and if access was withdrawn meanwhile, the held chunks never go out
    setup.switch.broken.store(true, Ordering::SeqCst);
    i.stream_hub.subject_changed("TH-1");
    tokio::time::sleep(Duration::from_millis(50)).await;
    setup.table.commit(3, text(3));
    i.streams.publish(&topic(OUTPUT), 3, &text(3)).unwrap();
    setup
        .switch
        .refused
        .lock()
        .unwrap()
        .push(support::user_id("bob"));
    setup.switch.broken.store(false, Ordering::SeqCst);
    assert_eq!(c.lines(1).await, ["error:forbidden"]);
    c.quiet(250).await;
}

// ---------------------------------------------------------------------------- accumulation

/// Concatenates `t` of consecutive values with the same `id` (a stand-in for the Threads hook).
fn concat_merge() -> wrapt_realtime::EphemeralMerge {
    Arc::new(|pending: &mut Value, next: &Value| {
        if pending["id"] != next["id"] {
            return false;
        }
        let (Some(a), Some(b)) = (pending["t"].as_str(), next["t"].as_str()) else {
            return false;
        };
        let joined = format!("{a}{b}");
        pending["t"] = Value::String(joined);
        true
    })
}

async fn drain_chunks(rx: &mut wrapt_realtime::broadcast::BroadcastReceiver) -> Vec<(u64, Value)> {
    let mut sent = Vec::new();
    while let Ok(Some(Received::Message(m))) =
        tokio::time::timeout(Duration::from_millis(50), rx.recv()).await
    {
        if let BroadcastMessage::Chunk { data, offset, .. } = &*m {
            sent.push((*offset, data.clone().unwrap()));
        }
    }
    sent
}

#[tokio::test]
async fn merging_ephemeral_stream_delivers_the_concatenated_text_in_order() {
    let broadcaster: Arc<dyn Broadcaster> = local();
    let mut rx = broadcaster.subscribe();
    let setup = Setup {
        merge: Some(concat_merge()),
        ..Setup::default()
    };
    let i = instance(&setup, &broadcaster);
    for part in ["Hel", "lo ", "wor", "ld"] {
        i.streams
            .publish_ephemeral(&topic(DELTA), json!({"id": "m1", "t": part}))
            .unwrap();
        i.clock.advance(jiff::SignedDuration::from_millis(5));
    }
    i.clock.advance(jiff::SignedDuration::from_millis(60));
    assert_eq!(i.streams.flush_due(), 1);
    let sent = drain_chunks(&mut rx).await;
    // the first value went out at once; the three after it arrived as one
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0].1, json!({"id": "m1", "t": "Hel"}));
    assert_eq!(sent[1].1, json!({"id": "m1", "t": "lo world"}));
    assert!(sent[0].0 < sent[1].0);
}

#[tokio::test]
async fn interleaved_ids_are_not_mixed_and_flush_in_order_with_own_offsets() {
    let broadcaster: Arc<dyn Broadcaster> = local();
    let mut rx = broadcaster.subscribe();
    let setup = Setup {
        merge: Some(concat_merge()),
        ..Setup::default()
    };
    let i = instance(&setup, &broadcaster);
    let p = |id: &str, t: &str| {
        i.streams
            .publish_ephemeral(&topic(DELTA), json!({"id": id, "t": t}))
            .unwrap();
    };
    p("a", "0"); // goes out at once
    p("a", "1");
    p("a", "2");
    p("b", "x");
    p("b", "y");
    p("a", "3");
    i.clock.advance(jiff::SignedDuration::from_millis(60));
    assert_eq!(i.streams.flush_due(), 1);
    let sent = drain_chunks(&mut rx).await;
    let values: Vec<Value> = sent.iter().map(|s| s.1.clone()).collect();
    assert_eq!(
        values,
        [
            json!({"id": "a", "t": "0"}),
            json!({"id": "a", "t": "12"}),
            json!({"id": "b", "t": "xy"}),
            json!({"id": "a", "t": "3"}),
        ]
    );
    assert!(sent.windows(2).all(|w| w[0].0 < w[1].0), "offsets increase");
}

#[tokio::test]
async fn stream_without_a_merge_hook_still_replaces() {
    let broadcaster: Arc<dyn Broadcaster> = local();
    let mut rx = broadcaster.subscribe();
    let setup = Setup::default();
    let i = instance(&setup, &broadcaster);
    for part in ["a", "b", "c"] {
        i.streams
            .publish_ephemeral(&topic(DELTA), json!({"id": "m1", "t": part}))
            .unwrap();
    }
    i.clock.advance(jiff::SignedDuration::from_millis(60));
    i.streams.flush_due();
    let sent = drain_chunks(&mut rx).await;
    let values: Vec<Value> = sent.iter().map(|s| s.1.clone()).collect();
    assert_eq!(
        values,
        [json!({"id": "m1", "t": "a"}), json!({"id": "m1", "t": "c"})]
    );
}

#[tokio::test]
async fn a_merge_that_would_exceed_the_size_limit_is_not_done() {
    let broadcaster: Arc<dyn Broadcaster> = local();
    let mut rx = broadcaster.subscribe();
    let setup = Setup {
        merge: Some(concat_merge()),
        ..Setup::default()
    };
    let i = instance(&setup, &broadcaster);
    let big = "x".repeat(wrapt_realtime::POINTER_ABOVE_BYTES / 2 + 100);
    for t in ["first", big.as_str(), big.as_str()] {
        i.streams
            .publish_ephemeral(&topic(DELTA), json!({"id": "m1", "t": t}))
            .unwrap();
    }
    i.clock.advance(jiff::SignedDuration::from_millis(60));
    i.streams.flush_due();
    let sent = drain_chunks(&mut rx).await;
    assert_eq!(sent.len(), 3, "the two big values stay apart");
    assert_eq!(sent[1].1["t"].as_str().unwrap(), big);
    assert_eq!(sent[2].1["t"].as_str().unwrap(), big);
}

// ---------------------------------------------------------------------------- bounds

const OUTPUT_2: &str = "channel:thread:TH-2/output";
const DELTA_2: &str = "channel:thread:TH-2/delta";

fn bounded(mailbox: usize, held_per_sub: usize, buffered_total: usize) -> Setup {
    let mut setup = Setup::default();
    setup.options.mailbox = mailbox;
    setup.options.held_per_sub = held_per_sub;
    setup.options.buffered_total = buffered_total;
    setup
}

/// Subscribes a persisted stream from 1 over an empty table and waits until the actor has
/// positioned it (its first replay call is done).
async fn subscribed(i: &Instance, setup: &Setup, c: &Wire, id: &str, channel: &str) {
    let before = setup.table.replay_calls.lock().unwrap().len();
    c.sub(id, channel, Some(1));
    wait_until(|| setup.table.replay_calls.lock().unwrap().len() > before).await;
    i.stream_hub.settle(channel).await;
}

/// Commits `n` and hands it to the hub as the broadcaster would, without yielding.
fn publish_sync(i: &Instance, setup: &Setup, channel: &str, n: u64) {
    setup.table.commit(n, text(n));
    i.stream_hub.on_chunk(channel, n, Some(text(n)), None);
}

impl Wire {
    /// Every frame that arrives within `ms`, described.
    async fn all_for(&mut self, ms: u64) -> Vec<String> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(ms);
        let mut out = Vec::new();
        while let Ok(Some(m)) = tokio::time::timeout_at(deadline, self.rx.recv()).await {
            if let WsMessage::Text(t) = m {
                let v: Value = serde_json::from_str(&t).unwrap();
                if v["t"] != "welcome" {
                    out.push(describe(&v));
                }
            }
        }
        out
    }
}

fn chunks(range: std::ops::RangeInclusive<u64>) -> Vec<String> {
    range.map(|n| format!("chunk:{n}")).collect()
}

#[tokio::test]
async fn a_full_mailbox_drops_live_chunks_and_the_replay_repairs_them_in_order() {
    let setup = bounded(2, 1_024, 8_192);
    let i = instance(&setup, &local());
    let mut a = i.connect();
    subscribed(&i, &setup, &a, "a", OUTPUT).await;
    for n in 1..=10 {
        publish_sync(&i, &setup, OUTPUT, n);
        assert!(i.stream_hub.buffered() <= 2, "buffered after chunk {n}");
    }
    assert_eq!(a.lines(10).await, chunks(1..=10));
    a.quiet(200).await;
    // the two live chunks were delivered, then the replay started at the next offset
    assert!(
        setup.table.replay_calls.lock().unwrap().contains(&3),
        "{:?}",
        setup.table.replay_calls.lock().unwrap()
    );
    i.stream_hub.settle(OUTPUT).await;
    assert_eq!(i.stream_hub.buffered(), 0);
}

#[tokio::test]
async fn an_ephemeral_subscriber_gets_one_gap_for_dropped_chunks() {
    let setup = bounded(2, 1_024, 8_192);
    let i = instance(&setup, &local());
    let mut d = i.connect();
    d.sub("d", DELTA, None);
    wait_until(|| i.stream_hub.active_channels() == 1).await;
    i.stream_hub.settle(DELTA).await;
    for n in 1001..=1010 {
        i.stream_hub.on_chunk(DELTA, n, Some(json!({"n": n})), None);
    }
    assert_eq!(
        d.lines(3).await,
        ["chunk:1001", "chunk:1002", "gap:1003-1010"]
    );
    d.quiet(200).await;
    // the stream goes on after the gap
    i.stream_hub
        .on_chunk(DELTA, 1011, Some(json!({"n": 1011})), None);
    assert_eq!(d.lines(1).await, ["chunk:1011"]);
}

#[tokio::test]
async fn a_chunk_admitted_after_a_loss_never_overtakes_its_gap() {
    // The budget is shared by a persisted channel (TH-1) and an ephemeral one (TH-2).
    let setup = bounded(1_024, 1_024, 2);
    let i = instance(&setup, &local());
    let mut c = i.connect();
    subscribed(&i, &setup, &c, "a", OUTPUT).await;
    c.sub("d", DELTA_2, None);
    wait_until(|| i.stream_hub.active_channels() == 2).await;
    i.stream_hub.settle(DELTA_2).await;
    // Keep the TH-2 actor busy in a re-check, so it cannot run between the calls below.
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *setup.switch.gate.lock().unwrap() = Some(Arc::clone(&gate));
    i.stream_hub.subject_changed("TH-2");
    // two persisted chunks spend the budget; the ephemeral chunk o11 is dropped for lack of it
    publish_sync(&i, &setup, OUTPUT, 1);
    publish_sync(&i, &setup, OUTPUT, 2);
    i.stream_hub
        .on_chunk(DELTA_2, 11, Some(json!({"n": 11})), None);
    // the persisted actor frees the budget
    i.stream_hub.settle(OUTPUT).await;
    assert_eq!(i.stream_hub.buffered(), 0);
    // there is room now, but the channel is in drop mode: o12 is dropped too
    i.stream_hub
        .on_chunk(DELTA_2, 12, Some(json!({"n": 12})), None);
    gate.add_permits(100);
    assert_eq!(c.lines(3).await, ["chunk:1", "chunk:2", "gap:11-12"]);
    c.quiet(200).await;
}

#[tokio::test]
async fn subject_changes_and_discontinuities_coalesce() {
    let setup = Setup::default();
    let i = instance(&setup, &local());
    let mut c = i.connect();
    subscribed(&i, &setup, &c, "a", OUTPUT).await;
    let checks = setup.switch.calls.lock().unwrap().len();
    for _ in 0..1_000 {
        i.stream_hub.subject_changed("TH-1");
    }
    i.stream_hub.settle(OUTPUT).await;
    let used = setup.switch.calls.lock().unwrap().len() - checks;
    assert!((1..=2).contains(&used), "{used} authorizer calls");

    let replays = setup.table.replay_calls.lock().unwrap().len();
    for _ in 0..1_000 {
        i.stream_hub.discontinuity();
    }
    wait_until(|| setup.table.replay_calls.lock().unwrap().len() > replays).await;
    i.stream_hub.settle(OUTPUT).await;
    let used = setup.table.replay_calls.lock().unwrap().len() - replays;
    assert!(used <= 2, "{used} replay calls");
    c.quiet(100).await;
}

#[tokio::test]
async fn a_chunk_queued_after_a_subject_change_waits_for_the_recheck() {
    for mailbox_full in [false, true] {
        let setup = bounded(2, 1_024, 8_192);
        let i = instance(&setup, &local());
        let mut c = i.connect();
        subscribed(&i, &setup, &c, "a", OUTPUT).await;
        let gate = Arc::new(tokio::sync::Semaphore::new(0));
        *setup.switch.gate.lock().unwrap() = Some(Arc::clone(&gate));
        setup
            .switch
            .refused
            .lock()
            .unwrap()
            .push(support::user_id("bob"));
        // the offset published after the subject change
        let after = if mailbox_full {
            // two chunks fill the mailbox, so the marker does not fit and is owed
            publish_sync(&i, &setup, OUTPUT, 1);
            publish_sync(&i, &setup, OUTPUT, 2);
            i.stream_hub.subject_changed("TH-1");
            publish_sync(&i, &setup, OUTPUT, 3);
            3
        } else {
            i.stream_hub.subject_changed("TH-1");
            publish_sync(&i, &setup, OUTPUT, 1);
            1
        };
        let late = format!("chunk:{after}");
        // while the authorizer is gated, the chunk is not delivered
        let before = c.all_for(150).await;
        assert!(
            !before.contains(&late),
            "mailbox_full = {mailbox_full}, gated: {before:?}"
        );
        gate.add_permits(100);
        let got = c.all_for(400).await;
        // chunks queued before the change may or may not reach the wire before the sub is cut;
        // the one admitted after it never does, and the refusal is told
        assert_eq!(
            got.last().map(String::as_str),
            Some("error:forbidden"),
            "mailbox_full = {mailbox_full}: {got:?}"
        );
        assert!(
            !got.contains(&late),
            "mailbox_full = {mailbox_full}: {got:?}"
        );
    }
}

#[tokio::test]
async fn a_failing_recheck_does_not_keep_the_others_from_their_data() {
    let mut setup = Setup::default();
    setup.options.source_timeout = Duration::from_millis(30);
    setup.options.reconcile_interval = Duration::from_millis(10);
    let i = instance(&setup, &local());
    let bob = i.connect_as("bob");
    let mut carol = i.connect_as("carol");
    subscribed(&i, &setup, &bob, "b", OUTPUT).await;
    subscribed(&i, &setup, &carol, "c", OUTPUT).await;
    // every check of bob ends by the timeout, after the next tick is already due
    setup
        .switch
        .hang
        .lock()
        .unwrap()
        .push(support::user_id("bob"));
    i.stream_hub.subject_changed("TH-1");
    publish_sync(&i, &setup, OUTPUT, 1);
    assert_eq!(carol.lines(1).await, ["chunk:1"]);
}

#[tokio::test]
async fn slow_head_checks_do_not_starve_a_replay() {
    let mut setup = Setup::default();
    setup.options.source_timeout = Duration::from_millis(30);
    setup.options.reconcile_interval = Duration::from_millis(10);
    setup.options.replay_page = 3;
    let i = instance(&setup, &local());
    // A is caught up (it asked for the offset after the head), so only the head check
    // concerns it
    let a = i.connect_as("alice");
    subscribed(&i, &setup, &a, "a", OUTPUT).await;
    setup.table.head_hang.store(true, Ordering::SeqCst);
    for n in 1..=9 {
        setup.table.commit(n, text(n));
    }
    // the head checks now run back to back: each outlasts the tick interval
    let before = setup.table.head_calls.load(Ordering::SeqCst);
    wait_until(|| setup.table.head_calls.load(Ordering::SeqCst) > before).await;
    let mut b = i.connect_as("carol");
    b.sub("b", OUTPUT, Some(1));
    assert_eq!(b.lines(9).await, chunks(1..=9));
}

#[tokio::test]
async fn subscribe_and_unsubscribe_are_never_dropped_while_the_mailbox_is_full() {
    let setup = bounded(2, 1_024, 8_192);
    let i = instance(&setup, &local());
    let mut a = i.connect();
    subscribed(&i, &setup, &a, "a", OUTPUT).await;
    let mut b = i.connect();
    // the mailbox overflows, and a new subscription arrives right behind it
    for n in 1..=6 {
        publish_sync(&i, &setup, OUTPUT, n);
    }
    b.sub("b", OUTPUT, Some(1));
    assert_eq!(b.lines(6).await, chunks(1..=6));
    assert_eq!(a.lines(6).await, chunks(1..=6));
    // again; this time the unsubscribe arrives right behind the overflow
    for n in 7..=12 {
        publish_sync(&i, &setup, OUTPUT, n);
    }
    a.send(&json!({"t": "unsub", "id": "a"}));
    assert_eq!(b.lines(6).await, chunks(7..=12));
    publish_sync(&i, &setup, OUTPUT, 13);
    assert_eq!(b.lines(1).await, ["chunk:13"]);
    let seen = a.all_for(200).await;
    assert!(!seen.contains(&"chunk:13".to_owned()), "{seen:?}");
}

#[tokio::test]
async fn held_chunks_stay_capped_per_subscription_and_the_replay_restores_them() {
    let setup = bounded(8, 4, 1_000);
    let i = instance(&setup, &local());
    let mut c = i.connect();
    subscribed(&i, &setup, &c, "a", OUTPUT).await;
    setup.table.fail.store(true, Ordering::SeqCst);
    // chunk 1 is delivered live; a discontinuity then makes the subscription dirty, and the
    // failing source keeps it so
    publish_sync(&i, &setup, OUTPUT, 1);
    i.stream_hub.discontinuity();
    i.stream_hub.settle(OUTPUT).await;
    for n in 2..=200 {
        publish_sync(&i, &setup, OUTPUT, n);
        assert!(i.stream_hub.buffered() <= 4 + 8, "buffered after chunk {n}");
        if n % 5 == 0 {
            i.stream_hub.settle(OUTPUT).await;
            assert!(i.stream_hub.buffered() <= 4, "held after chunk {n}");
        }
    }
    setup.table.fail.store(false, Ordering::SeqCst);
    assert_eq!(c.lines(200).await, chunks(1..=200));
    c.quiet(200).await;
}

#[tokio::test]
async fn a_suspended_subscription_holds_at_most_the_cap_and_catches_up_when_access_returns() {
    let setup = bounded(8, 4, 1_000);
    let i = instance(&setup, &local());
    let mut c = i.connect();
    subscribed(&i, &setup, &c, "a", OUTPUT).await;
    setup.switch.broken.store(true, Ordering::SeqCst);
    i.stream_hub.subject_changed("TH-1");
    i.stream_hub.settle(OUTPUT).await;
    for n in 1..=200 {
        publish_sync(&i, &setup, OUTPUT, n);
        assert!(i.stream_hub.buffered() <= 4 + 8, "buffered after chunk {n}");
        if n % 5 == 0 {
            i.stream_hub.settle(OUTPUT).await;
            assert!(i.stream_hub.buffered() <= 4, "held after chunk {n}");
        }
    }
    setup.switch.broken.store(false, Ordering::SeqCst);
    assert_eq!(c.lines(200).await, chunks(1..=200));
    c.quiet(200).await;
}

#[tokio::test]
async fn the_budget_caps_all_channels_together() {
    let setup = bounded(1_024, 1_024, 6);
    let i = instance(&setup, &local());
    let mut one = i.connect();
    let mut two = i.connect();
    subscribed(&i, &setup, &one, "a", OUTPUT).await;
    subscribed(&i, &setup, &two, "b", OUTPUT_2).await;
    for n in 1..=10 {
        setup.table.commit(n, text(n));
        for channel in [OUTPUT, OUTPUT_2] {
            i.stream_hub.on_chunk(channel, n, Some(text(n)), None);
            assert!(i.stream_hub.buffered() <= 6, "buffered after chunk {n}");
        }
    }
    assert_eq!(one.lines(10).await, chunks(1..=10));
    assert_eq!(two.lines(10).await, chunks(1..=10));
    one.quiet(200).await;
    two.quiet(200).await;
}

// ---------------------------------------------------------------------------- stepped loop

/// Makes every `replay` call of the table wait for a permit; the test adds them one at a time.
fn gate_replays(setup: &Setup) -> Arc<tokio::sync::Semaphore> {
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *setup.table.gate.lock().unwrap() = Some(Arc::clone(&gate));
    gate
}

fn replay_calls(setup: &Setup) -> Vec<u64> {
    setup.table.replay_calls.lock().unwrap().clone()
}

/// Waits until the table has seen `n` replay calls.
async fn wait_for_replays(setup: &Setup, n: usize) {
    wait_until(|| replay_calls(setup).len() >= n).await;
}

#[tokio::test]
async fn a_live_chunk_reaches_a_caught_up_subscriber_between_replay_pages() {
    let setup = Setup::default(); // replay_page = 3
    for n in 1..=9 {
        setup.table.commit(n, text(n));
    }
    let i = instance(&setup, &local());
    // B is positioned at the head and caught up (its head call and empty page are answered)
    let mut b = i.connect();
    b.sub("b", OUTPUT, None);
    wait_for_replays(&setup, 1).await;
    i.stream_hub.settle(OUTPUT).await;
    assert_eq!(replay_calls(&setup), [10]);

    let gate = gate_replays(&setup);
    let mut a = i.connect();
    a.sub("a", OUTPUT, Some(1));
    wait_for_replays(&setup, 2).await; // A's first page is in flight, gated
    setup.table.commit(10, text(10));
    i.stream_hub.on_chunk(OUTPUT, 10, Some(text(10)), None); // waits in the mailbox
    gate.add_permits(1);
    assert_eq!(a.lines(3).await, chunks(1..=3));
    // B gets the chunk before A's second page is read
    assert_eq!(b.lines(1).await, ["chunk:10"]);
    wait_for_replays(&setup, 3).await;
    assert_eq!(replay_calls(&setup), [10, 1, 4], "A's second page is gated");
    gate.add_permits(100);
    assert_eq!(a.lines(7).await, chunks(4..=10));
    a.quiet(200).await;
    b.quiet(100).await;
}

#[tokio::test]
async fn an_unsubscribe_during_a_long_replay_takes_effect_between_pages() {
    let setup = Setup::default();
    for n in 1..=9 {
        setup.table.commit(n, text(n));
    }
    let i = instance(&setup, &local());
    let gate = gate_replays(&setup);
    let mut a = i.connect();
    a.sub("a", OUTPUT, Some(1));
    wait_for_replays(&setup, 1).await;
    let conn = i.hub.connection_ids()[0];
    a.send(&json!({"t": "unsub", "id": "a"}));
    // the connection has handed the unsubscribe to the stream hub (it runs without yielding)
    wait_until(|| i.hub.subscriptions(conn).is_empty()).await;
    gate.add_permits(1);
    wait_until(|| i.stream_hub.active_channels() == 0).await;
    assert_eq!(replay_calls(&setup), [1], "no second page was read");
    assert_eq!(a.all_for(150).await, Vec::<String>::new());
}

#[tokio::test]
async fn replays_of_two_subscribers_take_turns() {
    let setup = Setup::default();
    for n in 1..=9 {
        setup.table.commit(n, text(n));
    }
    let i = instance(&setup, &local());
    let gate = gate_replays(&setup);
    let mut a = i.connect();
    a.sub("a", OUTPUT, Some(1));
    wait_for_replays(&setup, 1).await;
    let mut b = i.connect();
    b.sub("b", OUTPUT, Some(1));
    wait_until(|| {
        i.hub
            .connection_ids()
            .iter()
            .all(|c| !i.hub.subscriptions(*c).is_empty())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    gate.add_permits(100);
    assert_eq!(a.lines(9).await, chunks(1..=9));
    assert_eq!(b.lines(9).await, chunks(1..=9));
    // three full pages and an empty one each, interleaved
    assert_eq!(replay_calls(&setup), [1, 1, 4, 4, 7, 7, 10, 10]);
}

#[tokio::test]
async fn another_channel_is_served_while_a_replay_is_gated() {
    let setup = Setup::default();
    for n in 1..=3 {
        setup.table.commit(n, text(n));
    }
    let i = instance(&setup, &local());
    let mut b = i.connect();
    b.sub("b", OUTPUT_2, None);
    wait_for_replays(&setup, 1).await;
    i.stream_hub.settle(OUTPUT_2).await;
    let gate = gate_replays(&setup);
    let mut a = i.connect();
    a.sub("a", OUTPUT, Some(1));
    wait_for_replays(&setup, 2).await; // TH-1's page is gated
    publish_sync(&i, &setup, OUTPUT_2, 4);
    assert_eq!(b.lines(1).await, ["chunk:4"]);
    gate.add_permits(100);
    assert_eq!(a.lines(3).await, chunks(1..=3));
}

#[tokio::test]
async fn a_failed_replay_waits_for_the_next_reconciliation() {
    let mut setup = Setup::default();
    setup.options.reconcile_interval = Duration::from_secs(3_600);
    setup.table.fail.store(true, Ordering::SeqCst);
    let i = instance(&setup, &local());
    let a = i.connect();
    a.sub("a", OUTPUT, Some(1));
    wait_for_replays(&setup, 1).await;
    i.stream_hub.settle(OUTPUT).await;
    for n in 1..=5 {
        publish_sync(&i, &setup, OUTPUT, n);
    }
    i.stream_hub.settle(OUTPUT).await;
    assert_eq!(replay_calls(&setup).len(), 1, "not retried per live chunk");
}

// ---------------------------------------------------------------------------- re-check steps

#[tokio::test]
async fn a_recheck_pass_serves_control_between_authorizer_calls() {
    let setup = Setup::default();
    let i = instance(&setup, &local());
    let bob = i.connect_as("bob");
    subscribed(&i, &setup, &bob, "b", OUTPUT).await;
    let bob_conn = i.hub.connection_ids()[0];
    let mut carol = i.connect_as("carol");
    subscribed(&i, &setup, &carol, "a", OUTPUT).await;
    let carol_conn = *i
        .hub
        .connection_ids()
        .iter()
        .find(|c| **c != bob_conn)
        .unwrap();
    let before = setup.switch.calls.lock().unwrap().len();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *setup.switch.gate.lock().unwrap() = Some(Arc::clone(&gate));
    i.stream_hub.subject_changed("TH-1");
    wait_until(|| setup.switch.calls.lock().unwrap().len() > before).await; // the first call is gated
    carol.send(&json!({"t": "unsub", "id": "a"}));
    // the connection has handed the unsubscribe to the stream hub (it runs without yielding)
    wait_until(|| i.hub.subscriptions(carol_conn).is_empty()).await;
    gate.add_permits(100);
    i.stream_hub.settle(OUTPUT).await;
    let calls = setup.switch.calls.lock().unwrap()[before..].to_vec();
    assert_eq!(calls, [support::user_id("bob")], "carol was never checked");
    assert_eq!(carol.all_for(100).await, Vec::<String>::new());
}

#[tokio::test]
async fn nothing_reaches_a_subscription_before_its_recheck_completes() {
    let setup = Setup::default();
    let i = instance(&setup, &local());
    let mut bob = i.connect_as("bob");
    subscribed(&i, &setup, &bob, "b", OUTPUT).await;
    let mut carol = i.connect_as("carol");
    subscribed(&i, &setup, &carol, "a", OUTPUT).await;
    let before = setup.switch.calls.lock().unwrap().len();
    let gate = Arc::new(tokio::sync::Semaphore::new(0));
    *setup.switch.gate.lock().unwrap() = Some(Arc::clone(&gate));
    i.stream_hub.subject_changed("TH-1");
    publish_sync(&i, &setup, OUTPUT, 1); // queued after the marker
    wait_until(|| setup.switch.calls.lock().unwrap().len() > before).await;
    bob.quiet(100).await;
    carol.quiet(100).await;
    gate.add_permits(1); // bob is checked; carol's check is gated
    wait_until(|| setup.switch.calls.lock().unwrap().len() > before + 1).await;
    // bob may now get chunk 1 from a replay (his check is done, and a replay is not live
    // data); carol, whose check is pending, gets nothing
    carol.quiet(100).await;
    gate.add_permits(100);
    assert_eq!(bob.lines(1).await, ["chunk:1"]);
    assert_eq!(carol.lines(1).await, ["chunk:1"]);
    bob.quiet(100).await;
    carol.quiet(100).await;
}

// ---------------------------------------------------------------------------- pacing

#[tokio::test]
async fn a_replay_larger_than_the_outbound_queue_arrives_whole_and_the_connection_stays_open() {
    let mut setup = Setup::default();
    setup.config.limits.queue_frames = 8;
    setup.options.replay_page = 50;
    setup.options.replay_pace = Duration::from_millis(5);
    for n in 1..=40 {
        setup.table.commit(n, text(n));
    }
    let i = instance(&setup, &local());
    let mut c = i.connect();
    c.sub("a", OUTPUT, Some(1));
    assert_eq!(c.lines(40).await, chunks(1..=40));
    // nothing else, and above all no close
    let deadline = tokio::time::Instant::now() + Duration::from_millis(200);
    while let Ok(Some(m)) = tokio::time::timeout_at(deadline, c.rx.recv()).await {
        assert!(
            matches!(&m, WsMessage::Text(t) if t.contains("welcome")),
            "unexpected message {m:?}"
        );
    }
    assert_eq!(i.hub.stats().slow_consumer_closes, 0);
}
