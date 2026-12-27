//! The forward proxy: CONNECT, plain HTTP, denials, unknown sources.

use std::collections::HashMap;
use std::sync::atomic::Ordering;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wrapt_egress_api::internal::{Channel, Verdict};

use crate::common::*;

fn allowed_opts(echo: std::net::SocketAddr) -> Opts {
    Opts {
        resolver: HashMap::from([("allowed.example".to_owned(), vec![echo])]),
        exempt: vec![echo],
        ..Opts::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_to_an_allowed_host_tunnels_bytes_both_ways_and_is_logged() {
    let echo = spawn_echo().await;
    let stack = Stack::start(allowed_opts(echo.addr)).await;
    stack.bound().await;

    let (status, mut tunnel, _) = connect(stack.egress.proxy_addr, "allowed.example:443").await;
    assert_eq!(status, 200);
    tunnel.write_all(b"hello through the tunnel").await.unwrap();
    let mut back = vec![0u8; 24];
    tunnel.read_exact(&mut back).await.unwrap();
    assert_eq!(back, b"hello through the tunnel");
    drop(tunnel);

    eventually("access log line with bytes and allow", || {
        !stack
            .logs
            .lines_with(&[
                "egress.access",
                "decision=\"allow\"",
                "host=allowed.example",
                "bytes_up=24",
                "bytes_down=24",
            ])
            .is_empty()
    })
    .await;
    eventually("allowed record reaches the core", || {
        stack.core.state.accepted_records().iter().any(|r| {
            r.decision == Verdict::Allow
                && r.channel == Channel::Connect
                && r.host == "allowed.example"
                && r.sandbox == SANDBOX
                && r.bytes_up == 24
        })
    })
    .await;
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn connect_denials_carry_the_reason_and_reach_the_core() {
    let echo = spawn_echo().await;
    let mut opts = allowed_opts(echo.addr);
    opts.resolver.extend([
        ("allowed.example".to_owned(), vec![echo.addr]),
        // A policy-allowed name whose every address is forbidden: no exemption applies.
        (
            "private.allowed.example".to_owned(),
            vec!["10.0.0.1:443".parse().unwrap()],
        ),
        (
            "loop.allowed.example".to_owned(),
            vec!["127.0.0.1:9".parse().unwrap()],
        ),
        (
            "meta.allowed.example".to_owned(),
            vec!["169.254.169.254:443".parse().unwrap()],
        ),
    ]);
    opts.sandboxes = vec![sandbox_entry(
        SANDBOX,
        "127.0.0.1",
        "allowed.example\n*.allowed.example\nblocked.example\n",
        false,
    )];
    let stack = Stack::start(opts).await;
    stack.bound().await;

    let cases: &[(&str, &str)] = &[
        ("other.example:443", "not_allowed"),
        ("blocked.example:443", "deny_listed"),
        ("93.184.216.34:443", "ip_literal"),
        ("[2001:db8::1]:443", "ip_literal"),
        ("allowed.example:22", "port_not_allowed"),
        ("allowed.example:8443", "port_not_allowed"),
        // The policy allows port 80 for plain HTTP; CONNECT must still require 443.
        ("allowed.example:80", "port_not_allowed"),
        ("private.allowed.example:443", "forbidden_address"),
        ("loop.allowed.example:443", "forbidden_address"),
        ("meta.allowed.example:443", "forbidden_address"),
    ];
    for (target, reason) in cases {
        let (status, _s, head) = connect(stack.egress.proxy_addr, target).await;
        assert_eq!(status, 403, "{target}");
        assert!(
            has(&head, reason),
            "{target} should say {reason}: {}",
            String::from_utf8_lossy(&head)
        );
    }
    assert_eq!(
        echo.accepted.load(Ordering::Relaxed),
        0,
        "nothing was dialled"
    );

    eventually("every denial reaches the core", || {
        let records = stack.core.state.accepted_records();
        cases.iter().all(|(target, reason)| {
            let host = target.rsplit_once(':').unwrap().0;
            records.iter().any(|r| {
                r.decision == Verdict::Deny
                    && r.sandbox == SANDBOX
                    && r.host == host
                    && r.reason.as_deref() == Some(reason)
            })
        })
    })
    .await;
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_source_address_is_refused_everywhere() {
    let echo = spawn_echo().await;
    let upstream = spawn_http().await;
    let mut opts = allowed_opts(echo.addr);
    // The sandbox owns 127.0.0.9; the test client connects from 127.0.0.1.
    opts.sandboxes = vec![sandbox_entry(
        SANDBOX,
        "127.0.0.9",
        "allowed.example\n",
        true,
    )];
    opts.acme_upstream = Some(upstream.addr);
    let stack = Stack::start(opts).await;
    let state = stack.egress.state.clone();
    eventually("directory loaded", || state.sandbox_ids().len() == 1).await;

    let (status, _s, head) = connect(stack.egress.proxy_addr, "allowed.example:443").await;
    assert_eq!(status, 403);
    assert!(has(&head, "unknown_source"));
    let plain = raw(
        stack.egress.proxy_addr,
        "GET http://allowed.example/ HTTP/1.1\r\nHost: allowed.example\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(plain.status, 403);
    for host in [mcp_host(), acme_host()] {
        let r = raw(stack.egress.inject_addr, &get(&host, "/mcp")).await;
        assert_eq!(r.status, 403, "{host}");
    }
    assert_eq!(echo.accepted.load(Ordering::Relaxed), 0);
    assert!(upstream.state.seen_paths().is_empty());
    assert!(
        stack.core.state.seen_paths().is_empty(),
        "nothing reached the core's /mcp"
    );
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn plain_http_is_forwarded_without_proxy_credentials_and_checked() {
    let upstream = spawn_http().await;
    let opts = Opts {
        resolver: HashMap::from([("allowed.example".to_owned(), vec![upstream.addr])]),
        exempt: vec![upstream.addr],
        ..Opts::default()
    };
    let stack = Stack::start(opts).await;
    stack.bound().await;
    let proxy = stack.egress.proxy_addr;

    let ok = raw(
        proxy,
        "GET http://allowed.example/path?q=1 HTTP/1.1\r\nHost: allowed.example\r\n\
         Proxy-Authorization: Basic dGVzdDp0ZXN0\r\nProxy-Connection: keep-alive\r\n\
         X-Keep: yes\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(ok.status, 200, "{}", ok.text());
    assert!(ok.body().contains("ok"));
    let seen = upstream.state.seen_paths();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].uri.path_and_query().unwrap().as_str(), "/path?q=1");
    assert!(seen[0].headers.get("proxy-authorization").is_none());
    assert!(seen[0].headers.get("proxy-connection").is_none());
    assert_eq!(seen[0].headers.get("x-keep").unwrap(), "yes");

    let denied = raw(
        proxy,
        "GET http://other.example/ HTTP/1.1\r\nHost: other.example\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(denied.status, 403);
    assert!(denied.body().contains("not_allowed"));

    let wrong_port = raw(
        proxy,
        "GET http://allowed.example:8080/ HTTP/1.1\r\nHost: allowed.example:8080\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(wrong_port.status, 403);
    assert!(wrong_port.body().contains("port_not_allowed"));

    let mismatch = raw(
        proxy,
        "GET http://allowed.example/ HTTP/1.1\r\nHost: other.example\r\nConnection: close\r\n\r\n",
    )
    .await;
    assert_eq!(mismatch.status, 400);

    let origin_form = raw(proxy, &get("allowed.example", "/")).await;
    assert_eq!(origin_form.status, 400);
    assert_eq!(
        upstream.state.seen_paths().len(),
        1,
        "only the good request got through"
    );

    eventually("http records", || {
        let r = stack.core.state.accepted_records();
        r.iter()
            .any(|r| r.channel == Channel::Http && r.decision == Verdict::Allow)
            && r.iter()
                .any(|r| r.channel == Channel::Http && r.reason.as_deref() == Some("not_allowed"))
    })
    .await;
    // The path and query never reach the log or the records.
    assert!(!stack.logs.text().contains("path?q=1"));
    stack.egress.shutdown().await;
}
