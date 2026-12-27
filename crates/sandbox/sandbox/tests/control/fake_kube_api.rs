#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::disallowed_methods
)]
//! A fake Kubernetes API server on loopback (OV4d D4, D3): enough of the real API for the
//! provider's client to start (`/version`, the namespace object, empty lists) and a record of
//! every request, so a test can say which resources and verbs a client really calls.

use std::sync::{Arc, Mutex};

use axum::{
    Router,
    extract::{Request, State},
    http::{HeaderValue, StatusCode},
    response::{IntoResponse, Response},
};

/// One request the fake saw.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Seen {
    pub method: String,
    pub path: String,
    pub query: String,
}

struct Shared {
    namespace: String,
    uid: Option<String>,
    seen: Mutex<Vec<Seen>>,
}

pub struct FakeKubeApi {
    pub url: String,
    shared: Arc<Shared>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeKubeApi {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn status(code: u16, reason: &str) -> Response {
    let body = serde_json::json!({
        "kind": "Status", "apiVersion": "v1", "metadata": {}, "status": "Failure",
        "message": reason, "reason": reason, "code": code,
    });
    (
        StatusCode::from_u16(code).unwrap(),
        [("content-type", "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn json(body: &serde_json::Value) -> Response {
    ([("content-type", "application/json")], body.to_string()).into_response()
}

async fn handler(State(shared): State<Arc<Shared>>, request: Request) -> Response {
    let method = request.method().to_string();
    let path = request.uri().path().to_owned();
    let query = request.uri().query().unwrap_or_default().to_owned();
    shared.seen.lock().unwrap().push(Seen {
        method: method.clone(),
        path: path.clone(),
        query,
    });
    if method == "GET" && path == "/version" {
        let mut reply = json(&serde_json::json!({"major": "1", "minor": "31"}));
        let date = jiff::Timestamp::now()
            .strftime("%a, %d %b %Y %H:%M:%S GMT")
            .to_string();
        reply
            .headers_mut()
            .insert("date", HeaderValue::from_str(&date).unwrap());
        return reply;
    }
    if method == "GET" && path == format!("/api/v1/namespaces/{}", shared.namespace) {
        return match &shared.uid {
            Some(uid) => json(&serde_json::json!({
                "apiVersion": "v1", "kind": "Namespace",
                "metadata": {"name": shared.namespace, "uid": uid},
            })),
            None => status(403, "Forbidden"),
        };
    }
    // `/api/v1/namespaces/<ns>/<resource>` and `/apis/<group>/<version>/namespaces/<ns>/<resource>`:
    // a collection reads as empty, a named object as missing, anything that changes something is
    // refused (the tests look at what was asked, not at the answers).
    let prefix = format!("/namespaces/{}/", shared.namespace);
    if let Some((_, rest)) = path.split_once(&prefix)
        && method == "GET"
        && !rest.contains('/')
    {
        return json(&serde_json::json!({
            "apiVersion": "v1", "kind": "List", "metadata": {}, "items": [],
        }));
    }
    if method == "GET" {
        return status(404, "NotFound");
    }
    status(403, "Forbidden")
}

impl FakeKubeApi {
    /// A cluster whose namespace `namespace` has `uid` (`None`: the namespace cannot be read).
    pub async fn start(namespace: &str, uid: Option<&str>) -> Self {
        let shared = Arc::new(Shared {
            namespace: namespace.into(),
            uid: uid.map(str::to_owned),
            seen: Mutex::new(Vec::new()),
        });
        let app = Router::new().fallback(handler).with_state(shared.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { url, shared, task }
    }

    /// A kubeconfig document that points at this fake (a fictional token).
    pub fn kubeconfig(&self) -> String {
        format!(
            "apiVersion: v1\nkind: Config\nclusters:\n- name: fake\n  cluster:\n    server: {}\n\
             users:\n- name: fake\n  user:\n    token: fictional-kube-token\n\
             contexts:\n- name: fake\n  context:\n    cluster: fake\n    user: fake\n\
             current-context: fake\n",
            self.url
        )
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.shared.seen.lock().unwrap().clone()
    }
}
