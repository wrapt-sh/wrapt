//! The `runner.v1` stdio server (`serve_io`) driven with raw JSON lines.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::{io, sync::Arc, time::Duration};

use common::*;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::Notify,
    task::JoinHandle,
};
use wrapt_runner_api::{
    ConformanceProbes, GuestLink, GuestSession, Runner,
    protocol::{InitializeParams, MAX_FRAME_BYTES},
    provider::*,
};
use wrapt_runner_sdk::{
    FakeProvider, FakeState,
    serve::{ServeOptions, serve_io},
};

/// Delegates to the fake; claims whose token starts with `gate-a` wait until a claim whose
/// token starts with `gate-b` has finished, and claims starting with `slow` take 150 ms.
struct Gated {
    inner: FakeProvider,
    gate: Arc<Notify>,
    /// When set, `open` answers with a guest that already said these lines and then ended.
    scripted: Option<Vec<String>>,
}

#[async_trait::async_trait]
impl SandboxProvider for Gated {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        let token = req.token.as_str();
        if token.contains("gate-a") {
            self.gate.notified().await;
        }
        if token.contains("slow") {
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
        let machine = self.inner.claim(req).await;
        if token.contains("gate-b") {
            self.gate.notify_one();
        }
        machine
    }
    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        self.inner.create_workspace(req).await
    }
    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        self.inner.attach(m, ws).await
    }
    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.inner.detach(m, ws).await
    }
    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        self.inner.terminate(m).await
    }
    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        self.inner.snapshot(ws, token).await
    }
    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.inner.delete_workspace(ws).await
    }
    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        self.inner.delete_snapshot(s).await
    }
    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        self.inner.inventory().await
    }
    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.inner.put_runtime_file(m, f).await
    }
    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.inner.remove_runtime_files(m, paths).await
    }
}

#[async_trait::async_trait]
impl GuestLink for Gated {
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError> {
        if let Some(lines) = &self.scripted {
            let (tx, _outgoing) = tokio::sync::mpsc::channel(16);
            let (incoming, rx) = tokio::sync::mpsc::channel(lines.len().max(1));
            for line in lines {
                incoming.try_send(line.clone()).unwrap();
            }
            return Ok(GuestSession { tx, rx });
        }
        self.inner.open(machine).await
    }
}

impl Runner for Gated {
    fn probes(&self) -> Option<&dyn ConformanceProbes> {
        Some(&self.inner)
    }
}

type Serving = JoinHandle<io::Result<()>>;

fn start_with(state: Arc<FakeState>, options: ServeOptions) -> (Raw, Serving) {
    start_scripted(state, options, None)
}

fn start_scripted(
    state: Arc<FakeState>,
    options: ServeOptions,
    scripted: Option<Vec<String>>,
) -> (Raw, Serving) {
    let (raw, (reader, writer)) = pair();
    let gate = Arc::new(Notify::new());
    let factory = move |_: &InitializeParams| {
        Ok(Gated {
            inner: FakeProvider::with_state(Arc::clone(&state)),
            gate: Arc::clone(&gate),
            scripted: scripted.clone(),
        })
    };
    let serving = tokio::spawn(serve_io(factory, reader, writer, options));
    (raw, serving)
}

fn start() -> (Raw, Serving) {
    start_with(Arc::default(), ServeOptions::default())
}

async fn ended(serving: Serving) -> io::Result<()> {
    tokio::time::timeout(WAIT, serving)
        .await
        .expect("serve_io did not end")
        .unwrap()
}

#[tokio::test]
async fn initialize_returns_the_runners_capabilities() {
    let (mut raw, _serving) = start();
    let frame = raw.initialize(&[1], false).await;
    let result = &frame["result"];
    assert_eq!(result["protocol_version"], 1);
    assert_eq!(result["capabilities"]["provider"], "fake");
    assert_eq!(result["conformance"], false);
    assert!(result["name"].is_string() && result["version"].is_string());
}

#[tokio::test]
async fn requests_before_initialize_are_refused() {
    let (mut raw, _serving) = start();
    let frame = raw.call("capabilities", json!({})).await;
    assert_eq!(frame["error"]["code"], -32002);
}

#[tokio::test]
async fn a_second_initialize_is_refused() {
    let (mut raw, _serving) = start();
    raw.initialize(&[1], false).await;
    let frame = raw.initialize(&[1], false).await;
    assert_eq!(frame["error"]["code"], -32003);
}

#[tokio::test]
async fn unsupported_versions_are_refused_and_common_ones_negotiated() {
    let (mut raw, _serving) = start();
    let frame = raw.initialize(&[2], false).await;
    assert_eq!(frame["error"]["code"], -32001);
    assert_eq!(frame["error"]["data"]["supported"], json!([1]));
    // A refused initialize does not initialize: the next one may succeed.
    let frame = raw.initialize(&[2, 1], false).await;
    assert_eq!(frame["result"]["protocol_version"], 1);
}

#[tokio::test]
async fn the_highest_common_version_wins_when_options_override_the_supported_ones() {
    let options = ServeOptions {
        supported_versions: vec![1, 2],
        ..ServeOptions::default()
    };
    let (mut raw, _serving) = start_with(Arc::default(), options);
    let frame = raw.initialize(&[1, 2, 3], false).await;
    assert_eq!(frame["result"]["protocol_version"], 2);
}

#[tokio::test]
async fn unknown_methods_and_bad_params_have_protocol_codes() {
    let (mut raw, _serving) = start();
    raw.initialize(&[1], false).await;
    let frame = raw.call("no_such_method", json!({})).await;
    assert_eq!(frame["error"]["code"], -32601);
    let frame = raw.call("claim", json!({"req": 7})).await;
    assert_eq!(frame["error"]["code"], -32602);
    let frame = raw.call("claim", json!({"req": 7, "instance": 9})).await;
    assert_eq!(frame["error"]["code"], -32602);
}

#[tokio::test]
async fn a_malformed_line_gets_a_parse_error_and_ends_the_server() {
    let (mut raw, serving) = start();
    raw.send_raw(b"this is not json\n").await;
    let frame = raw.recv().await;
    assert_eq!(frame["error"]["code"], -32700);
    assert_eq!(frame["id"], Value::Null);
    let _ = ended(serving).await;
    assert!(raw.next().await.is_none());
}

#[tokio::test]
async fn a_batch_is_an_invalid_request() {
    let (mut raw, serving) = start();
    raw.send_raw(b"[{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"capabilities\"}]\n")
        .await;
    assert_eq!(raw.recv().await["error"]["code"], -32600);
    let _ = ended(serving).await;
}

#[tokio::test]
async fn an_oversized_line_ends_the_server() {
    let (mut raw, serving) = start();
    let big = vec![b'a'; MAX_FRAME_BYTES + 1];
    raw.send_raw(&big).await;
    let frame = raw.recv().await;
    assert_eq!(frame["error"]["code"], -32600);
    let _ = ended(serving).await;
}

#[tokio::test]
async fn end_of_input_ends_the_server_after_in_flight_requests_finish() {
    let (mut raw, serving) = start();
    raw.initialize(&[1], false).await;
    let req = claim_req("slow-one");
    let id = raw
        .request("claim", json!({"req": serde_json::to_value(req).unwrap()}))
        .await;
    raw.close_input().await;
    let frame = raw.recv().await;
    assert_eq!(frame["id"], json!(id));
    assert!(frame["result"]["id"].is_string(), "{frame}");
    ended(serving).await.unwrap();
    assert!(raw.next().await.is_none());
}

#[tokio::test]
async fn requests_run_concurrently() {
    let (mut raw, _serving) = start();
    raw.initialize(&[1], false).await;
    // gate-a waits for gate-b, so an answer for b arriving first proves concurrency.
    let a = raw
        .request(
            "claim",
            json!({"req": serde_json::to_value(claim_req("gate-a")).unwrap()}),
        )
        .await;
    let b = raw
        .request(
            "claim",
            json!({"req": serde_json::to_value(claim_req("gate-b")).unwrap()}),
        )
        .await;
    let first = raw.recv().await;
    let second = raw.recv().await;
    assert_eq!(first["id"], json!(b), "{first}");
    assert_eq!(second["id"], json!(a), "{second}");
    assert!(first["result"].is_object() && second["result"].is_object());
}

#[tokio::test]
async fn typed_errors_carry_their_code_and_data() {
    let (mut raw, _serving) = start();
    raw.initialize(&[1], false).await;
    let missing = "harness-ws-never-created";
    let frame = raw
        .call("attach", {
            let machine = FakeProvider::default()
                .claim(&claim_req("typed"))
                .await
                .unwrap();
            json!({"m": machine, "ws": missing})
        })
        .await;
    assert_eq!(frame["error"]["code"], -32011);
    assert_eq!(frame["error"]["data"]["kind"], "machine");
}

#[tokio::test]
async fn conformance_methods_are_served_only_when_asked_for() {
    let (mut raw, _serving) = start();
    raw.initialize(&[1], false).await;
    for method in [
        "conformance.workspace_files",
        "conformance.restore_channel_images",
        "conformance.new_instance",
    ] {
        let frame = raw.call(method, json!({})).await;
        assert_eq!(frame["error"]["code"], -32601, "{method}");
    }

    let (mut raw, _serving) = start();
    let frame = raw.initialize(&[1], true).await;
    assert_eq!(frame["result"]["conformance"], true);
    let frame = raw
        .call(
            "conformance.workspace_files",
            json!({"ws": "harness-ws-unknown"}),
        )
        .await;
    assert_eq!(frame["error"]["code"], -32011, "{frame}");
    let frame = raw
        .call("conformance.restore_channel_images", json!({}))
        .await;
    assert!(
        frame["result"].is_null() && frame.get("error").is_none(),
        "{frame}"
    );
}

#[tokio::test]
async fn new_instance_calls_the_factory_again_and_tags_route_to_it() {
    let calls = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let counter = Arc::clone(&calls);
    let (mut raw, (reader, writer)) = {
        let (raw, io) = pair();
        (raw, io)
    };
    let factory = move |_: &InitializeParams| {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Each instance has its own state, like a runner with instance-local memory.
        Ok(FakeProvider::default())
    };
    let _serving = tokio::spawn(serve_io(factory, reader, writer, ServeOptions::default()));
    raw.initialize(&[1], true).await;
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    let frame = raw.call("conformance.new_instance", json!({})).await;
    assert_eq!(frame["result"]["instance"], 1, "{frame}");
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);

    // Instance 1 has its own state: the same token with other arguments conflicts on
    // instance 0 (it saw the first claim) and succeeds on instance 1 (it did not).
    let req = serde_json::to_value(claim_req("routed")).unwrap();
    let mut other = req.clone();
    other["launch"]["size"] = json!("8x32");
    assert!(raw.call("claim", json!({"req": req})).await["result"].is_object());
    let conflict = raw.call("claim", json!({"req": other})).await;
    assert_eq!(conflict["error"]["code"], -32012, "{conflict}");
    let on_one = raw
        .call("claim", json!({"req": other, "instance": 1}))
        .await;
    assert!(on_one["result"].is_object(), "{on_one}");
    let conflict = raw.call("claim", json!({"req": req, "instance": 0})).await;
    assert!(conflict["result"].is_object(), "{conflict}");
    let unknown = raw.call("claim", json!({"req": req, "instance": 5})).await;
    assert_eq!(unknown["error"]["code"], -32602);
}

/// Claims, creates a workspace and attaches in-process so the relay has a running machine.
async fn running_machine(state: &Arc<FakeState>) -> (FakeProvider, Machine) {
    let provider = FakeProvider::with_state(Arc::clone(state));
    let machine = provider.claim(&claim_req("relay")).await.unwrap();
    let ws = provider
        .create_workspace(&workspace_req("relay", &machine))
        .await
        .unwrap();
    let machine = provider.attach(&machine, &ws.id).await.unwrap();
    (provider, machine)
}

#[tokio::test]
async fn the_relay_forwards_lines_and_half_close_keeps_output_flowing() {
    let state = Arc::new(FakeState::default());
    let (provider, machine) = running_machine(&state).await;
    let mut guest = provider.guest(&machine.id).unwrap();
    let (mut raw, _serving) = start_with(Arc::clone(&state), ServeOptions::default());
    raw.initialize(&[1], false).await;

    let opened = raw.call("guest.open", json!({"machine": machine})).await;
    let session = opened["result"]["session"].as_str().unwrap().to_owned();

    // Host to guest.
    raw.notify("guest.line", json!({"session": session, "line": "ping"}))
        .await;
    let mut seen = vec![0u8; 5];
    tokio::time::timeout(WAIT, guest.stdin.read_exact(&mut seen))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(seen, b"ping\n");

    // Guest to host, in order.
    guest.stdout.send(Ok(b"one\ntwo\n".to_vec())).await.unwrap();
    let first = raw.recv().await;
    let second = raw.recv().await;
    assert_eq!(first["method"], "guest.line");
    assert_eq!(first["params"], json!({"session": session, "line": "one"}));
    assert_eq!(second["params"], json!({"session": session, "line": "two"}));

    // Half-close: the guest sees EOF on stdin and can still answer.
    raw.notify("guest.eof", json!({"session": session})).await;
    let mut rest = Vec::new();
    tokio::time::timeout(WAIT, guest.stdin.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    assert!(rest.is_empty());
    guest.stdout.send(Ok(b"final\n".to_vec())).await.unwrap();
    let last = raw.recv().await;
    assert_eq!(last["params"], json!({"session": session, "line": "final"}));

    // Guest EOF closes the session.
    drop(guest);
    let closed = raw.recv().await;
    assert_eq!(closed["method"], "guest.close");
    assert_eq!(closed["params"], json!({"session": session}));
}

#[tokio::test]
async fn a_host_close_ends_the_guest_session_completely() {
    let state = Arc::new(FakeState::default());
    let (provider, machine) = running_machine(&state).await;
    let mut guest = provider.guest(&machine.id).unwrap();
    let (mut raw, _serving) = start_with(Arc::clone(&state), ServeOptions::default());
    raw.initialize(&[1], false).await;
    let opened = raw.call("guest.open", json!({"machine": machine})).await;
    let session = opened["result"]["session"].as_str().unwrap().to_owned();

    raw.notify("guest.close", json!({"session": session})).await;
    let mut rest = Vec::new();
    tokio::time::timeout(WAIT, guest.stdin.read_to_end(&mut rest))
        .await
        .unwrap()
        .unwrap();
    // The session is gone: further lines for it are ignored, and the server still answers.
    raw.notify("guest.line", json!({"session": session, "line": "late"}))
        .await;
    let frame = raw.call("capabilities", json!({})).await;
    assert_eq!(frame["result"]["provider"], "fake");
    let _ = guest.stdout.send(Ok(b"unseen\n".to_vec())).await;
}

#[tokio::test]
async fn guest_open_without_a_scripted_guest_is_a_typed_error() {
    let (mut raw, _serving) = start();
    raw.initialize(&[1], false).await;
    let machine = FakeProvider::default()
        .claim(&claim_req("noguest"))
        .await
        .unwrap();
    let frame = raw.call("guest.open", json!({"machine": machine})).await;
    assert!(
        frame["error"]["code"].as_i64().unwrap() <= -32010,
        "{frame}"
    );
    drop(raw.writer.shutdown().await);
}

#[tokio::test]
async fn a_request_pipelined_before_initialize_is_refused() {
    let (mut raw, _serving) = start();
    let mut both = Vec::new();
    both.extend_from_slice(
        json!({"jsonrpc": "2.0", "id": 1, "method": "capabilities", "params": {}})
            .to_string()
            .as_bytes(),
    );
    both.push(b'\n');
    both.extend_from_slice(
        json!({"jsonrpc": "2.0", "id": 2, "method": "initialize",
            "params": {"protocol_versions": [1], "profile": "test"}})
        .to_string()
        .as_bytes(),
    );
    both.push(b'\n');
    raw.send_raw(&both).await;
    let mut seen = std::collections::HashMap::new();
    for _ in 0..2 {
        let frame = raw.recv().await;
        seen.insert(frame["id"].as_i64().unwrap(), frame);
    }
    assert_eq!(seen[&1]["error"]["code"], -32002, "{}", seen[&1]);
    assert!(seen[&2]["result"].is_object());
}

/// One open against a guest that already spoke; the answer must be the first frame.
async fn open_answer_comes_first(machine: &Machine, round: usize) {
    // Immediate output then immediate end, and immediate end alone.
    let lines: Vec<String> = if round.is_multiple_of(2) {
        (0..20).map(|n| format!("line-{n}")).collect()
    } else {
        Vec::new()
    };
    let (mut raw, _serving) =
        start_scripted(Arc::default(), ServeOptions::default(), Some(lines.clone()));
    raw.initialize(&[1], false).await;
    let id = raw.request("guest.open", json!({"machine": machine})).await;
    let answer = raw.recv().await;
    assert_eq!(answer["id"], json!(id), "round {round}: {answer}");
    let session = answer["result"]["session"].as_str().unwrap().to_owned();
    for line in &lines {
        let frame = raw.recv().await;
        assert_eq!(frame["method"], "guest.line", "round {round}: {frame}");
        assert_eq!(frame["params"], json!({"session": session, "line": line}));
    }
    let closed = raw.recv().await;
    assert_eq!(closed["method"], "guest.close", "round {round}: {closed}");
    assert_eq!(closed["params"], json!({"session": session}));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_open_answer_precedes_the_guests_first_output() {
    let machine = FakeProvider::default()
        .claim(&claim_req("early"))
        .await
        .unwrap();
    let mut workers = Vec::new();
    for worker in 0..16 {
        let machine = machine.clone();
        workers.push(tokio::spawn(async move {
            for round in 0..300 {
                open_answer_comes_first(&machine, round + worker).await;
            }
        }));
    }
    for worker in workers {
        worker.await.unwrap();
    }
}

#[tokio::test]
async fn a_blocked_guest_input_does_not_stall_close_or_other_requests() {
    let state = Arc::new(FakeState::default());
    let (provider, machine) = running_machine(&state).await;
    // The guest never reads its stdin, so delivering input to it blocks.
    let mut guest = provider.guest(&machine.id).unwrap();
    let (mut raw, _serving) = start_with(Arc::clone(&state), ServeOptions::default());
    raw.initialize(&[1], false).await;
    let opened = raw.call("guest.open", json!({"machine": machine})).await;
    let session = opened["result"]["session"].as_str().unwrap().to_owned();

    let big = "x".repeat(16 * 1024);
    for _ in 0..40 {
        raw.notify("guest.line", json!({"session": session, "line": big}))
            .await;
    }
    // Other requests still complete while that input is stuck.
    let id = raw.request("capabilities", json!({})).await;
    let frame = tokio::time::timeout(Duration::from_secs(3), raw.next())
        .await
        .expect("the reader is stalled behind the blocked guest input")
        .unwrap();
    assert_eq!(frame["id"], json!(id), "{frame}");

    // And closing the session ends it: the guest sees the end of its input.
    raw.notify("guest.close", json!({"session": session})).await;
    let mut sink = Vec::new();
    tokio::time::timeout(Duration::from_secs(3), guest.stdin.read_to_end(&mut sink))
        .await
        .expect("guest.close did not end the session")
        .unwrap();
    let id = raw.request("capabilities", json!({})).await;
    let frame = raw.recv().await;
    assert_eq!(frame["id"], json!(id), "{frame}");
}
