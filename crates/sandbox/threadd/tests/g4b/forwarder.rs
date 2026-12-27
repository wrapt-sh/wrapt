use super::*;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::any,
};
use futures_util::StreamExt;
use std::{convert::Infallible, net::SocketAddr};
use tokio::sync::mpsc;

struct Upstream {
    address: SocketAddr,
    requests: mpsc::Receiver<(String, HeaderMap, Bytes)>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Upstream {
    fn drop(&mut self) {
        self.task.abort();
    }
}
async fn upstream(statuses: Vec<StatusCode>) -> Upstream {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (tx, requests) = mpsc::channel(32);
    let statuses = std::sync::Arc::new(std::sync::Mutex::new(statuses.into_iter()));
    let app = Router::new().fallback(any(move |r: Request| {
        let tx = tx.clone();
        let statuses = statuses.clone();
        async move {
            let status = statuses.lock().unwrap().next().unwrap_or(StatusCode::OK);
            let (parts, body) = r.into_parts();
            let body = axum::body::to_bytes(body, 5 * 1024 * 1024).await.unwrap();
            tx.send((
                format!("{} {}", parts.method, parts.uri),
                parts.headers,
                body,
            ))
            .await
            .unwrap();
            Response::builder()
                .status(status)
                .header("content-type", "application/json")
                .header("mcp-session-id", "fictional-session")
                .header("cache-control", "no-store")
                .header("set-cookie", "secret=fictional")
                .header("x-disallowed", "no")
                .header("mcp-fictional-extension", "kept")
                .body(Body::from("fictional-response"))
                .unwrap()
        }
    }));
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Upstream {
        address,
        requests,
        task,
    }
}

async fn address(s: &Service) -> SocketAddr {
    let mut rx = s.handle.subscribe_mcp_address();
    tokio::time::timeout(Duration::from_secs(2), rx.wait_for(Option::is_some))
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}
fn client() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}
fn env(cfg: &Settings, upstream: SocketAddr) {
    std::fs::write(
        &cfg.agent_env_file,
        format!("WRAPT_URL=http://wrapt.example\nWRAPT_MCP_URL=http://{upstream}/mcp\n"),
    )
    .unwrap();
}

#[tokio::test]
async fn forward_current_bearer_headers_query_body_rotation_and_scrub() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    let addr = address(&s).await;
    let url = format!("http://{addr}/mcp?fictional=query");
    let client = client();
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(credential("fictional-first-token", false)).await;
    barrier(&mut p).await;
    assert_eq!(client.post(&url).send().await.unwrap().status(), 503); // late environment file
    let mut up = upstream(vec![]).await;
    env(&cfg, up.address);
    let r = client
        .post(&url)
        .header("authorization", "Bearer fictional-incoming")
        .header("cookie", "fictional=discard")
        .header("x-private", "discard")
        .header("content-type", "application/json")
        .header("accept", "text/event-stream")
        .header("mcp-session-id", "fictional-session")
        .header("mcp-protocol-version", "2026-01-01")
        .header("mcp-method", "tools/call")
        .header("mcp-name", "wrapt_whoami")
        .header(
            "traceparent",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        )
        .header("tracestate", "fictional=1")
        .header("x-forwarded-for", "192.0.2.1")
        .header("last-event-id", "fictional-event")
        .header("user-agent", "fictional-agent")
        .header("x-workplace-sandbox", "other")
        .body("fictional-body")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    assert_eq!(r.headers()["mcp-session-id"], "fictional-session");
    assert_eq!(r.headers()["cache-control"], "no-store");
    assert!(!r.headers().contains_key("set-cookie"));
    assert!(!r.headers().contains_key("x-disallowed"));
    // Every MCP protocol header passes in both directions (the 2026-07-28 envelope needs
    // Mcp-Method and Mcp-Name; image CI run 3 showed the gateway rejecting requests without them).
    assert_eq!(r.headers()["mcp-fictional-extension"], "kept");
    assert_eq!(r.text().await.unwrap(), "fictional-response");
    let (uri, h, b) = up.requests.recv().await.unwrap();
    assert_eq!(uri, "POST /mcp?fictional=query");
    assert_eq!(b, "fictional-body");
    assert_eq!(h["authorization"], "Bearer fictional-first-token");
    assert!(!h.contains_key("cookie"));
    assert!(!h.contains_key("x-private"));
    assert!(!h.contains_key("x-forwarded-for"));
    // The forwarder names the sandbox from its own binding (th-12 in the fixture); a client's
    // value is never forwarded, and the header appears exactly once.
    assert_eq!(h.get_all("x-workplace-sandbox").iter().count(), 1);
    assert_eq!(h["x-workplace-sandbox"], "th-12");
    for (key, value) in [
        ("content-type", "application/json"),
        ("accept", "text/event-stream"),
        ("mcp-session-id", "fictional-session"),
        ("mcp-protocol-version", "2026-01-01"),
        ("mcp-method", "tools/call"),
        ("mcp-name", "wrapt_whoami"),
        (
            "traceparent",
            "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        ),
        ("tracestate", "fictional=1"),
        ("last-event-id", "fictional-event"),
        ("user-agent", "fictional-agent"),
    ] {
        assert_eq!(h[key], value);
    }
    p.send(credential("fictional-rotated-token", false)).await;
    barrier(&mut p).await;
    assert_eq!(client.get(&url).send().await.unwrap().status(), 200);
    assert_eq!(
        up.requests.recv().await.unwrap().1["authorization"],
        "Bearer fictional-rotated-token"
    );
    // Read the upstream at request time too.
    let mut next = upstream(vec![]).await;
    env(&cfg, next.address);
    assert_eq!(client.delete(&url).send().await.unwrap().status(), 200);
    assert_eq!(
        next.requests.recv().await.unwrap().0,
        "DELETE /mcp?fictional=query"
    );
    s.handle.seats().scrub(Duration::from_secs(1)).await;
    assert_eq!(client.get(&url).send().await.unwrap().status(), 503);
    s.shutdown().await;
}

#[tokio::test]
async fn boundaries_no_token_refresh_trigger_and_body_limit() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    let addr = address(&s).await;
    let client = client();
    let url = format!("http://{addr}/mcp");
    let up = upstream(vec![]).await;
    env(&cfg, up.address);
    bind(&mut p, 3, 3, "codex_auth_json").await;
    assert_eq!(client.get(&url).send().await.unwrap().status(), 503);
    // Adoption's unanswered request and the missing-token trigger are single-flight.
    no_message(&mut p, "need_credentials", Duration::from_millis(50)).await;
    for (path, header, status) in [
        ("/mcp", Some(("Origin", "https://foreign.example")), 403),
        ("/mcp", Some(("Host", "foreign.example")), 403),
        ("/mcp", Some(("Host", "127.0.0.1:1")), 403),
        ("/other", None, 404),
    ] {
        let mut req = client.get(format!("http://{addr}{path}"));
        if let Some((k, v)) = header {
            req = req.header(k, v);
        }
        assert_eq!(req.send().await.unwrap().status(), status);
    }
    p.send(credential("fictional-token", false)).await;
    barrier(&mut p).await;
    assert_eq!(
        client
            .post(&url)
            .body(vec![b'x'; 4 * 1024 * 1024 + 1])
            .send()
            .await
            .unwrap()
            .status(),
        413
    );
    assert_eq!(
        client
            .get(&url)
            .header("host", format!("localhost:{}", addr.port()))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for value in [
        "file:///tmp/fictional",
        "https://user:pass@wrapt.example/mcp",
        "",
    ] {
        std::fs::write(&cfg.agent_env_file, format!("WRAPT_MCP_URL={value}\n")).unwrap();
        assert_eq!(client.get(&url).send().await.unwrap().status(), 503);
    }
    s.shutdown().await;
}

#[tokio::test]
async fn upstream_401_refresh_is_single_flight_and_retries_once() {
    for final_status in [StatusCode::OK, StatusCode::UNAUTHORIZED] {
        let dir = temp();
        let cfg = settings(dir.path());
        let (s, mut p) = start(&cfg).await;
        let addr = address(&s).await;
        let client = client();
        let url = format!("http://{addr}/mcp");
        let mut up = upstream(vec![
            StatusCode::UNAUTHORIZED,
            StatusCode::UNAUTHORIZED,
            final_status,
            final_status,
        ])
        .await;
        env(&cfg, up.address);
        bind(&mut p, 3, 3, "codex_auth_json").await;
        p.send(credential("fictional-old-token", false)).await;
        barrier(&mut p).await;
        let a = tokio::spawn({
            let client = client.clone();
            let url = url.clone();
            async move {
                client
                    .post(url)
                    .body("fictional-request-a")
                    .send()
                    .await
                    .unwrap()
            }
        });
        let b = tokio::spawn(async move {
            client
                .post(url)
                .body("fictional-request-b")
                .send()
                .await
                .unwrap()
        });
        for _ in 0..2 {
            assert_eq!(
                up.requests.recv().await.unwrap().1["authorization"],
                "Bearer fictional-old-token"
            );
        }
        assert_eq!(p.kind("need_credentials").await["generation"], 3);
        no_message(&mut p, "need_credentials", Duration::from_millis(50)).await;
        p.send(credential("fictional-new-token", false)).await;
        let expected = if final_status == StatusCode::OK {
            200
        } else {
            503
        };
        assert_eq!(a.await.unwrap().status(), expected);
        assert_eq!(b.await.unwrap().status(), expected);
        for _ in 0..2 {
            assert_eq!(
                up.requests.recv().await.unwrap().1["authorization"],
                "Bearer fictional-new-token"
            );
        }
        s.shutdown().await;
    }
}

#[tokio::test]
async fn sse_first_chunk_is_received_before_upstream_finishes() {
    let dir = temp();
    let cfg = settings(dir.path());
    let (s, mut p) = start(&cfg).await;
    let addr = address(&s).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    env(&cfg, listener.local_addr().unwrap());
    let (tx, rx) = mpsc::channel::<Result<Bytes, Infallible>>(2);
    let rx = std::sync::Arc::new(std::sync::Mutex::new(Some(rx)));
    let app = Router::new().route(
        "/mcp",
        any(move || {
            let rx = rx.lock().unwrap().take().unwrap();
            async move {
                Response::builder()
                    .header("content-type", "text/event-stream")
                    .body(Body::from_stream(
                        tokio_stream::wrappers::ReceiverStream::new(rx),
                    ))
                    .unwrap()
            }
        }),
    );
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(credential("fictional-stream-token", false)).await;
    barrier(&mut p).await;
    let mut response = client()
        .get(format!("http://{addr}/mcp"))
        .send()
        .await
        .unwrap()
        .bytes_stream();
    tx.send(Ok(Bytes::from_static(b"data: first\n\n")))
        .await
        .unwrap();
    let chunk = tokio::time::timeout(Duration::from_secs(1), response.next())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(chunk, "data: first\n\n");
    tx.send(Ok(Bytes::from_static(b"data: final\n\n")))
        .await
        .unwrap();
    drop(tx);
    assert_eq!(response.next().await.unwrap().unwrap(), "data: final\n\n");
    assert!(response.next().await.is_none());
    s.shutdown().await;
    task.abort();
}

#[tokio::test]
async fn non_loopback_listener_is_refused() {
    let dir = temp();
    let mut cfg = settings(dir.path());
    cfg.mcp_listen = "0.0.0.0:874".parse().unwrap();
    assert!(Service::start(cfg, State::default()).await.is_err());
}

#[tokio::test]
async fn bind_failure_retries_without_stopping_the_agent_service() {
    let dir = temp();
    let mut cfg = settings(dir.path());
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    cfg.mcp_listen = occupied.local_addr().unwrap();
    let config = wrapt_threadd::agent::Config {
        mcp_bind_retry: Duration::from_millis(30),
        ..Default::default()
    };
    let s = Service::start_with_config(cfg.clone(), State::default(), config)
        .await
        .unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    barrier(&mut p).await;
    assert!(s.handle.subscribe_mcp_address().borrow().is_none());
    drop(occupied);
    assert_eq!(address(&s).await, cfg.mcp_listen);
    s.shutdown().await;
}

#[tokio::test]
async fn upstream_401_without_a_different_token_becomes_503() {
    let dir = temp();
    let cfg = settings(dir.path());
    let config = wrapt_threadd::agent::Config {
        mcp_refresh_timeout: Duration::from_millis(120),
        ..Default::default()
    };
    let s = Service::start_with_config(cfg.clone(), State::default(), config)
        .await
        .unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.kind("hello").await;
    bind(&mut p, 3, 3, "codex_auth_json").await;
    p.send(credential("fictional-unchanged-token", false)).await;
    barrier(&mut p).await;
    let mut up = upstream(vec![StatusCode::UNAUTHORIZED]).await;
    env(&cfg, up.address);
    let url = format!("http://{}/mcp", address(&s).await);
    let task = tokio::spawn(async move { client().post(url).send().await.unwrap() });
    p.kind("need_credentials").await;
    p.send(credential("fictional-unchanged-token", false)).await;
    assert_eq!(task.await.unwrap().status(), 503);
    up.requests.recv().await.unwrap();
    assert!(up.requests.try_recv().is_err()); // no retry with the same token
    s.shutdown().await;
}
