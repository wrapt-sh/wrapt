//! The host client (`ProcessRunner`) over `connect_io`, against the real server and against
//! scripted peers.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::{sync::Arc, time::Duration};

use common::*;
use secrecy::SecretSlice;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wrapt_runner_api::{
    ConformanceProbes, GuestLink, GuestSession, protocol::InitializeParams, provider::*,
};
use wrapt_runner_sdk::{
    FakeProvider, FakeState,
    host::{HostConfig, ProcessRunner},
    serve::{ServeOptions, serve_io},
};

fn config() -> HostConfig {
    HostConfig::new("unused-binary").request_timeout(Duration::from_secs(5))
}

/// A `ProcessRunner` against the real server over a duplex pair.
async fn connect(state: Arc<FakeState>, conformance: bool) -> ProcessRunner {
    let (raw, (reader, writer)) = pair();
    let factory = move |_: &InitializeParams| Ok(FakeProvider::with_state(Arc::clone(&state)));
    tokio::spawn(serve_io(factory, reader, writer, ServeOptions::default()));
    let Raw {
        reader: host_reader,
        writer: host_writer,
        ..
    } = raw;
    ProcessRunner::connect_io(host_reader, host_writer, config().conformance(conformance))
        .await
        .unwrap()
}

/// A scripted server end: answers `initialize` with the fake's capabilities and version `version`.
async fn scripted(version: u32) -> (Raw, ProcessRunner) {
    let (mut raw, (reader, writer)) = pair();
    let connecting = tokio::spawn(ProcessRunner::connect_io(
        reader,
        writer,
        config().request_timeout(Duration::from_secs(5)),
    ));
    let init = raw.recv().await;
    assert_eq!(init["method"], "initialize");
    assert_eq!(init["params"]["protocol_versions"], json!([1]));
    raw.send(json!({"jsonrpc": "2.0", "id": init["id"], "result": {
        "protocol_version": version,
        "name": "scripted", "version": "0",
        "capabilities": FakeProvider::default().capabilities(),
        "conformance": false,
    }}))
    .await;
    let runner = connecting.await.unwrap().unwrap();
    (raw, runner)
}

#[tokio::test]
async fn every_trait_method_round_trips() {
    let runner = connect(Arc::default(), false).await;
    assert_eq!(runner.capabilities().provider, "fake");

    let machine = runner.claim(&claim_req("round")).await.unwrap();
    let ws = runner
        .create_workspace(&workspace_req("round", &machine))
        .await
        .unwrap();
    let attached = runner.attach(&machine, &ws.id).await.unwrap();
    assert!(attached.address.is_some());

    let path: RuntimePath = "/run/wrapt/auth.json".parse().unwrap();
    let file = RuntimeFile::new(
        path.clone(),
        RuntimeOwner::Dev,
        0o600,
        SecretSlice::from(b"fictional-secret".to_vec()),
    )
    .unwrap();
    runner.put_runtime_file(&attached, file).await.unwrap();
    runner
        .remove_runtime_files(&attached, &[path])
        .await
        .unwrap();

    runner.detach(&attached, &ws.id).await.unwrap();
    let snap = runner
        .snapshot(&ws.id, &"snap-token".parse().unwrap())
        .await
        .unwrap();
    let inventory = runner.inventory().await.unwrap();
    assert_eq!(inventory.machines.len(), 1);
    assert_eq!(inventory.snapshots.len(), 1);
    runner.delete_snapshot(&snap).await.unwrap();
    runner.terminate(&attached).await.unwrap();
    runner.delete_workspace(&ws.id).await.unwrap();
    let inventory = runner.inventory().await.unwrap();
    assert!(inventory.machines.is_empty() && inventory.workspaces.is_empty());
}

#[tokio::test]
async fn typed_errors_come_back_as_the_same_variants() {
    let runner = connect(Arc::default(), false).await;
    let req = claim_req("typed");
    runner.claim(&req).await.unwrap();
    let mut changed = req.clone();
    changed.launch.size = "8x32".parse().unwrap();
    assert!(matches!(
        runner.claim(&changed).await,
        Err(SandboxError::Conflict(_))
    ));
    let machine = runner.claim(&req).await.unwrap();
    let missing: WorkspaceId = "harness-ws-never-created".parse().unwrap();
    assert!(matches!(
        runner.attach(&machine, &missing).await,
        Err(SandboxError::NotFound {
            kind: "workspace",
            ..
        })
    ));
}

#[tokio::test]
async fn probes_work_only_when_asked_for_and_the_handle_can_make_a_fresh_instance() {
    let state = Arc::new(FakeState::default());
    let without = connect(Arc::clone(&state), false).await;
    assert!(!without.has_probes());
    assert!(matches!(
        without.restore_channel_images().await,
        Err(SandboxError::Unsupported(_))
    ));
    assert!(matches!(
        without.fresh_instance().await,
        Err(SandboxError::Unsupported(_))
    ));

    let with = connect(state, true).await;
    assert!(with.has_probes());
    let machine = with.claim(&claim_req("probe")).await.unwrap();
    let ws = with
        .create_workspace(&workspace_req("probe", &machine))
        .await
        .unwrap();
    let machine = with.attach(&machine, &ws.id).await.unwrap();
    with.write_data_file(&machine, "workspace/a.txt", b"\x00\xffbytes")
        .await
        .unwrap();
    assert_eq!(
        with.read_data_file(&machine, "workspace/a.txt")
            .await
            .unwrap()
            .as_deref(),
        Some(b"\x00\xffbytes".as_slice())
    );
    assert!(
        with.workspace_files(&ws.id)
            .await
            .unwrap()
            .contains_key("workspace/a.txt")
    );
    let published = with
        .publish_channel_image(ImageChannel::Canary)
        .await
        .unwrap();
    with.restore_channel_images().await.unwrap();
    let next = with.claim(&claim_req("after-restore")).await.unwrap();
    assert_ne!(next.image, published);

    let second = with.fresh_instance().await.unwrap();
    assert_eq!(second.instance(), Some(1));
    // Same backend state, so the idempotent claim returns the same machine.
    assert_eq!(second.claim(&claim_req("probe")).await.unwrap().id, {
        // `machine` was attached; compare identity only.
        machine.id.clone()
    });
}

#[tokio::test]
async fn a_version_the_host_did_not_offer_is_refused() {
    let (mut raw, (reader, writer)) = pair();
    let connecting = tokio::spawn(ProcessRunner::connect_io(reader, writer, config()));
    let init = raw.recv().await;
    raw.send(json!({"jsonrpc": "2.0", "id": init["id"], "result": {
        "protocol_version": 7, "name": "odd", "version": "0",
        "capabilities": FakeProvider::default().capabilities(),
    }}))
    .await;
    let result = connecting.await.unwrap();
    assert!(matches!(result, Err(SandboxError::PlaneUnavailable(_))));
}

#[tokio::test]
async fn a_server_that_refuses_the_version_is_a_readable_error() {
    let (mut raw, (reader, writer)) = pair();
    let connecting = tokio::spawn(ProcessRunner::connect_io(reader, writer, config()));
    let init = raw.recv().await;
    raw.send(json!({"jsonrpc": "2.0", "id": init["id"], "error": {
        "code": -32001, "message": "unsupported protocol version", "data": {"supported": [2]}}}))
        .await;
    match connecting.await.unwrap() {
        Err(SandboxError::PlaneUnavailable(text)) => {
            assert!(text.contains('2'), "{text}");
            assert!(!text.contains('\n'));
        }
        other => panic!("unexpected: {:?}", other.err()),
    }
}

#[tokio::test]
async fn a_server_that_never_answers_initialize_times_out() {
    let (_raw, (reader, writer)) = pair();
    let result = ProcessRunner::connect_io(
        reader,
        writer,
        config().request_timeout(Duration::from_millis(200)),
    )
    .await;
    assert!(matches!(result, Err(SandboxError::Timeout(_))));
}

#[tokio::test]
async fn a_call_that_is_never_answered_times_out() {
    let (_raw, runner) = scripted(1).await;
    let runner = runner.with_request_timeout(Duration::from_millis(200));
    let result = runner.inventory().await;
    assert!(matches!(result, Err(SandboxError::Timeout(_))));
}

#[tokio::test]
async fn a_server_that_dies_mid_call_is_plane_unavailable_and_closed_resolves() {
    let (mut raw, runner) = scripted(1).await;
    let pending = {
        let runner = runner.clone();
        tokio::spawn(async move { runner.inventory().await })
    };
    let request = raw.recv().await;
    assert_eq!(request["method"], "inventory");
    drop(raw);
    let result = tokio::time::timeout(WAIT, pending).await.unwrap().unwrap();
    assert!(matches!(result, Err(SandboxError::PlaneUnavailable(_))));
    tokio::time::timeout(WAIT, runner.closed())
        .await
        .expect("closed() must resolve");
    assert!(matches!(
        runner.inventory().await,
        Err(SandboxError::PlaneUnavailable(_))
    ));
}

#[tokio::test]
async fn a_response_for_an_unknown_id_is_ignored() {
    let (mut raw, runner) = scripted(1).await;
    let call = {
        let runner = runner.clone();
        tokio::spawn(async move { runner.inventory().await })
    };
    let request = raw.recv().await;
    raw.send(json!({"jsonrpc": "2.0", "id": 99_999, "result": null}))
        .await;
    raw.send(json!({"jsonrpc": "2.0", "id": request["id"], "result":
        {"machines": [], "workspaces": [], "snapshots": []}}))
        .await;
    let inventory = tokio::time::timeout(WAIT, call)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(inventory.machines.is_empty());
}

#[tokio::test]
async fn a_malformed_result_is_a_backend_error_not_a_panic() {
    let (mut raw, runner) = scripted(1).await;
    let call = {
        let runner = runner.clone();
        tokio::spawn(async move { runner.inventory().await })
    };
    let request = raw.recv().await;
    raw.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": {"machines": 5}}))
        .await;
    let result = tokio::time::timeout(WAIT, call).await.unwrap().unwrap();
    assert!(matches!(result, Err(SandboxError::Backend(_))));
}

async fn open_session(
    raw: &mut Raw,
    runner: &ProcessRunner,
) -> (wrapt_runner_api::GuestSession, String) {
    let machine = FakeProvider::default()
        .claim(&claim_req("session"))
        .await
        .unwrap();
    let opening = {
        let runner = runner.clone();
        tokio::spawn(async move { runner.open(&machine).await })
    };
    let request = raw.recv().await;
    assert_eq!(request["method"], "guest.open");
    raw.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": {"session": "s-7"}}))
        .await;
    // A line sent in the same burst as the answer must not be lost.
    raw.notify("guest.line", json!({"session": "s-7", "line": "first"}))
        .await;
    let session = opening.await.unwrap().unwrap();
    (session, "s-7".into())
}

#[tokio::test]
async fn the_host_side_of_a_session_delivers_lines_in_order_and_closes_on_guest_close() {
    let (mut raw, runner) = scripted(1).await;
    let (mut session, id) = open_session(&mut raw, &runner).await;
    raw.notify("guest.line", json!({"session": id, "line": "second"}))
        .await;
    raw.notify("guest.line", json!({"session": id, "line": "third"}))
        .await;
    raw.notify("guest.close", json!({"session": id})).await;
    let mut seen = Vec::new();
    while let Some(line) = tokio::time::timeout(WAIT, session.rx.recv()).await.unwrap() {
        seen.push(line);
    }
    assert_eq!(seen, ["first", "second", "third"]);

    // Outgoing lines are framed as notifications too.
    let (session, id) = open_session(&mut raw, &runner).await;
    session.tx.send("hello".into()).await.unwrap();
    let frame = raw.recv().await;
    assert_eq!(frame["method"], "guest.line");
    assert_eq!(frame["params"], json!({"session": id, "line": "hello"}));
}

#[tokio::test]
async fn dropping_every_tx_sends_eof_and_dropping_the_session_sends_close() {
    let (mut raw, runner) = scripted(1).await;
    let (session, id) = open_session(&mut raw, &runner).await;
    let wrapt_runner_api::GuestSession { tx, rx } = session;
    tx.send("last".into()).await.unwrap();
    drop(tx);
    assert_eq!(raw.recv().await["params"]["line"], "last");
    let eof = raw.recv().await;
    assert_eq!(eof["method"], "guest.eof");
    assert_eq!(eof["params"], json!({"session": id}));
    drop(rx);
    let close = raw.recv().await;
    assert_eq!(close["method"], "guest.close");
    assert_eq!(close["params"], json!({"session": id}));

    // Dropping the whole session at once closes it, too.
    let (session, id) = open_session(&mut raw, &runner).await;
    drop(session);
    // Either `guest.eof` then `guest.close`, or `guest.close` alone.
    let mut methods = Vec::new();
    for _ in 0..2 {
        let frame = raw.recv().await;
        assert_eq!(frame["params"]["session"], json!(id));
        let method = frame["method"].as_str().unwrap().to_owned();
        methods.push(method.clone());
        if method == "guest.close" {
            break;
        }
    }
    assert_eq!(
        methods.last().map(String::as_str),
        Some("guest.close"),
        "{methods:?}"
    );
}

#[tokio::test]
async fn a_relay_over_the_real_server_works_end_to_end() {
    let state = Arc::new(FakeState::default());
    let runner = connect(Arc::clone(&state), false).await;
    let machine = runner.claim(&claim_req("e2e")).await.unwrap();
    let ws = runner
        .create_workspace(&workspace_req("e2e", &machine))
        .await
        .unwrap();
    let machine = runner.attach(&machine, &ws.id).await.unwrap();
    let mut guest = FakeProvider::with_state(state).guest(&machine.id).unwrap();

    let mut session = runner.open(&machine).await.unwrap();
    session.tx.send("ping".into()).await.unwrap();
    let mut seen = vec![0u8; 5];
    tokio::time::timeout(WAIT, guest.stdin.read_exact(&mut seen))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seen, b"ping\n");
    guest
        .stdout
        .send(Ok(b"pong\nagain\n".to_vec()))
        .await
        .unwrap();
    assert_eq!(session.rx.recv().await.as_deref(), Some("pong"));
    assert_eq!(session.rx.recv().await.as_deref(), Some("again"));

    // Half-close: the guest sees EOF, still answers, and the session then ends.
    let wrapt_runner_api::GuestSession { tx, mut rx } = session;
    drop(tx);
    let mut rest = Vec::new();
    tokio::time::timeout(WAIT, guest.stdin.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    guest.stdout.send(Ok(b"bye\n".to_vec())).await.unwrap();
    assert_eq!(rx.recv().await.as_deref(), Some("bye"));
    drop(guest);
    assert_eq!(
        tokio::time::timeout(WAIT, rx.recv()).await.unwrap(),
        None::<String>
    );
    let _ = Value::Null;
    let _ = tokio::io::sink().shutdown().await;
}

/// Opens a session on a scripted peer. `before_answer` is what the peer sends ahead of its
/// `guest.open` answer; the session id is `s1`.
async fn open_scripted(
    raw: &mut Raw,
    runner: &ProcessRunner,
    before_answer: Vec<Value>,
) -> GuestSession {
    let machine = FakeProvider::default()
        .claim(&claim_req("relay"))
        .await
        .unwrap();
    let opening = {
        let runner = runner.clone();
        tokio::spawn(async move { runner.open(&machine).await })
    };
    let request = raw.recv().await;
    assert_eq!(request["method"], "guest.open");
    for frame in before_answer {
        raw.send(frame).await;
    }
    raw.send(json!({"jsonrpc": "2.0", "id": request["id"], "result": {"session": "s1"}}))
        .await;
    opening.await.unwrap().unwrap()
}

fn guest_line(line: &str) -> Value {
    json!({"jsonrpc": "2.0", "method": "guest.line", "params": {"session": "s1", "line": line}})
}

#[tokio::test]
async fn lines_that_outrun_the_open_answer_are_not_lost() {
    let (mut raw, runner) = scripted(1).await;
    let mut session = open_scripted(
        &mut raw,
        &runner,
        vec![
            guest_line("early-1"),
            guest_line("early-2"),
            json!({"jsonrpc": "2.0", "method": "guest.close", "params": {"session": "s1"}}),
        ],
    )
    .await;
    for expected in ["early-1", "early-2"] {
        let line = tokio::time::timeout(WAIT, session.rx.recv()).await.unwrap();
        assert_eq!(line.as_deref(), Some(expected));
    }
    let end = tokio::time::timeout(WAIT, session.rx.recv()).await.unwrap();
    assert_eq!(end, None);
}

#[tokio::test]
async fn a_burst_larger_than_the_queue_survives_a_paused_consumer() {
    let (mut raw, runner) = scripted(1).await;
    let mut session = open_scripted(&mut raw, &runner, Vec::new()).await;
    // The consumer is not reading while the runner sends far more than any queue holds.
    for n in 0..1500 {
        raw.send(guest_line(&format!("burst-{n}"))).await;
    }
    raw.send(json!({"jsonrpc": "2.0", "method": "guest.close", "params": {"session": "s1"}}))
        .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    for n in 0..1500 {
        let line = tokio::time::timeout(WAIT, session.rx.recv())
            .await
            .unwrap_or_else(|_| panic!("timed out before line {n}"));
        assert_eq!(line, Some(format!("burst-{n}")), "line {n}");
    }
    let end = tokio::time::timeout(WAIT, session.rx.recv()).await.unwrap();
    assert_eq!(end, None);
}

#[tokio::test]
async fn an_oversized_outgoing_line_closes_the_session_both_ways() {
    let (mut raw, runner) = scripted(1).await;
    let mut session = open_scripted(&mut raw, &runner, Vec::new()).await;
    let too_long = "x".repeat(wrapt_runner_api::MAX_LINE_BYTES + 1);
    session.tx.send(too_long).await.unwrap();
    // The remote session is told to close.
    let close = raw.recv().await;
    assert_eq!(close["method"], "guest.close", "{close}");
    assert_eq!(close["params"]["session"], "s1");
    // Both local channels end: nothing more can be sent, and the receiver is closed.
    let end = tokio::time::timeout(WAIT, session.rx.recv()).await.unwrap();
    assert_eq!(end, None);
    tokio::time::timeout(WAIT, session.tx.closed())
        .await
        .unwrap();
}
