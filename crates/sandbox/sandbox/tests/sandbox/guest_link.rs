#![allow(clippy::unwrap_used, clippy::expect_used)]

use futures_util::StreamExt;
use std::{future::Future, time::Duration};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use wrapt_sandbox::{
    GuestLink,
    local::{LocalConfig, LocalProvider, docker::*, guest::GuestOp},
    provider::*,
    testing::{FakeProvider, fake_docker::DockerCall, fake_docker::FakeDocker},
};

const LINE_LIMIT: usize = 1024 * 1024;

async fn bounded<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(Duration::from_secs(5), future)
        .await
        .expect("relay operation must finish")
}

async fn resources(p: &impl SandboxProvider) -> (Machine, Workspace) {
    let m = p
        .claim(&ClaimRequest {
            token: "relay-machine".parse().unwrap(),
            sandbox: "relay-test".parse().unwrap(),
            launch: LaunchSettings {
                size: Size::FourX16,
                channel: ImageChannel::Stable,
                thread: Some("TH-42".parse().unwrap()),
            },
            zone: None,
        })
        .await
        .unwrap();
    let ws = p
        .create_workspace(&WorkspaceRequest {
            token: "relay-workspace".parse().unwrap(),
            sandbox: m.sandbox.clone(),
            size_gb: 60,
            zone: m.zone.clone(),
            launch: m.launch.clone(),
            from: None,
        })
        .await
        .unwrap();
    (m, ws)
}

async fn local() -> (LocalProvider<FakeDocker>, FakeDocker, Machine, Workspace) {
    let d = FakeDocker::default();
    let p = LocalProvider::connect(LocalConfig::default(), d.clone())
        .await
        .unwrap();
    let (m, ws) = resources(&p).await;
    let m = p.attach(&m, &ws.id).await.unwrap();
    (p, d, m, ws)
}

#[tokio::test]
async fn fake_exec_stream_keeps_stdin_open_and_preserves_chunks_and_exit() {
    let d = FakeDocker::default();
    let mut peer = d.exec_peer("wrapt-egress").await.unwrap();
    let mut exec = d
        .exec_stream("wrapt-egress", &GuestOp::Relay)
        .await
        .unwrap();
    exec.stdin.write_all(b"{\"t\":\"pi").await.unwrap();
    exec.stdin
        .write_all(b"ng\"}\n{\"t\":\"ping\"}\n")
        .await
        .unwrap();
    let mut input = BufReader::new(&mut peer.stdin);
    for _ in 0..2 {
        let mut line = String::new();
        bounded(input.read_line(&mut line)).await.unwrap();
        assert_eq!(line, "{\"t\":\"ping\"}\n");
        peer.stdout.send(Ok(b"{\"t\":\"po".to_vec())).await.unwrap();
        peer.stdout.send(Ok(b"ng\"}\n".to_vec())).await.unwrap();
        assert_eq!(
            bounded(exec.stdout.next()).await.unwrap().unwrap(),
            b"{\"t\":\"po"
        );
        assert_eq!(
            bounded(exec.stdout.next()).await.unwrap().unwrap(),
            b"ng\"}\n"
        );
    }
    exec.stdin.shutdown().await.unwrap();
    assert_eq!(
        bounded(input.read_line(&mut String::new())).await.unwrap(),
        0
    );
    peer.finish(37);
    assert!(bounded(exec.stdout.next()).await.is_none());
    assert_eq!(bounded(exec.exit).await.unwrap().unwrap(), 37);
}

#[tokio::test]
async fn fake_exec_stream_rejects_missing_and_stopped_containers() {
    let d = FakeDocker::default();
    assert!(matches!(
        d.exec_stream("missing", &GuestOp::Relay).await,
        Err(DockerError::NotFound)
    ));
    let _peer = d.exec_peer("wrapt-egress").await.unwrap();
    d.stop_container("wrapt-egress", 1).await.unwrap();
    assert!(
        d.exec_stream("wrapt-egress", &GuestOp::Relay)
            .await
            .is_err()
    );
}

#[test]
fn relay_argv_is_exact() {
    let argv = GuestOp::Relay.argv();
    assert_eq!(&argv[..3], ["sh", "-c", argv[2].as_str()]);
    // The new binary first, the pre-rename one for an image built before the rename (ADR-0113).
    assert!(argv[2].contains("/usr/local/bin/wrapt-threadd relay"));
    assert!(argv[2].contains("/usr/local/bin/workplace-threadd relay"));
    assert!(argv[2].contains("/usr/local/bin/harness-threadd relay"));
    let at = |n: &str| argv[2].find(n).unwrap();
    assert!(at("exec /usr/local/bin/wrapt-threadd") < at("exec /usr/local/bin/workplace-threadd"));
    assert!(
        at("exec /usr/local/bin/workplace-threadd") < at("exec /usr/local/bin/harness-threadd")
    );
}

#[tokio::test]
async fn local_relay_round_trip_reassembles_partial_chunks_and_closes() {
    let (p, d, m, _) = local().await;
    assert!(!d.calls().await.iter().any(|call| matches!(
        call,
        DockerCall::Exec {
            op: GuestOp::Relay,
            ..
        }
    )));
    let mut peer = d.exec_peer(m.id.as_str()).await.unwrap();
    // Lookup uses the backend attachment, even when the caller's address is stale.
    let mut stale = m.clone();
    stale.address = None;
    let mut session = p.open(&stale).await.unwrap();
    let calls = d.calls().await;
    let streaming: Vec<_> = calls
        .iter()
        .filter_map(|call| match call {
            DockerCall::ExecStream {
                container,
                op,
                user,
            } => Some((container, op.argv(), *user)),
            _ => None,
        })
        .collect();
    assert_eq!(
        streaming,
        vec![(&m.id.to_string(), GuestOp::Relay.argv(), RuntimeOwner::Root)]
    );

    let mut input = BufReader::new(&mut peer.stdin);
    for line in [r#"{"t":"ping","n":1}"#, r#"{"t":"ping","n":2}"#] {
        session.tx.send(line.into()).await.unwrap();
        let mut received = String::new();
        bounded(input.read_line(&mut received)).await.unwrap();
        assert_eq!(received, format!("{line}\n"));
    }
    // Split a UTF-8 codepoint as well as JSON across arbitrary Docker frames.
    let reply = "{\"t\":\"pong\",\"text\":\"é\"}\n{\"t\":\"pong\",\"n\":2}\n".as_bytes();
    let split = reply.iter().position(|b| *b == 0xc3).unwrap() + 1;
    peer.stdout.send(Ok(reply[..split].to_vec())).await.unwrap();
    peer.stdout.send(Ok(reply[split..].to_vec())).await.unwrap();
    assert_eq!(
        bounded(session.rx.recv()).await.as_deref(),
        Some("{\"t\":\"pong\",\"text\":\"é\"}")
    );
    assert_eq!(
        bounded(session.rx.recv()).await.as_deref(),
        Some(r#"{"t":"pong","n":2}"#)
    );
    peer.finish(0);
    assert_eq!(bounded(session.rx.recv()).await, None);
    bounded(session.tx.closed()).await;
}

#[tokio::test]
async fn dropping_tx_closes_stdin_while_stdout_can_still_finish() {
    let (p, d, m, _) = local().await;
    let mut peer = d.exec_peer(m.id.as_str()).await.unwrap();
    let mut session = p.open(&m).await.unwrap();
    session.tx.send(r#"{"t":"shutdown"}"#.into()).await.unwrap();
    drop(session.tx);
    let mut written = String::new();
    bounded(peer.stdin.read_to_string(&mut written))
        .await
        .unwrap();
    assert_eq!(written, "{\"t\":\"shutdown\"}\n");
    peer.stdout
        .send(Ok(b"{\"t\":\"stopped\"}\n".to_vec()))
        .await
        .unwrap();
    peer.finish(0);
    assert_eq!(
        bounded(session.rx.recv()).await.as_deref(),
        Some(r#"{"t":"stopped"}"#)
    );
    assert_eq!(bounded(session.rx.recv()).await, None);
}

#[tokio::test]
async fn local_relay_rejects_detached_stopped_and_unknown_machines() {
    let (p, d, m, ws) = local().await;
    d.stop_container(m.id.as_str(), 1).await.unwrap();
    assert!(matches!(p.open(&m).await, Err(SandboxError::Conflict(_))));
    p.detach(&m, &ws.id).await.unwrap();
    assert!(matches!(p.open(&m).await, Err(SandboxError::Conflict(_))));
    p.terminate(&m).await.unwrap();
    assert!(matches!(
        p.open(&m).await,
        Err(SandboxError::NotFound {
            kind: "machine",
            ..
        })
    ));
    assert!(
        !d.calls()
            .await
            .iter()
            .any(|call| matches!(call, DockerCall::ExecStream { .. }))
    );
}

#[tokio::test]
async fn relay_accepts_exactly_one_mib_in_both_directions() {
    let (p, d, m, _) = local().await;
    let mut peer = d.exec_peer(m.id.as_str()).await.unwrap();
    let mut session = p.open(&m).await.unwrap();
    let line = format!("\"{}\"", "a".repeat(LINE_LIMIT - 2));
    session.tx.send(line.clone()).await.unwrap();
    let mut written = String::new();
    bounded(BufReader::new(&mut peer.stdin).read_line(&mut written))
        .await
        .unwrap();
    assert_eq!(written, format!("{line}\n"));
    // A single chunk may exceed the per-line limit when it holds several valid lines.
    peer.stdout
        .send(Ok(format!("{line}\n{line}\n").into_bytes()))
        .await
        .unwrap();
    for _ in 0..2 {
        assert_eq!(bounded(session.rx.recv()).await, Some(line.clone()));
    }
    peer.finish(0);
    assert_eq!(bounded(session.rx.recv()).await, None);
}

#[tokio::test]
async fn overlong_guest_line_closes_the_entire_session_with_or_without_newline() {
    for newline in [false, true] {
        let (p, d, m, _) = local().await;
        let mut peer = d.exec_peer(m.id.as_str()).await.unwrap();
        let mut session = p.open(&m).await.unwrap();
        peer.stdout.send(Ok(vec![b'a'; LINE_LIMIT])).await.unwrap();
        let overflow = if newline {
            b"a\n".to_vec()
        } else {
            b"a".to_vec()
        };
        peer.stdout.send(Ok(overflow)).await.unwrap();
        assert_eq!(bounded(session.rx.recv()).await, None);
        bounded(session.tx.closed()).await;
        assert_eq!(bounded(peer.stdin.read(&mut [0])).await.unwrap(), 0);
    }
}

#[tokio::test]
async fn overlong_or_multiline_outgoing_message_closes_without_writing_it() {
    for invalid in ["a".repeat(LINE_LIMIT + 1), "{}\n{}".into()] {
        let (p, d, m, _) = local().await;
        let mut peer = d.exec_peer(m.id.as_str()).await.unwrap();
        let mut session = p.open(&m).await.unwrap();
        session.tx.send(invalid).await.unwrap();
        assert_eq!(bounded(session.rx.recv()).await, None);
        bounded(session.tx.closed()).await;
        let mut bytes = Vec::new();
        bounded(peer.stdin.read_to_end(&mut bytes)).await.unwrap();
        assert!(bytes.is_empty());
    }
}

#[tokio::test]
async fn invalid_utf8_and_transport_errors_close_the_session() {
    for frame in [
        Ok(vec![0xff, b'\n']),
        Err(DockerError::Other("fictional-opaque-error".into())),
    ] {
        let (p, d, m, _) = local().await;
        let peer = d.exec_peer(m.id.as_str()).await.unwrap();
        let mut session = p.open(&m).await.unwrap();
        peer.stdout.send(frame).await.unwrap();
        assert_eq!(bounded(session.rx.recv()).await, None);
        bounded(session.tx.closed()).await;
    }
}

#[tokio::test]
async fn fake_provider_guest_is_scripted_per_machine() {
    let p = FakeProvider::default();
    let (m, ws) = resources(&p).await;
    assert!(p.open(&m).await.is_err());
    p.attach(&m, &ws.id).await.unwrap();
    let mut peer = p.guest(&m.id).unwrap();
    let mut session = p.open(&m).await.unwrap();
    let script = tokio::spawn(async move {
        let mut input = BufReader::new(&mut peer.stdin);
        for n in 1..=2 {
            let mut line = String::new();
            bounded(input.read_line(&mut line)).await.unwrap();
            assert_eq!(line, format!("{{\"t\":\"ping\",\"n\":{n}}}\n"));
            peer.stdout
                .send(Ok(format!("{{\"t\":\"pong\",\"n\":{n}}}\n").into_bytes()))
                .await
                .unwrap();
        }
        peer.finish(0);
    });
    for n in 1..=2 {
        session
            .tx
            .send(format!("{{\"t\":\"ping\",\"n\":{n}}}"))
            .await
            .unwrap();
        assert_eq!(
            bounded(session.rx.recv()).await,
            Some(format!("{{\"t\":\"pong\",\"n\":{n}}}"))
        );
    }
    bounded(script).await.unwrap();
    assert_eq!(bounded(session.rx.recv()).await, None);
    p.detach(&m, &ws.id).await.unwrap();
    assert!(p.open(&m).await.is_err());
    p.terminate(&m).await.unwrap();
    assert!(matches!(
        p.open(&m).await,
        Err(SandboxError::NotFound {
            kind: "machine",
            ..
        })
    ));
}
