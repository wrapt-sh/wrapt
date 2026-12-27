//! `wrapt loop ...` against a stub server: the requests each subcommand sends (path, headers,
//! body), the output in every format, and the exit codes of the problems it gets back. No
//! database needed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};
use wrapt_cli::{Env, Io, MemoryStore};

/// One request the stub saw.
#[derive(Debug, Clone)]
struct Seen {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Option<Value>,
}

impl Seen {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

/// A scripted answer: status, optional ETag, body.
type Answer = (u16, Option<String>, Value);

#[derive(Clone, Default)]
struct Stub {
    /// `METHOD /path` (without the query) to status, optional ETag and body.
    routes: Arc<Mutex<BTreeMap<String, Answer>>>,
    seen: Arc<Mutex<Vec<Seen>>>,
}

async fn handle(
    State(stub): State<Stub>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    stub.seen.lock().unwrap().push(Seen {
        method: method.to_string(),
        target: uri
            .path_and_query()
            .map(ToString::to_string)
            .unwrap_or_default(),
        headers: headers
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
            .collect(),
        body: serde_json::from_slice(&body).ok(),
    });
    let key = format!("{method} {}", uri.path());
    let found = stub.routes.lock().unwrap().get(&key).cloned();
    let Some((status, etag, value)) = found else {
        return (StatusCode::NOT_FOUND, format!("no route {key}")).into_response();
    };
    let mut response = (
        StatusCode::from_u16(status).unwrap(),
        [("content-type", "application/json")],
        value.to_string(),
    )
        .into_response();
    if let Some(etag) = etag {
        response.headers_mut().insert("etag", etag.parse().unwrap());
    }
    response
}

impl Stub {
    async fn start() -> (Self, String) {
        let stub = Self::default();
        let app = Router::new().fallback(handle).with_state(stub.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        (stub, url)
    }

    fn route(&self, key: &str, status: u16, etag: Option<&str>, body: Value) {
        self.routes
            .lock()
            .unwrap()
            .insert(key.to_owned(), (status, etag.map(str::to_owned), body));
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

struct Out {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout).unwrap_or_else(|e| panic!("{e}: {}", self.stdout))
    }

    fn error(&self) -> Value {
        serde_json::from_str(self.stderr.trim()).unwrap_or_else(|e| panic!("{e}: {}", self.stderr))
    }
}

async fn wrapt(url: &str, args: &[&str]) -> Out {
    let (io, captured) = Io::capture();
    let env = Env::empty()
        .with_var("WRAPT_URL", url)
        .with_var("WRAPT_TOKEN", "hrn_example_token");
    let argv: Vec<&str> = std::iter::once("harness")
        .chain(args.iter().copied())
        .collect();
    let code = wrapt_cli::run_code(argv, env, io, &MemoryStore::new()).await;
    Out {
        code,
        stdout: captured.stdout(),
        stderr: captured.stderr(),
    }
}

fn loop_json(status: &str) -> Value {
    json!({
        "key": "L-3", "ref": "L-3", "name": "Weekly work digest", "status": status,
        "class": "workflow", "current_version": 2, "draft_version": null,
        "consecutive_failures": 0, "paused": null
    })
}

fn run_json(number: u64, mode: &str) -> Value {
    json!({
        "ref": format!("L-3/run-{number}"), "loop_key": "L-3", "number": number, "status": "queued",
        "mode": mode, "version": 2, "trigger_kind": "manual", "queued_at": "2026-10-25T10:00:00Z"
    })
}

fn is_uuid_v7(text: &str) -> bool {
    text.len() == 36
        && text.as_bytes()[14] == b'7'
        && matches!(text.as_bytes()[19], b'8' | b'9' | b'a' | b'b')
        && text.chars().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == '-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

#[tokio::test]
async fn list_prints_a_table_and_json() {
    let (stub, url) = Stub::start().await;
    stub.route(
        "GET /api/v1/loops",
        200,
        None,
        json!({"items": [{
            "key": "L-3", "name": "Weekly work digest", "status": "active", "class": "workflow",
            "trigger_summary": "0 8 * * 1 (UTC)", "next_fire": "2026-10-26T08:00:00Z",
            "pending_reviews": 2, "last_run": {"status": "succeeded"}
        }], "next_cursor": "c2"}),
    );
    let out = wrapt(&url, &["--format", "table", "loop", "list", "--limit", "5"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert!(lines[0].starts_with("KEY"), "{}", out.stdout);
    assert!(lines[1].contains("Weekly work digest") && lines[1].contains("succeeded"));
    assert!(out.stdout.contains("--cursor c2"), "{}", out.stdout);
    assert_eq!(stub.seen()[0].target, "/api/v1/loops?limit=5");
    assert_eq!(
        stub.seen()[0].header("authorization"),
        Some("Bearer hrn_example_token")
    );
    let out = wrapt(&url, &["--format", "json", "loops", "list"]).await;
    assert_eq!(out.json()["items"][0]["key"], "L-3");
}

#[tokio::test]
async fn show_and_versions_read_the_loop() {
    let (stub, url) = Stub::start().await;
    stub.route(
        "GET /api/v1/loops/L-3",
        200,
        Some("\"7\""),
        json!({"loop": loop_json("paused"), "current": null, "draft": null,
               "next_fires": ["2026-10-26T08:00:00Z"]}),
    );
    stub.route(
        "GET /api/v1/loops/L-3/versions",
        200,
        None,
        json!({"items": [
            {"version": 2, "state": "published", "class": "workflow", "template": "weekly_digest@1",
             "created_at": "2026-10-20T00:00:00Z", "published_at": "2026-10-20T00:01:00Z"},
            {"version": 1, "state": "superseded", "class": "workflow",
             "created_at": "2026-10-19T00:00:00Z"}
        ]}),
    );
    let out = wrapt(&url, &["--format", "table", "loop", "show", "L-3"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("Weekly work digest") && out.stdout.contains("paused"));
    assert!(out.stdout.contains("2026-10-26T08:00:00Z"));
    let out = wrapt(&url, &["--format", "table", "loop", "versions", "L-3"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.lines().next().unwrap().starts_with("VERSION"));
    assert!(out.stdout.contains("weekly_digest@1") && out.stdout.contains("superseded"));
    let out = wrapt(&url, &["--format", "ndjson", "loop", "versions", "L-3"]).await;
    assert_eq!(out.stdout.lines().count(), 2);
}

#[tokio::test]
async fn publish_without_yes_shows_the_access_and_publishes_nothing() {
    let (stub, url) = Stub::start().await;
    stub.route(
        "GET /api/v1/loops/L-3/access",
        200,
        None,
        json!({"version": 3, "class": "workflow", "digest": "d-1", "writes": ["notes.create"]}),
    );
    let out = wrapt(&url, &["loop", "publish", "L-3"]).await;
    assert_eq!(out.code, 2);
    let error = out.error();
    assert_eq!(error["code"], "confirmation_required");
    assert!(error["message"].as_str().unwrap().contains("--yes"));
    assert_eq!(error["access"]["digest"], "d-1");
    assert_eq!(error["access"]["writes"][0], "notes.create");
    let seen = stub.seen();
    assert_eq!(seen.len(), 1, "{seen:?}");
    assert_eq!(seen[0].method, "GET");
}

#[tokio::test]
async fn publish_with_yes_sends_the_digest_and_the_loops_etag() {
    let (stub, url) = Stub::start().await;
    stub.route(
        "GET /api/v1/loops/L-3/access",
        200,
        None,
        json!({"version": 3, "digest": "d-1"}),
    );
    stub.route(
        "GET /api/v1/loops/L-3",
        200,
        Some("\"7\""),
        json!({"loop": loop_json("draft"), "next_fires": []}),
    );
    stub.route(
        "POST /api/v1/loops/L-3:publish",
        200,
        Some("\"8\""),
        loop_json("active"),
    );
    let out = wrapt(&url, &["loop", "publish", "L-3", "--yes"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.json()["status"], "active");
    let post = stub
        .seen()
        .into_iter()
        .find(|s| s.method == "POST")
        .unwrap();
    assert_eq!(post.target, "/api/v1/loops/L-3:publish");
    assert_eq!(post.header("if-match"), Some("\"7\""));
    assert_eq!(post.body, Some(json!({"access_digest": "d-1"})));
    assert!(is_uuid_v7(post.header("idempotency-key").unwrap()));
}

#[tokio::test]
async fn test_and_run_start_the_right_runs() {
    let (stub, url) = Stub::start().await;
    stub.route("POST /api/v1/loops/L-3:run", 202, None, run_json(4, "test"));
    let out = wrapt(&url, &["loop", "test", "L-3"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.json()["ref"], "L-3/run-4");
    let out = wrapt(&url, &["loop", "test", "L-3", "--draft"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let out = wrapt(&url, &["--format", "table", "loop", "run", "L-3"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("L-3/run-4"), "{}", out.stdout);
    let posts: Vec<Seen> = stub
        .seen()
        .into_iter()
        .filter(|s| s.method == "POST")
        .collect();
    assert_eq!(
        posts[0].body,
        Some(json!({"mode": "test", "version": "current"}))
    );
    assert_eq!(
        posts[1].body,
        Some(json!({"mode": "test", "version": "draft"}))
    );
    assert_eq!(
        posts[2].body,
        Some(json!({"mode": "normal", "version": "current"}))
    );
    let keys: Vec<&str> = posts
        .iter()
        .map(|p| p.header("idempotency-key").unwrap())
        .collect();
    assert!(keys.iter().all(|k| is_uuid_v7(k)), "{keys:?}");
    assert!(
        keys[0] != keys[1] && keys[1] != keys[2],
        "a fresh key per invocation"
    );
    assert!(posts.iter().all(|p| p.header("if-match").is_none()));
}

#[tokio::test]
async fn pause_and_resume_send_a_fresh_etag() {
    let (stub, url) = Stub::start().await;
    stub.route(
        "GET /api/v1/loops/L-3",
        200,
        Some("\"7\""),
        json!({"loop": loop_json("active"), "next_fires": []}),
    );
    let mut paused = loop_json("paused");
    paused["paused"] = json!({"reason": "Provider outage", "cause": "manual"});
    stub.route("POST /api/v1/loops/L-3:pause", 200, Some("\"8\""), paused);
    stub.route(
        "POST /api/v1/loops/L-3:resume",
        200,
        Some("\"9\""),
        loop_json("active"),
    );
    let out = wrapt(
        &url,
        &[
            "--format",
            "table",
            "loop",
            "pause",
            "L-3",
            "--reason",
            "Provider outage",
            "--cancel-running",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("Provider outage"), "{}", out.stdout);
    let out = wrapt(&url, &["loop", "resume", "L-3"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let posts: Vec<Seen> = stub
        .seen()
        .into_iter()
        .filter(|s| s.method == "POST")
        .collect();
    assert_eq!(posts[0].header("if-match"), Some("\"7\""));
    assert_eq!(
        posts[0].body,
        Some(json!({"reason": "Provider outage", "cancel_running": true}))
    );
    assert_eq!(posts[1].target, "/api/v1/loops/L-3:resume");
    assert_eq!(posts[1].header("if-match"), Some("\"7\""));
    assert_eq!(posts[1].body, None);
    assert!(is_uuid_v7(posts[0].header("idempotency-key").unwrap()));
    assert!(is_uuid_v7(posts[1].header("idempotency-key").unwrap()));
    // Each write is preceded by its own fresh read.
    let methods: Vec<String> = stub.seen().iter().map(|s| s.method.clone()).collect();
    assert_eq!(methods, ["GET", "POST", "GET", "POST"]);
}

#[tokio::test]
async fn a_412_on_pause_exits_6_and_shows_the_reason() {
    let (stub, url) = Stub::start().await;
    stub.route(
        "GET /api/v1/loops/L-3",
        200,
        Some("\"7\""),
        json!({"loop": loop_json("active"), "next_fires": []}),
    );
    stub.route(
        "POST /api/v1/loops/L-3:pause",
        412,
        None,
        json!({"code": "version_conflict", "message": "The loop changed since you read it.",
               "reason": "stale_version", "retryable": false}),
    );
    let out = wrapt(
        &url,
        &["loop", "pause", "L-3", "--reason", "Provider outage"],
    )
    .await;
    assert_eq!(out.code, 6);
    let error = out.error();
    assert_eq!(error["code"], "version_conflict");
    assert_eq!(error["reason"], "stale_version");
    assert!(
        error["message"].as_str().unwrap().contains("stale_version"),
        "{error}"
    );
}

#[tokio::test]
async fn runs_lists_the_runs() {
    let (stub, url) = Stub::start().await;
    stub.route(
        "GET /api/v1/loops/L-3/runs",
        200,
        None,
        json!({"items": [
            {"ref": "L-3/run-2", "status": "succeeded", "mode": "normal", "trigger_kind": "cron",
             "started_at": "2026-10-19T08:00:00Z", "summary": "4 tasks, 2 notes"},
            {"ref": "L-3/run-1", "status": "failed", "mode": "test", "trigger_kind": "manual"}
        ], "next_cursor": null}),
    );
    let out = wrapt(
        &url,
        &[
            "--format", "table", "loop", "runs", "L-3", "--cursor", "a b",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.lines().next().unwrap().starts_with("RUN"));
    assert!(out.stdout.contains("4 tasks, 2 notes") && out.stdout.contains("L-3/run-1"));
    assert_eq!(stub.seen()[0].target, "/api/v1/loops/L-3/runs?cursor=a+b");
}

#[tokio::test]
async fn logs_parse_the_run_reference_and_print_the_entries() {
    let (stub, url) = Stub::start().await;
    stub.route(
        "GET /api/v1/loops/L-3/runs/12/events",
        200,
        None,
        json!({"items": [
            {"seq": 1, "at": "2026-10-25T08:00:00Z", "kind": "status", "payload": {"status": "running"}},
            {"seq": 2, "at": "2026-10-25T08:00:05Z", "kind": "host.started", "payload": {"thread": "TH-9"}}
        ]}),
    );
    let out = wrapt(
        &url,
        &[
            "--format",
            "table",
            "loop",
            "logs",
            "L-3/run-12",
            "--after-seq",
            "0",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("host.started") && out.stdout.contains("TH-9"));
    assert_eq!(
        stub.seen()[0].target,
        "/api/v1/loops/L-3/runs/12/events?after_seq=0"
    );
    let out = wrapt(&url, &["--format", "ndjson", "loop", "logs", "L-3/run-12"]).await;
    assert_eq!(out.stdout.lines().count(), 2);
}

#[tokio::test]
async fn bad_keys_and_run_references_are_usage_errors_that_reach_no_server() {
    let (stub, url) = Stub::start().await;
    for args in [
        vec!["loop", "show", "T-3"],
        vec!["loop", "show", "L-"],
        vec!["loop", "run", "../x"],
        vec!["loop", "logs", "L-3"],
        vec!["loop", "logs", "L-3/12"],
        vec!["loop", "logs", "L-3/run-0"],
        vec!["loop", "logs", "run-1"],
    ] {
        let out = wrapt(&url, &args).await;
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        assert_eq!(out.error()["code"], "malformed_request", "{args:?}");
    }
    assert!(stub.seen().is_empty(), "{:?}", stub.seen());
    // Missing required arguments are clap's usage errors.
    assert_eq!(wrapt(&url, &["loop", "pause", "L-3"]).await.code, 2);
}

#[tokio::test]
async fn problems_exit_by_their_code_and_name_the_reason() {
    let (stub, url) = Stub::start().await;
    stub.route(
        "POST /api/v1/loops/L-3:run",
        422,
        None,
        json!({"code": "validation_failed", "message": "This class cannot run here.",
               "reason": "class_unavailable"}),
    );
    stub.route(
        "GET /api/v1/loops/L-9",
        404,
        None,
        json!({"code": "not_found", "message": "No such loop."}),
    );
    let out = wrapt(&url, &["loop", "run", "L-3"]).await;
    assert_eq!(out.code, 2);
    assert!(
        out.error()["message"]
            .as_str()
            .unwrap()
            .contains("class_unavailable")
    );
    let out = wrapt(&url, &["loop", "show", "L-9"]).await;
    assert_eq!(out.code, 4);
}
