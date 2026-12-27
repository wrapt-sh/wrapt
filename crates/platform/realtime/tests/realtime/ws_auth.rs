//! T15: the upgrade route over a real socket: origin rules, credentials, the close codes of a
//! failed authentication, readiness, and the cookie name from the configuration.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::sync::Arc;
use std::time::Duration;

use support::server::{APP_ORIGIN, End, Server};
use support::{member, test_config, world};
use tokio_tungstenite::tungstenite::Error as WsError;
use wrapt_realtime::RealtimeConfig;

fn status_of(error: &WsError) -> u16 {
    match error {
        WsError::Http(response) => response.status().as_u16(),
        other => panic!("expected an HTTP refusal, got {other:?}"),
    }
}

#[tokio::test]
async fn a_session_cookie_with_the_app_origin_connects_and_gets_a_welcome() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let mut ws = server
        .connect(Some(APP_ORIGIN), Some("sess-alice"), None)
        .await
        .unwrap();
    assert_eq!(ws.response.status().as_u16(), 101);
    let welcome = ws.handshake().await;
    assert_eq!(welcome["server_version"], env!("CARGO_PKG_VERSION"));
    server.stop().await;
}

#[tokio::test]
async fn the_origin_comparison_ignores_ascii_case() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let mut ws = server
        .connect(Some("HTTP://LocalHost:5173"), Some("sess-alice"), None)
        .await
        .unwrap();
    ws.handshake().await;
    server.stop().await;
}

#[tokio::test]
async fn a_cookie_with_another_origin_is_forbidden_without_an_upgrade() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let error = server
        .connect(Some("https://evil.example"), Some("sess-alice"), None)
        .await
        .err()
        .expect("refused");
    assert_eq!(status_of(&error), 403);
    assert_eq!(
        server.auth.calls(),
        0,
        "no authentication before the origin check"
    );
    server.stop().await;
}

#[tokio::test]
async fn a_cookie_without_an_origin_is_forbidden() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let error = server
        .connect(None, Some("sess-alice"), None)
        .await
        .err()
        .expect("refused");
    assert_eq!(status_of(&error), 403);
    server.stop().await;
}

#[tokio::test]
async fn an_origin_without_a_cookie_must_match_too() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let error = server
        .connect(Some("https://evil.example"), None, Some("pat-alice"))
        .await
        .err()
        .expect("refused");
    assert_eq!(status_of(&error), 403);
    let mut ws = server
        .connect(Some(APP_ORIGIN), None, Some("pat-alice"))
        .await
        .unwrap();
    ws.handshake().await;
    server.stop().await;
}

#[tokio::test]
async fn a_bearer_token_without_an_origin_connects() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let mut ws = server.connect(None, None, Some("pat-bob")).await.unwrap();
    ws.handshake().await;
    let credentials = server.auth.last_credentials().unwrap();
    assert_eq!(credentials.listener, wrapt_core::auth::Listener::Public);
    assert_eq!(credentials.session, None);
    assert_eq!(
        credentials.client_ip,
        Some("127.0.0.1".parse().unwrap()),
        "the peer address reaches the authenticator"
    );
    server.stop().await;
}

#[tokio::test]
async fn an_unknown_cookie_upgrades_and_is_closed_with_4401() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let mut ws = server
        .connect(Some(APP_ORIGIN), Some("sess-nobody"), None)
        .await
        .unwrap();
    assert!(matches!(ws.expect_end().await, End::Closed(4401, _)));
    server.stop().await;
}

#[tokio::test]
async fn a_session_that_is_pending_onboarding_upgrades_and_is_closed_before_any_frame() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    server.auth.set_session(
        "sess-pending",
        support::server::authenticated(member("alice").with_onboarding_pending(true)),
    );
    let mut ws = server
        .connect(Some(APP_ORIGIN), Some("sess-pending"), None)
        .await
        .unwrap();
    assert_eq!(ws.response.status().as_u16(), 101);
    // The very first thing the client sees is the close: no welcome, no frame.
    match ws.next_frame().await {
        Err(End::Closed(4401, reason)) => assert_eq!(reason, "onboarding_required"),
        other => panic!("expected a 4401 close, got {other:?}"),
    }
    // A pending person's token is closed the same way.
    server.auth.set_token(
        "pat-pending",
        support::server::authenticated(member("bob").with_onboarding_pending(true)),
    );
    let mut ws = server
        .connect(None, None, Some("pat-pending"))
        .await
        .unwrap();
    assert!(matches!(ws.expect_end().await, End::Closed(4401, _)));
    // Once the gate is lifted the same session works.
    server.auth.set_session(
        "sess-pending",
        support::server::authenticated(member("alice")),
    );
    let mut ws = server
        .connect(Some(APP_ORIGIN), Some("sess-pending"), None)
        .await
        .unwrap();
    ws.handshake().await;
    server.stop().await;
}

#[tokio::test]
async fn an_unavailable_authenticator_closes_with_1013() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    server.auth.set_unavailable(true);
    let mut ws = server
        .connect(Some(APP_ORIGIN), Some("sess-alice"), None)
        .await
        .unwrap();
    assert!(matches!(ws.expect_end().await, End::Closed(1013, _)));
    server.stop().await;
}

#[tokio::test]
async fn before_the_tailer_is_ready_the_answer_is_503_with_retry_after() {
    let world = Arc::new(world().await);
    let mut server = Server::build(&world, test_config()).await;
    let error = server
        .connect(Some(APP_ORIGIN), Some("sess-alice"), None)
        .await
        .err()
        .expect("refused");
    match &error {
        WsError::Http(response) => {
            assert_eq!(response.status().as_u16(), 503);
            assert_eq!(response.headers().get("retry-after").unwrap(), "1");
        }
        other => panic!("{other:?}"),
    }
    server.spawn().await;
    let mut ws = server.session("alice").await;
    ws.handshake().await;
    server.stop().await;
}

#[tokio::test]
async fn a_request_without_the_upgrade_headers_is_a_plain_client_error() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let response = plain_get(server.addr).await;
    assert!(response.starts_with("HTTP/1.1 4"), "{response}");
    server.stop().await;
}

async fn plain_get(addr: std::net::SocketAddr) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
    stream
        .write_all(b"GET /api/v1/ws HTTP/1.1\r\nHost: wrapt.example\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).await.unwrap();
    text
}

#[tokio::test]
async fn the_cookie_name_comes_from_the_configuration() {
    let world = Arc::new(world().await);
    // The development origin uses `wrapt_session`; production `__Host-wrapt_session`.
    let mut config: RealtimeConfig = test_config();
    config.session_cookie = "__Host-wrapt_session".to_owned();
    let server = Server::start(&world, config).await;
    let mut ws = server
        .connect(Some(APP_ORIGIN), Some("sess-alice"), None)
        .await
        .unwrap();
    ws.handshake().await;
    // A cookie of the other name is not read: no session, no bearer: 4401.
    let mut other = support::server::Ws::connect(
        server.addr,
        &[
            ("Origin".to_owned(), APP_ORIGIN.to_owned()),
            ("Cookie".to_owned(), "wrapt_session=sess-alice".to_owned()),
        ],
    )
    .await
    .unwrap();
    assert!(matches!(other.expect_end().await, End::Closed(4401, _)));

    let dev = Server::start(&world, test_config()).await;
    assert_eq!(dev.realtime.config().session_cookie, "wrapt_session");
    let mut ws = dev
        .connect(Some(APP_ORIGIN), Some("sess-bob"), None)
        .await
        .unwrap();
    ws.handshake().await;
    server.stop().await;
    dev.stop().await;
}

#[tokio::test]
async fn an_oversized_frame_closes_the_connection_with_1008() {
    let world = Arc::new(world().await);
    let server = Server::start(&world, test_config()).await;
    let mut ws = server.session("alice").await;
    ws.handshake().await;
    ws.send_text("x".repeat(65 * 1024 + 1)).await;
    let end = tokio::time::timeout(Duration::from_secs(5), ws.expect_end())
        .await
        .unwrap();
    assert!(matches!(end, End::Closed(1008, _)), "{end:?}");
    server.stop().await;
}
