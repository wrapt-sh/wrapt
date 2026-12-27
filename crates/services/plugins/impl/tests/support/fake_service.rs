//! A fake service plugin on loopback for the PL8 tests: it records every request it gets, verifies
//! webhook signatures with the SDK, serves `/healthz` and a minimal MCP endpoint (`/mcp`, JSON-RPC
//! `tools/list` and `tools/call`), and can be told to fail. Fictional data only; nothing leaves
//! the machine (it binds `127.0.0.1` on an ephemeral port).
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};
use wrapt_plugin_sdk::webhook_signature;

/// One request the fake received.
#[derive(Debug, Clone)]
pub struct Recorded {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// For a webhook: whether the signature verified under the configured secret.
    pub signature_valid: Option<bool>,
}

impl Recorded {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

/// What the fake does next.
#[derive(Debug, Clone, Default)]
pub struct Behaviour {
    /// Answer every request with this status (a failing service).
    pub fail_with: Option<u16>,
    /// Hold every answer this long, in milliseconds (a slow service).
    pub delay_ms: u64,
    /// The tools `tools/list` returns (an empty list when none).
    pub tools: Vec<Value>,
    /// The text `tools/call` returns.
    pub call_text: String,
    /// Where `/redirect` sends the caller (a 302), if set.
    pub redirect_to: Option<String>,
    /// How many bytes `/big` returns.
    pub big_bytes: usize,
    /// Answer `tools/call` (only) with this HTTP status.
    pub call_status: Option<u16>,
    /// Answer `tools/call` with a JSON-RPC result whose `isError` is true.
    pub call_is_error: bool,
}

struct Inner {
    secret: Mutex<Option<String>>,
    requests: Mutex<Vec<Recorded>>,
    behaviour: Mutex<Behaviour>,
    /// The unix time the signature check uses; `None` is the real clock.
    now: Mutex<Option<i64>>,
}

/// The running fake. It stops when dropped.
pub struct FakeService {
    pub addr: SocketAddr,
    inner: Arc<Inner>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeService {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn record(inner: &Inner, method: &str, path: &str, headers: &HeaderMap, body: &[u8]) -> usize {
    let mut list = inner.requests.lock().unwrap();
    list.push(Recorded {
        method: method.to_owned(),
        path: path.to_owned(),
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_owned()))
            .collect(),
        body: body.to_vec(),
        signature_valid: None,
    });
    list.len() - 1
}

async fn gate(inner: &Inner) -> Option<Response> {
    let b = inner.behaviour.lock().unwrap().clone();
    if b.delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(b.delay_ms)).await;
    }
    b.fail_with
        .map(|s| StatusCode::from_u16(s).unwrap().into_response())
}

async fn healthz(State(inner): State<Arc<Inner>>, headers: HeaderMap) -> Response {
    record(&inner, "GET", "/healthz", &headers, b"");
    if let Some(r) = gate(&inner).await {
        return r;
    }
    Json200(json!({"status": "ok"}))
}

#[allow(non_snake_case)]
fn Json200(v: Value) -> Response {
    (StatusCode::OK, axum::Json(v)).into_response()
}

async fn webhook(State(inner): State<Arc<Inner>>, headers: HeaderMap, body: Bytes) -> Response {
    let i = record(&inner, "POST", "/webhooks", &headers, &body);
    let secret = inner.secret.lock().unwrap().clone();
    let valid = match (secret, headers.get(webhook_signature::HEADER)) {
        (Some(secret), Some(h)) => {
            use wrapt_core::time::Clock as _;
            let now = inner
                .now
                .lock()
                .unwrap()
                .unwrap_or_else(|| wrapt_core::time::SystemClock.now().as_jiff().as_second());
            webhook_signature::verify_signature(
                secret.as_bytes(),
                h.to_str().unwrap_or_default(),
                &body,
                now,
                webhook_signature::TOLERANCE_SECS,
            )
            .is_ok()
        }
        _ => false,
    };
    inner.requests.lock().unwrap()[i].signature_valid = Some(valid);
    if let Some(r) = gate(&inner).await {
        return r;
    }
    if !valid {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    StatusCode::NO_CONTENT.into_response()
}

async fn redirect(State(inner): State<Arc<Inner>>, headers: HeaderMap) -> Response {
    record(&inner, "GET", "/redirect", &headers, b"");
    let to = inner.behaviour.lock().unwrap().redirect_to.clone();
    match to {
        Some(to) => (
            StatusCode::FOUND,
            [(axum::http::header::LOCATION, to)],
            "moved",
        )
            .into_response(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn big(State(inner): State<Arc<Inner>>, headers: HeaderMap) -> Response {
    record(&inner, "GET", "/big", &headers, b"");
    let n = inner.behaviour.lock().unwrap().big_bytes;
    (StatusCode::OK, vec![b'x'; n]).into_response()
}

async fn mcp(
    State(inner): State<Arc<Inner>>,
    uri: axum::http::Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    record(&inner, "POST", uri.path(), &headers, &body);
    if let Some(r) = gate(&inner).await {
        return r;
    }
    let req: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let b = inner.behaviour.lock().unwrap().clone();
    let result = match req["method"].as_str() {
        Some("initialize") => json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "fake-service", "version": "1.0.0"},
        }),
        Some("tools/list") => json!({"tools": b.tools}),
        Some("tools/call") => {
            if let Some(status) = b.call_status {
                return StatusCode::from_u16(status).unwrap().into_response();
            }
            json!({
                "content": [{"type": "text", "text": b.call_text}],
                "isError": b.call_is_error,
            })
        }
        _ => json!({}),
    };
    Json200(json!({"jsonrpc": "2.0", "id": req["id"], "result": result}))
}

impl FakeService {
    /// Starts the fake on an ephemeral loopback port.
    pub async fn start() -> Self {
        Self::start_at("/mcp").await
    }

    /// As [`start`](Self::start), serving the MCP endpoint at `mcp_path` instead of `/mcp`.
    pub async fn start_at(mcp_path: &str) -> Self {
        let inner = Arc::new(Inner {
            secret: Mutex::new(None),
            requests: Mutex::new(Vec::new()),
            behaviour: Mutex::new(Behaviour::default()),
            now: Mutex::new(None),
        });
        let app = Router::new()
            .route("/healthz", get(healthz))
            .route("/webhooks", post(webhook))
            .route(mcp_path, post(mcp))
            .route("/redirect", get(redirect))
            .route("/big", get(big))
            .with_state(inner.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { addr, inner, task }
    }

    /// `http://127.0.0.1:<port>`: what a manifest names as `service.endpoint`.
    pub fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The signing secret the fake verifies webhooks with.
    pub fn set_secret(&self, secret: &str) {
        *self.inner.secret.lock().unwrap() = Some(secret.to_owned());
    }

    /// The unix time the signature check uses (a manual clock); `None` restores the real one.
    pub fn set_now(&self, now: Option<i64>) {
        *self.inner.now.lock().unwrap() = now;
    }

    /// Changes what the fake does from the next request on.
    pub fn behave(&self, f: impl FnOnce(&mut Behaviour)) {
        f(&mut self.inner.behaviour.lock().unwrap());
    }

    /// Fails every request with `status` (`None` heals).
    pub fn fail_with(&self, status: Option<u16>) {
        self.behave(|b| b.fail_with = status);
    }

    /// The `tools/call` requests received so far.
    pub fn tool_calls(&self) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|r| r.method == "POST" && r.json()["method"] == "tools/call")
            .collect()
    }

    /// Everything received so far, in order.
    pub fn requests(&self) -> Vec<Recorded> {
        self.inner.requests.lock().unwrap().clone()
    }

    /// The webhook deliveries received so far.
    pub fn webhooks(&self) -> Vec<Recorded> {
        self.requests()
            .into_iter()
            .filter(|r| r.path == "/webhooks")
            .collect()
    }

    pub fn clear(&self) {
        self.inner.requests.lock().unwrap().clear();
    }
}
