//! The broadcaster (KR8 plan T12, D13). The Postgres tests need `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::future::BoxFuture;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_db::Db;
use wrapt_realtime::broadcast::{
    BatchSink, BroadcastMessage, BroadcastReceiver, Broadcaster, LocalBroadcaster, PgBroadcaster,
    PgBroadcasterConfig, PgSink, Received,
};
use wrapt_testkit::TestDb;

const CAP: Duration = Duration::from_secs(10);

fn user(kind: &str) -> BroadcastMessage {
    BroadcastMessage::User {
        user_id: UserId::from_uuid(Uuid::from_u128(7)),
        kind: kind.to_owned(),
        reference: None,
        id: None,
        acl: None,
        entity_id: None,
    }
}

fn kind_of(r: &Received) -> String {
    match r {
        Received::Message(m) => match &**m {
            BroadcastMessage::User { kind, .. } => kind.clone(),
            other => panic!("unexpected {other:?}"),
        },
        Received::Discontinuity => "DISCONTINUITY".to_owned(),
    }
}

async fn next(rx: &mut BroadcastReceiver) -> Received {
    tokio::time::timeout(CAP, rx.recv())
        .await
        .expect("a message arrives")
        .expect("the channel is open")
}

async fn nothing_for(rx: &mut BroadcastReceiver, wait: Duration) {
    if let Ok(got) = tokio::time::timeout(wait, rx.recv()).await {
        panic!("expected silence, got {got:?}");
    }
}

// ------------------------------------------------------------------ local

#[tokio::test]
async fn local_delivers_to_every_subscriber_in_order() {
    let b = LocalBroadcaster::new(64);
    let mut one = b.subscribe();
    let mut two = b.subscribe();
    for i in 0..10 {
        b.publish(user(&format!("n{i}")));
    }
    for rx in [&mut one, &mut two] {
        for i in 0..10 {
            assert_eq!(kind_of(&next(rx).await), format!("n{i}"));
        }
    }
}

#[tokio::test]
async fn local_reports_a_discontinuity_to_a_subscriber_that_lagged() {
    let b = LocalBroadcaster::new(4);
    let mut slow = b.subscribe();
    for i in 0..20 {
        b.publish(user(&format!("n{i}")));
    }
    assert_eq!(next(&mut slow).await, Received::Discontinuity);
    // Afterwards it reads on from the retained tail, in order.
    let mut kinds = Vec::new();
    while let Ok(Some(r)) = tokio::time::timeout(Duration::from_millis(50), slow.recv()).await {
        kinds.push(kind_of(&r));
    }
    assert_eq!(kinds, ["n16", "n17", "n18", "n19"]);
}

#[tokio::test]
async fn a_lost_message_is_a_discontinuity_locally_too() {
    let b = LocalBroadcaster::new(8);
    let mut rx = b.subscribe();
    b.publish(BroadcastMessage::Lost {});
    assert_eq!(next(&mut rx).await, Received::Discontinuity);
}

#[test]
fn messages_serialize_with_the_k_tag() {
    let m: BroadcastMessage = serde_json::from_str(
        r#"{"k":"activity","id":"0192d3c5-7a1e-7c3b-9f0e-2b4c6d8e0a11","ref":"WG-1","kind":"activity.entry.created","notable":true,"acl":{"visibility":"org","principals":[],"data_class":null}}"#,
    )
    .unwrap();
    assert!(matches!(
        m,
        BroadcastMessage::Activity { notable: true, .. }
    ));
    assert_eq!(
        serde_json::to_value(BroadcastMessage::Lost {}).unwrap(),
        serde_json::json!({"k": "lost"})
    );
    let u = serde_json::to_value(user("x")).unwrap();
    assert_eq!(u["k"], "user");
    assert!(u.get("ref").is_none() && u.get("id").is_none());
}

// ------------------------------------------------------------------ postgres

struct Stop(watch::Sender<bool>);

impl Stop {
    fn new() -> (Self, impl std::future::Future<Output = ()> + Send + 'static) {
        let (tx, mut rx) = watch::channel(false);
        (Self(tx), async move {
            let _ = rx.wait_for(|v| *v).await;
        })
    }

    fn now(&self) {
        let _ = self.0.send(true);
    }
}

/// Wraps the real sink: counts statements and batch sizes, can fail the first calls.
struct Spy {
    inner: PgSink,
    calls: AtomicUsize,
    fail_first: AtomicUsize,
    sizes: Mutex<Vec<usize>>,
    fail_all: std::sync::atomic::AtomicBool,
}

impl Spy {
    fn new(db: &Db, config: &PgBroadcasterConfig, fail_first: usize) -> Arc<Self> {
        Arc::new(Self {
            inner: PgSink::new(db, &config.channel),
            calls: AtomicUsize::new(0),
            fail_first: AtomicUsize::new(fail_first),
            sizes: Mutex::new(Vec::new()),
            fail_all: std::sync::atomic::AtomicBool::new(false),
        })
    }
}

impl BatchSink for Spy {
    fn send<'a>(&'a self, payloads: Vec<String>) -> BoxFuture<'a, Result<(), sqlx::Error>> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail_all.load(Ordering::SeqCst)
                || self
                    .fail_first
                    .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                    .is_ok()
            {
                return Err(sqlx::Error::PoolTimedOut);
            }
            self.sizes.lock().unwrap().push(payloads.len());
            self.inner.send(payloads).await
        })
    }
}

fn config(app: &str) -> PgBroadcasterConfig {
    PgBroadcasterConfig {
        listener_application_name: app.to_owned(),
        reconnect_backoff: Duration::from_millis(400),
        retry_backoff: Duration::from_millis(50),
        ..PgBroadcasterConfig::default()
    }
}

struct Node {
    b: Arc<PgBroadcaster>,
    task: JoinHandle<()>,
    stop: Stop,
}

async fn node(db: &Db, config: PgBroadcasterConfig) -> Node {
    let (stop, fut) = Stop::new();
    let (b, task) = PgBroadcaster::spawn(db, config, fut);
    tokio::time::timeout(CAP, b.wait_listening()).await.unwrap();
    Node { b, task, stop }
}

async fn node_with(db: &Db, config: PgBroadcasterConfig, sink: Arc<dyn BatchSink>) -> Node {
    let (stop, fut) = Stop::new();
    let (b, task) = PgBroadcaster::spawn_with_sink(db, config, sink, fut);
    tokio::time::timeout(CAP, b.wait_listening()).await.unwrap();
    Node { b, task, stop }
}

impl Node {
    async fn shutdown(self) {
        self.stop.now();
        tokio::time::timeout(CAP, self.task).await.unwrap().unwrap();
    }
}

async fn terminate(test: &TestDb, app: &str) {
    let n = sqlx::query(
        "SELECT pg_terminate_backend(pid) FROM pg_stat_activity \
         WHERE application_name = $1 AND datname = current_database()",
    )
    .bind(app)
    .execute(test.admin())
    .await
    .unwrap()
    .rows_affected();
    assert_eq!(n, 1, "exactly one backend with application_name {app}");
}

#[tokio::test]
async fn a_hundred_messages_in_one_window_arrive_in_order_in_a_few_statements() {
    let test = TestDb::new().await.unwrap();
    let cfg = config("rt-test-a");
    let spy = Spy::new(test.db(), &cfg, 0);
    let a = node_with(test.db(), cfg, spy.clone()).await;
    let b = node(test.db(), config("rt-test-b")).await;
    let mut rx = b.b.subscribe();
    for i in 0..100 {
        a.b.publish(user(&format!("n{i}")));
    }
    for i in 0..100 {
        assert_eq!(kind_of(&next(&mut rx).await), format!("n{i}"));
    }
    let calls = spy.calls.load(Ordering::SeqCst);
    assert!((1..=3).contains(&calls), "{calls} statements");
    assert_eq!(spy.sizes.lock().unwrap().iter().sum::<usize>(), 100);
    a.shutdown().await;
    b.shutdown().await;
    test.close().await.unwrap();
}

#[tokio::test]
async fn publishing_does_not_wait_for_a_domain_transaction() {
    let test = TestDb::new().await.unwrap();
    let a = node(test.db(), config("rt-test-a")).await;
    let b = node(test.db(), config("rt-test-b")).await;
    let mut rx = b.b.subscribe();
    // A transaction stays open while the message goes out: a pg_notify inside it would be held
    // back until commit.
    let mut tx = test.db().pool().begin().await.unwrap();
    sqlx::query("SELECT 1").execute(&mut *tx).await.unwrap();
    a.b.publish(user("during"));
    assert_eq!(kind_of(&next(&mut rx).await), "during");
    tx.rollback().await.unwrap();
    a.shutdown().await;
    b.shutdown().await;
    test.close().await.unwrap();
}

#[tokio::test]
async fn an_oversized_message_is_dropped_counted_and_reported_as_lost() {
    let test = TestDb::new().await.unwrap();
    let a = node(test.db(), config("rt-test-a")).await;
    let b = node(test.db(), config("rt-test-b")).await;
    let mut rx = b.b.subscribe();
    a.b.publish(user(&"x".repeat(10_000)));
    a.b.publish(user("small"));
    assert_eq!(kind_of(&next(&mut rx).await), "small");
    assert_eq!(next(&mut rx).await, Received::Discontinuity);
    assert_eq!(a.b.metrics().snapshot().realtime_broadcast_dropped_total, 1);
    nothing_for(&mut rx, Duration::from_millis(300)).await;
    a.shutdown().await;
    b.shutdown().await;
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_lost_listener_connection_is_reported_without_any_later_notification() {
    let test = TestDb::new().await.unwrap();
    let a = node(test.db(), config("rt-test-a")).await;
    let b = node(test.db(), config("rt-test-b")).await;
    let mut rx = b.b.subscribe();
    let generation = b.b.listen_generation();

    // A message flows while the listener is up.
    a.b.publish(user("before"));
    assert_eq!(kind_of(&next(&mut rx).await), "before");

    terminate(&test, "rt-test-b").await;
    // Published while the listener is down (it waits 400 ms before reconnecting): lost.
    a.b.publish(user("while-down"));
    // The new LISTEN alone produces the signal; nothing else is sent until it arrives.
    assert_eq!(next(&mut rx).await, Received::Discontinuity);
    assert!(b.b.listen_generation() > generation);
    nothing_for(&mut rx, Duration::from_millis(300)).await;

    a.b.publish(user("after"));
    assert_eq!(kind_of(&next(&mut rx).await), "after");
    a.shutdown().await;
    b.shutdown().await;
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_failed_send_is_retried_and_delivered_once() {
    let test = TestDb::new().await.unwrap();
    let cfg = config("rt-test-a");
    let spy = Spy::new(test.db(), &cfg, 2);
    let a = node_with(test.db(), cfg, spy.clone()).await;
    let b = node(test.db(), config("rt-test-b")).await;
    let mut rx = b.b.subscribe();
    a.b.publish(user("one"));
    assert_eq!(kind_of(&next(&mut rx).await), "one");
    assert_eq!(
        spy.calls.load(Ordering::SeqCst),
        3,
        "two failures, one success"
    );
    nothing_for(&mut rx, Duration::from_millis(300)).await;
    a.shutdown().await;
    b.shutdown().await;
    test.close().await.unwrap();
}

#[tokio::test]
async fn messages_that_fall_out_of_the_bounded_buffer_are_counted_and_the_next_batch_says_lost() {
    let test = TestDb::new().await.unwrap();
    let mut cfg = config("rt-test-a");
    cfg.buffer = 5;
    cfg.window = Duration::from_millis(10);
    let spy = Spy::new(test.db(), &cfg, 0);
    spy.fail_all.store(true, Ordering::SeqCst);
    let a = node_with(test.db(), cfg, spy.clone()).await;
    let b = node(test.db(), config("rt-test-b")).await;
    let mut rx = b.b.subscribe();
    for i in 0..9 {
        a.b.publish(user(&format!("n{i}")));
    }
    assert_eq!(a.b.metrics().snapshot().realtime_broadcast_dropped_total, 4);
    spy.fail_all.store(false, Ordering::SeqCst);
    // The newest five survive, in order; the loss is reported.
    let mut got = Vec::new();
    while got.len() < 6 {
        got.push(kind_of(&next(&mut rx).await));
    }
    assert!(got.contains(&"DISCONTINUITY".to_owned()), "{got:?}");
    let kinds: Vec<_> = got
        .iter()
        .filter(|k| *k != "DISCONTINUITY")
        .cloned()
        .collect();
    assert_eq!(kinds, ["n4", "n5", "n6", "n7", "n8"]);
    a.shutdown().await;
    b.shutdown().await;
    test.close().await.unwrap();
}

#[tokio::test]
async fn shutdown_flushes_the_pending_batch() {
    let test = TestDb::new().await.unwrap();
    let mut cfg = config("rt-test-a");
    cfg.window = Duration::from_secs(30);
    let a = node(test.db(), cfg).await;
    let b = node(test.db(), config("rt-test-b")).await;
    let mut rx = b.b.subscribe();
    a.b.publish(user("last words"));
    tokio::time::sleep(Duration::from_millis(100)).await;
    a.shutdown().await;
    assert_eq!(kind_of(&next(&mut rx).await), "last words");
    b.shutdown().await;
    test.close().await.unwrap();
}

#[tokio::test]
async fn notify_per_second_counts_a_sliding_second() {
    let test = TestDb::new().await.unwrap();
    let a = node(test.db(), config("rt-test-a")).await;
    let b = node(test.db(), config("rt-test-b")).await;
    let mut rx = b.b.subscribe();
    for i in 0..10 {
        a.b.publish(user(&format!("n{i}")));
    }
    for _ in 0..10 {
        next(&mut rx).await;
    }
    // The sender records the metric after its send returns, so the receiver can win the race:
    // wait (with a cap) for the sliding second to show all ten.
    let start = tokio::time::Instant::now();
    loop {
        let per_second = a.b.metrics().snapshot().realtime_notify_per_second;
        if (per_second - 10.0).abs() < f64::EPSILON {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "notify per second stayed at {per_second}"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    a.shutdown().await;
    b.shutdown().await;
    test.close().await.unwrap();
}

// ------------------------------------------------------------------ the first LISTEN

/// A broadcaster whose first `LISTEN` waits until the returned gate is opened.
fn held(
    db: &Db,
    app: &str,
) -> (
    Arc<PgBroadcaster>,
    JoinHandle<()>,
    Stop,
    watch::Sender<bool>,
) {
    let (gate_tx, gate_rx) = watch::channel(false);
    let cfg = PgBroadcasterConfig {
        hold_first_listen: Some(gate_rx),
        ..config(app)
    };
    let (stop, fut) = Stop::new();
    let (b, task) = PgBroadcaster::spawn(db, cfg, fut);
    (b, task, stop, gate_tx)
}

#[tokio::test]
async fn a_broadcaster_is_not_listening_until_its_first_listen_succeeds() {
    let test = TestDb::new().await.unwrap();
    let (b, task, stop, gate) = held(test.db(), "rt-test-held");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!b.is_listening(), "no LISTEN yet");
    assert!(
        tokio::time::timeout(Duration::from_millis(100), Broadcaster::wait_listening(&*b))
            .await
            .is_err(),
        "wait_listening waits"
    );
    gate.send(true).unwrap();
    tokio::time::timeout(CAP, Broadcaster::wait_listening(&*b))
        .await
        .unwrap();
    assert!(b.is_listening());
    stop.now();
    task.await.unwrap();
    assert!(LocalBroadcaster::new(4).is_listening());
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_first_listen_is_a_discontinuity_for_a_subscriber_and_a_notice_before_it_is_lost() {
    let test = TestDb::new().await.unwrap();
    let a = node(test.db(), config("rt-test-a")).await;
    let (b, task, stop, gate) = held(test.db(), "rt-test-held");
    let mut rx = b.subscribe();
    // Published while b has no LISTEN: gone for good.
    a.b.publish(user("before-listen"));
    tokio::time::sleep(Duration::from_millis(300)).await;
    gate.send(true).unwrap();
    assert_eq!(
        next(&mut rx).await,
        Received::Discontinuity,
        "the first LISTEN reports what may have been missed"
    );
    assert!(b.is_listening());
    nothing_for(&mut rx, Duration::from_millis(300)).await;
    a.b.publish(user("after"));
    assert_eq!(kind_of(&next(&mut rx).await), "after");
    stop.now();
    task.await.unwrap();
    a.shutdown().await;
    test.close().await.unwrap();
}

// ------------------------------------------------------------------ publish_now

#[tokio::test]
async fn publish_now_reaches_a_listener_in_order() {
    let test = TestDb::new().await.unwrap();
    let listener = node(test.db(), config("rt-test-publish-now")).await;
    let mut rx = listener.b.subscribe();
    let messages: Vec<BroadcastMessage> = (0..5).map(|i| user(&format!("p{i}"))).collect();
    wrapt_realtime::broadcast::publish_now(test.db(), &messages)
        .await
        .unwrap();
    for i in 0..5 {
        assert_eq!(kind_of(&next(&mut rx).await), format!("p{i}"));
    }
    // nothing to send is not an error and sends nothing
    wrapt_realtime::broadcast::publish_now(test.db(), &[])
        .await
        .unwrap();
    nothing_for(&mut rx, Duration::from_millis(300)).await;
    listener.shutdown().await;
}

#[tokio::test]
async fn publish_now_refuses_an_oversized_message_and_sends_nothing() {
    use wrapt_realtime::broadcast::{MAX_PAYLOAD_BYTES, PublishError};
    let test = TestDb::new().await.unwrap();
    let listener = node(test.db(), config("rt-test-publish-big")).await;
    let mut rx = listener.b.subscribe();
    let big = user(&"x".repeat(MAX_PAYLOAD_BYTES));
    let err = wrapt_realtime::broadcast::publish_now(test.db(), &[user("small"), big])
        .await
        .unwrap_err();
    assert!(
        matches!(err, PublishError::Oversized { index: 1, .. }),
        "{err:?}"
    );
    nothing_for(&mut rx, Duration::from_millis(500)).await;
    listener.shutdown().await;
}
