#![allow(clippy::unwrap_used)]
use crate::common;
use common::{browser::*, preview::*, *};
use futures_util::{FutureExt, SinkExt, StreamExt};
use http::StatusCode;
use serde_json::{Value, json};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;
use wrapt_config::Loader;
use wrapt_gateway::{GatewayConfig, start, tunnel::Timings};
use wrapt_tunnel_api::{TunnelCa, timing::ACCESS_RECHECK_INTERVAL};

#[tokio::test]
async fn preview_hosts_route_before_console_paths_and_system_ports_are_refused() {
    let f = Fixture::new().await;
    for path in ["/console", "/ssh", "/healthz", "/anything"] {
        assert_eq!(
            request(&f, &host(3000), path)
                .send()
                .await
                .unwrap()
                .status(),
            302
        );
    }
    assert_eq!(
        request(&f, "console.wrapt.example", "/healthz")
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
    for invalid in [
        "1024--th-1.preview.localhost:8090",
        "22--th-1.preview.localhost:8090",
        "3000--th-1.other.example:8090",
        "3000--th-1.preview.localhost.evil.example:8090",
    ] {
        assert_eq!(
            request(&f, invalid, "/dev-only")
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
        assert_eq!(
            request(&f, invalid, "/__wrapt/auth?ticket=fake")
                .send()
                .await
                .unwrap()
                .status(),
            404
        );
    }
    assert!(f.core.requests("/access").is_empty());
    f.running.shutdown().await;
}

#[tokio::test]
async fn no_cookie_redirects_to_core_with_percent_encoded_path_and_query() {
    let f = Fixture::new().await;
    let response = request(&f, &host(3000), "/a%20b?x=1&next=%2Fsafe")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 302);
    assert_eq!(
        response.headers()["location"],
        "http://app.wrapt.example/api/v1/threads/TH-1/previews/3000/open?next=%2Fa%2520b%3Fx%3D1%26next%3D%252Fsafe"
    );
    f.running.shutdown().await;
}

#[tokio::test]
async fn auth_callback_rejects_wrong_kind_thread_port_and_replayed_ticket() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    for change in [
        json!({"knd":"console","port":3000}),
        json!({"knd":"ssh","port":3000}),
        json!({"thr":"TH-2","knd":"preview","port":3000}),
        json!({"knd":"preview","port":3001}),
        json!({"knd":"preview"}),
    ] {
        let mut c = claims();
        for (k, v) in change.as_object().unwrap() {
            c[k] = v.clone();
        }
        let ticket = sign(&signer.0, "current", &c);
        let response = callback(&f, &host(3000), &ticket, "/").await;
        assert_eq!(response.status(), 403);
        assert!(!response.headers().contains_key("set-cookie"));
    }
    let ticket = ticket(&signer, 3000);
    assert_eq!(callback(&f, &host(3000), &ticket, "/").await.status(), 302);
    assert_eq!(callback(&f, &host(3000), &ticket, "/").await.status(), 403);
    f.running.shutdown().await;
}

#[tokio::test]
async fn auth_callback_sets_exact_host_only_cookie_and_sanitizes_next() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    for (next, expected) in [
        ("/assets/app.js?x=1&y=2", "/assets/app.js?x=1&y=2"),
        ("//evil.example", "/"),
        ("https://evil.example/path", "/"),
        ("/\\evil.example", "/"),
    ] {
        let response = callback(&f, &host(3000), &ticket(&signer, 3000), next).await;
        assert_eq!(response.status(), 302);
        assert_eq!(response.headers()["location"], expected);
        let set = response.headers()["set-cookie"].to_str().unwrap();
        assert!(set.starts_with("__wrapt_preview="));
        assert_eq!(
            set.split(';').skip(1).map(str::trim).collect::<Vec<_>>(),
            ["HttpOnly", "SameSite=Lax", "Path=/"]
        );
        assert_eq!(response.headers()["cache-control"], "no-store");
    }
    f.running.shutdown().await;
}

#[tokio::test]
async fn https_preview_configuration_sets_secure_cookie() {
    let core = FakeCore::start().await;
    let signer = Signer::new(&core);
    let dir = tempfile::tempdir().unwrap();
    TunnelCa::generate(wrapt_gateway::now())
        .unwrap()
        .write_dir(dir.path())
        .unwrap();
    let cfg = GatewayConfig::load(
        &Loader::new()
            .dir(concat!(env!("CARGO_MANIFEST_DIR"), "/config"))
            .environment([
                ("WRAPT__GATEWAY__CORE_TOKEN", TOKEN),
                ("WRAPT__GATEWAY__CORE_URL", core.url.as_str()),
                (
                    "WRAPT__GATEWAY__TUNNEL_CA_DIR",
                    dir.path().to_str().unwrap(),
                ),
                ("WRAPT__GATEWAY__PUBLIC_LISTEN", "127.0.0.1:0"),
                ("WRAPT__GATEWAY__TUNNEL_LISTEN", "127.0.0.1:0"),
                ("WRAPT__GATEWAY__PREVIEW_SCHEME", "https"),
                ("WRAPT__GATEWAY__PREVIEW_DOMAIN", "preview.wrapt.example"),
            ]),
    )
    .unwrap();
    let running = start(cfg.gateway, Timings::default()).await.unwrap();
    let response = client()
        .get(format!(
            "http://{}/__wrapt/auth?ticket={}&next=%2F",
            running.public_addr,
            ticket(&signer, 3000)
        ))
        .header("host", "3000--th-1.preview.wrapt.example")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 302);
    let set = response.headers()["set-cookie"].to_str().unwrap();
    assert_eq!(
        set.split(';').skip(1).map(str::trim).collect::<Vec<_>>(),
        ["HttpOnly", "SameSite=Lax", "Path=/", "Secure"]
    );
    running.shutdown().await;
}

#[tokio::test]
async fn foreign_host_tampered_expired_and_other_process_cookies_redirect_to_sign_in() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let cookie = cookie(&f, &signer, 3000).await;
    for foreign in [host(3001), "3000--th-2.preview.localhost:8090".into()] {
        assert_eq!(
            request(&f, &foreign, "/")
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap()
                .status(),
            302
        );
    }
    let mut tampered = cookie.clone().into_bytes();
    let index = COOKIE.len() + 2;
    tampered[index] = if tampered[index] == b'A' { b'B' } else { b'A' };
    assert_eq!(
        request(&f, &host(3000), "/")
            .header("cookie", String::from_utf8(tampered).unwrap())
            .send()
            .await
            .unwrap()
            .status(),
        302
    );
    let other = Fixture::new().await;
    assert_eq!(
        request(&other, &host(3000), "/")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        302
    );
    other.running.shutdown().await;
    step(Duration::from_secs(8 * 60 * 60)).await;
    assert_eq!(
        request(&f, &host(3000), "/")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        302
    );
    f.running.shutdown().await;
}

#[tokio::test]
async fn http_proxy_strips_auth_preserves_body_and_cookies_and_replaces_response_headers() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let server = DevServer::start().await;
    let _peer = TcpPeer::start(&f).await;
    let cookie = cookie(&f, &signer, server.port).await;
    let response = client()
        .post(format!("http://{}/echo?x=1&y=2", f.running.public_addr))
        .header("host", host(server.port))
        .header("x-wrapt-viewer", "@forged")
        .header("x-workplace-viewer", "@forged")
        .header("x-harness-viewer", "@forged")
        .header("cookie", format!("dev=abc; {cookie}; last=xyz"))
        .header("cookie", "other=kept")
        .body("hello preview")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    for (header, value) in [
        ("cache-control", "no-store"),
        ("content-security-policy", CSP),
        ("x-content-type-options", "nosniff"),
        ("referrer-policy", "no-referrer"),
    ] {
        assert_eq!(response.headers()[header], value);
    }
    let sets: Vec<_> = response
        .headers()
        .get_all("set-cookie")
        .iter()
        .map(|h| h.to_str().unwrap())
        .collect();
    assert_eq!(
        sets,
        [
            "dev_session=retained; Path=/",
            "__wrapt_preview_extra=retained; Path=/"
        ]
    );
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["method"], "POST");
    assert_eq!(body["uri"], "/echo?x=1&y=2");
    assert_eq!(body["version"], "HTTP/1.1");
    assert_eq!(body["body"], "hello preview");
    assert_eq!(body["headers"]["x-wrapt-viewer"], "@maya");
    // Preview apps written for the older names keep working for one release (ADR-0113, ADR-0124).
    assert_eq!(body["headers"]["x-workplace-viewer"], "@maya");
    // Preview apps written for the old name keep working for one release (ADR-0113).
    assert_eq!(body["headers"]["x-harness-viewer"], "@maya");
    assert_eq!(body["headers"]["cookie"], "dev=abc; last=xyz; other=kept");
    poll(|| f.running.state.connections.is_empty()).await;
    assert_eq!(
        f.core.requests("/access")[0].json["checks"][0]["need"],
        "view"
    );
    f.running.shutdown().await;
}

#[tokio::test]
async fn websocket_upgrade_is_spliced_in_both_directions() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let server = DevServer::start().await;
    let _peer = TcpPeer::start(&f).await;
    let cookie = cookie(&f, &signer, server.port).await;
    let mut ws = websocket(&f, server.port, &cookie).await;
    ws.send(Message::Text("hello websocket".into()))
        .await
        .unwrap();
    assert_eq!(
        ws.next().await.unwrap().unwrap(),
        Message::Text("hello websocket".into())
    );
    ws.send(Message::Binary(b"binary"[..].into()))
        .await
        .unwrap();
    assert_eq!(bytes(&mut ws).await, b"binary"[..]);
    assert_eq!(f.running.state.connections.len(), 1);
    ws.close(None).await.unwrap();
    closed(&mut ws).await;
    drop(ws);
    poll(|| f.running.state.connections.is_empty()).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn preview_errors_distinguish_missing_or_stale_tunnel_and_non_running_thread() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let cookie = cookie(&f, &signer, 3000).await;
    let response = request(&f, &host(3000), "/")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 502);
    assert!(
        response.headers()["content-type"]
            .to_str()
            .unwrap()
            .starts_with("text/plain")
    );
    assert!(response.text().await.unwrap().len() < 128);
    let _peer = TcpPeer::start(&f).await;
    f.core.state.access.lock().unwrap()["sandbox"]["machine_id"] = json!("machine-new");
    step(Duration::from_secs(31)).await;
    assert_eq!(
        request(&f, &host(3000), "/")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        502
    );
    f.core.state.access.lock().unwrap()["sandbox"]["state"] = json!("suspended");
    step(Duration::from_secs(31)).await;
    assert_eq!(
        request(&f, &host(3000), "/")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        503
    );
    f.running.shutdown().await;
}

#[tokio::test]
async fn preview_authorization_is_cached_for_at_most_thirty_seconds() {
    let f = Fixture::new().await;
    let signer = Signer::new(&f.core);
    let cookie = cookie(&f, &signer, 3000).await;
    for _ in 0..3 {
        assert_eq!(
            request(&f, &host(3000), "/")
                .header("cookie", &cookie)
                .send()
                .await
                .unwrap()
                .status(),
            502
        );
    }
    assert_eq!(f.core.requests("/access").len(), 1);
    f.core.state.access.lock().unwrap()["allowed"] = json!(false);
    step(Duration::from_secs(31)).await;
    assert_eq!(
        request(&f, &host(3000), "/")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert_eq!(f.core.requests("/access").len(), 2);
    f.running.shutdown().await;
}

#[tokio::test]
async fn revocation_aborts_pending_headers_streaming_body_and_upgraded_websocket() {
    let f = Fixture::with_timings(fast_timings()).await;
    let signer = Signer::new(&f.core);
    let server = DevServer::start().await;
    let _peer = TcpPeer::start(&f).await;
    let cookie = cookie(&f, &signer, server.port).await;
    let mut ws = websocket(&f, server.port, &cookie).await;
    let mut stream = request(&f, &host(server.port), "/stream")
        .header("cookie", &cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(stream.chunk().await.unwrap().unwrap(), b"waiting"[..]);
    let slow = tokio::spawn(
        request(&f, &host(server.port), "/slow")
            .header("cookie", &cookie)
            .send(),
    );
    poll(|| {
        server
            .seen
            .lock()
            .unwrap()
            .iter()
            .any(|r| r["uri"] == "/slow")
    })
    .await;
    assert_eq!(f.running.state.connections.len(), 3);
    f.core.state.access.lock().unwrap()["allowed"] = json!(false);
    closed(&mut ws).await;
    assert!(stream.chunk().await.is_err());
    let response = slow.await.unwrap();
    assert!(response.is_err() || response.unwrap().status() == StatusCode::FORBIDDEN);
    poll(|| f.running.state.connections.is_empty()).await;
    assert_eq!(
        request(&f, &host(server.port), "/")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    assert!(f.core.requests("/access").iter().any(|r| {
        r.json["checks"]
            .as_array()
            .is_some_and(|checks| checks.len() == 3 && checks.iter().all(|c| c["need"] == "view"))
    }));
    f.running.shutdown().await;
}

#[tokio::test]
async fn failed_or_hanging_core_closes_preview_http_and_websocket_after_45_seconds() {
    for hangs in [false, true] {
        let f = Fixture::with_timings(Timings {
            heartbeat_interval: Duration::from_secs(100),
            ..Timings::default()
        })
        .await;
        let signer = Signer::new(&f.core);
        let server = DevServer::start().await;
        let _peer = TcpPeer::start(&f).await;
        let cookie = cookie(&f, &signer, server.port).await;
        let mut ws = websocket(&f, server.port, &cookie).await;
        let mut stream = request(&f, &host(server.port), "/stream")
            .header("cookie", &cookie)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .unwrap();
        stream.chunk().await.unwrap();
        if hangs {
            f.core.state.hangs.lock().unwrap().insert(ACCESS.into());
        } else {
            f.core.status(ACCESS, 503);
        }
        step(ACCESS_RECHECK_INTERVAL).await;
        poll(|| {
            f.core
                .requests("/access")
                .iter()
                .any(|r| r.json["checks"].as_array().is_some_and(|c| c.len() == 2))
        })
        .await;
        step(Duration::from_secs(10)).await;
        step(Duration::from_secs(14)).await;
        ws.send(Message::Binary(b"still-authorized"[..].into()))
            .await
            .unwrap();
        assert_eq!(bytes(&mut ws).await, b"still-authorized"[..]);
        assert!(stream.chunk().now_or_never().is_none());
        step(Duration::from_secs(1)).await;
        closed(&mut ws).await;
        assert!(
            tokio::time::timeout(Duration::from_secs(20), stream.chunk())
                .await
                .unwrap()
                .is_err()
        );
        poll(|| f.running.state.connections.is_empty()).await;
        f.running.shutdown().await;
    }
}

#[tokio::test]
async fn cached_preview_access_does_not_extend_the_fail_closed_deadline() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(100),
        recheck_interval: Duration::from_secs(100),
        ..Timings::default()
    })
    .await;
    let signer = Signer::new(&f.core);
    let server = DevServer::start().await;
    let cookie = cookie(&f, &signer, server.port).await;
    assert_eq!(
        request(&f, &host(server.port), "/")
            .header("cookie", &cookie)
            .send()
            .await
            .unwrap()
            .status(),
        502
    );
    step(Duration::from_secs(25)).await;
    let _peer = TcpPeer::start(&f).await;
    let mut ws = websocket(&f, server.port, &cookie).await;
    assert_eq!(f.core.requests("/access").len(), 1);
    f.core.status(ACCESS, 503);
    step(Duration::from_secs(19)).await;
    ws.send(Message::Binary(b"before-expiry"[..].into()))
        .await
        .unwrap();
    assert_eq!(bytes(&mut ws).await, b"before-expiry"[..]);
    step(Duration::from_secs(1)).await;
    closed(&mut ws).await;
    poll(|| f.running.state.connections.is_empty()).await;
    f.running.shutdown().await;
}

#[tokio::test]
async fn preview_touches_are_deduplicated_and_batched_at_twenty_seconds() {
    let f = Fixture::with_timings(Timings {
        heartbeat_interval: Duration::from_secs(100),
        ..Timings::default()
    })
    .await;
    let signer = Signer::new(&f.core);
    let first = DevServer::start().await;
    let second = DevServer::start().await;
    let _peer = TcpPeer::start(&f).await;
    for server in [&first, &first, &second] {
        let cookie = cookie(&f, &signer, server.port).await;
        let response = request(&f, &host(server.port), "/")
            .header("cookie", cookie)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        response.bytes().await.unwrap();
    }
    assert!(f.core.requests("previews:touch").is_empty());
    step(Duration::from_secs(20)).await;
    poll(|| !f.core.requests("previews:touch").is_empty()).await;
    let batches = f.core.requests("previews:touch");
    assert_eq!(batches.len(), 1);
    let previews = batches[0].json["previews"].as_array().unwrap();
    assert_eq!(previews.len(), 2);
    for port in [first.port, second.port] {
        assert!(
            previews.contains(&json!({"thread_key":"TH-1","machine_id":"machine-1","port":port}))
        );
    }
    step(Duration::from_secs(20)).await;
    assert_eq!(f.core.requests("previews:touch").len(), 1);
    f.running.shutdown().await;
}
