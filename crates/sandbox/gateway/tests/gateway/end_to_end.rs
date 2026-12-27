//! D17: outside binaries interact over the real mTLS tunnel, never by linking each other.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::common;
use common::{browser::*, *};
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use std::{
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    time::Duration,
};
use tokio_tungstenite::tungstenite::Message;
use wrapt_gateway::{start, tunnel::Timings};
use wrapt_tunnel_api::TunnelCa;

struct Daemon {
    child: Child,
    socket: PathBuf,
}
impl Drop for Daemon {
    fn drop(&mut self) {
        // Both resources belong exclusively to this test; never kill a global tmux server.
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = Command::new("tmux")
            .arg("-S")
            .arg(&self.socket)
            .arg("kill-server")
            .output();
    }
}
fn tmux_available() -> bool {
    if Command::new("tmux")
        .arg("-V")
        .output()
        .is_ok_and(|o| o.status.success())
    {
        return true;
    }
    assert!(
        std::env::var_os("CI").is_none(),
        "CI must install tmux (D17)"
    );
    use std::io::Write;
    let _ = writeln!(std::io::stderr(), "SKIP: tmux is not on PATH");
    false
}
fn binary() -> PathBuf {
    std::env::var_os("WRAPT_THREADD_BIN").map_or_else(
        || {
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .parent()
                .unwrap()
                .join("wrapt-threadd")
        },
        PathBuf::from,
    )
}
fn launch(cert_dir: &Path, socket: &Path, tunnel: std::net::SocketAddr, run_dir: &Path) -> Daemon {
    let bin = binary();
    assert!(
        bin.is_file(),
        "build wrapt-threadd first or set WRAPT_THREADD_BIN: {}",
        bin.display()
    );
    let child = Command::new(bin)
        .arg("serve")
        .arg("--tunnel-addr")
        .arg(tunnel.to_string())
        .args(["--tunnel-server-name", "tunnel.sb.wrapt.example"])
        .arg("--cert-dir")
        .arg(cert_dir)
        .arg("--tmux-socket")
        .arg(socket)
        .arg("--workdir")
        .arg(cert_dir)
        .arg("--run-dir")
        .arg(run_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    Daemon {
        child,
        socket: socket.to_owned(),
    }
}
async fn until(ws: &mut Browser, stage: &str, needle: &str) {
    let mut all = Vec::new();
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            match ws
                .next()
                .await
                .expect("terminal ended")
                .expect("terminal protocol")
            {
                Message::Binary(bytes) => all.extend(bytes),
                Message::Ping(_) => {
                    ws.flush().await.unwrap();
                }
                Message::Text(text) => {
                    let value: serde_json::Value = serde_json::from_str(&text).unwrap();
                    assert_ne!(value["t"], "error", "{stage}: {value}");
                }
                Message::Close(frame) => panic!("{stage}: closed before {needle:?}: {frame:?}"),
                _ => {}
            }
            if String::from_utf8_lossy(&all).contains(needle) {
                break;
            }
        }
    })
    .await;
    assert!(
        result.is_ok(),
        "{stage}: terminal did not show {needle:?}; received {:?}",
        String::from_utf8_lossy(&all)
    );
}
#[tokio::test]
async fn real_threadd_preserves_tmux_across_gateway_restart_and_uploads_recording() {
    if !tmux_available() {
        return;
    }
    let dir = tempfile::Builder::new()
        .prefix("gw")
        .tempdir_in("/tmp")
        .unwrap();
    let socket = dir.path().join("t");
    assert!(socket.as_os_str().len() < 104);
    let core = FakeCore::start().await;
    let signer = Signer::new(&core);
    *core.state.pending.lock().unwrap() = true;
    let ca = TunnelCa::generate(wrapt_gateway::now()).unwrap();
    ca.write_dir(dir.path()).unwrap();
    let cert = ca.issue_client(&identity(), wrapt_gateway::now()).unwrap();
    std::fs::write(dir.path().join("cert.pem"), cert.cert_pem).unwrap();
    std::fs::write(dir.path().join("key.pem"), cert.key_pem).unwrap();
    let gateway = start(settings(&core, dir.path()), Timings::default())
        .await
        .unwrap();
    let mut daemon = launch(
        dir.path(),
        &socket,
        gateway.tunnel_addr,
        &dir.path().join("run"),
    );
    poll(|| gateway.registry.len() == 1).await;
    let mut a = connect(
        gateway.public_addr,
        "console",
        &signer.ticket("console", "interactive", "@maya"),
        true,
        Some("http://app.wrapt.example"),
    )
    .await
    .unwrap();
    frame(&mut a, "status").await;
    // Presence is available before the real PTY is attached. Observe its initial redraw
    // before typing; this is a protocol readiness barrier, independent of host load.
    assert!(!bytes(&mut a).await.is_empty());
    let random = uuid::Uuid::now_v7().simple().to_string();
    let marker = format!("hello-{random}");
    a.send(Message::Binary(
        format!("printf 'hello-%s\\n' {random}\r")
            .into_bytes()
            .into(),
    ))
    .await
    .unwrap();
    until(&mut a, "interactive command", &marker).await;
    let mut b = connect(
        gateway.public_addr,
        "console",
        &signer.ticket("console", "read-only", "@mo"),
        true,
        Some("http://app.wrapt.example"),
    )
    .await
    .unwrap();
    assert_eq!(frame(&mut b, "mode").await["readOnly"], true);
    until(&mut b, "read-only redraw", &marker).await;
    let forbidden = dir.path().join("must-not-exist");
    b.send(Message::Binary(
        format!("touch {}\r", forbidden.display())
            .into_bytes()
            .into(),
    ))
    .await
    .unwrap();
    send_json(&mut b, json!({"t":"ping"})).await;
    frame(&mut b, "pong").await;
    a.send(Message::Binary(
        format!("printf 'barrier-%s\\n' {random}\r")
            .into_bytes()
            .into(),
    ))
    .await
    .unwrap();
    until(&mut a, "input barrier", &format!("barrier-{random}")).await;
    assert!(!forbidden.exists());
    let public_addr = gateway.public_addr;
    let tunnel_addr = gateway.tunnel_addr;
    let shutdown = tokio::spawn(gateway.shutdown());
    assert_eq!(frame(&mut a, "error").await["code"], "gateway_restart");
    assert_eq!(frame(&mut b, "error").await["code"], "gateway_restart");
    closed(&mut a).await;
    closed(&mut b).await;
    shutdown.await.unwrap();
    let mut conf = settings(&core, dir.path());
    conf.public_listen = public_addr;
    conf.tunnel_listen = tunnel_addr;
    let gateway = start(conf, Timings::default()).await.unwrap();
    poll(|| gateway.registry.len() == 1).await;
    let mut c = connect(
        gateway.public_addr,
        "console",
        &signer.ticket("console", "interactive", "@maya"),
        true,
        Some("http://app.wrapt.example"),
    )
    .await
    .unwrap();
    until(&mut c, "redraw after restart", &marker).await;
    c.close(None).await.unwrap();
    // Signal only our child PID: SIGTERM flushes a recording chunk without a minute-long sleep.
    assert!(
        Command::new("kill")
            .arg("-TERM")
            .arg(daemon.child.id().to_string())
            .status()
            .unwrap()
            .success()
    );
    poll(|| daemon.child.try_wait().unwrap().is_some()).await;
    poll(|| !core.requests("/upload").is_empty()).await;
    assert!(core.requests("/upload")[0].bytes.starts_with(&[0x1f, 0x8b]));
    let recording = &core.requests("/recordings")[0].json;
    assert_eq!(recording["sandbox_id"], "th-1");
    assert_eq!(recording["machine_id"], "machine-1");
    assert!(recording["bytes"].as_u64().unwrap() > 0);
    gateway.shutdown().await;
}

#[tokio::test]
async fn real_threadd_finite_tcp_output_drains_before_normal_exit_with_stalled_consumer() {
    use tokio::io::AsyncWriteExt;
    use wrapt_tunnel_api::proto::{StreamKind, TcpParams, open_stream};

    if !tmux_available() {
        return;
    }
    let f = Fixture::new().await;
    let cert =
        f.ca.issue_client(&identity(), wrapt_gateway::now())
            .unwrap();
    std::fs::write(f.dir.path().join("cert.pem"), cert.cert_pem).unwrap();
    std::fs::write(f.dir.path().join("key.pem"), cert.key_pem).unwrap();
    let socket = f.dir.path().join("t");
    let _daemon = launch(
        f.dir.path(),
        &socket,
        f.running.tunnel_addr,
        &f.dir.path().join("run"),
    );
    poll(|| f.running.registry.len() == 1).await;
    let payload: Vec<_> = (0..2 * 1024 * 1024)
        .map(|n| u8::try_from(n % 251).unwrap())
        .collect();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let expected = payload.clone();
    let target = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        socket.write_all(&expected).await.unwrap();
        socket.shutdown().await.unwrap();
    });
    let mut stream = f
        .running
        .registry
        .open_stream(
            "th-1",
            "machine-1",
            StreamKind::Tcp,
            Some(open_stream::Params::Tcp(TcpParams { port: port.into() })),
        )
        .await
        .unwrap();
    let control = stream.control();
    // Stall beyond both old one-second waits. The payload exceeds every per-stream queue.
    tokio::time::sleep(Duration::from_secs(3)).await;
    let mut received = Vec::new();
    tokio::time::timeout(Duration::from_secs(30), async {
        // Stall again with a finite suffix in flight, so target EOF is reached while the
        // gateway's output queue and Data RPC still contain unread output.
        while received.len() < payload.len() - 400 * 1024 {
            match stream.receiver.recv().await.unwrap() {
                Some(bytes) => received.extend(bytes),
                None => break,
            }
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        while let Some(bytes) = stream.receiver.recv().await.unwrap() {
            received.extend(bytes);
        }
    })
    .await
    .expect("finite output did not finish draining");
    assert_eq!(
        received.len(),
        payload.len(),
        "StreamExit truncated queued TCP output"
    );
    assert_eq!(received, payload, "TCP output changed byte order");
    assert_eq!(control.wait_exit().await.unwrap(), 0);
    target.await.unwrap();
    f.running.shutdown().await;
}

fn launch_fixture(f: &Fixture) -> Daemon {
    let cert =
        f.ca.issue_client(&identity(), wrapt_gateway::now())
            .unwrap();
    std::fs::write(f.dir.path().join("cert.pem"), cert.cert_pem).unwrap();
    std::fs::write(f.dir.path().join("key.pem"), cert.key_pem).unwrap();
    launch(
        f.dir.path(),
        &f.dir.path().join("t"),
        f.running.tunnel_addr,
        &f.dir.path().join("run"),
    )
}

fn terminate(daemon: &Daemon) {
    assert!(
        Command::new("kill")
            .arg("-TERM")
            .arg(daemon.child.id().to_string())
            .status()
            .unwrap()
            .success()
    );
}

fn tmux(daemon: &Daemon, args: &[&str]) -> String {
    let output = Command::new("tmux")
        .arg("-S")
        .arg(&daemon.socket)
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "tmux {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

async fn fill_recording_chunk(daemon: &Daemon, target: &str) {
    poll(|| {
        tmux(
            daemon,
            &["display-message", "-p", "-t", target, "#{pane_pipe}"],
        ) == "1"
    })
    .await;
    tmux(
        daemon,
        &[
            "send-keys",
            "-t",
            target,
            "head -c 1200000 /dev/zero | tr '\\000' x",
            "Enter",
        ],
    );
}

async fn rejection_does_not_starve_other_panes(status: u16, completion: bool) {
    if !tmux_available() {
        return;
    }
    let f = Fixture::new().await;
    *f.core.state.pending.lock().unwrap() = true;
    let statuses = if completion {
        &f.core.state.completion_statuses
    } else {
        &f.core.state.recording_statuses
    };
    statuses.lock().unwrap().insert("agent".into(), status);
    let mut daemon = launch_fixture(&f);
    poll(|| f.running.registry.len() == 1).await;
    fill_recording_chunk(&daemon, "th-1:agent").await;
    poll(|| {
        f.core
            .requests("/recordings")
            .iter()
            .any(|r| r.json["window"] == "agent")
    })
    .await;
    // threadd starts tmux with only the agent window (OS5c-3); open a second one as a person
    // would over SSH.
    tmux(
        &daemon,
        &["new-window", "-d", "-t", "=th-1:", "-n", "shell"],
    );
    fill_recording_chunk(&daemon, "th-1:shell").await;
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let registrations = f.core.requests("/recordings");
            if registrations
                .iter()
                .filter(|r| r.json["window"] == "shell")
                .any(|r| {
                    f.core
                        .requests(":complete")
                        .iter()
                        .any(|done| done.path.contains(r.json["recording_id"].as_str().unwrap()))
                })
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(30)).await;
        }
    })
    .await
    .expect("rejected agent header starved healthy shell recording");
    if status == 503 {
        poll(|| {
            f.core
                .requests("/recordings")
                .iter()
                .filter(|r| r.json["window"] == "agent")
                .count()
                >= 2
        })
        .await;
    }
    terminate(&daemon);
    poll(|| daemon.child.try_wait().unwrap().is_some()).await;
    let registrations = f.core.requests("/recordings");
    assert!(
        registrations.iter().any(|r| r.json["window"] == "shell"),
        "rejected agent header starved healthy shell recording"
    );
    let rejected: Vec<_> = registrations
        .iter()
        .filter(|r| r.json["window"] == "agent")
        .collect();
    assert!(!rejected.is_empty());
    let id = rejected[0].json["recording_id"].as_str().unwrap();
    assert!(
        f.core
            .requests(":complete")
            .iter()
            .any(|r| !r.path.contains(id)),
        "healthy recording never completed"
    );
    if status == 503 {
        assert!(
            rejected.len() > 1,
            "transiently rejected evidence must remain retryable"
        );
    } else {
        assert_eq!(rejected.len(), 1, "permanently rejected header was retried");
        let retained: Vec<_> = std::fs::read_dir(f.dir.path().join("run/spool/rejected"))
            .expect("rejected evidence area missing")
            .map(|entry| entry.unwrap().path())
            .collect();
        let gzip = retained
            .iter()
            .find(|path| path.extension().is_some_and(|e| e == "gz"))
            .expect("rejected gzip was lost");
        assert!(gzip.file_name().unwrap().to_string_lossy().starts_with(id));
        assert!(
            gzip.with_extension("meta").is_file(),
            "rejected metadata was lost"
        );
        assert!(!std::fs::read(gzip).unwrap().is_empty());
    }
    f.running.shutdown().await;
}

#[tokio::test]
async fn real_threadd_permanent_registration_rejection_retains_evidence_and_uploads_other_panes() {
    rejection_does_not_starve_other_panes(400, false).await;
}

#[tokio::test]
async fn real_threadd_permanent_completion_rejection_retains_evidence_and_uploads_other_panes() {
    rejection_does_not_starve_other_panes(422, true).await;
}

#[tokio::test]
async fn real_threadd_transient_rejection_does_not_starve_other_panes() {
    rejection_does_not_starve_other_panes(503, false).await;
}

#[tokio::test]
async fn real_threadd_window_with_slash_uploads_with_core_component_validation() {
    if !tmux_available() {
        return;
    }
    let f = Fixture::new().await;
    *f.core.state.pending.lock().unwrap() = true;
    let mut daemon = launch_fixture(&f);
    poll(|| f.running.registry.len() == 1).await;
    tmux(
        &daemon,
        &["new-window", "-d", "-t", "th-1", "-n", "feature/api"],
    );
    fill_recording_chunk(&daemon, "th-1:feature/api").await;
    poll(|| !f.core.requests("/recordings").is_empty()).await;
    terminate(&daemon);
    poll(|| daemon.child.try_wait().unwrap().is_some()).await;
    let registrations = f.core.requests("/recordings");
    let recording = registrations
        .iter()
        .find(|r| r.json["window"] == "feature%2Fapi")
        .expect("feature/api was not encoded as an accepted object-key component");
    let id = recording.json["recording_id"].as_str().unwrap();
    assert!(
        f.core
            .requests(":complete")
            .iter()
            .any(|r| r.path.contains(id)),
        "feature/api recording did not upload and complete"
    );
    assert!(
        !registrations
            .iter()
            .any(|r| r.json["window"] == "feature/api")
    );
    f.running.shutdown().await;
}
