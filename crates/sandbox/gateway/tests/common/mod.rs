#![allow(dead_code, clippy::unwrap_used)]

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::{
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    response::Response,
};
use http::{HeaderMap, StatusCode};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity};
use wrapt_config::Secret;
use wrapt_gateway::{Running, Settings, start, tunnel::Timings};
use wrapt_tunnel_api::{
    IssuedCert, TunnelCa, TunnelIdentity,
    proto::{self, Chunk, ControlMsg, chunk, control_msg, tunnel_client::TunnelClient},
};

/// The fictional staging object the fake core hands out for recording uploads.
pub const STAGING_OBJECT: &str = "incoming/recordings/test";

pub mod browser;
pub mod preview;

pub const TOKEN: &str = "gateway-test-token";

#[derive(Clone, Debug)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub headers: HeaderMap,
    pub bytes: Bytes,
    pub json: Value,
}

#[derive(Default)]
pub struct CoreState {
    pub seen: Mutex<Vec<Seen>>,
    pub machines: Mutex<HashMap<String, String>>,
    pub overrides: Mutex<HashMap<String, (u16, Value)>>,
    pub hangs: Mutex<HashSet<String>>,
    pub tunnel_reply_gates: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
    pub jwks: Mutex<Value>,
    pub used: Mutex<HashSet<String>>,
    pub pending: Mutex<bool>,
    pub recording_statuses: Mutex<HashMap<String, u16>>,
    pub completion_statuses: Mutex<HashMap<String, u16>>,
    pub base: Mutex<String>,
    pub access: Mutex<Value>,
}

pub struct FakeCore {
    pub state: Arc<CoreState>,
    pub url: String,
    task: tokio::task::JoinHandle<()>,
}

impl FakeCore {
    pub async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(CoreState::default());
        state
            .machines
            .lock()
            .unwrap()
            .insert("th-1".into(), "machine-1".into());
        state
            .machines
            .lock()
            .unwrap()
            .insert("th-2".into(), "machine-2".into());
        *state.base.lock().unwrap() = url.clone();
        *state.jwks.lock().unwrap() = json!({"keys": []});
        *state.access.lock().unwrap() = json!({"allowed":true,"mode":"interactive","role":"owner","handle":"@maya","frozen":false,"sandbox":{"sandbox_id":"th-1","machine_id":"machine-1","state":"ready"}});
        let app = axum::Router::new()
            .fallback(core_request)
            .with_state(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { state, url, task }
    }

    pub fn requests(&self, suffix: &str) -> Vec<Seen> {
        self.state
            .seen
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.ends_with(suffix))
            .cloned()
            .collect()
    }

    pub fn status(&self, path: &str, status: u16) {
        self.state
            .overrides
            .lock()
            .unwrap()
            .insert(path.into(), (status, json!({"code":"fake_error"})));
    }

    pub fn down(&self) {
        self.task.abort();
    }
}

impl Drop for FakeCore {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn core_request(State(s): State<Arc<CoreState>>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, 8 * 1024 * 1024).await.unwrap();
    let data = serde_json::from_slice::<Value>(&bytes).unwrap_or(Value::Null);
    let path = parts.uri.path().to_owned();
    s.seen.lock().unwrap().push(Seen {
        method: parts.method.to_string(),
        path: path.clone(),
        headers: parts.headers,
        bytes,
        json: data.clone(),
    });
    let hang = s.hangs.lock().unwrap().contains(&path);
    if hang {
        std::future::pending::<()>().await;
    }
    let (status, answer) = if let Some(value) = s.overrides.lock().unwrap().get(&path).cloned() {
        value
    } else if path == "/api/internal/tickets/jwks" {
        (200, s.jwks.lock().unwrap().clone())
    } else if path.ends_with(":consume") {
        if s.used.lock().unwrap().insert(path.clone()) {
            (
                200,
                json!({"audience":"console-gateway", "subject": "00000000-0000-0000-0000-000000000001"}),
            )
        } else {
            (409, json!({"code":"ticket_used"}))
        }
    } else if path.ends_with("/tunnels") {
        match s
            .machines
            .lock()
            .unwrap()
            .get(data["sandbox_id"].as_str().unwrap())
        {
            Some(machine) if machine == data["machine_id"].as_str().unwrap() => (
                200,
                json!({"thread_id":"00000000-0000-0000-0000-000000000001", "current":true}),
            ),
            Some(_) => (409, json!({"code":"stale_machine"})),
            None => (404, json!({"code":"not_found"})),
        }
    } else if path.ends_with("/recordings") {
        // The production core's service::component rule. Real tmux names must reach it
        // as one accepted object-key component, just as they do outside this fake.
        let valid = ["window", "pane"].into_iter().all(|field| {
            data[field].as_str().is_some_and(|name| {
                !name.is_empty()
                    && name.len() <= 200
                    && !matches!(name, "." | "..")
                    && !name.chars().any(|c| c.is_control() || "/\\".contains(c))
            })
        });
        let status = s
            .recording_statuses
            .lock()
            .unwrap()
            .get(data["window"].as_str().unwrap_or_default())
            .copied();
        if !valid {
            (400, json!({"code":"invalid_recording_component"}))
        } else if let Some(status) = status {
            (status, json!({"code":"recording_rejected"}))
        } else if *s.pending.lock().unwrap() {
            (
                200,
                json!({"state":"pending", "upload_url":format!("{}/upload", s.base.lock().unwrap()), "staging_key": STAGING_OBJECT}),
            )
        } else {
            (200, json!({"state":"ready"}))
        }
    } else if path.ends_with(":complete") {
        let window = s
            .seen
            .lock()
            .unwrap()
            .iter()
            .find(|seen| {
                seen.path.ends_with("/recordings")
                    && seen.json["recording_id"]
                        .as_str()
                        .is_some_and(|id| path.contains(id))
            })
            .and_then(|seen| seen.json["window"].as_str().map(str::to_owned));
        let status =
            window.and_then(|window| s.completion_statuses.lock().unwrap().get(&window).copied());
        if let Some(status) = status {
            (status, json!({"code":"completion_rejected"}))
        } else {
            (200, json!({"state":"ready"}))
        }
    } else if path.ends_with("/access") {
        let answer = s.access.lock().unwrap().clone();
        let results: Vec<_> = data["checks"]
            .as_array()
            .unwrap()
            .iter()
            .map(|check| {
                let mut result = answer.clone();
                result["id"] = check["id"].clone();
                if check["need"] == "read-only" && result["allowed"] == true {
                    result["mode"] = json!("read-only");
                }
                result
            })
            .collect();
        (200, json!({"results":results}))
    } else if path.ends_with("/ssh-ca") {
        (200, json!({"public_key":"ssh-ed25519 fictional"}))
    } else {
        (200, json!({"ok":true}))
    };
    let gate = s
        .tunnel_reply_gates
        .lock()
        .unwrap()
        .get(data["machine_id"].as_str().unwrap_or_default())
        .cloned();
    if path.ends_with("/tunnels")
        && let Some(gate) = gate
    {
        gate.notified().await;
    }
    Response::builder()
        .status(StatusCode::from_u16(status).unwrap())
        .header("content-type", "application/json")
        .body(Body::from(answer.to_string()))
        .unwrap()
}

pub fn identity() -> TunnelIdentity {
    TunnelIdentity::new("th-1", "TH-1", "machine-1").unwrap()
}

pub fn settings(core: &FakeCore, ca_dir: &std::path::Path) -> Settings {
    Settings {
        public_listen: "127.0.0.1:0".parse().unwrap(),
        tunnel_listen: "127.0.0.1:0".parse().unwrap(),
        app_origin: "http://app.wrapt.example".into(),
        environment: "development".into(),
        core_url: core.url.clone(),
        core_token: Secret::new(TOKEN),
        tunnel_ca_dir: ca_dir.to_owned(),
        tunnel_domain: "sb.wrapt.example".into(),
        preview_domain: "preview.localhost:8090".into(),
        preview_scheme: "http".into(),
    }
}

pub struct Fixture {
    pub core: FakeCore,
    pub running: Running,
    pub ca: TunnelCa,
    pub dir: tempfile::TempDir,
}

impl Fixture {
    pub async fn new() -> Self {
        Self::with_timings(Timings::default()).await
    }
    pub async fn with_timings(timings: Timings) -> Self {
        let core = FakeCore::start().await;
        let dir = tempfile::tempdir().unwrap();
        let ca = TunnelCa::generate(wrapt_gateway::now()).unwrap();
        ca.write_dir(dir.path()).unwrap();
        let running = start(settings(&core, dir.path()), timings).await.unwrap();
        Self {
            core,
            running,
            ca,
            dir,
        }
    }
    pub async fn client_with(
        &self,
        cert: Option<&IssuedCert>,
    ) -> Result<TunnelClient<Channel>, tonic::transport::Error> {
        let mut tls = ClientTlsConfig::new()
            .domain_name("tunnel.sb.wrapt.example")
            .ca_certificate(Certificate::from_pem(self.ca.cert_pem()));
        if let Some(cert) = cert {
            tls = tls.identity(Identity::from_pem(&cert.cert_pem, &cert.key_pem));
        }
        let channel = Endpoint::from_shared(format!("https://{}", self.running.tunnel_addr))
            .unwrap()
            .tls_config(tls)?
            .connect_timeout(Duration::from_secs(10))
            .connect()
            .await?;
        Ok(TunnelClient::new(channel))
    }
    pub async fn client(&self, identity: &TunnelIdentity) -> TunnelClient<Channel> {
        let cert = self
            .ca
            .issue_client(identity, wrapt_gateway::now())
            .unwrap();
        self.client_with(Some(&cert)).await.unwrap()
    }
    pub async fn connect(&self) -> Peer {
        Peer::connect(self.client(&identity()).await, &identity(), true).await
    }
    pub async fn count(&self, count: usize) {
        poll(|| self.running.registry.len() == count).await;
    }
}

pub struct Peer {
    pub client: TunnelClient<Channel>,
    pub tx: mpsc::Sender<ControlMsg>,
    pub incoming: tonic::Streaming<ControlMsg>,
    heartbeat: Option<tokio::task::JoinHandle<()>>,
}

impl Peer {
    pub async fn connect(
        mut client: TunnelClient<Channel>,
        identity: &TunnelIdentity,
        heartbeats: bool,
    ) -> Self {
        let (tx, rx) = mpsc::channel(128);
        tx.send(ControlMsg {
            msg: Some(control_msg::Msg::Hello(proto::Hello {
                sandbox_id: identity.sandbox_id.clone(),
                thread_key: identity.thread_key.clone(),
                machine_id: identity.machine_id.clone(),
                version: "test".into(),
                boot_id: "test".into(),
            })),
        })
        .await
        .unwrap();
        let incoming = client
            .control(ReceiverStream::new(rx))
            .await
            .unwrap()
            .into_inner();
        let heartbeat = heartbeats.then(|| {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(50));
                loop {
                    tick.tick().await;
                    if tx
                        .send(ControlMsg {
                            msg: Some(control_msg::Msg::Heartbeat(proto::Heartbeat { seq: 1 })),
                        })
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            })
        });
        Self {
            client,
            tx,
            incoming,
            heartbeat,
        }
    }
    pub async fn send(&self, msg: control_msg::Msg) {
        self.tx.send(ControlMsg { msg: Some(msg) }).await.unwrap();
    }
    pub async fn next(&mut self) -> control_msg::Msg {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let msg = self.incoming.message().await.unwrap().unwrap().msg.unwrap();
                if !matches!(msg, control_msg::Msg::Heartbeat(_)) {
                    return msg;
                }
            }
        })
        .await
        .unwrap()
    }
    pub async fn data(
        &mut self,
        id: u64,
        kind: proto::StreamKind,
    ) -> (mpsc::Sender<Chunk>, tonic::Streaming<Chunk>) {
        let (tx, rx) = mpsc::channel(16);
        tx.send(Chunk {
            msg: Some(chunk::Msg::Open(proto::Open {
                stream_id: id,
                kind: kind.into(),
                recording: None,
            })),
        })
        .await
        .unwrap();
        let response = self
            .client
            .data(ReceiverStream::new(rx))
            .await
            .unwrap()
            .into_inner();
        (tx, response)
    }
}
impl Drop for Peer {
    fn drop(&mut self) {
        if let Some(task) = self.heartbeat.take() {
            task.abort();
        }
    }
}

pub async fn poll(mut predicate: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !predicate() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

pub fn fast_timings() -> Timings {
    Timings {
        heartbeat_interval: Duration::from_secs(1),
        recheck_interval: Duration::from_millis(100),
        authorization_validity: Duration::from_secs(2),
        ..Timings::default()
    }
}
