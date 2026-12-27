//! G4a's agent service can run without tmux, a certificate or a control plane.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::common;

use common::{Peer, event, fixture, settings, temp};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use wrapt_threadd::{
    State,
    agent::Service,
    protocol,
    socket::{LineReader, MAX_LINE_BYTES},
};

#[tokio::test]
async fn line_codec_valid_unknown_bad_json_and_oversize() {
    let data = b"{\"t\":\"ping\"}\n{\"t\":\"future\",\"secret\":\"fictional\"}\nnot-json\n{\"t\":\"ping\"}\n";
    let mut reader = LineReader::new(BufReader::new(&data[..]));
    assert!(matches!(
        protocol::decode_control(&reader.next_line().await.unwrap().unwrap()).unwrap(),
        protocol::ControlMessage::Ping
    ));
    assert!(
        matches!(protocol::decode_control(&reader.next_line().await.unwrap().unwrap()).unwrap(), protocol::ControlMessage::Unknown(t) if t == "future")
    );
    assert!(protocol::decode_control(&reader.next_line().await.unwrap().unwrap()).is_err());
    assert!(matches!(
        protocol::decode_control(&reader.next_line().await.unwrap().unwrap()).unwrap(),
        protocol::ControlMessage::Ping
    ));
    assert!(reader.next_line().await.unwrap().is_none());
    let mut bytes = vec![b' '; MAX_LINE_BYTES];
    bytes.push(b'\n');
    let mut reader = LineReader::new(BufReader::new(bytes.as_slice()));
    assert_eq!(
        reader.next_line().await.unwrap().unwrap().len(),
        MAX_LINE_BYTES
    );
    bytes.insert(0, b' ');
    let mut reader = LineReader::new(BufReader::new(bytes.as_slice()));
    assert_eq!(
        reader.next_line().await.unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
}

#[test]
fn core_fixture_deserialization() {
    let b: protocol::ThreadBinding = serde_json::from_value(fixture("thread_binding")).unwrap();
    assert_eq!(b.generation, 3);
    assert_eq!(b.owner.display_name, "Maya Example");
    assert_eq!(b.owner.git_email, "maya@wrapt.example");
    assert_eq!(b.repos[0].base_branch, "main");
    assert_eq!(b.seat.unwrap().fence, 41);
    for v in fixture("driver_commands")["commands"].as_array().unwrap() {
        let c: protocol::DriverCommand = serde_json::from_value(v.clone()).unwrap();
        assert_eq!(serde_json::to_value(c).unwrap(), *v);
    }
    let ack: protocol::DriverCommandAck =
        serde_json::from_value(fixture("driver_command_ack")).unwrap();
    assert_eq!(ack.generation, 3);
    assert_eq!(ack.result.outcome, protocol::CommandOutcome::Ok);
    let a: protocol::EventBatchAck = serde_json::from_value(fixture("event_batch_ack")).unwrap();
    assert_eq!(a.assigned[0].seq, Some(1042));
    assert_eq!(a.assigned[1].seq, None);
    // These are forwarded intact, with no locally re-created core event/secret DTO.
    for (t, field, name) in [
        ("events", "events", "event_batch"),
        ("steps", "steps", "step_report"),
        ("repo_config", "repos", "repo_config"),
    ] {
        let mut v = fixture(name);
        v["t"] = t.into();
        assert!(v[field].is_array());
        assert_eq!(
            serde_json::from_slice::<Value>(&serde_json::to_vec(&v).unwrap()).unwrap(),
            v
        );
    }
    let seat = json!({"t":"seat","delivery":fixture("seat_delivery")});
    assert!(matches!(
        protocol::decode_control(&serde_json::to_vec(&seat).unwrap()).unwrap(),
        protocol::ControlMessage::Seat { .. }
    ));
    let mut credentials = fixture("sandbox_credentials");
    credentials["t"] = "credentials".into();
    assert!(matches!(
        protocol::decode_control(&serde_json::to_vec(&credentials).unwrap()).unwrap(),
        protocol::ControlMessage::Credentials { .. }
    ));
}

#[tokio::test]
async fn relay_generation_fence_binding_and_files() {
    use std::os::unix::fs::PermissionsExt;
    let dir = temp();
    let cfg = settings(dir.path());
    let service = Service::start(cfg.clone(), State::default()).await.unwrap();
    for (name, mode) in [("control.sock", 0o600), ("threadd.sock", 0o660)] {
        assert_eq!(
            std::fs::metadata(cfg.run_dir.join(name))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            mode
        );
    }
    let mut peer = Peer::connect(&cfg).await;
    let hello = peer.next().await;
    assert_eq!(hello["t"], "hello");
    assert!(hello.get("generation").is_none());
    assert!(uuid::Uuid::parse_str(hello["boot_id"].as_str().unwrap()).is_ok());
    peer.send(json!({"t":"hello_ack","generation":90})).await;
    peer.bind(3).await;
    assert_eq!(service.handle.generation(), Some(3));
    peer.bind(2).await;
    assert_eq!(service.handle.generation(), Some(3));
    peer.bind(4).await;
    assert_eq!(service.handle.generation(), Some(4));
    let mut raw = fixture("thread_binding");
    raw["generation"] = 4.into();
    raw["access_TOKEN"] = "fictional".into();
    raw["nested"] =
        json!({"SecretValue":"fictional","keep":[{"passWORD":"fictional","visible":1}]});
    peer.send(json!({"t":"binding","binding":raw,"repo_urls":{}}))
        .await;
    peer.send(json!({"t":"ping"})).await;
    peer.kind("pong").await;
    let saved: Value = serde_json::from_slice(&std::fs::read(&cfg.thread_json).unwrap()).unwrap();
    assert!(saved.get("access_TOKEN").is_none());
    assert_eq!(saved["nested"], json!({"keep":[{"visible":1}]}));
    assert_eq!(
        std::fs::metadata(&cfg.thread_json)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o644
    );
    for (key, expected) in [
        ("user.name", "Maya Example"),
        ("user.email", "maya@wrapt.example"),
    ] {
        let output = std::process::Command::new("git")
            .arg("config")
            .arg("--file")
            .arg(cfg.data_root.join("home/.gitconfig"))
            .arg("--get")
            .arg(key)
            .output()
            .unwrap();
        assert!(output.status.success());
        assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), expected);
    }
    assert_eq!(
        std::fs::read_to_string(cfg.data_root.join("workspace/.wrapt/CONTEXT.md")).unwrap(),
        raw["context_md"].as_str().unwrap()
    );
    assert_eq!(service.handle.binding().unwrap().raw, raw);
    service.shutdown().await;
}

#[tokio::test]
async fn binding_writes_wrapt_thread() {
    let dir = temp();
    let cfg = settings(dir.path());
    let service = Service::start(cfg.clone(), State::default()).await.unwrap();
    let mut peer = Peer::connect(&cfg).await;
    peer.next().await;
    peer.bind(3).await;
    let output = std::process::Command::new("git")
        .arg("config")
        .arg("--file")
        .arg(cfg.data_root.join("home/.gitconfig"))
        .arg("--get")
        .arg("harness.thread")
        .output()
        .unwrap();
    assert!(output.status.success());
    // The image's commit-msg hook turns it into a `Wrapt-Thread: TH-12` trailer.
    assert_eq!(String::from_utf8(output.stdout).unwrap().trim(), "TH-12");
    service.shutdown().await;
}

#[tokio::test]
async fn commands_deduplicate_across_restart_and_fail_wrong_generation() {
    use std::sync::Arc;
    let dir = temp();
    let cfg = settings(dir.path());
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    p.bind(3).await;
    let c = json!({"seq":41,"generation":3,"kind":"interrupt"});
    p.send(json!({"t":"commands","commands":[c]})).await;
    let first = p.kind("ack").await;
    assert_eq!(
        first,
        json!({"t":"ack","seq":41,"outcome":"failed","detail":"driver not available"})
    );
    s.shutdown().await;
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    let (handler, mut commands) = wrapt_threadd::agent::command_channel(4);
    s.handle.set_command_handler(Arc::new(handler));
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    p.bind(3).await;
    p.send(json!({"t":"commands","commands":[c]})).await;
    assert_eq!(p.kind("ack").await, first);
    assert!(commands.try_recv().is_err());
    p.send(json!({"t":"commands","commands":[{"seq":42,"generation":2,"kind":"stop"}]}))
        .await;
    assert_eq!(p.kind("ack").await["outcome"], "failed");
    assert!(commands.try_recv().is_err());
    p.send(json!({"t":"commands","commands":[{"seq":43,"generation":3,"kind":"stop"}]}))
        .await;
    let request = commands.recv().await.unwrap();
    assert_eq!(request.command.seq, 43);
    request.reply.send(protocol::CommandResult::ok()).unwrap();
    assert_eq!(p.kind("ack").await["outcome"], "ok");
    let disk: Value =
        serde_json::from_slice(&std::fs::read(cfg.run_dir.join("state.json")).unwrap()).unwrap();
    assert_eq!(disk["last_seq"], 43);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(cfg.run_dir.join("state.json"))
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    s.shutdown().await;
}

/// Seeds `state.json` with `journal`, binds generation 3 of the fixture thread (with
/// `thread_id`, when given) and sends command seq 1. Returns whether the command reached the
/// handler (true) or was answered from the journal (false), and the journal on disk afterwards.
async fn seq_1_after_journal(journal: &Value, thread_id: Option<&str>) -> (bool, Value) {
    use std::sync::Arc;
    let dir = temp();
    let cfg = settings(dir.path());
    std::fs::create_dir_all(&cfg.run_dir).unwrap();
    std::fs::write(cfg.run_dir.join("state.json"), journal.to_string()).unwrap();
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    let (handler, mut commands) = wrapt_threadd::agent::command_channel(4);
    s.handle.set_command_handler(Arc::new(handler));
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    let mut binding = fixture("thread_binding");
    binding["generation"] = 3.into();
    match thread_id {
        Some(id) => binding["thread_id"] = id.into(),
        None => {
            binding.as_object_mut().unwrap().remove("thread_id");
        }
    }
    p.send(json!({"t":"binding","binding":binding})).await;
    p.send(json!({"t":"ping"})).await;
    p.kind("pong").await;
    p.send(json!({"t":"commands","commands":[{"seq":1,"generation":3,"kind":"interrupt"}]}))
        .await;
    let first = tokio::select! {
        request = commands.recv() => Ok(request.unwrap()),
        ack = p.kind("ack") => Err(ack),
    };
    let handled = match first {
        Ok(request) => {
            assert_eq!(request.command.seq, 1);
            request
                .reply
                .send(protocol::CommandResult::failed("handled"))
                .unwrap();
            let ack = p.kind("ack").await;
            assert_eq!(ack["detail"], "handled");
            true
        }
        Err(ack) => {
            assert_eq!(ack["seq"], 1);
            false
        }
    };
    let disk: Value =
        serde_json::from_slice(&std::fs::read(cfg.run_dir.join("state.json")).unwrap()).unwrap();
    s.shutdown().await;
    (handled, disk)
}

const THREAD_ID: &str = "0190a1b2-0000-7000-8000-0000000000aa";
const OTHER_THREAD_ID: &str = "0190f00d-0000-7000-8000-0000000000bb";

/// 2026-12-19: the run directory held another Wrapt's TH-1 journal (an older threadd's, with
/// no owner), and the new thread's first `send` (seq 1) was acknowledged `ok` from it without
/// ever reaching the agent. A journal that is not this thread's is never used.
#[tokio::test]
async fn a_command_journal_that_is_not_this_threads_is_never_used() {
    let stale = |owner: Value| {
        let mut j = json!({"last_seq":1,"outcomes":{"1":{"outcome":"ok"}}});
        if !owner.is_null() {
            j["owner"] = owner;
        }
        j
    };
    for (what, journal, thread_id) in [
        (
            "no owner (older threadd)",
            stale(Value::Null),
            Some(THREAD_ID),
        ),
        (
            "same key and generation, another thread id (another Wrapt)",
            stale(
                json!({"thread_id":OTHER_THREAD_ID,"thread":"TH-12","sandbox":"th-12","generation":3}),
            ),
            Some(THREAD_ID),
        ),
        (
            "this thread's earlier generation",
            stale(json!({"thread_id":THREAD_ID,"thread":"TH-12","sandbox":"th-12","generation":2})),
            Some(THREAD_ID),
        ),
        (
            "another thread key, no thread id from an older core",
            stale(json!({"thread":"TH-9","sandbox":"th-9","generation":3})),
            None,
        ),
    ] {
        let (handled, disk) = seq_1_after_journal(&journal, thread_id).await;
        assert!(handled, "{what}: seq 1 was answered from the journal");
        assert_eq!(disk["outcomes"]["1"]["detail"], "handled", "{what}");
        assert_eq!(disk["owner"]["generation"], 3, "{what}");
        assert_eq!(disk["owner"]["thread"], "TH-12", "{what}");
    }
}

/// The journal keeps its purpose: this thread's own outcomes are replayed after a restart.
#[tokio::test]
async fn this_threads_own_journal_is_still_replayed() {
    for (journal, thread_id) in [
        (
            json!({"owner":{"thread_id":THREAD_ID,"thread":"TH-12","sandbox":"th-12","generation":3},"last_seq":1,"outcomes":{"1":{"outcome":"ok"}}}),
            Some(THREAD_ID),
        ),
        (
            json!({"owner":{"thread":"TH-12","sandbox":"th-12","generation":3},"last_seq":1,"outcomes":{"1":{"outcome":"ok"}}}),
            None,
        ),
    ] {
        let (handled, disk) = seq_1_after_journal(&journal, thread_id).await;
        assert!(!handled, "{journal}");
        assert_eq!(disk["outcomes"]["1"]["outcome"], "ok");
    }
}

#[tokio::test]
async fn outbox_resends_in_batches_delivered_removes_and_deltas_are_ephemeral() {
    let dir = temp();
    let cfg = settings(dir.path());
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    s.handle
        .outbox
        .push(event(0, "message.agent.delta"))
        .unwrap();
    let events: Vec<_> = (0..205).map(|n| event(n, "message.agent")).collect();
    for e in &events {
        s.handle.outbox.push(e.clone()).unwrap();
    }
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    let mut received = Vec::new();
    while received.len() < 205 {
        let batch = p.kind("events").await;
        assert!(batch["events"].as_array().unwrap().len() <= 100);
        received.extend(batch["events"].as_array().unwrap().clone());
    }
    assert_eq!(received, events);
    let delta = event(206, "tool.output.delta");
    s.handle.outbox.push(delta.clone()).unwrap();
    assert_eq!(p.kind("events").await["events"], json!([delta]));
    p.send(json!({"t":"delivered","event_ids":events.iter().take(200).map(|e|e["event_id"].clone()).collect::<Vec<_>>()})).await;
    p.send(json!({"t":"ping"})).await;
    p.kind("pong").await;
    assert_eq!(s.handle.outbox.pending(), events[200..]);
    drop(p);
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    assert_eq!(p.kind("events").await["events"], json!(events[200..]));
    p.send(json!({"t":"shutdown","deadline_ms":500})).await;
    assert_eq!(
        p.kind("stopped").await,
        json!({"t":"stopped","dirty":false,"write_back_confirmed":true})
    );
    s.shutdown().await;
}

#[test]
fn outbox_cap_retains_one_dropped_notice() {
    let out = wrapt_threadd::outbox::Outbox::default();
    for n in 0..10_020 {
        out.push(event(n, "message.agent")).unwrap();
    }
    let pending = out.pending();
    assert_eq!(pending.len(), 10_000);
    let warnings: Vec<_> = pending
        .iter()
        .filter(|e| e["kind"] == "system" && e["data"]["code"] == "events.dropped")
        .collect();
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0]["data"]["count"], 21);
    assert_eq!(
        pending
            .iter()
            .find(|e| e["kind"] == "message.agent")
            .unwrap()["data"]["n"],
        21
    );
}

#[test]
fn the_outbox_keeps_only_the_newest_git_status_and_leaves_other_events_alone() {
    let out = wrapt_threadd::outbox::Outbox::default();
    out.push(event(1, "git.status")).unwrap();
    out.push(event(2, "message.agent")).unwrap();
    out.push(event(3, "git.status")).unwrap();
    out.push(event(4, "tool.completed")).unwrap();
    out.push(event(5, "git.status")).unwrap();
    let pending = out.pending();
    let kinds: Vec<_> = pending
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["message.agent", "tool.completed", "git.status"]);
    assert_eq!(pending[2]["data"]["n"], 5);
}

#[test]
fn the_outbox_keeps_only_the_newest_context_report_and_it_does_not_mix_with_git_status() {
    let out = wrapt_threadd::outbox::Outbox::default();
    out.push(event(1, "context.report")).unwrap();
    out.push(event(2, "message.agent")).unwrap();
    out.push(event(3, "git.status")).unwrap();
    out.push(event(4, "context.report")).unwrap();
    out.push(event(5, "tool.completed")).unwrap();
    out.push(event(6, "git.status")).unwrap();
    out.push(event(7, "context.report")).unwrap();
    let pending = out.pending();
    let kinds: Vec<_> = pending
        .iter()
        .map(|e| e["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "message.agent",
            "tool.completed",
            "git.status",
            "context.report"
        ]
    );
    assert_eq!(pending[2]["data"]["n"], 6);
    assert_eq!(pending[3]["data"]["n"], 7);
}

#[tokio::test]
async fn replaced_relay_closes_old_and_bad_lines_do_not_break_service() {
    let dir = temp();
    let cfg = settings(dir.path());
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    let mut a = Peer::connect(&cfg).await;
    let hello = a.next().await;
    s.handle.state.set_driver("console");
    let mut b = Peer::connect(&cfg).await;
    let hello_b = b.next().await;
    assert_eq!(hello["boot_id"], hello_b["boot_id"]);
    assert_eq!(hello_b["driver"], "console");
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), a.read.next_line())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    b.write
        .write_all(b"not-json\n{\"t\":\"future\",\"secret\":\"fictional\"}\n{\"t\":\"ping\"}\n")
        .await
        .unwrap();
    assert_eq!(b.kind("pong").await, json!({"t":"pong"}));
    let huge = vec![b'x'; MAX_LINE_BYTES + 1];
    // A server may close as soon as it sees the byte over the limit.
    let _ = b.write.write_all(&huge).await;
    assert!(
        tokio::time::timeout(std::time::Duration::from_secs(2), b.read.next_line())
            .await
            .unwrap()
            .unwrap()
            .is_none()
    );
    s.shutdown().await;
}

#[tokio::test]
async fn hooks_nonce_handshake_and_deferred_delivery_have_subscriptions() {
    let dir = temp();
    let cfg = settings(dir.path());
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    let mut hooks = s.handle.subscribe_hooks();
    let mut deferred = s.handle.subscribe_deferred();
    let mut socket = tokio::net::UnixStream::connect(cfg.run_dir.join("threadd.sock"))
        .await
        .unwrap();
    socket
        .write_all(b"{\"t\":\"hook\",\"event\":\"Stop\",\"payload\":{}}\n")
        .await
        .unwrap();
    assert_eq!(hooks.recv().await.unwrap().event, "Stop");
    assert_eq!(s.handle.state.hook_count(), 1);
    let connection = s.handle.expect_driver("fictional-nonce".into());
    let mut bad = tokio::net::UnixStream::connect(cfg.run_dir.join("threadd.sock"))
        .await
        .unwrap();
    bad.write_all(b"{\"t\":\"hello\",\"nonce\":\"wrong\",\"version\":\"0.0.0\"}\n")
        .await
        .unwrap();
    assert_eq!(bad.read(&mut [0]).await.unwrap(), 0);
    let mut malformed = tokio::net::UnixStream::connect(cfg.run_dir.join("threadd.sock"))
        .await
        .unwrap();
    malformed
        .write_all(b"{\"t\":\"hello\",\"nonce\":\"fictional-nonce\",\"version\":null}\n")
        .await
        .unwrap();
    assert_eq!(
        tokio::time::timeout(
            std::time::Duration::from_millis(300),
            malformed.read(&mut [0])
        )
        .await
        .expect("malformed hello must close without consuming the nonce")
        .unwrap(),
        0
    );
    let mut driver = tokio::net::UnixStream::connect(cfg.run_dir.join("threadd.sock"))
        .await
        .unwrap();
    driver.write_all(b"{\"t\":\"hello\",\"nonce\":\"fictional-nonce\",\"version\":\"0.0.0\"}\n{\"t\":\"state\",\"busy\":false}\n").await.unwrap();
    let mut connection = connection.await.unwrap();
    assert_eq!(
        serde_json::from_slice::<Value>(&connection.reader.next_line().await.unwrap().unwrap())
            .unwrap()["t"],
        "state"
    );
    let mut replay = tokio::net::UnixStream::connect(cfg.run_dir.join("threadd.sock"))
        .await
        .unwrap();
    replay
        .write_all(b"{\"t\":\"hello\",\"nonce\":\"fictional-nonce\",\"version\":\"0.0.0\"}\n")
        .await
        .unwrap();
    assert_eq!(replay.read(&mut [0]).await.unwrap(), 0);
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    for v in [
        json!({"t":"archive_ack","id":"fictional","result":"stored"}),
        json!({"t":"restore_session","agent":"codex","session_id":"fictional","sha256":"abc","content_b64":""}),
    ] {
        p.send(v.clone()).await;
        assert_eq!(deferred.recv().await.unwrap().message, v);
    }
    s.shutdown().await;
}

#[tokio::test]
async fn serve_agent_survives_missing_and_invalid_tunnel_certificates() {
    let dir = temp();
    let cfg = settings(dir.path());
    let serving = wrapt_threadd::serve(cfg.clone()).await.unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    p.send(json!({"t":"ping"})).await;
    p.kind("pong").await;
    std::fs::create_dir_all(&cfg.cert_dir).unwrap();
    std::fs::write(
        cfg.cert_dir.join("cert.pem"),
        "invalid fictional certificate",
    )
    .unwrap();
    std::fs::write(cfg.cert_dir.join("key.pem"), "invalid fictional key").unwrap();
    std::fs::write(cfg.cert_dir.join("ca.pem"), "invalid fictional CA").unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    p.send(json!({"t":"ping"})).await;
    p.kind("pong").await;
    serving.shutdown().await;
}

#[tokio::test]
async fn in_flight_command_survives_relay_replacement_without_repeating_action() {
    use std::sync::Arc;
    let dir = temp();
    let cfg = settings(dir.path());
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    let (handler, mut commands) = wrapt_threadd::agent::command_channel(4);
    s.handle.set_command_handler(Arc::new(handler));
    let mut a = Peer::connect(&cfg).await;
    a.next().await;
    a.bind(3).await;
    let cmd = json!({"t":"commands","commands":[{"seq":1,"generation":3,"kind":"send","text":"fictional","refs":[],"interrupt":false}]});
    a.send(cmd.clone()).await;
    let request = commands.recv().await.unwrap();
    let mut b = Peer::connect(&cfg).await;
    b.next().await;
    b.send(cmd).await;
    request.reply.send(protocol::CommandResult::ok()).unwrap();
    let first = b.kind("ack").await;
    assert_eq!(first["outcome"], "ok");
    assert_eq!(b.kind("ack").await, first);
    assert!(commands.try_recv().is_err());
    s.shutdown().await;
}

#[tokio::test]
async fn stale_sockets_are_replaced_and_non_socket_files_are_preserved() {
    let dir = temp();
    let cfg = settings(dir.path());
    std::fs::create_dir_all(&cfg.run_dir).unwrap();
    for name in ["control.sock", "threadd.sock"] {
        drop(std::os::unix::net::UnixListener::bind(cfg.run_dir.join(name)).unwrap());
    }
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    s.shutdown().await;
    std::fs::write(cfg.run_dir.join("control.sock"), "fictional non-socket").unwrap();
    assert!(Service::start(cfg.clone(), State::default()).await.is_err());
    assert_eq!(
        std::fs::read_to_string(cfg.run_dir.join("control.sock")).unwrap(),
        "fictional non-socket"
    );
}

#[tokio::test]
async fn outbound_steps_and_repo_config_use_attached_relay() {
    let dir = temp();
    let cfg = settings(dir.path());
    let s = Service::start(cfg.clone(), State::default()).await.unwrap();
    let mut p = Peer::connect(&cfg).await;
    p.next().await;
    for (t, name) in [("steps", "step_report"), ("repo_config", "repo_config")] {
        let mut msg = fixture(name);
        msg["t"] = t.into();
        s.handle.send_relay(msg.clone()).unwrap();
        assert_eq!(p.kind(t).await, msg);
    }
    s.shutdown().await;
}
