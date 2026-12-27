//! A10: the snapshot client against a fake server (plan DT3 D2): first load, `304`, the last
//! good snapshot kept on a `500` and on a timeout, and readiness only after the first load.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use support::fixtures::snapshot;
use wiremock::matchers::{header, header_exists, method, path};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_collect::Readiness;
use wrapt_collect::snapshot::{Refresh, SnapshotClient, SnapshotClientConfig, SnapshotHandle};
use wrapt_config::Secret;

const PATH: &str = "/api/internal/analytics/collect/snapshot";
const TOKEN: &str = "hrn_sat_example_token";

fn config(server: &MockServer) -> SnapshotClientConfig {
    SnapshotClientConfig {
        url: format!("{}{PATH}", server.uri()),
        token: Secret::new(TOKEN),
        refresh: Duration::from_millis(50),
        timeout: Duration::from_millis(300),
    }
}

fn ok(etag: &str) -> ResponseTemplate {
    ResponseTemplate::new(200)
        .insert_header("etag", etag)
        .set_body_json(snapshot())
}

fn client(server: &MockServer) -> (SnapshotClient, SnapshotHandle, Readiness) {
    let handle = SnapshotHandle::default();
    let readiness = Readiness::new();
    let client = SnapshotClient::new(config(server), handle.clone(), readiness.clone());
    (client, handle, readiness)
}

#[tokio::test]
async fn the_edge_is_not_ready_before_the_first_load() {
    let server = MockServer::start().await;
    let (_client, handle, readiness) = client(&server);
    assert!(handle.current().is_none());
    assert!(!readiness.is_ready());
}

#[tokio::test]
async fn the_first_load_stores_the_snapshot_and_makes_the_edge_ready() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PATH))
        .and(header("authorization", format!("Bearer {TOKEN}").as_str()))
        .respond_with(ok("\"gen-1\""))
        .expect(1)
        .mount(&server)
        .await;
    let (client, handle, readiness) = client(&server);
    assert!(matches!(client.refresh().await, Refresh::Loaded));
    assert_eq!(*handle.current().unwrap(), snapshot());
    assert!(readiness.is_ready());
}

#[tokio::test]
async fn a_304_keeps_the_snapshot_and_the_request_carries_the_etag() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path(PATH))
        .and(header_exists("if-none-match"))
        .respond_with(ResponseTemplate::new(304))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(PATH))
        .respond_with(ok("\"gen-1\""))
        .expect(1)
        .mount(&server)
        .await;
    let (client, handle, _readiness) = client(&server);
    assert!(matches!(client.refresh().await, Refresh::Loaded));
    let first = handle.current().unwrap();
    assert!(matches!(client.refresh().await, Refresh::NotModified));
    assert!(std::sync::Arc::ptr_eq(&first, &handle.current().unwrap()));
}

#[tokio::test]
async fn the_last_good_snapshot_survives_a_500() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(header_exists("if-none-match"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ok("\"gen-1\""))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let (client, handle, readiness) = client(&server);
    assert!(matches!(client.refresh().await, Refresh::Loaded));
    assert!(matches!(client.refresh().await, Refresh::Failed(_)));
    assert_eq!(*handle.current().unwrap(), snapshot());
    assert!(readiness.is_ready());
}

#[tokio::test]
async fn the_last_good_snapshot_survives_a_timeout() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(header_exists("if-none-match"))
        .respond_with(ok("\"gen-2\"").set_delay(Duration::from_secs(5)))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ok("\"gen-1\""))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    let (client, handle, _readiness) = client(&server);
    assert!(matches!(client.refresh().await, Refresh::Loaded));
    assert!(matches!(client.refresh().await, Refresh::Failed(_)));
    assert_eq!(*handle.current().unwrap(), snapshot());
}

#[tokio::test]
async fn a_failing_first_load_leaves_the_edge_not_ready() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500))
        .mount(&server)
        .await;
    let (client, handle, readiness) = client(&server);
    assert!(matches!(client.refresh().await, Refresh::Failed(_)));
    assert!(handle.current().is_none());
    assert!(!readiness.is_ready());
}

#[tokio::test]
async fn a_newer_schema_or_garbage_is_refused() {
    let server = MockServer::start().await;
    let mut newer = serde_json::to_value(snapshot()).unwrap();
    newer["schema_version"] = serde_json::json!(99);
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_json(newer))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("not json"))
        .mount(&server)
        .await;
    let (client, handle, readiness) = client(&server);
    assert!(matches!(client.refresh().await, Refresh::Failed(_)));
    assert!(matches!(client.refresh().await, Refresh::Failed(_)));
    assert!(handle.current().is_none());
    assert!(!readiness.is_ready());
}

#[tokio::test]
async fn the_refresh_loop_loads_and_makes_the_edge_ready() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .respond_with(ok("\"gen-1\""))
        .mount(&server)
        .await;
    let (client, handle, readiness) = client(&server);
    let cancel = tokio_util::sync::CancellationToken::new();
    let task = tokio::spawn(client.run(cancel.clone()));
    for _ in 0..100 {
        if readiness.is_ready() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(readiness.is_ready());
    assert!(handle.current().is_some());
    cancel.cancel();
    task.await.unwrap();
}
