//! A withdrawn permission ends open tunnels and injected exchanges.

use std::collections::HashMap;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::common::*;

async fn open_tunnel(stack: &Stack) -> TcpStream {
    let (status, mut tunnel, _) = connect(stack.egress.proxy_addr, "allowed.example:443").await;
    assert_eq!(status, 200);
    tunnel.write_all(b"ping").await.unwrap();
    let mut back = [0u8; 4];
    tunnel.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"ping");
    tunnel
}

/// The tunnel passes no more bytes: reads end (EOF or error) or writes fail, within a few seconds.
async fn assert_closed(mut tunnel: TcpStream) {
    let outcome = tokio::time::timeout(Duration::from_secs(5), async {
        let mut buf = [0u8; 16];
        loop {
            let _ = tunnel.write_all(b"more").await;
            let read =
                tokio::time::timeout(Duration::from_millis(200), tunnel.read(&mut buf)).await;
            if let Ok(Ok(0) | Err(_)) = read {
                return;
            }
        }
    })
    .await;
    assert!(outcome.is_ok(), "the tunnel was still open");
}

fn opts(echo: &Echo) -> Opts {
    Opts {
        resolver: HashMap::from([("allowed.example".to_owned(), vec![echo.addr])]),
        exempt: vec![echo.addr],
        ..Opts::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tunnel_closes_after_the_refresh_removes_its_sandbox() {
    let echo = spawn_echo().await;
    let stack = Stack::start(opts(&echo)).await;
    stack.ready().await;
    let tunnel = open_tunnel(&stack).await;
    assert_eq!(stack.egress.state.tunnels().len(), 1);

    stack.core.state.set_directory(vec![]);
    assert_closed(tunnel).await;
    eventually("the withdrawal is logged", || {
        !stack
            .logs
            .lines_with(&["egress.access", "policy_withdrawn"])
            .is_empty()
    })
    .await;
    eventually("the tunnel is unregistered", || {
        stack.egress.state.tunnels().is_empty()
    })
    .await;
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tunnel_closes_after_the_refresh_drops_its_host_from_the_policy() {
    let echo = spawn_echo().await;
    let stack = Stack::start(opts(&echo)).await;
    stack.ready().await;
    let tunnel = open_tunnel(&stack).await;

    stack.core.state.set_directory(vec![sandbox_entry(
        SANDBOX,
        "127.0.0.1",
        "somewhere-else.example\n",
        false,
    )]);
    assert_closed(tunnel).await;
    eventually("the withdrawal is recorded", || {
        stack
            .core
            .state
            .accepted_records()
            .iter()
            .any(|r| r.reason.as_deref() == Some("policy_withdrawn") && r.host == "allowed.example")
    })
    .await;
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tunnel_survives_a_refresh_that_keeps_its_permission() {
    let echo = spawn_echo().await;
    let stack = Stack::start(opts(&echo)).await;
    stack.ready().await;
    let mut tunnel = open_tunnel(&stack).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    tunnel.write_all(b"pong").await.unwrap();
    let mut back = [0u8; 4];
    tunnel.read_exact(&mut back).await.unwrap();
    assert_eq!(&back, b"pong");
    stack.egress.shutdown().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_410_cuts_the_sandboxes_streaming_exchange() {
    let stack = Stack::start(Opts::default()).await;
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
        let n = s.read(&mut buf).await.unwrap();
        assert!(n > 0);
        seen.extend_from_slice(&buf[..n]);
    }
    stack.core.state.set_session(SANDBOX, SessionScript::Gone);
    // The stream ends: further reads reach EOF or an error without the second event.
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match s.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => seen.extend_from_slice(&buf[..n]),
            }
        }
    })
    .await;
    assert!(
        ended.is_ok(),
        "the exchange was still open after the grant was revoked"
    );
    stack.egress.shutdown().await;
}
