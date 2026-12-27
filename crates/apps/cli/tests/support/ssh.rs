//! Fake console API and SSH gateway; no database or VM required.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::Path;
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::Router;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::SinkExt;
use serde_json::{Value, json};
use ssh_key::certificate::{Builder, CertType};
use ssh_key::private::Ed25519Keypair;
use ssh_key::{LineEnding, PrivateKey, PublicKey};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use wrapt_cli::Env;
use wrapt_console_api::dto::{SshCertRequest, SshCertResponse};
use wrapt_core::time::{Clock, SystemClock};

pub const TOKEN: &str = "hrn_ssh_fixture";
pub const TICKET: &str = "ssh+/=& ticket";
pub const WAIT: Duration = Duration::from_secs(20);

pub fn now() -> u64 {
    u64::try_from(SystemClock.now().as_jiff().as_second()).unwrap()
}

pub fn key() -> PrivateKey {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).unwrap();
    PrivateKey::from(Ed25519Keypair::from_seed(&seed))
}

pub fn certificate(ca: &PrivateKey, public: &PublicKey, after: u64, before: u64) -> String {
    let mut builder = Builder::new(vec![1; 32], public.key_data().clone(), after, before).unwrap();
    builder
        .cert_type(CertType::User)
        .unwrap()
        .key_id("@maya/TH-1")
        .unwrap()
        .valid_principal("dev")
        .unwrap()
        .extension("permit-pty", "")
        .unwrap()
        .extension("permit-port-forwarding", "")
        .unwrap();
    builder.sign(ca).unwrap().to_openssh().unwrap()
}

pub fn write_identity(dir: &Path, ca: &PrivateKey, remaining: i64) -> PrivateKey {
    std::fs::create_dir_all(dir).unwrap();
    let private = key();
    std::fs::write(
        dir.join("th-1"),
        private.to_openssh(LineEnding::LF).unwrap().as_bytes(),
    )
    .unwrap();
    let before = u64::try_from(i64::try_from(now()).unwrap() + remaining).unwrap();
    let cert = certificate(ca, private.public_key(), now() - 3600, before);
    std::fs::write(dir.join("th-1-cert.pub"), cert).unwrap();
    private
}

#[derive(Clone, Copy, Default)]
pub enum Gateway {
    #[default]
    Echo,
    Refuse,
    Close,
    Sshd(SocketAddr),
}

#[derive(Default)]
pub struct Options {
    pub gateway: Gateway,
    pub cert_error: bool,
    pub ticket_error: bool,
}

pub struct Api {
    pub ca: PrivateKey,
    pub cert_calls: AtomicUsize,
    pub ticket_calls: AtomicUsize,
    pub requests: Mutex<Vec<(String, HeaderMap, Value)>>,
    pub upgrades: Mutex<Vec<HeaderMap>>,
    pub closes: AtomicUsize,
    url: String,
    options: Options,
}

pub struct Server {
    pub url: String,
    pub api: Arc<Api>,
    task: JoinHandle<()>,
}

fn problem(message: &str) -> Response {
    (StatusCode::FORBIDDEN, [(header::CONTENT_TYPE, "application/problem+json")],
        Json(json!({"type":"https://wrapt.example/problems/forbidden", "title":"Forbidden", "status":403, "code":"forbidden", "detail":message})))
        .into_response()
}

async fn issue(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    api.cert_calls.fetch_add(1, Ordering::SeqCst);
    api.requests
        .lock()
        .unwrap()
        .push(("cert".into(), headers, body.clone()));
    if api.options.cert_error {
        return problem("Certificate access was refused by the API.");
    }
    let request: SshCertRequest = serde_json::from_value(body).unwrap();
    let public = PublicKey::from_openssh(&request.public_key).unwrap();
    let after = now() - 60;
    let before = now() + 900;
    Json(SshCertResponse {
        certificate: certificate(&api.ca, &public, after, before),
        valid_after: jiff::Timestamp::from_second(i64::try_from(after).unwrap()).unwrap(),
        valid_before: jiff::Timestamp::from_second(i64::try_from(before).unwrap()).unwrap(),
        principal: "dev".into(),
        key_id: "@maya/TH-1".into(),
    })
    .into_response()
}

async fn ticket(
    State(api): State<Arc<Api>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    api.ticket_calls.fetch_add(1, Ordering::SeqCst);
    api.requests
        .lock()
        .unwrap()
        .push(("ticket".into(), headers, body));
    if api.options.ticket_error {
        return problem("Ticket access was refused by the API.");
    }
    Json(json!({"url": format!("{}/ssh?route=ssh", api.url.replace("http://", "ws://")), "ticket":TICKET, "expires_in":60,"mode":"interactive"})).into_response()
}

async fn upgrade(
    State(api): State<Arc<Api>>,
    Query(query): Query<std::collections::HashMap<String, String>>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    assert_eq!(query.get("ticket").unwrap(), TICKET);
    assert_eq!(query.get("route").unwrap(), "ssh");
    api.upgrades.lock().unwrap().push(headers);
    match api.options.gateway {
        Gateway::Refuse => problem("The gateway refused the SSH upgrade."),
        Gateway::Echo => ws.on_upgrade(move |socket| echo(socket, api)),
        Gateway::Close => ws.on_upgrade(|mut socket| async move {
            socket
                .send(Message::Binary(b"SSH closed\0\xff".to_vec().into()))
                .await
                .unwrap();
            socket.send(Message::Close(None)).await.unwrap();
            while let Some(Ok(message)) = socket.recv().await {
                if matches!(message, Message::Close(_)) {
                    return;
                }
            }
        }),
        Gateway::Sshd(addr) => ws.on_upgrade(move |socket| splice(socket, addr)),
    }
}

async fn echo(mut socket: WebSocket, api: Arc<Api>) {
    while let Some(Ok(message)) = socket.recv().await {
        match message {
            Message::Binary(bytes) => {
                if socket.send(Message::Binary(bytes)).await.is_err() {
                    return;
                }
            }
            Message::Close(_) => {
                api.closes.fetch_add(1, Ordering::SeqCst);
                let _ = socket.close().await;
                return;
            }
            Message::Ping(_) | Message::Pong(_) => {}
            other @ Message::Text(_) => panic!("unexpected SSH frame: {other:?}"),
        }
    }
}

async fn splice(mut socket: WebSocket, addr: SocketAddr) {
    let mut tcp = TcpStream::connect(addr).await.unwrap();
    let mut bytes = vec![0; 32 * 1024];
    loop {
        tokio::select! {
            message = socket.recv() => match message {
                Some(Ok(Message::Binary(bytes))) => {
                    if tcp.write_all(&bytes).await.is_err() { return; }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {},
                _ => { let _ = tcp.shutdown().await; return; }
            },
            read = tcp.read(&mut bytes) => match read {
                Ok(0) | Err(_) => { let _ = socket.send(Message::Close(None)).await; return; }
                Ok(n) => if socket.send(Message::Binary(bytes[..n].to_vec().into())).await.is_err() { return; },
            },
        }
    }
}

impl Server {
    pub async fn start(options: Options) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let api = Arc::new(Api {
            ca: key(),
            cert_calls: AtomicUsize::new(0),
            ticket_calls: AtomicUsize::new(0),
            requests: Mutex::default(),
            upgrades: Mutex::default(),
            closes: AtomicUsize::new(0),
            url: url.clone(),
            options,
        });
        let router = Router::new()
            .route("/api/v1/threads/TH-1/ssh-cert", post(issue))
            .route("/api/v1/threads/TH-1/console/ticket", post(ticket))
            .route("/ssh", get(upgrade))
            .with_state(api.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self { url, api, task }
    }

    pub fn env(&self, home: &Path) -> Env {
        Env::empty()
            .with_var("HOME", home.to_str().unwrap())
            .with_var("WRAPT_URL", &self.url)
            .with_var("WRAPT_TOKEN", TOKEN)
    }

    pub fn command(&self, home: &Path) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_wrapt"));
        for (name, _) in std::env::vars() {
            if name.starts_with("WRAPT_") {
                cmd.env_remove(name);
            }
        }
        cmd.env_remove("XDG_CONFIG_HOME")
            .env("HOME", home)
            .env("WRAPT_URL", &self.url)
            .env("WRAPT_TOKEN", TOKEN);
        cmd
    }

    pub fn assert_requests(&self) {
        for (_, headers, _) in self.api.requests.lock().unwrap().iter() {
            assert_eq!(
                headers.get(header::AUTHORIZATION).unwrap(),
                &format!("Bearer {TOKEN}")
            );
            assert!(headers.contains_key("idempotency-key"));
        }
        for headers in self.api.upgrades.lock().unwrap().iter() {
            assert!(!headers.contains_key(header::ORIGIN));
            assert!(!headers.contains_key(header::SEC_WEBSOCKET_PROTOCOL));
            assert!(!headers.contains_key(header::AUTHORIZATION));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Kill and reap only the process this test started, including during unwinding.
pub struct Process(pub Child);

impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

pub fn wait_output(mut command: Command, stdin: Option<Vec<u8>>) -> Output {
    wait(&mut command, stdin, false)
}

pub fn wait_output_open_stdin(mut command: Command) -> Output {
    wait(&mut command, None, true)
}

fn wait(command: &mut Command, stdin: Option<Vec<u8>>, keep_open: bool) -> Output {
    use std::io::{Read, Write};
    let mut child = Process(
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
    );
    let writer = if keep_open {
        None
    } else {
        let mut input = child.0.stdin.take().unwrap();
        Some(std::thread::spawn(move || {
            if let Some(bytes) = stdin {
                let _ = input.write_all(&bytes);
            }
        }))
    };
    let mut stdout = child.0.stdout.take().unwrap();
    let out = std::thread::spawn(move || {
        let mut b = Vec::new();
        stdout.read_to_end(&mut b).unwrap();
        b
    });
    let mut stderr = child.0.stderr.take().unwrap();
    let err = std::thread::spawn(move || {
        let mut b = Vec::new();
        stderr.read_to_end(&mut b).unwrap();
        b
    });
    let deadline = std::time::Instant::now() + WAIT;
    let (status, timed_out) = loop {
        if let Some(status) = child.0.try_wait().unwrap() {
            break (status, false);
        }
        if std::time::Instant::now() >= deadline {
            child.0.kill().unwrap();
            break (child.0.wait().unwrap(), true);
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    if let Some(writer) = writer {
        writer.join().unwrap();
    }
    let output = Output {
        status,
        stdout: out.join().unwrap(),
        stderr: err.join().unwrap(),
    };
    assert!(
        !timed_out,
        "child process timed out after {WAIT:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}
