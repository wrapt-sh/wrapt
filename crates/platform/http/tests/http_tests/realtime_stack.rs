//! KR8 T17: the realtime router inside KR7's layer stack (`wrapt_http::layers::apply`): the upgrade
//! succeeds, the handler timeout does not cut the socket, the `101` carries the request id and
//! no `Content-Encoding`, and an unknown path is still KR7's `not_found` problem.

#![allow(clippy::unwrap_used, clippy::expect_used)]
// The realtime crate's own support: a migrated database with the fixture modules, a real
// server and a `tokio-tungstenite` client. It lives there; this crate may depend on realtime
// (layer 7 on layer 6) and realtime may not depend on this crate.
#[path = "../../../realtime/tests/support/mod.rs"]
mod support;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::SinkExt;
use support::server::{APP_ORIGIN, Server, Ws};
use support::{test_config, world};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::protocol::Message;
use wrapt_core::time::Clock;
use wrapt_http::{HttpConfig, HttpContext, RouteTable, layers};
use wrapt_testkit::manual_clock;

async fn stacked_server(timeout_ms: u64) -> Server {
    let world = Arc::new(world().await);
    let mut server = Server::build_with(&world, test_config(), move |listener, router, auth| {
        Box::pin(async move {
            let mut config = HttpConfig::new(APP_ORIGIN);
            config.handler_timeout_ms = timeout_ms;
            let clock: Arc<dyn Clock> = manual_clock();
            let cx = HttpContext::new(config, auth, clock).with_session_cookie("workplace_session");
            let app = layers::apply(router, &RouteTable::new(), Arc::new(cx));
            axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await
            .unwrap();
        })
    })
    .await;
    server.spawn().await;
    server
}

#[tokio::test]
async fn the_upgrade_works_inside_the_layer_stack_and_survives_the_handler_timeout() {
    let server = stacked_server(150).await;
    let mut ws = Ws::connect(
        server.addr,
        &[
            ("Origin".to_owned(), APP_ORIGIN.to_owned()),
            (
                "Cookie".to_owned(),
                "workplace_session=sess-alice".to_owned(),
            ),
            ("Accept-Encoding".to_owned(), "gzip, br".to_owned()),
        ],
    )
    .await
    .expect("the upgrade succeeds");
    assert_eq!(ws.response.status().as_u16(), 101);
    assert!(
        ws.response.headers().contains_key("x-request-id"),
        "the stack's request id: {:?}",
        ws.response.headers()
    );
    assert!(
        !ws.response.headers().contains_key("content-encoding"),
        "compression leaves the 101 alone"
    );
    ws.handshake().await;

    // Well past the handler timeout the socket still works.
    tokio::time::sleep(Duration::from_millis(500)).await;
    ws.send(serde_json::json!({"t": "ping"})).await;
    let pong = ws.next_frame().await.expect("a pong");
    assert_eq!(pong["t"], "pong");
    ws.stream.send(Message::Ping(vec![1].into())).await.unwrap();
    server.stop().await;
}

#[tokio::test]
async fn an_unknown_path_is_still_the_not_found_problem() {
    let server = stacked_server(150).await;
    let mut stream = tokio::net::TcpStream::connect(server.addr).await.unwrap();
    stream
        .write_all(b"GET /api/v1/nope HTTP/1.1\r\nHost: wrapt.example\r\nConnection: close\r\n\r\n")
        .await
        .unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).await.unwrap();
    assert!(text.starts_with("HTTP/1.1 404"), "{text}");
    assert!(
        text.to_lowercase().contains("application/problem+json"),
        "{text}"
    );
    assert!(text.contains("not_found"), "{text}");
    server.stop().await;
}
