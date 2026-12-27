//! Scripted MCP/REST responses and captured requests, without a database.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use wrapt_cli::{Env, Io, MemoryStore};

use super::Out;

/// One request, including its original headers and JSON body.
#[derive(Debug, Clone)]
pub struct Seen {
    pub method: Method,
    pub target: String,
    pub headers: HeaderMap,
    pub body: Value,
}

type Answer = (u16, Vec<u8>);

#[derive(Clone, Default)]
struct Script {
    answers: Arc<Mutex<VecDeque<Answer>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

async fn handle(
    State(script): State<Script>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    script.seen.lock().unwrap().push(Seen {
        method,
        target: uri.to_string(),
        headers,
        body: serde_json::from_slice(&body).unwrap_or(Value::Null),
    });
    let (status, bytes) = script
        .answers
        .lock()
        .unwrap()
        .pop_front()
        .unwrap_or((500, b"unscripted request".to_vec()));
    (StatusCode::from_u16(status).unwrap(), bytes).into_response()
}

/// A fake server following the CLI's existing TCP fixture pattern.
pub struct ToolServer {
    pub url: String,
    script: Script,
    task: tokio::task::JoinHandle<()>,
}

impl ToolServer {
    pub async fn start() -> Self {
        let script = Script::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let app = Router::new().fallback(handle).with_state(script.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, script, task }
    }

    pub fn raw(&self, status: u16, bytes: &[u8]) {
        self.script
            .answers
            .lock()
            .unwrap()
            .push_back((status, bytes.to_vec()));
    }

    pub fn result(&self, value: &Value) {
        self.raw(
            200,
            &serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":1,
                "result":{"content":[{"type":"text","text":"not the structured result"}],
                    "structuredContent":value}
            }))
            .unwrap(),
        );
    }

    pub fn error(&self, code: &str) -> Value {
        let value =
            json!({"code":code,"message":"Fictional refusal","retryable":false,"hint":null});
        self.raw(
            200,
            &serde_json::to_vec(&json!({
                "jsonrpc":"2.0", "id":1,
                "result":{"isError":true,"structuredContent":value}
            }))
            .unwrap(),
        );
        value
    }

    pub fn seen(&self) -> Vec<Seen> {
        self.script.seen.lock().unwrap().clone()
    }

    pub async fn run(&self, args: &[&str]) -> Out {
        self.input(args, "").await
    }

    pub async fn input(&self, args: &[&str], stdin: &str) -> Out {
        self.input_with(args, stdin, &[]).await
    }

    /// Like [`Self::input`] with extra environment variables.
    pub async fn input_with(&self, args: &[&str], stdin: &str, vars: &[(&str, &str)]) -> Out {
        let (mut io, captured) = Io::capture();
        io.input = Box::new(std::io::Cursor::new(stdin.to_owned()));
        let mut env = Env::empty()
            .with_var("WRAPT_URL", &self.url)
            .with_var("WRAPT_TOKEN", "hrn_pat_fictional");
        for (name, value) in vars {
            env = env.with_var(name, value);
        }
        let argv = std::iter::once("harness").chain(args.iter().copied());
        let code = wrapt_cli::run_code(argv, env, io, &MemoryStore::new()).await;
        Out {
            code,
            stdout: captured.stdout(),
            stderr: captured.stderr(),
        }
    }

    pub fn assert_call(&self, index: usize, name: &str, args: &Value) {
        let seen = self.seen();
        let req = &seen[index];
        assert_eq!(req.method, Method::POST);
        assert_eq!(req.target, "/mcp");
        assert_eq!(req.headers["authorization"], "Bearer hrn_pat_fictional");
        assert_eq!(req.headers["mcp-name"], name);
        assert_eq!(req.body["method"], "tools/call");
        assert_eq!(req.body["params"]["name"], name);
        assert_eq!(&req.body["params"]["arguments"], args);
    }
}

impl Drop for ToolServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn assert_uuid_v7(value: &Value) {
    let text = value.as_str().unwrap();
    let id = uuid::Uuid::parse_str(text).unwrap();
    assert_eq!(id.get_version_num(), 7);
    assert_eq!(id.to_string(), text);
}
