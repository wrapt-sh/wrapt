//! M1: the make-service `axum::serve` uses keeps the pre-routing action rewrite, the
//! internal-path protection and the connection's `ConnectInfo`.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::net::SocketAddr;
use std::sync::Arc;

use axum::extract::Path;
use support::{authenticated, config, wrapt_cx};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use utoipa_axum::routes;
use wrapt_core::principal::PrincipalKind;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{ApiParts, ApiRouter, Ctx};

#[utoipa::path(post, path = "/w/{key}:stop", operation_id = "w_stop",
    params(("key" = String, Path)), responses((status = 200, body = String)))]
async fn stop(_ctx: Ctx, Path(key): Path<String>) -> String {
    format!("stop:{key}")
}

/// Sends one HTTP/1.1 request and returns (status, body).
async fn raw(addr: SocketAddr, path: &str) -> (u16, String) {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: wrapt.example\r\nAuthorization: Bearer pat-1\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut text = String::new();
    stream.read_to_string(&mut text).await.unwrap();
    let status = text.split(' ').nth(1).unwrap().parse().unwrap();
    let body = text.split("\r\n\r\n").nth(1).unwrap_or_default().to_owned();
    (status, body)
}

#[tokio::test]
async fn the_served_app_rewrites_actions_hides_the_internal_path_and_keeps_connect_info() {
    let ApiParts { router, routes, .. } = ApiRouter::<()>::new()
        .routes(routes!(stop))
        .split()
        .unwrap();
    let auth = StaticAuthenticator::new().with_token("pat-1", authenticated(PrincipalKind::Pat));
    let h = wrapt_cx(router, &routes, config(), auth, |cx| cx);
    let auth: Arc<StaticAuthenticator> = h.auth.clone();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            h.app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await
        .unwrap();
    });

    let (status, body) = raw(addr, "/w/WG-1:stop").await;
    assert_eq!((status, body.as_str()), (200, "stop:WG-1"));
    let ip = auth.last_credentials().unwrap().client_ip;
    assert_eq!(ip, Some(addr.ip()), "ConnectInfo reaches the authenticator");

    let (status, body) = raw(addr, "/w/WG-1/__wrapt_action__/stop").await;
    assert_eq!(status, 404, "{body}");
    assert!(body.contains("not_found"), "{body}");
    server.abort();
}
