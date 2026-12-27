use super::common::*;
use std::sync::atomic::Ordering;
use std::time::Duration;
use wrapt_tunnel_api::proto::{self, control_msg, open_stream};

async fn advance_clock(duration: Duration) {
    tokio::time::pause();
    tokio::time::advance(duration).await;
    // Let real socket/process I/O progress without auto-advancing the next timeout.
    tokio::time::resume();
}

#[tokio::test]
async fn binding_bootstraps_public_handles_before_tunnel_certificates_arrive() {
    use tokio::io::AsyncWriteExt;
    if !tmux_available() {
        return;
    }
    let socket = Socket::new();
    let settings = wrapt_threadd::Settings {
        tmux_socket: socket.path.clone(),
        workdir: socket.dir.path().to_owned(),
        run_dir: socket.dir.path().join("run"),
        data_root: socket.dir.path().join("data"),
        thread_json: socket.dir.path().join("thread.json"),
        cert_dir: socket.dir.path().join("missing"),
        tunnel_config: socket.dir.path().join("tunnel.json"),
        ..wrapt_threadd::Settings::default()
    };
    let serving = wrapt_threadd::serve(settings.clone()).await.unwrap();
    let mut handles = serving.subscribe_console();
    let text = include_str!("../../fixtures/core/contract__thread_binding.snap");
    let binding: serde_json::Value =
        serde_json::from_str(text.splitn(3, "---").nth(2).unwrap().trim()).unwrap();
    let mut relay = tokio::net::UnixStream::connect(settings.run_dir.join("control.sock"))
        .await
        .unwrap();
    relay
        .write_all(
            format!(
                "{}\n",
                // G6 now starts automatically; keep this console-only fixture local.
                serde_json::json!({"t":"binding","binding":binding,"repo_urls":{"wrapt-example/shop":"file:///nonexistent-wrapt-fixture.git"}})
            )
            .as_bytes(),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(3), handles.wait_for(Option::is_some))
        .await
        .expect("binding must make AG4 handles available without a certificate")
        .unwrap();
    let console = handles.borrow().clone().unwrap();
    assert_eq!(console.tmux.session(), "th-12");
    assert!(!console.tunnel.is_connected());
    console.state.set_driver("chat");
    assert_eq!(serving.agent.state.status().driver, "chat");
    console.recorder.mark(None, "driver: chat").await.unwrap();
    serving.shutdown().await;
}

#[tokio::test]
async fn heartbeats_are_sent_and_three_missed_reconnect_with_backoff() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let mut control = stack.ready().await;
    control.status(&["agent"]).await;
    // Control messages are ordered. Completing this refused stream proves the initial
    // peer heartbeat has been handled before advancing the receive deadline.
    control
        .send(control_msg::Msg::OpenStream(proto::OpenStream {
            stream_id: 20,
            kind: proto::StreamKind::Tcp.into(),
            params: Some(open_stream::Params::Tcp(proto::TcpParams { port: 0 })),
        }))
        .await;
    let mut barrier = stack.data(20).await;
    assert_ne!(barrier.end().await, 0);
    control
        .next(|m| matches!(m, control_msg::Msg::StreamExit(e) if e.stream_id == 20))
        .await;
    let pane = stack
        .socket
        .command(&["display-message", "-p", "-t", "th-27:agent", "#{pane_id}"]);
    for seq in 1..=2 {
        advance_clock(wrapt_tunnel_api::timing::HEARTBEAT_INTERVAL).await;
        control
            .next(|m| matches!(m, control_msg::Msg::Heartbeat(h) if h.seq == seq))
            .await;
    }
    advance_clock(wrapt_tunnel_api::timing::HEARTBEAT_INTERVAL + Duration::from_secs(1)).await;
    let mut next = stack.ready().await;
    assert!(stack.running().state.reconnects() >= 1);
    next.status(&["agent"]).await;
    assert_eq!(
        stack
            .socket
            .command(&["display-message", "-p", "-t", "th-27:agent", "#{pane_id}"]),
        pane
    );
    stack.shutdown().await;
}

#[tokio::test]
async fn overdue_certificate_requests_renewal_and_foreign_identity_is_never_used() {
    if !tmux_available() {
        return;
    }
    let past = clock_now()
        .checked_sub(jiff::SignedDuration::from_hours(17))
        .unwrap();
    let mut stack = Stack::issued_at(22, past).await;
    let mut control = stack.ready().await;
    control
        .next(|m| matches!(m, control_msg::Msg::RenewCert(_)))
        .await;
    let foreign = stack
        .ca
        .issue_client(
            &wrapt_tunnel_api::TunnelIdentity::new("th-28", "TH-28", "machine-2").unwrap(),
            clock_now(),
        )
        .unwrap();
    control
        .send(control_msg::Msg::CertIssued(proto::CertIssued {
            cert_pem: foreign.cert_pem,
            key_pem: foreign.key_pem,
            not_after_unix: foreign.not_after.as_second(),
        }))
        .await;
    let next = stack.ready().await;
    assert_eq!(
        wrapt_tunnel_api::identity_from_cert_der(&next.peer).unwrap(),
        stack.identity
    );
    assert_eq!(
        std::fs::read_to_string(stack.socket.dir.path().join("cert.pem")).unwrap(),
        stack.cert.cert_pem
    );
    stack.shutdown().await;
}

#[tokio::test]
async fn hello_is_certificate_identity_and_reconnect_keeps_tmux_and_pane() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    stack.add_window("shell");
    let mut control = stack.ready().await;
    assert_eq!(
        wrapt_tunnel_api::identity_from_cert_der(&control.peer).unwrap(),
        stack.identity
    );
    let mut pty = open_pty(&mut stack, &control, 8, "shell", false).await;
    let marker = format!("persist-{}", uuid::Uuid::new_v4());
    pty.send(
        format!("export WRAPT_MARKER={marker}; printf 'stored=%s\\n' \"$WRAPT_MARKER\"\r")
            .as_bytes(),
    )
    .await;
    pty.until(&format!("stored={marker}")).await;
    stack
        .socket
        .command(&["set-option", "-t", "th-27", "@marker", &marker]);
    let pane = stack
        .socket
        .command(&["display-message", "-p", "-t", "th-27:shell", "#{pane_id}"]);
    control
        .tx
        .send(Err(tonic::Status::unavailable("gateway restart")))
        .await
        .unwrap();
    let mut reconnected = stack.ready().await;
    reconnected
        .send(control_msg::Msg::Heartbeat(proto::Heartbeat { seq: 2 }))
        .await;
    assert_eq!(
        stack
            .socket
            .command(&["show-options", "-v", "-t", "th-27", "@marker"]),
        marker
    );
    assert_eq!(
        stack
            .socket
            .command(&["display-message", "-p", "-t", "th-27:shell", "#{pane_id}"]),
        pane,
        "windows after reconnect: {}",
        stack.socket.command(&[
            "list-windows",
            "-a",
            "-F",
            "#{session_name}:#{window_index} #{window_name} #{pane_id}"
        ])
    );
    let mut next = open_pty(&mut stack, &reconnected, 9, "shell", false).await;
    next.send(b"printf 'marker=%s\\n' \"$WRAPT_MARKER\"\r")
        .await;
    next.until(&format!("marker={marker}")).await;
    assert!(stack.running().state.reconnects() >= 1);
    // Keep these alive until reconnect completes: cleanup must cancel old blocked streams.
    let _ = &mut control;
    let _ = &mut reconnected;
    stack.shutdown().await;
}

#[tokio::test]
async fn ssh_and_tcp_echo_and_privileged_tcp_ports_are_not_dialled() {
    if !tmux_available() {
        return;
    }
    let echo = Echo::start().await;
    let mut stack = Stack::start(echo.port).await;
    let mut control = stack.ready().await;
    for (id, kind, params) in [
        (10, proto::StreamKind::Ssh, None),
        (
            11,
            proto::StreamKind::Tcp,
            Some(open_stream::Params::Tcp(proto::TcpParams {
                port: echo.port.into(),
            })),
        ),
    ] {
        control
            .send(control_msg::Msg::OpenStream(proto::OpenStream {
                stream_id: id,
                kind: kind.into(),
                params,
            }))
            .await;
        let mut stream = stack.data(id).await;
        stream.send(b"loopback-echo").await;
        stream.until("loopback-echo").await;
        control
            .send(control_msg::Msg::CloseStream(proto::CloseStream {
                stream_id: id,
            }))
            .await;
        control.next(|m| matches!(m, control_msg::Msg::StreamExit(e) if e.stream_id == id && e.code != 0)).await;
    }
    assert_eq!(echo.accepted.load(Ordering::Relaxed), 2);
    for (id, port) in [(12, 22), (13, 1024), (14, 0), (15, 65536)] {
        control
            .send(control_msg::Msg::OpenStream(proto::OpenStream {
                stream_id: id,
                kind: proto::StreamKind::Tcp.into(),
                params: Some(open_stream::Params::Tcp(proto::TcpParams { port })),
            }))
            .await;
        let mut stream = stack.data(id).await;
        assert_ne!(stream.end().await, 0);
        control.next(|m| matches!(m, control_msg::Msg::StreamExit(e) if e.stream_id == id && e.code != 0)).await;
    }
    assert_eq!(echo.accepted.load(Ordering::Relaxed), 2);
    stack.shutdown().await;
}

/// On the host runner loopback is the person's own computer (LC1): with `--pty-only` an `ssh`
/// or a `tcp` stream is refused before anything is dialled, and terminals still work.
#[tokio::test]
async fn pty_only_refuses_ssh_and_tcp_streams_and_still_serves_terminals() {
    if !tmux_available() {
        return;
    }
    let echo = Echo::start().await;
    let mut stack = Stack::start_with(echo.port, |_, settings| settings.pty_only = true).await;
    let mut control = stack.ready().await;
    control.status(&["agent"]).await;
    stack.add_window("shell");
    control.status(&["agent", "shell"]).await;
    for (id, kind, params) in [
        (30, proto::StreamKind::Ssh, None),
        (
            31,
            proto::StreamKind::Tcp,
            Some(open_stream::Params::Tcp(proto::TcpParams {
                port: echo.port.into(),
            })),
        ),
    ] {
        control
            .send(control_msg::Msg::OpenStream(proto::OpenStream {
                stream_id: id,
                kind: kind.into(),
                params,
            }))
            .await;
        let mut stream = stack.data(id).await;
        assert_ne!(stream.end().await, 0);
        control.next(|m| matches!(m, control_msg::Msg::StreamExit(e) if e.stream_id == id && e.code != 0)).await;
    }
    assert_eq!(echo.accepted.load(Ordering::Relaxed), 0);
    let mut data = open_pty(&mut stack, &control, 32, "shell", false).await;
    data.send(b"printf 'pty-%s\\n' only\r").await;
    data.until("pty-only").await;
    stack.shutdown().await;
}

#[tokio::test]
async fn ssh_uses_configured_port_even_with_unrelated_pty_parameters() {
    if !tmux_available() {
        return;
    }
    let ssh = Echo::start().await;
    let decoy = Echo::start().await;
    let mut stack = Stack::start(ssh.port).await;
    let control = stack.ready().await;
    control
        .send(control_msg::Msg::OpenStream(proto::OpenStream {
            stream_id: 18,
            kind: proto::StreamKind::Ssh.into(),
            params: Some(open_stream::Params::Pty(proto::PtyParams {
                cols: decoy.port.into(),
                ..Default::default()
            })),
        }))
        .await;
    let mut stream = stack.data(18).await;
    stream.send(b"configured-ssh-port").await;
    stream.until("configured-ssh-port").await;
    assert_eq!(ssh.accepted.load(Ordering::Relaxed), 1);
    assert_eq!(decoy.accepted.load(Ordering::Relaxed), 0);
    stack.shutdown().await;
}

#[tokio::test]
async fn cancelled_tcp_stream_reports_non_normal_control_exit() {
    if !tmux_available() {
        return;
    }
    let echo = Echo::start().await;
    let mut stack = Stack::start(echo.port).await;
    let mut control = stack.ready().await;
    control
        .send(control_msg::Msg::OpenStream(proto::OpenStream {
            stream_id: 81,
            kind: proto::StreamKind::Ssh.into(),
            params: None,
        }))
        .await;
    let mut data = stack.data(81).await;
    data.send(b"before cancellation").await;
    data.until("before cancellation").await;
    control
        .send(control_msg::Msg::CloseStream(proto::CloseStream {
            stream_id: 81,
        }))
        .await;
    let exit = control
        .next(|m| matches!(m, control_msg::Msg::StreamExit(e) if e.stream_id == 81))
        .await;
    let control_msg::Msg::StreamExit(exit) = exit else {
        unreachable!()
    };
    assert_ne!(
        exit.code, 0,
        "cancelled stream was reported as normal completion"
    );
    stack.shutdown().await;
}

#[tokio::test]
async fn cert_issued_is_atomic_private_and_used_on_the_next_connection() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let control = stack.ready().await;
    let renewed = stack.ca.issue_client(&stack.identity, clock_now()).unwrap();
    control
        .send(control_msg::Msg::CertIssued(proto::CertIssued {
            cert_pem: renewed.cert_pem.clone(),
            key_pem: renewed.key_pem.clone(),
            not_after_unix: renewed.not_after.as_second(),
        }))
        .await;
    poll("renewed certificate", || {
        std::fs::read_to_string(stack.socket.dir.path().join("cert.pem")).unwrap()
            == renewed.cert_pem
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(stack.socket.dir.path().join("key.pem")).unwrap(),
        renewed.key_pem
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        for file in ["cert.pem", "key.pem"] {
            assert_eq!(
                std::fs::metadata(stack.socket.dir.path().join(file))
                    .unwrap()
                    .permissions()
                    .mode()
                    & 0o777,
                0o600
            );
        }
    }
    control
        .tx
        .send(Err(tonic::Status::unavailable("renewed connection")))
        .await
        .unwrap();
    let next = stack.ready().await;
    assert_ne!(next.peer, control.peer);
    assert_eq!(
        wrapt_tunnel_api::identity_from_cert_der(&next.peer).unwrap(),
        stack.identity
    );
    stack.shutdown().await;
}

#[tokio::test]
async fn recorder_hooks_open_high_bit_stream_and_deliver_acks() {
    if !tmux_available() {
        return;
    }
    let mut stack = Stack::start(22).await;
    let control = stack.ready().await;
    let mut acks = stack.running().tunnel.subscribe_recording_acks();
    let handle = stack.running().tunnel.clone();
    let opening = tokio::spawn(async move {
        handle
            .open_recording(proto::RecordingMeta {
                recording_id: "fictional-recording".into(),
                thread_key: "TH-27".into(),
                ..Default::default()
            })
            .await
            .unwrap()
    });
    let mut stream = opening.await.unwrap();
    assert_ne!(stream.stream_id() & (1 << 63), 0);
    let mut data = stack.data(stream.stream_id()).await;
    assert_eq!(data.open.kind, i32::from(proto::StreamKind::Recording));
    assert_eq!(
        data.open.recording.as_ref().unwrap().recording_id,
        "fictional-recording"
    );
    stream.write(b"recording-bytes".to_vec()).await.unwrap();
    data.until("recording-bytes").await;
    control
        .send(control_msg::Msg::RecordingAck(proto::RecordingAck {
            recording_id: "fictional-recording".into(),
            seq: 3,
            ok: true,
            retry: false,
        }))
        .await;
    let ack = tokio::time::timeout(LIMIT, acks.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(ack.seq, 3);
    assert!(ack.ok);
    let finishing = tokio::spawn(stream.finish(0));
    assert_eq!(data.end().await, 0);
    data.tx
        .send(Ok(proto::Chunk {
            msg: Some(proto::chunk::Msg::End(proto::End { code: 0 })),
        }))
        .await
        .unwrap();
    tokio::time::timeout(LIMIT, finishing)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    stack.shutdown().await;
}
