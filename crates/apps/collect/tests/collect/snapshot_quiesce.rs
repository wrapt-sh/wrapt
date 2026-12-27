//! PL7 Analytics T1 (collector side of the purge quiescence protocol, plan decision 2): the
//! snapshot carries `accepting` (default true, so an old snapshot is unchanged); the collector
//! reports its state and instance id on every snapshot request (`x-collect-state: accepting`,
//! then `quiesced` once the snapshot says stop and its sinks are flushed). Written before the
//! implementation: it fails at runtime today because the headers are never sent.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::json;
use support::fixtures::snapshot;
use wiremock::matchers::{header, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_collect::Readiness;
use wrapt_collect::snapshot::{Refresh, SnapshotClient, SnapshotClientConfig, SnapshotHandle};
use wrapt_config::Secret;

const PATH: &str = "/api/internal/analytics/collect/snapshot";

fn client(server: &MockServer) -> (SnapshotClient, SnapshotHandle) {
    let handle = SnapshotHandle::default();
    let config = SnapshotClientConfig {
        url: format!("{}{PATH}", server.uri()),
        token: Secret::new("hrn_sat_example_token"),
        refresh: Duration::from_millis(50),
        timeout: Duration::from_millis(300),
    };
    (
        SnapshotClient::new(config, handle.clone(), Readiness::new()),
        handle,
    )
}

fn body(accepting: Option<bool>) -> serde_json::Value {
    let mut v = serde_json::to_value(snapshot()).unwrap();
    if let Some(a) = accepting {
        v["accepting"] = json!(a);
    }
    v
}

#[tokio::test]
async fn a_snapshot_without_accepting_keeps_the_collector_accepting_and_it_reports_its_state() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PATH))
        .and(header("x-collect-state", "accepting"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(None)))
        .expect(1)
        .mount(&server)
        .await;
    let (client, _handle) = client(&server);
    assert!(matches!(client.refresh().await, Refresh::Loaded));
}

#[tokio::test]
async fn after_a_snapshot_that_says_stop_the_collector_reports_quiesced_with_its_instance() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PATH))
        .and(header("x-collect-state", "accepting"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(Some(false))))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    // The next request carries `quiesced` and the instance id (the pod incarnation).
    Mock::given(method("GET"))
        .and(path(PATH))
        .and(header("x-collect-state", "quiesced"))
        .and(wiremock::matchers::header_exists("x-collect-instance"))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(Some(false))))
        .expect(1)
        .mount(&server)
        .await;
    let (client, _handle) = client(&server);
    assert!(matches!(client.refresh().await, Refresh::Loaded));
    // The collector stops accepting, flushes its sinks and reports on the next request.
    let second = tokio::time::timeout(Duration::from_secs(5), client.refresh())
        .await
        .expect("the second refresh returns");
    assert!(
        matches!(second, Refresh::Loaded | Refresh::NotModified),
        "the quiesced report was accepted by the server: {second:?}"
    );
}

/// A fake edge whose drain can time out, counting the calls the client makes.
#[derive(Debug, Default)]
struct FakeEdge {
    flushed: std::sync::atomic::AtomicBool,
    quiesces: std::sync::atomic::AtomicUsize,
    resumes: std::sync::atomic::AtomicUsize,
}

impl wrapt_collect::snapshot::Quiesce for FakeEdge {
    fn quiesce(&self) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + '_>> {
        use std::sync::atomic::Ordering;
        self.quiesces.fetch_add(1, Ordering::SeqCst);
        let flushed = self.flushed.load(Ordering::SeqCst);
        Box::pin(async move { flushed })
    }

    fn resume(&self) {
        self.resumes
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[tokio::test]
async fn a_timed_out_drain_followed_by_an_accepting_snapshot_resumes_collection() {
    use std::sync::atomic::Ordering;
    let server = MockServer::start().await;
    // The first snapshot says stop; the drain times out (the edge is not flushed).
    Mock::given(method("GET"))
        .and(path(PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(Some(false))))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    // Then the plugin is enabled again: the snapshot accepts.
    Mock::given(method("GET"))
        .and(path(PATH))
        .respond_with(ResponseTemplate::new(200).set_body_json(body(Some(true))))
        .mount(&server)
        .await;
    let edge = std::sync::Arc::new(FakeEdge::default());
    let (client, _handle) = client(&server);
    let client = client.with_quiesce(edge.clone());
    assert!(matches!(client.refresh().await, Refresh::Loaded));
    assert_eq!(edge.quiesces.load(Ordering::SeqCst), 1);
    // The edge reports `accepting`, not `quiesced`, after the timed-out drain.
    // The accepting snapshot arrives (a changed document, so it is a 200).
    assert!(matches!(client.refresh().await, Refresh::Loaded));
    assert_eq!(
        edge.resumes.load(Ordering::SeqCst),
        1,
        "the edge accepts again after a timed-out drain"
    );
}
