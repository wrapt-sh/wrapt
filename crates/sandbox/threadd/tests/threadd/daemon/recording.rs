use super::common::*;
use flate2::read::MultiGzDecoder;
use std::io::Read;
use std::time::Duration;
use wrapt_tunnel_api::proto::{self, chunk, control_msg};

fn recording_text(chunks: &[wrapt_threadd::recording::SpoolChunk], pane: &str) -> String {
    let mut chunks: Vec<_> = chunks.iter().filter(|c| c.meta.pane == pane).collect();
    chunks.sort_by_key(|c| c.meta.seq);
    let bytes: Vec<u8> = chunks
        .iter()
        .flat_map(|c| std::fs::read(&c.path).unwrap())
        .collect();
    let mut text = String::new();
    MultiGzDecoder::new(bytes.as_slice())
        .read_to_string(&mut text)
        .unwrap();
    text
}

#[tokio::test]
async fn fifo_captures_pane_output_resize_and_markers_but_never_read_s_secret() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    stack.add_window("shell");
    let control = stack.ready().await;
    let mut pty = open_pty(&mut stack, &control, 71, "shell", false).await;
    let pane = stack
        .socket
        .command(&["display-message", "-p", "-t", "th-27:shell", "#{pane_id}"]);
    let ready = stack.socket.dir.path().join("secret-ready");
    let command = format!(
        "bash -c 'stty -echo; printf ready > {}; IFS= read -r -s value; stty echo; printf \"\\nREAD_COMPLETED\\n\"'\r",
        ready.display()
    );
    pty.send(command.as_bytes()).await;
    poll("read -s ready with echo off", || ready.exists()).await;
    pty.send(b"fictional-hidden-secret-4829\r").await;
    pty.until("READ_COMPLETED").await;
    pty.send(b"printf 'recorded-%s\\n' output\r").await;
    pty.until("recorded-output").await;
    control
        .send(control_msg::Msg::Resize(proto::Resize {
            stream_id: 71,
            cols: 132,
            rows: 40,
        }))
        .await;
    poll("pane resize", || {
        stack
            .running()
            .state
            .panes()
            .iter()
            .any(|p| p.id == pane && p.cols == 132 && p.rows == 40)
    })
    .await;
    let recorder = stack.running().recorder.clone();
    recorder.mark(Some(&pane), "driver: console").await.unwrap();
    recorder.mark(None, "approval: allowed").await.unwrap();
    tokio::time::timeout(LIMIT, async {
        loop {
            recorder.flush().await.unwrap();
            let chunks = recorder.pending().await;
            let text = recording_text(&chunks, &pane);
            if text.contains("recorded-output") && text.contains("132x40") {
                assert!(!text.contains("fictional-hidden-secret-4829"));
                assert!(text.contains("driver: console"));
                assert!(text.contains("approval: allowed"));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    assert!(recorder.last_activity(&pane).await.is_some());
    assert!(stack.socket.dir.path().join("run/rec").is_dir());
    stack.shutdown().await;
}

async fn receive_chunk(stack: &mut Stack) -> (proto::RecordingMeta, Vec<u8>) {
    let mut stream = stack.next_data().await;
    assert_eq!(stream.open.kind, i32::from(proto::StreamKind::Recording));
    assert_ne!(stream.open.stream_id & (1 << 63), 0);
    let meta = stream.open.recording.clone().unwrap();
    let bytes = tokio::time::timeout(LIMIT, async {
        let mut bytes = Vec::new();
        while let Some(msg) = stream.rx.recv().await {
            match msg.msg.unwrap() {
                chunk::Msg::Data(data) => bytes.extend(data),
                chunk::Msg::End(end) => {
                    assert_eq!(end.code, 0);
                    return bytes;
                }
                chunk::Msg::Open(_) => panic!("duplicate Open"),
            }
        }
        panic!("recording closed without End")
    })
    .await
    .unwrap();
    stream
        .tx
        .send(Ok(proto::Chunk {
            msg: Some(chunk::Msg::End(proto::End { code: 0 })),
        }))
        .await
        .unwrap();
    (meta, bytes)
}

#[tokio::test]
async fn retry_ack_resends_identical_chunk_and_ok_ack_removes_it() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let control = stack.ready().await;
    let recorder = stack.running().recorder.clone();
    recorder.mark(None, "upload evidence").await.unwrap();
    recorder.flush().await.unwrap();
    let (first, original) = receive_chunk(&mut stack).await;
    control
        .send(control_msg::Msg::RecordingAck(proto::RecordingAck {
            recording_id: first.recording_id.clone(),
            seq: first.seq,
            ok: false,
            retry: true,
        }))
        .await;
    let (retry, bytes) = loop {
        let (meta, bytes) = receive_chunk(&mut stack).await;
        if meta.recording_id == first.recording_id {
            break (meta, bytes);
        }
        // A transient failure yields to other recordings before this recording retries.
        control
            .send(control_msg::Msg::RecordingAck(proto::RecordingAck {
                recording_id: meta.recording_id,
                seq: meta.seq,
                ok: true,
                retry: false,
            }))
            .await;
    };
    assert_eq!(first, retry);
    assert_eq!(bytes, original);
    assert!(recorder.pending().await.iter().any(|c| c.meta == first));
    control
        .send(control_msg::Msg::RecordingAck(proto::RecordingAck {
            recording_id: first.recording_id.clone(),
            seq: first.seq,
            ok: true,
            retry: false,
        }))
        .await;
    tokio::time::timeout(LIMIT, async {
        while recorder.pending().await.iter().any(|c| c.meta == first) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    stack.shutdown().await;
}

#[tokio::test]
async fn library_shutdown_flushes_open_chunks_and_waits_for_storage_ack() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let control = stack.ready().await;
    stack
        .running()
        .recorder
        .mark(None, "final flush evidence")
        .await
        .unwrap();
    // One chunk per pane: tmux starts with only the agent window (OS5c-3).
    let panes = stack.running().state.panes().len();
    assert_eq!(panes, 1);
    let running = stack.running.take().unwrap();
    let recorder = running.recorder.clone();
    let shutdown = tokio::spawn(running.shutdown());
    for _ in 0..panes {
        let (meta, bytes) = receive_chunk(&mut stack).await;
        let mut text = String::new();
        MultiGzDecoder::new(bytes.as_slice())
            .read_to_string(&mut text)
            .unwrap();
        assert!(text.contains("final flush evidence"));
        assert!(
            !shutdown.is_finished(),
            "End is not a storage acknowledgement"
        );
        control
            .send(control_msg::Msg::RecordingAck(proto::RecordingAck {
                recording_id: meta.recording_id,
                seq: meta.seq,
                ok: true,
                retry: false,
            }))
            .await;
    }
    tokio::time::timeout(LIMIT, shutdown)
        .await
        .unwrap()
        .unwrap();
    assert!(recorder.pending().await.is_empty());
}

#[tokio::test]
async fn shutdown_gives_up_on_an_unconfirmed_recording_and_keeps_it() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let _control = stack.ready().await;
    let running = stack.running.take().unwrap();
    let recorder = running.recorder.clone();
    recorder.mark(None, "never confirmed").await.unwrap();
    let started = std::time::Instant::now();
    tokio::time::timeout(LIMIT, running.shutdown())
        .await
        .expect("a gateway that never confirms cannot hold up the shutdown");
    assert!(started.elapsed() >= Duration::from_secs(9));
    assert!(!recorder.pending().await.is_empty(), "the evidence is kept");
}

#[tokio::test]
async fn reconnect_replays_unacked_header_before_later_chunks() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let control = stack.ready().await;
    let recorder = stack.running().recorder.clone();
    recorder.mark(None, "before reconnect").await.unwrap();
    recorder.flush().await.unwrap();
    let (first, bytes) = receive_chunk(&mut stack).await;
    recorder
        .mark(Some(&first.pane), "later chunk")
        .await
        .unwrap();
    recorder.flush().await.unwrap();
    control
        .tx
        .send(Err(tonic::Status::unavailable(
            "gateway restart before storage ack",
        )))
        .await
        .unwrap();
    let next = stack.ready().await;
    let (replay, replay_bytes) = loop {
        let (meta, bytes) = receive_chunk(&mut stack).await;
        if meta.recording_id == first.recording_id {
            break (meta, bytes);
        }
        next.send(control_msg::Msg::RecordingAck(proto::RecordingAck {
            recording_id: meta.recording_id,
            seq: meta.seq,
            ok: true,
            retry: false,
        }))
        .await;
    };
    assert_eq!(replay, first);
    assert_eq!(replay_bytes, bytes);
    next.send(control_msg::Msg::RecordingAck(proto::RecordingAck {
        recording_id: replay.recording_id.clone(),
        seq: replay.seq,
        ok: true,
        retry: false,
    }))
    .await;
    // Other panes can occur between this pane's chunks, but seq 1 may never precede its header.
    loop {
        let (meta, _) = receive_chunk(&mut stack).await;
        let same = meta.recording_id == replay.recording_id;
        next.send(control_msg::Msg::RecordingAck(proto::RecordingAck {
            recording_id: meta.recording_id,
            seq: meta.seq,
            ok: true,
            retry: false,
        }))
        .await;
        if same {
            assert_eq!(meta.seq, 1);
            break;
        }
    }
    stack.shutdown().await;
}

/// F2-1: the console is recorded for 12 months and readable by every reader of the thread. A
/// credential value the daemon holds (here delivered as the agent credentials file the daemon
/// writes: `WRAPT_TOKEN`, `ACME_API_TOKEN`) must be replaced by `[redacted]` before pane
/// output enters a recording chunk, even when the agent or a person prints it (`env`).
#[tokio::test]
async fn redaction_pane_output_never_records_credential_values() {
    if !tmux_available() {
        return;
    }
    const AGENT_TOKEN: &str = "fictional-wrapt-agent-token-redact";
    const ACME_KEY: &str = "fictional-acme-key-redact";
    let mut stack = Stack::start_with(22, |dir, settings| {
        let file = dir.join("agent-credentials.env");
        std::fs::write(
            &file,
            format!("WRAPT_TOKEN={AGENT_TOKEN}\nACME_API_TOKEN={ACME_KEY}\n"),
        )
        .unwrap();
        settings.credentials_file = file;
    })
    .await;
    stack.add_window("shell");
    let control = stack.ready().await;
    let mut pty = open_pty(&mut stack, &control, 72, "shell", false).await;
    let pane = stack
        .socket
        .command(&["display-message", "-p", "-t", "th-27:shell", "#{pane_id}"]);
    pty.send(format!("printf 'shown-%s %s\\n' {AGENT_TOKEN} {ACME_KEY}\r").as_bytes())
        .await;
    pty.until("shown-").await;
    let recorder = stack.running().recorder.clone();
    tokio::time::timeout(LIMIT, async {
        loop {
            recorder.flush().await.unwrap();
            let text = recording_text(&recorder.pending().await, &pane);
            if text.contains("shown-") {
                assert!(!text.contains(AGENT_TOKEN), "agent token was recorded");
                assert!(!text.contains(ACME_KEY), "harness credential was recorded");
                assert!(text.contains("[redacted]"));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    stack.shutdown().await;
}

/// Owner report 2026-12-19: tmux keeps a pane whose process has exited (`remain-on-exit`, as the
/// agent window of an OpenCode thread, which has no console). The recorder made a FIFO for it,
/// could not pipe the dead pane and tried again every two seconds, so the thread's run directory
/// (a 64 MiB RAM volume on a Mac) gained a FIFO each time. A dead pane gets no FIFO and no warning;
/// once respawned it is recorded again.
#[tokio::test]
async fn a_dead_pane_gets_no_fifo_until_it_is_respawned() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let _control = stack.ready().await;
    stack
        .socket
        .command(&["set-option", "-wg", "remain-on-exit", "on"]);
    stack
        .socket
        .command(&["new-window", "-d", "-t", "th-27:", "-n", "gone", "true"]);
    let pane = stack
        .socket
        .command(&["display-message", "-p", "-t", "th-27:gone", "#{pane_id}"]);
    poll("the pane's process exits", || {
        stack
            .socket
            .command(&["display-message", "-p", "-t", &pane, "#{pane_dead}"])
            == "1"
    })
    .await;
    let rec = stack.socket.dir.path().join("run/rec");
    let prefix = format!("{}-", pane.trim_start_matches('%'));
    let fifos = || {
        std::fs::read_dir(&rec)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .count()
    };
    // The recorder rescans tmux every two seconds: give it a few rounds.
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert_eq!(fifos(), 0, "a dead pane has no FIFO");
    stack.socket.command(&[
        "respawn-pane",
        "-k",
        "-t",
        &pane,
        // Again and again: the recorder starts piping at its next scan, and sees only what follows.
        "sh -c 'while :; do printf \"respawned-%s\\n\" output; sleep 0.3; done'",
    ]);
    let recorder = stack.running().recorder.clone();
    tokio::time::timeout(LIMIT, async {
        loop {
            recorder.flush().await.unwrap();
            // The pane may have been recorded before its process exited: read the new recording.
            let chunks = recorder.pending().await;
            let latest = chunks
                .iter()
                .filter(|c| c.meta.pane == pane)
                .map(|c| c.meta.recording_id.clone())
                .max();
            let latest: Vec<_> = chunks
                .into_iter()
                .filter(|c| Some(&c.meta.recording_id) == latest.as_ref())
                .collect();
            if !latest.is_empty() && recording_text(&latest, &pane).contains("respawned-output") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("the respawned pane is recorded");
    assert_eq!(fifos(), 1, "one FIFO for the live pane");
    stack.shutdown().await;
}

/// A shell opened as a console tab is recorded like any pane (OS5c-3 D3): the recorder follows
/// the session's panes, so the new window's output lands in its own recording.
#[tokio::test]
async fn a_shell_opened_as_a_tab_is_recorded() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    let mut pty = open_pty(&mut stack, &control, 73, "agent", false).await;
    control
        .send(control_msg::Msg::OpenWindow(proto::OpenWindow {
            stream_id: 73,
        }))
        .await;
    control
        .next(|m| matches!(m, control_msg::Msg::Selected(s) if s.stream_id == 73 && s.window == "shell"))
        .await;
    let pane = stack
        .socket
        .command(&["display-message", "-p", "-t", "th-27:shell", "#{pane_id}"]);
    poll("the tab's pane is followed", || {
        stack.running().state.panes().iter().any(|p| p.id == pane)
    })
    .await;
    poll("the viewer shows the tab", || {
        stack
            .socket
            .command(&["display-message", "-p", "-t", "th-27_v73", "#{window_name}"])
            == "shell"
    })
    .await;
    // The recorder attaches to a new pane within its reconcile interval; keep typing until the
    // output is in the tab's recording.
    let recorder = stack.running().recorder.clone();
    tokio::time::timeout(LIMIT, async {
        loop {
            pty.send(b"printf 'tab-%s\\n' recorded\r").await;
            pty.until("tab-recorded").await;
            recorder.flush().await.unwrap();
            if recording_text(&recorder.pending().await, &pane).contains("tab-recorded") {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        }
    })
    .await
    .unwrap();
    stack.shutdown().await;
}
