//! The injecting routes: `mcp.` and the named ones.

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::*;

fn mcp_opts(token: &str) -> Opts {
    Opts {
        session: Some(SessionScript::Ok {
            token: token.into(),
            acme: None,
            expires_in_secs: 1800,
        }),
        ..Opts::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn mcp_route_injects_the_session_and_strips_client_credentials() {
    let token = fake_token("hrn_agt_");
    let stack = Stack::start(mcp_opts(&token)).await;
    stack.ready().await;

    let forged = "hrn_agt_FAKE-forged-by-the-client";
    let request = format!(
        "POST /mcp?x=1 HTTP/1.1\r\nHost: {host}\r\nAuthorization: Bearer {forged}\r\n\
         Proxy-Authorization: Basic Zm9vOmJhcg==\r\nX-Workplace-Sandbox: sb-other\r\nX-Harness-Sandbox: sb-other-old\r\n\
         Cookie: session=forged-cookie\r\nForwarded: for=1.2.3.4\r\nX-Forwarded-For: 1.2.3.4\r\n\
         X-Forwarded-Host: evil.example\r\nContent-Type: application/json\r\n\
         Content-Length: 17\r\nConnection: close\r\n\r\n{{\"jsonrpc\":\"2.0\"}}",
        host = mcp_host()
    );
    let reply = raw(stack.egress.inject_addr, &request).await;
    assert_eq!(reply.status, 200, "{}", reply.text());

    let seen = stack.core.state.seen_paths();
    assert_eq!(seen.len(), 1);
    let s = &seen[0];
    assert_eq!(s.uri.path_and_query().unwrap().as_str(), "/mcp?x=1");
    assert_eq!(
        s.headers.get("authorization").unwrap(),
        &format!("Bearer {token}")
    );
    assert_eq!(s.headers.get_all("authorization").iter().count(), 1);
    assert_eq!(s.headers.get("x-workplace-sandbox").unwrap(), SANDBOX);
    assert!(
        s.headers.get("x-harness-sandbox").is_none(),
        "a forged pre-rename sandbox header never reaches the core (ADR-0113)"
    );
    for gone in [
        "cookie",
        "proxy-authorization",
        "forwarded",
        "x-forwarded-for",
        "x-forwarded-host",
    ] {
        assert!(s.headers.get(gone).is_none(), "{gone} must be stripped");
    }
    assert_eq!(s.headers.get("content-type").unwrap(), "application/json");
    assert_eq!(&s.body[..], b"{\"jsonrpc\":\"2.0\"}");
    // The Host the core sees is the core's, not the injecting route's.
    assert!(
        !s.headers
            .get("host")
            .unwrap()
            .to_str()
            .unwrap()
            .contains("sb.wrapt.example")
    );
    assert!(!has(&reply.raw, &token));
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn only_mcp_is_served_on_the_mcp_host_and_unknown_hosts_are_404() {
    let stack = Stack::start(mcp_opts(&fake_token("hrn_agt_"))).await;
    stack.ready().await;
    let addr = stack.egress.inject_addr;

    assert_eq!(raw(addr, &get(&mcp_host(), "/other")).await.status, 404);
    assert_eq!(
        raw(addr, &get(&mcp_host(), "/api/internal/sandbox/egress"))
            .await
            .status,
        404
    );
    assert_eq!(
        raw(addr, &get("elsewhere.example", "/mcp")).await.status,
        404
    );
    assert!(stack.core.state.seen_paths().is_empty());
    assert_eq!(raw(addr, &get(&mcp_host(), "/mcp")).await.status, 200);
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_sse_response_streams_through() {
    let stack = Stack::start(mcp_opts(&fake_token("hrn_agt_"))).await;
    stack.ready().await;

    let mut s = TcpStream::connect(stack.egress.inject_addr).await.unwrap();
    s.write_all(
        get(&mcp_host(), "/mcp?mode=sse")
            .replace("Connection: close\r\n", "")
            .as_bytes(),
    )
    .await
    .unwrap();
    let mut seen = Vec::new();
    let mut buf = [0u8; 512];
    while !has(&seen, "data: one") {
        let n = tokio::time::timeout(std::time::Duration::from_secs(5), s.read(&mut buf))
            .await
            .expect("first event arrives while the response is still open")
            .unwrap();
        assert!(n > 0, "closed before the first event");
        seen.extend_from_slice(&buf[..n]);
    }
    assert!(!has(&seen, "data: two"), "the second event is gated");
    stack.core.state.sse_gate.notify_one();
    while !has(&seen, "data: two") {
        let n = tokio::time::timeout(std::time::Duration::from_secs(5), s.read(&mut buf))
            .await
            .expect("second event arrives")
            .unwrap();
        assert!(n > 0, "closed before the second event");
        seen.extend_from_slice(&buf[..n]);
    }
    stack.egress.shutdown().await;
}

fn acme_session(token: &str, acme: Option<&str>) -> SessionScript {
    SessionScript::Ok {
        token: token.into(),
        acme: acme.map(str::to_owned),
        expires_in_secs: 1800,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_named_route_injects_its_credential() {
    let upstream = spawn_http().await;
    let acme = fake_token("acme_");
    let agent = fake_token("hrn_agt_");
    let opts = Opts {
        sandboxes: vec![sandbox_entry(
            SANDBOX,
            "127.0.0.1",
            "allowed.example\n",
            true,
        )],
        session: Some(acme_session(&agent, Some(&acme))),
        acme_upstream: Some(upstream.addr),
        ..Opts::default()
    };
    let stack = Stack::start(opts).await;
    stack.ready().await;

    let request = format!(
        "GET /v1/specs?limit=2 HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer client-made-up\r\n\
         Cookie: c=1\r\nX-Workplace-Sandbox: sb-other\r\nConnection: close\r\n\r\n",
        acme_host()
    );
    let reply = raw(stack.egress.inject_addr, &request).await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let seen = upstream.state.seen_paths();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0].uri.path_and_query().unwrap().as_str(),
        "/v1/specs?limit=2"
    );
    assert_eq!(
        seen[0].headers.get("authorization").unwrap(),
        &format!("Bearer {acme}")
    );
    assert!(seen[0].headers.get("cookie").is_none());
    assert!(
        seen[0].headers.get("x-workplace-sandbox").is_none(),
        "the agent token and sandbox header are for the core only"
    );
    assert!(!has(&reply.raw, &acme));
    assert!(stack.core.state.seen_paths().is_empty());
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_route_without_a_credential_is_503() {
    let upstream = spawn_http().await;
    let opts = Opts {
        sandboxes: vec![sandbox_entry(
            SANDBOX,
            "127.0.0.1",
            "allowed.example\n",
            true,
        )],
        session: Some(acme_session(&fake_token("hrn_agt_"), None)),
        acme_upstream: Some(upstream.addr),
        ..Opts::default()
    };
    let stack = Stack::start(opts).await;
    stack.ready().await;
    let reply = raw(stack.egress.inject_addr, &get(&acme_host(), "/v1/x")).await;
    assert_eq!(reply.status, 503);
    assert!(reply.body().contains("credential_not_connected"));
    assert!(has(&reply.raw, "application/problem+json"));
    assert!(upstream.state.seen_paths().is_empty());
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_sandbox_without_the_grant_gets_403_and_nothing_is_forwarded() {
    let upstream = spawn_http().await;
    // Even a session that carries the credential must not be used for an ungranted sandbox.
    let opts = Opts {
        sandboxes: vec![sandbox_entry(
            SANDBOX,
            "127.0.0.1",
            "allowed.example\n",
            false,
        )],
        session: Some(acme_session(
            &fake_token("hrn_agt_"),
            Some(&fake_token("acme_")),
        )),
        acme_upstream: Some(upstream.addr),
        ..Opts::default()
    };
    let stack = Stack::start(opts).await;
    stack.ready().await;
    let reply = raw(stack.egress.inject_addr, &get(&acme_host(), "/v1/x")).await;
    assert_eq!(reply.status, 403);
    assert!(reply.body().contains("integration_not_granted"));
    assert!(upstream.state.seen_paths().is_empty());
    eventually("the refusal is recorded as a denial", || {
        stack.core.state.accepted_records().iter().any(|r| {
            r.channel == wrapt_egress_api::internal::Channel::Credential
                && r.decision == wrapt_egress_api::internal::Verdict::Deny
                && r.reason.as_deref() == Some("integration_not_granted")
        })
    })
    .await;
    stack.egress.shutdown().await;
}

// ---- OS7d T6: a route whose credential id is not its name

fn route_opts(upstream: std::net::SocketAddr, session: SessionScript, granted: bool) -> Opts {
    let mut entry = sandbox_entry(SANDBOX, "127.0.0.1", "allowed.example\n", false);
    if granted {
        entry.integrations = wrapt_egress_api::internal::Integrations::from_credentials(
            ["acme.crm".to_owned()].into(),
        );
    }
    Opts {
        sandboxes: vec![entry],
        session: Some(session),
        tune: Box::new(move |settings| {
            settings.routes.insert(
                "acme".to_owned(),
                wrapt_egress::RouteSettings {
                    base_url: format!("http://{upstream}"),
                    credential: Some("acme.crm".to_owned()),
                },
            );
        }),
        ..Opts::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_configured_route_injects_its_credential_by_id() {
    let upstream = spawn_http().await;
    let secret = fake_token("acme_");
    let session = SessionScript::WithCredentials {
        token: fake_token("hrn_agt_"),
        credentials: vec![("acme.crm".into(), secret.clone())],
    };
    let stack = Stack::start(route_opts(upstream.addr, session, true)).await;
    stack.ready().await;
    let reply = raw(
        stack.egress.inject_addr,
        &get(&format!("acme.{DOMAIN}"), "/v1/x?q=1"),
    )
    .await;
    assert_eq!(reply.status, 200, "{}", reply.text());
    let seen = upstream.state.seen_paths();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].uri.path_and_query().unwrap().as_str(), "/v1/x?q=1");
    assert_eq!(
        seen[0].headers.get("authorization").unwrap(),
        &format!("Bearer {secret}")
    );
    assert!(!has(&reply.raw, &secret));
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_configured_route_without_the_grant_is_403_and_without_the_credential_503() {
    let upstream = spawn_http().await;
    let session = |with: bool| SessionScript::WithCredentials {
        token: fake_token("hrn_agt_"),
        credentials: if with {
            vec![("acme.crm".into(), fake_token("acme_"))]
        } else {
            vec![]
        },
    };
    let host = format!("acme.{DOMAIN}");
    // Not granted: 403, even though the session carries the credential; nothing is forwarded.
    let stack = Stack::start(route_opts(upstream.addr, session(true), false)).await;
    stack.ready().await;
    let reply = raw(stack.egress.inject_addr, &get(&host, "/v1/x")).await;
    assert_eq!(reply.status, 403);
    assert!(reply.body().contains("integration_not_granted"));
    stack.egress.shutdown().await;
    // Granted, but the session has no such credential: 503 with the new code and the id.
    let stack = Stack::start(route_opts(upstream.addr, session(false), true)).await;
    stack.ready().await;
    let reply = raw(stack.egress.inject_addr, &get(&host, "/v1/x")).await;
    assert_eq!(reply.status, 503);
    assert!(reply.body().contains("credential_not_connected"));
    assert!(reply.body().contains("acme.crm"));
    assert!(upstream.state.seen_paths().is_empty());
    stack.egress.shutdown().await;
}
