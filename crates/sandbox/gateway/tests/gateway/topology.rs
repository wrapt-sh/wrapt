//! Opt-in Docker Desktop topology: a real threadd, TCP relay, tmux, sshd and preview server.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use common::{browser::*, *};
use futures_util::{SinkExt, StreamExt};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    path::Path,
    process::{Command, Output, Stdio},
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;
use wrapt_tunnel_api::TunnelCa;

const RELAY: &str =
    "haproxy:3.2.26-alpine@sha256:5893840576071e6217cd52ebdcc14f454c6f7a631056fa6f4e0f40d3cac4215b";
const STANDIN: &str = "wrapt-console-standin:dev";
// Also catches a missing build definition during the ordinary, Docker-free compilation check.
const _: &str = include_str!("../../../../../dev/console/standin.Dockerfile");
const WAIT: Duration = Duration::from_secs(45);
const PREVIEW_PORT: u16 = 18080;

fn docker() -> Command {
    let mut command = Command::new("docker");
    command.args(["--context", "default"]);
    for variable in [
        "DOCKER_HOST",
        "DOCKER_CONTEXT",
        "DOCKER_TLS",
        "DOCKER_TLS_VERIFY",
        "DOCKER_CERT_PATH",
    ] {
        command.env_remove(variable);
    }
    command
}

fn success(output: Output, stage: &str) -> Vec<u8> {
    assert!(
        output.status.success(),
        "{stage}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn checked(args: &[&str]) -> Vec<u8> {
    success(
        docker()
            .args(args)
            .output()
            .expect("Docker Desktop CLI required"),
        &args.join(" "),
    )
}

fn stdin(command: &mut Command, bytes: &[u8]) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(bytes).unwrap();
    child.wait_with_output().unwrap()
}

/// Resources are recorded before creation, so setup failures and assertion panics also clean up.
struct DockerScope {
    containers: Vec<String>,
    networks: Vec<String>,
    images: Vec<String>,
}

impl Drop for DockerScope {
    fn drop(&mut self) {
        for name in self.containers.iter().rev() {
            let _ = docker().args(["rm", "--force", "--volumes", name]).output();
        }
        for name in self.networks.iter().rev() {
            let _ = docker().args(["network", "rm", name]).output();
        }
        for name in self.images.iter().rev() {
            let _ = docker().args(["image", "rm", name]).output();
        }
    }
}

struct Bridge(tokio::task::JoinHandle<()>);
impl Drop for Bridge {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn ssh_bridge(gateway: std::net::SocketAddr, ticket: String) -> (u16, Bridge) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        let ws = connect(gateway, "ssh", &ticket, false, None).await.unwrap();
        let (mut send, mut receive) = ws.split();
        let (mut read, mut write) = tcp.into_split();
        let upload = async {
            let mut buffer = [0_u8; 16384];
            loop {
                let count = read.read(&mut buffer).await.unwrap();
                if count == 0 {
                    break;
                }
                send.send(Message::Binary(buffer[..count].to_vec().into()))
                    .await
                    .unwrap();
            }
        };
        let download = async {
            while let Some(message) = receive.next().await {
                match message.unwrap() {
                    Message::Binary(bytes) => write.write_all(&bytes).await.unwrap(),
                    Message::Close(_) => break,
                    _ => {}
                }
            }
        };
        tokio::select! { () = upload => {}, () = download => {} }
    });
    (port, Bridge(task))
}

async fn ssh(
    gateway: std::net::SocketAddr,
    signer: &Signer,
    key: &Path,
    certificate: Option<&Path>,
) -> Output {
    let (port, _bridge) = ssh_bridge(gateway, signer.ticket("ssh", "interactive", "@maya")).await;
    let mut ssh = tokio::process::Command::new("ssh");
    ssh.kill_on_drop(true)
        .arg("-F")
        .arg("/dev/null")
        .args([
            "-o",
            "BatchMode=yes",
            "-o",
            "IdentitiesOnly=yes",
            "-o",
            "IdentityAgent=none",
            "-o",
            "StrictHostKeyChecking=no",
            "-o",
            "UserKnownHostsFile=/dev/null",
            "-o",
            "ForwardAgent=no",
            "-o",
            "ConnectTimeout=15",
            "-i",
        ])
        .arg(key)
        .arg("-p")
        .arg(port.to_string());
    if let Some(certificate) = certificate {
        ssh.arg("-o")
            .arg(format!("CertificateFile={}", certificate.display()));
    } else {
        ssh.args(["-o", "CertificateFile=none"]);
    }
    ssh.args([
        "dev@127.0.0.1",
        "printf 'ssh-%s\\n' certificate-authenticated",
    ]);
    tokio::time::timeout(WAIT, ssh.output())
        .await
        .unwrap()
        .unwrap()
}

async fn terminal_until(ws: &mut Browser, needle: &str) {
    let mut output = Vec::new();
    let result = tokio::time::timeout(WAIT, async {
        loop {
            match ws.next().await.expect("console closed").unwrap() {
                Message::Binary(bytes) => output.extend(bytes),
                Message::Ping(_) => ws.flush().await.unwrap(),
                Message::Text(text) => {
                    let frame: serde_json::Value = serde_json::from_str(&text).unwrap();
                    assert_ne!(frame["t"], "error", "{frame}");
                }
                Message::Close(reason) => panic!("console closed: {reason:?}"),
                _ => {}
            }
            if String::from_utf8_lossy(&output).contains(needle) {
                break;
            }
        }
    })
    .await;
    assert!(
        result.is_ok(),
        "missing {needle:?}: {}",
        String::from_utf8_lossy(&output)
    );
}

fn runtime_file(container: &str, path: &str, bytes: &[u8]) {
    success(
        stdin(
            docker().args([
                "exec",
                "--interactive",
                container,
                "sh",
                "-ec",
                "umask 077; cat > \"$1\"; chmod 600 \"$1\"",
                "sh",
                path,
            ]),
            bytes,
        ),
        "runtime file delivery",
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "needs Docker Desktop, dev/console-gateway.sh standin-build and the pinned haproxy image"]
async fn topology_console_ssh_preview_recording_and_public_isolation() {
    // Image preparation is explicit: this test never pulls, builds or deletes shared images.
    for image in [STANDIN, RELAY] {
        assert!(
            docker()
                .args(["image", "inspect", image])
                .output()
                .unwrap()
                .status
                .success(),
            "missing {image}; run dev/console-gateway.sh standin-build and docker --context default pull {RELAY} first"
        );
    }
    let suffix = uuid::Uuid::new_v4().simple().to_string();
    let thread = format!("wrapt-console-thread-{suffix}");
    let relay = format!("wrapt-console-relay-{suffix}");
    let probe = format!("wrapt-console-probe-{suffix}");
    let internal = format!("wrapt-console-internal-{suffix}");
    let outbound = format!("wrapt-console-out-{suffix}");
    let standin_image = format!("wrapt-console-standin-{suffix}:test");
    let relay_image = format!("wrapt-console-relay-{suffix}:test");
    let _scope = DockerScope {
        containers: vec![relay.clone(), thread.clone(), probe.clone()],
        networks: vec![outbound.clone(), internal.clone()],
        images: vec![standin_image.clone(), relay_image.clone()],
    };
    checked(&["tag", STANDIN, &standin_image]);
    checked(&["tag", RELAY, &relay_image]);
    let dir = tempfile::tempdir().unwrap();
    let ca = TunnelCa::generate(wrapt_gateway::now()).unwrap();
    ca.write_dir(dir.path()).unwrap();
    let core = FakeCore::start().await;
    *core.state.pending.lock().unwrap() = true;
    let signer = Signer::new(&core);
    let mut config = settings(&core, dir.path());
    config.public_listen = "127.0.0.1:8090".parse().unwrap();
    config.tunnel_listen = "127.0.0.1:8091".parse().unwrap();
    let gateway = wrapt_gateway::start(config, wrapt_gateway::tunnel::Timings::default())
        .await
        .unwrap();
    assert!(gateway.public_addr.ip().is_loopback() && gateway.tunnel_addr.ip().is_loopback());
    checked(&["network", "create", &outbound]);
    checked(&[
        "network",
        "create",
        "--internal",
        "--opt",
        "com.docker.network.bridge.gateway_mode_ipv4=isolated",
        &internal,
    ]);
    let relay_config = "global\n    log stdout format raw local0\ndefaults\n    mode tcp\n    timeout connect 10s\n    timeout client 1h\n    timeout server 1h\nfrontend tunnel\n    bind :443\n    default_backend gateway\nbackend gateway\n    server mac host.docker.internal:8091\n";
    checked(&[
        "run",
        "--detach",
        "--name",
        &relay,
        "--label",
        "harness.managed=true",
        "--label",
        "harness.kind=plane",
        "--network",
        &outbound,
        "--sysctl",
        "net.ipv4.ip_unprivileged_port_start=443",
        "--entrypoint",
        "/bin/sh",
        &relay_image,
        "-ec",
        "printf \"%s\\n\" \"$1\" > /tmp/haproxy.cfg; exec haproxy -W -db -f /tmp/haproxy.cfg",
        "sh",
        relay_config,
    ]);
    checked(&[
        "network",
        "connect",
        "--alias",
        "tunnel.sb.wrapt.example",
        &internal,
        &relay,
    ]);
    checked(&[
        "run",
        "--detach",
        "--name",
        &thread,
        "--network",
        &internal,
        "--tmpfs",
        "/run",
        "--tmpfs",
        "/run/lock",
        &standin_image,
    ]);
    assert_eq!(
        String::from_utf8(checked(&["exec", &thread, "wrapt-threadd", "--version"]))
            .unwrap()
            .trim(),
        env!("CARGO_PKG_VERSION")
    );
    // Start the image's runtime services only after tmpfs credentials are fully installed.
    checked(&[
        "exec",
        &thread,
        "mkdir",
        "-p",
        "/run/wrapt/tunnel",
        "/run/wrapt/ssh",
    ]);
    let cert = ca.issue_client(&identity(), wrapt_gateway::now()).unwrap();
    runtime_file(
        &thread,
        "/run/wrapt/tunnel/ca.pem",
        ca.cert_pem().as_bytes(),
    );
    runtime_file(
        &thread,
        "/run/wrapt/tunnel/key.pem",
        cert.key_pem.as_bytes(),
    );
    runtime_file(
        &thread,
        "/run/wrapt/tunnel/cert.pem",
        cert.cert_pem.as_bytes(),
    );
    let ssh_ca = dir.path().join("ssh-ca");
    let user_key = dir.path().join("user");
    for key in [&ssh_ca, &user_key] {
        success(
            Command::new("ssh-keygen")
                .args([
                    "-q",
                    "-t",
                    "ed25519",
                    "-N",
                    "",
                    "-C",
                    "maya@wrapt.example",
                    "-f",
                ])
                .arg(key)
                .output()
                .unwrap(),
            "generate SSH key",
        );
    }
    runtime_file(
        &thread,
        "/run/wrapt/ssh/user_ca.pub",
        &std::fs::read(ssh_ca.with_extension("pub")).unwrap(),
    );
    // No auto-discovered certificate exists yet, so this must fail even though /ssh works.
    checked(&["exec", &thread, "touch", "/run/wrapt/console-ready"]);
    poll(|| gateway.registry.len() == 1).await;
    // Observe the recorder's real pipe-pane attachment before producing the
    // marker whose presence in stored asciicast we assert below.
    poll(|| {
        let output = docker()
            .args([
                "exec",
                "--user",
                "dev",
                &thread,
                "tmux",
                "-S",
                "/run/wrapt/tmux.sock",
                "display-message",
                "-p",
                "-t",
                "th-1:agent.0",
                "#{pane_pipe}",
            ])
            .output()
            .unwrap();
        output.status.success() && String::from_utf8_lossy(&output.stdout).trim() == "1"
    })
    .await;
    let host_probe = "import socket,sys\ns=socket.socket();s.settimeout(3)\ntry: s.connect((sys.argv[1],int(sys.argv[2])))\nexcept OSError: sys.exit(0)\nsys.exit(1)\n";
    // A working tunnel above is the positive control for the internal-network probe.
    checked(&[
        "exec",
        &thread,
        "python3",
        "-c",
        host_probe,
        "host.docker.internal",
        "8090",
    ]);
    // Probe the relay's network namespace with Python from the stand-in image,
    // rather than treating a missing/unsupported netcat as proof of isolation.
    checked(&[
        "run",
        "--rm",
        "--name",
        &probe,
        "--network",
        &format!("container:{relay}"),
        "--entrypoint",
        "python3",
        &standin_image,
        "-c",
        "import socket; socket.create_connection(('host.docker.internal',8091),3).close()",
    ]);
    checked(&[
        "run",
        "--rm",
        "--name",
        &probe,
        "--network",
        &format!("container:{relay}"),
        "--entrypoint",
        "python3",
        &standin_image,
        "-c",
        host_probe,
        "host.docker.internal",
        "8090",
    ]);
    let mut console = connect(
        gateway.public_addr,
        "console",
        &signer.ticket("console", "interactive", "@maya"),
        true,
        Some("http://app.wrapt.example"),
    )
    .await
    .unwrap();
    frame(&mut console, "status").await;
    assert!(!bytes(&mut console).await.is_empty());
    let marker = format!("console-{suffix}");
    console
        .send(Message::Binary(
            format!("printf 'console-%s\\n' {suffix}\r")
                .into_bytes()
                .into(),
        ))
        .await
        .unwrap();
    terminal_until(&mut console, &marker).await;
    assert!(
        !ssh(gateway.public_addr, &signer, &user_key, None)
            .await
            .status
            .success(),
        "uncertified SSH key was accepted"
    );
    success(
        Command::new("ssh-keygen")
            .arg("-s")
            .arg(&ssh_ca)
            .args(["-I", "@maya/TH-1", "-n", "dev", "-V", "-1m:+15m"])
            .arg(user_key.with_extension("pub"))
            .output()
            .unwrap(),
        "sign OpenSSH user certificate",
    );
    let certificate = dir.path().join("user-cert.pub");
    assert_eq!(
        success(
            ssh(gateway.public_addr, &signer, &user_key, Some(&certificate)).await,
            "SSH through /ssh"
        ),
        b"ssh-certificate-authenticated\n"
    );
    let client = common::preview::client();
    let host = common::preview::host(PREVIEW_PORT);
    let mut auth_url =
        reqwest::Url::parse(&format!("http://{}/__wrapt/auth", gateway.public_addr)).unwrap();
    auth_url
        .query_pairs_mut()
        .append_pair("ticket", &common::preview::ticket(&signer, PREVIEW_PORT))
        .append_pair("next", "/marker.txt");
    let auth = client
        .get(auth_url)
        .header("host", &host)
        .send()
        .await
        .unwrap();
    assert_eq!(auth.status(), 302);
    let cookie = auth.headers()["set-cookie"]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let response = client
        .get(format!("http://{}/marker.txt", gateway.public_addr))
        .header("host", &host)
        .header("cookie", cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.text().await.unwrap(), "wrapt console preview\n");
    console.close(None).await.unwrap();
    // Only this container's daemon receives SIGTERM; its shutdown flushes real pane recordings.
    // Docker bounds the wait if the daemon fails to finish its ten-second flush.
    checked(&["stop", "--time", "20", &thread]);
    assert_eq!(
        String::from_utf8(checked(&[
            "inspect",
            "--format",
            "{{.State.ExitCode}}",
            &thread
        ]))
        .unwrap()
        .trim(),
        "0",
        "threadd shutdown failed"
    );
    poll(|| !core.requests(":complete").is_empty()).await;
    let uploads = core.requests("/upload");
    assert!(!uploads.is_empty());
    let mut recordings: std::collections::BTreeMap<
        String,
        std::collections::BTreeMap<u64, Vec<u8>>,
    > = std::collections::BTreeMap::new();
    for upload in &uploads {
        assert_eq!(upload.method, "PUT");
        assert!(upload.bytes.starts_with(&[0x1f, 0x8b]));
        assert!(!upload.headers.contains_key("authorization"));
        let digest = format!("{:x}", Sha256::digest(&upload.bytes));
        let requests = core.requests("/recordings");
        let meta = &requests
            .iter()
            .find(|recording| recording.json["sha256"] == digest)
            .unwrap()
            .json;
        assert_eq!(meta["bytes"], upload.bytes.len());
        assert_eq!(meta["machine_id"], "machine-1");
        assert_eq!(meta["sandbox_id"], "th-1");
        recordings
            .entry(meta["recording_id"].as_str().unwrap().into())
            .or_default()
            .insert(meta["seq"].as_u64().unwrap(), upload.bytes.to_vec());
    }
    // The fake core retained the gzip bytes. Parse actual asciicast and require the console output.
    let mut recording = Command::new("python3");
    recording.args(["-c", "import gzip,json,sys\nrows=[json.loads(x) for x in gzip.decompress(sys.stdin.buffer.read()).splitlines()]\nassert rows[0]['version']==2\nprint(''.join(row[2] for row in rows[1:] if row[1]=='o'))\n"]);
    let output: Vec<u8> = recordings
        .values()
        .flat_map(|chunks| {
            let gzip: Vec<u8> = chunks.values().flatten().copied().collect();
            success(stdin(&mut recording, &gzip), "stored asciicast parses")
        })
        .collect();
    assert!(String::from_utf8_lossy(&output).contains(&marker));
    gateway.shutdown().await;
}
