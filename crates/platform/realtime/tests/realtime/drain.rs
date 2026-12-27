//! T18: the drain of D17 and the shutdown of `spawn`.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use support::server::{End, Server};
use support::{eventually, test_config, world};
use tokio_tungstenite::tungstenite::Error as WsError;

#[tokio::test]
async fn drain_sends_reconnect_to_every_client_and_refuses_new_upgrades() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let mut a = server.session("alice").await;
    let mut b = server.session("bob").await;
    a.handshake().await;
    b.handshake().await;
    eventually(|| async { server.realtime.hub().stats().connections == 2 }).await;

    let realtime = server.realtime.clone();
    let drain = tokio::spawn(async move { realtime.drain(Duration::from_secs(5)).await });

    for ws in [&mut a, &mut b] {
        let frame = ws.next_frame().await.expect("a reconnect frame");
        assert_eq!(frame["t"], "reconnect", "{frame}");
        let after = frame["after_ms"].as_u64().expect("after_ms");
        assert!(after < 5000, "{after}");
    }

    let error = server
        .connect(Some(support::server::APP_ORIGIN), Some("sess-carol"), None)
        .await
        .err()
        .expect("refused during the drain");
    match error {
        WsError::Http(response) => assert_eq!(response.status().as_u16(), 503),
        other => panic!("{other:?}"),
    }

    // The clients leave; the drain ends before its grace.
    drop(a);
    drop(b);
    tokio::time::timeout(Duration::from_secs(3), drain)
        .await
        .expect("the drain ends once every connection is gone")
        .unwrap();
    server.stop().await;
}

#[tokio::test]
async fn a_client_that_stays_past_the_grace_is_closed_with_1012() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let mut ws = server.session("alice").await;
    ws.handshake().await;
    eventually(|| async { server.realtime.hub().stats().connections == 1 }).await;

    let realtime = server.realtime.clone();
    let drain = tokio::spawn(async move { realtime.drain(Duration::from_millis(300)).await });
    let frame = ws.next_frame().await.expect("reconnect first");
    assert_eq!(frame["t"], "reconnect");
    // The client does not leave.
    let end = ws.expect_end().await;
    assert!(matches!(end, End::Closed(1012, _)), "{end:?}");
    tokio::time::timeout(Duration::from_secs(3), drain)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(server.realtime.hub().stats().connections, 0);
    server.stop().await;
}

#[tokio::test]
async fn drain_with_no_connection_returns_at_once_and_stops_the_tasks() {
    let world = Arc::new(world().await);
    let mut server = Server::start(&world, test_config()).await;
    let start = tokio::time::Instant::now();
    server.realtime.drain(Duration::from_secs(20)).await;
    assert!(start.elapsed() < Duration::from_secs(2));
    server.wait_spawned_done().await;
    server.stop().await;
}

#[tokio::test]
async fn the_shutdown_future_given_to_spawn_stops_the_tasks() {
    let world = Arc::new(world().await);
    let mut server = Server::start(&world, test_config()).await;
    server.shutdown();
    server.wait_spawned_done().await;
    server.stop().await;
}
