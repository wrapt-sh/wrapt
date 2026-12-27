//! The records queue and its delivery to the core (AG3 plan D12).

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use wrapt_egress::Settings;
use wrapt_egress::core_client::CoreClient;
use wrapt_egress::records::{Flusher, RecordQueue};
use wrapt_egress_api::internal::{Channel, EgressRecord, Verdict};

use crate::common::*;

fn record(n: u32) -> EgressRecord {
    EgressRecord {
        id: format!("rec-{n}"),
        grant_id: None,
        sandbox: SANDBOX.into(),
        subject: SUBJECT.into(),
        channel: Channel::Connect,
        host: format!("host-{n}.example"),
        port: 443,
        decision: Verdict::Allow,
        reason: None,
        bytes_up: 1,
        bytes_down: 2,
        duration_ms: 3,
        at: clock_now(),
    }
}

async fn client(core: &FakeCore) -> CoreClient {
    CoreClient::new(&Settings::new(&core.url, SERVICE_TOKEN, DOMAIN)).unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_batch_keeps_one_idempotency_key_across_retries() {
    let echo = spawn_echo().await;
    let mut opts = Opts {
        resolver: HashMap::from([("allowed.example".to_owned(), vec![echo.addr])]),
        exempt: vec![echo.addr],
        ..Opts::default()
    };
    opts.tune = Box::new(|_| {});
    let stack = Stack::start(opts).await;
    stack.bound().await;
    // The core answers 503 to the next two posts, then accepts.
    stack.core.state.records_fail.store(2, Ordering::SeqCst);
    let (status, _s, _) = connect(stack.egress.proxy_addr, "denied.example:443").await;
    assert_eq!(status, 403);

    eventually("the batch is finally accepted", || {
        stack
            .core
            .state
            .posts
            .lock()
            .unwrap()
            .iter()
            .any(|(_, _, ok)| *ok)
    })
    .await;
    let posts = stack.core.state.posts.lock().unwrap().clone();
    assert!(
        posts.len() >= 3,
        "two failures and a success: {}",
        posts.len()
    );
    let key = &posts[0].0;
    assert!(
        uuid::Uuid::parse_str(key).is_ok(),
        "the key is a UUID: {key}"
    );
    assert_eq!(uuid::Uuid::parse_str(key).unwrap().get_version_num(), 7);
    for (k, batch, _) in &posts[..3] {
        assert_eq!(k, key, "every retry reuses the key");
        assert_eq!(batch, &posts[0].1, "and the same records");
    }

    // The next batch gets a new key.
    let (status, _s, _) = connect(stack.egress.proxy_addr, "denied-again.example:443").await;
    assert_eq!(status, 403);
    eventually("a second batch", || {
        stack
            .core
            .state
            .posts
            .lock()
            .unwrap()
            .iter()
            .any(|(k, _, _)| k != key)
    })
    .await;
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_full_queue_drops_the_oldest_and_logs_the_count() {
    let logs = Logs::capture();
    let core = spawn_core().await;
    let queue = Arc::new(RecordQueue::new(3));
    for n in 1..=5 {
        queue.push(record(n));
    }
    let mut flusher = Flusher::new(queue.clone(), client(&core).await);
    assert!(flusher.flush_once().await);

    let delivered = core.state.accepted_records();
    let hosts: Vec<_> = delivered.iter().map(|r| r.host.as_str()).collect();
    assert_eq!(
        hosts,
        ["host-3.example", "host-4.example", "host-5.example"]
    );
    let lines = logs.lines_with(&["egress.audit_dropped"]);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("dropped=2"), "{}", lines[0]);
    assert!(lines[0].contains("WARN"), "{}", lines[0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn batches_hold_at_most_500_records() {
    let core = spawn_core().await;
    let queue = Arc::new(RecordQueue::new(10_000));
    for n in 0..1_200 {
        queue.push(record(n));
    }
    let mut flusher = Flusher::new(queue, client(&core).await);
    assert!(flusher.flush_once().await);
    let sizes: Vec<_> = core
        .state
        .posts
        .lock()
        .unwrap()
        .iter()
        .map(|(_, b, _)| b.records.len())
        .collect();
    assert_eq!(sizes, [500, 500, 200]);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_service_token_goes_to_the_records_route() {
    let core = spawn_core().await;
    let queue = Arc::new(RecordQueue::new(10));
    queue.push(record(1));
    // A wrong token is refused by the core (503 in the fake): nothing is accepted, the batch stays.
    let bad = CoreClient::new(&Settings::new(&core.url, "hrn_sat_wrong", DOMAIN)).unwrap();
    let mut flusher = Flusher::new(queue.clone(), bad);
    core.state.down.store(true, Ordering::Relaxed);
    assert!(
        !flusher.flush_once().await,
        "a failed post is retried, not lost"
    );
    core.state.down.store(false, Ordering::Relaxed);
    assert!(core.state.accepted_records().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn records_carry_the_grant_of_the_session_cached_when_they_were_made() {
    let echo = spawn_echo().await;
    let stack = Stack::start(Opts {
        resolver: HashMap::from([("allowed.example".to_owned(), vec![echo.addr])]),
        exempt: vec![echo.addr],
        ..Opts::default()
    })
    .await;
    stack.ready().await;
    let (status, tunnel, _) = connect(stack.egress.proxy_addr, "allowed.example:443").await;
    assert_eq!(status, 200);
    drop(tunnel);
    let (status, _, _) = connect(stack.egress.proxy_addr, "other.example:443").await;
    assert_eq!(status, 403);
    eventually("both records reach the core", || {
        stack.core.state.accepted_records().len() >= 2
    })
    .await;
    for record in stack.core.state.accepted_records() {
        assert_eq!(record.grant_id.as_deref(), Some(GRANT), "{record:?}");
    }
    stack.egress.shutdown().await;
}
