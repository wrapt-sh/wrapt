//! `wrapt thread list|show|usage|brief` and `wrapt pool list` (plan AG6a G10, D17): argument
//! parsing, table and JSON output, the requests they send, and the exit codes of every failure.
//! The server is a small in-process fake with fictional data; it needs no database.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use clap::Parser;
use serde_json::{Value, json};
use wrapt_cli::cli::{Cli, Command, PoolCommand, Thread, ThreadCommand, ThreadGroup};
use wrapt_cli::{Env, Io, MemoryStore, run_code};

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("harness").chain(args.iter().copied()))
}

// ---- the fake server ----

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<String>>>);

impl Seen {
    fn push(&self, line: String) {
        self.0.lock().unwrap().push(line);
    }
    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

fn problem(status: u16, code: &str) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        [(header::CONTENT_TYPE, "application/problem+json")],
        json!({"type": format!("/problems/{code}"), "title": code, "status": status, "code": code})
            .to_string(),
    )
        .into_response()
}

fn summary(key: &str, title: &str, status: &str) -> Value {
    json!({
        "id": "019a0000-0000-7000-8000-000000000001", "key": key, "version": 3,
        "kind": "interactive", "title": title, "status": status,
        "pill": {"label": status, "tone": "info"},
        "agent": "claude", "owner_id": "019a0000-0000-7000-8000-0000000000a1",
        "task": {"ref": "T-205", "title": "Fix login", "chip_state": "todo", "state": "active"},
        "result": null, "created_at": "2026-10-25T10:00:00Z", "updated_at": "2026-10-25T11:30:00Z"
    })
}

fn detail() -> Value {
    let mut thread = summary("TH-1", "Fix the login redirect", "running");
    let extra = json!({
        "goal": "Make the login redirect keep the return path",
        "model": "claude-opus-5-5", "autonomy": "ask", "driver": "chat",
        "project": {"id": "019a0000-0000-7000-8000-0000000000d1", "name": "Web", "archived": false},
        "repos": [{"repo": "acme/app", "branch": "t-205/fix-login"}],
        "pull_requests": [
            {"id": "019a0000-0000-7000-8000-0000000000b1", "repo": "acme/app", "number": 42,
             "url": "https://github.example/acme/app/pull/42", "state": "open"}
        ],
        "usage": {
            "models": [
                {"model": "claude-opus-5-5", "input": 1200, "cache_read": 30000, "cache_write": 800, "output": 4500}
            ],
            "machine_seconds": 5400
        }
    });
    thread
        .as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    thread
}

async fn list(
    State(seen): State<Seen>,
    headers: HeaderMap,
    Query(q): Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    seen.push(format!(
        "GET /api/v1/threads group={} auth={}",
        q.get("group").map_or("-", String::as_str),
        headers.contains_key(header::AUTHORIZATION)
    ));
    if !headers.contains_key(header::AUTHORIZATION) {
        return problem(401, "unauthenticated");
    }
    let items = match q.get("group").map(String::as_str) {
        Some("finished") => vec![summary("TH-2", "Write the digest", "done")],
        _ => vec![
            summary("TH-3", "Triage the inbox", "idle"),
            summary("TH-1", "Fix the login redirect", "running"),
        ],
    };
    axum::Json(json!({"items": items, "next_cursor": null})).into_response()
}

async fn one(State(seen): State<Seen>, Path(key): Path<String>) -> Response {
    seen.push(format!("GET /api/v1/threads/{key}"));
    match key.as_str() {
        "TH-1" => axum::Json(detail()).into_response(),
        "TH-8" => problem(403, "forbidden"),
        _ => problem(404, "not_found"),
    }
}

async fn buckets(State(seen): State<Seen>) -> Response {
    seen.push("GET /api/v1/threads/pool/buckets".to_owned());
    axum::Json(json!([
        {"id": "019a0000-0000-7000-8000-0000000000c1", "label": "claude-pool-01",
         "provider": "anthropic", "plan": "Claude Max", "sharing": "pooled", "slots": 2, "in_use": 1,
         "holders": [], "status": "healthy", "five_hour_pct": 42.0, "weekly_pct": 11.5, "version": 1},
        {"id": "019a0000-0000-7000-8000-0000000000c2", "label": "claude-pool-02",
         "provider": "anthropic", "plan": "Claude Max", "sharing": "pooled", "slots": 2, "in_use": 0,
         "holders": [], "status": "cooling", "five_hour_pct": null, "weekly_pct": null, "version": 4}
    ]))
    .into_response()
}

async fn mcp(State(seen): State<Seen>, headers: HeaderMap, body: String) -> Response {
    let request: Value = serde_json::from_str(&body).unwrap();
    let params = &request["params"];
    seen.push(format!(
        "MCP {} {} key={} auth={}",
        request["method"].as_str().unwrap(),
        params["name"].as_str().unwrap_or("-"),
        params["arguments"]["key"].as_str().unwrap_or("-"),
        headers.contains_key(header::AUTHORIZATION)
    ));
    let key = params["arguments"]["key"].as_str().unwrap_or("");
    if key == "TH-9" {
        return axum::Json(json!({"jsonrpc": "2.0", "id": 1, "result": {
            "isError": true,
            "structuredContent": {"code": "not_found", "message": "not found", "retryable": false, "hint": null}
        }}))
        .into_response();
    }
    axum::Json(
        json!({"jsonrpc": "2.0", "id": 1, "result": {"structuredContent": {
            "key": key,
            "context_md": "# Fix the login redirect\n\n## Goal\n\nKeep the return path.\n",
            "refs": [{"ref": "N-9", "title": "Auth notes", "note": "read first"}]
        }}}),
    )
    .into_response()
}

async fn fake() -> (SocketAddr, Seen) {
    let seen = Seen::default();
    let app = Router::new()
        .route("/api/v1/threads", get(list))
        .route("/api/v1/threads/pool/buckets", get(buckets))
        .route("/api/v1/threads/{key}", get(one))
        .route("/mcp", post(mcp))
        .with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, seen)
}

struct Out {
    code: u8,
    stdout: String,
    stderr: String,
}

impl Out {
    fn json(&self) -> Value {
        serde_json::from_str(&self.stdout)
            .unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {:?}", self.stdout))
    }
    fn error(&self) -> Value {
        serde_json::from_str(self.stderr.trim()).unwrap()
    }
}

async fn wrapt(addr: SocketAddr, token: Option<&str>, args: &[&str]) -> Out {
    let mut env = Env::empty().with_var("WRAPT_URL", &format!("http://{addr}"));
    if let Some(token) = token {
        env = env.with_var("WRAPT_TOKEN", token);
    }
    let (io, captured) = Io::capture();
    let argv: Vec<&str> = std::iter::once("harness")
        .chain(args.iter().copied())
        .collect();
    let code = run_code(argv, env, io, &MemoryStore::new()).await;
    Out {
        code,
        stdout: captured.stdout(),
        stderr: captured.stderr(),
    }
}

const TOKEN: &str = "hrn_pat_fictional-cli-token";

// ---- parsing ----

#[test]
fn the_commands_parse_with_their_options() {
    let Command::Thread(ThreadCommand::List(a)) =
        parse(&["thread", "list", "--group", "finished", "--json"])
            .unwrap()
            .command
    else {
        panic!("thread list");
    };
    assert_eq!(a.group, Some(ThreadGroup::Finished));
    assert!(a.json);
    let Command::Thread(ThreadCommand::List(a)) = parse(&["thread", "list"]).unwrap().command
    else {
        panic!("thread list");
    };
    assert_eq!((a.group, a.json), (None, false));
    let Command::Thread(ThreadCommand::Show(a)) = parse(&["thread", "show", "TH-12", "--json"])
        .unwrap()
        .command
    else {
        panic!("thread show");
    };
    assert_eq!(a.key, "TH-12");
    assert!(a.json);
    assert!(matches!(
        parse(&["thread", "usage", "TH-1"]).unwrap().command,
        Command::Thread(ThreadCommand::Usage(_))
    ));
    assert!(matches!(
        parse(&["thread", "brief", "TH-1"]).unwrap().command,
        Command::Thread(ThreadCommand::Brief(_))
    ));
    assert!(matches!(
        parse(&["pool", "list", "--json"]).unwrap().command,
        Command::Pool(PoolCommand::List(a)) if a.json
    ));
    // The SSH commands are still there.
    assert!(matches!(
        parse(&["thread", "ssh", "TH-1"]).unwrap().command,
        Command::Thread(ThreadCommand::Connect(Thread::Ssh(_)))
    ));
}

#[test]
fn a_missing_key_and_an_unknown_group_are_usage_errors() {
    for args in [
        &["thread", "show"][..],
        &["thread", "usage"],
        &["thread", "list", "--group", "all"],
        &["pool"],
    ] {
        let error = parse(args).unwrap_err();
        assert_eq!(error.exit_code(), 2, "{args:?}");
    }
}

// ---- list ----

#[tokio::test]
async fn list_prints_a_table_and_sends_the_group() {
    let (addr, seen) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["--format", "table", "thread", "list"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        ["KEY", "STATUS", "AGENT", "TASK", "UPDATED", "TITLE"]
    );
    assert!(lines[1].starts_with("TH-3"), "{}", out.stdout);
    assert!(lines[1].contains("idle") && lines[1].contains("T-205"));
    assert!(lines[2].contains("Fix the login redirect"));
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "thread", "list", "--group", "finished"],
    )
    .await;
    assert_eq!(out.code, 0);
    assert!(out.stdout.contains("TH-2") && !out.stdout.contains("TH-3"));
    assert_eq!(
        seen.all(),
        [
            "GET /api/v1/threads group=- auth=true",
            "GET /api/v1/threads group=finished auth=true"
        ]
    );
}

#[tokio::test]
async fn list_json_overrides_the_format_and_ndjson_is_one_line_per_thread() {
    let (addr, _) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "thread", "list", "--json"],
    )
    .await;
    assert_eq!(out.code, 0);
    let body = out.json();
    assert_eq!(body["items"].as_array().unwrap().len(), 2);
    assert_eq!(body["items"][0]["key"], "TH-3");
    assert!(out.stdout.starts_with("{\n  \"items\""), "pretty JSON");
    let out = wrapt(addr, Some(TOKEN), &["--format", "ndjson", "thread", "list"]).await;
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(
        serde_json::from_str::<Value>(lines[1]).unwrap()["key"],
        "TH-1"
    );
    // Off a terminal the default is JSON.
    let out = wrapt(addr, Some(TOKEN), &["thread", "list"]).await;
    assert_eq!(out.json()["items"][1]["key"], "TH-1");
}

#[tokio::test]
async fn list_without_a_token_exits_3() {
    let (addr, _) = fake().await;
    let out = wrapt(addr, None, &["thread", "list"]).await;
    assert_eq!(out.code, 3);
    assert_eq!(out.error()["code"], "unauthenticated");
    assert!(out.stdout.is_empty());
}

// ---- show ----

#[tokio::test]
async fn show_prints_the_thread_as_a_table_and_as_json() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "thread", "show", "th-1"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    for expected in [
        "TH-1",
        "Fix the login redirect",
        "running",
        "claude-opus-5-5",
        "T-205",
        "project  Web",
        "acme/app",
        "t-205/fix-login",
        "acme/app#42",
        "https://github.example/acme/app/pull/42",
    ] {
        assert!(
            out.stdout.contains(expected),
            "{expected} in\n{}",
            out.stdout
        );
    }
    let out = wrapt(addr, Some(TOKEN), &["thread", "show", "TH-1", "--json"]).await;
    let body = out.json();
    assert_eq!(body["key"], "TH-1");
    assert_eq!(body["pull_requests"][0]["number"], 42);
    // A lower-case key is accepted and sent canonical.
    assert_eq!(seen.all()[0], "GET /api/v1/threads/TH-1");
}

#[tokio::test]
async fn show_failures_use_the_exit_code_table() {
    let (addr, _) = fake().await;
    let missing = wrapt(addr, Some(TOKEN), &["thread", "show", "TH-404"]).await;
    assert_eq!(missing.code, 4);
    assert_eq!(missing.error()["code"], "not_found");
    let forbidden = wrapt(addr, Some(TOKEN), &["thread", "show", "TH-8"]).await;
    assert_eq!(forbidden.code, 5);
    for bad in ["12", "TH-0", "TH-x", "T-12", "TH-1/../x", "TH-007"] {
        let out = wrapt(addr, Some(TOKEN), &["thread", "show", bad]).await;
        assert_eq!(out.code, 2, "{bad}");
        assert_eq!(out.error()["code"], "malformed_request", "{bad}");
    }
}

// ---- usage ----

#[tokio::test]
async fn usage_prints_tokens_per_model_and_machine_time() {
    let (addr, _) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "thread", "usage", "TH-1"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        ["MODEL", "INPUT", "CACHE_READ", "CACHE_WRITE", "OUTPUT"]
    );
    assert_eq!(
        lines[1].split_whitespace().collect::<Vec<_>>(),
        ["claude-opus-5-5", "1200", "30000", "800", "4500"]
    );
    // Machine time as hours and minutes; no dollar figures anywhere.
    assert!(
        out.stdout.contains("machine time: 1h 30m"),
        "{}",
        out.stdout
    );
    assert!(!out.stdout.contains('$'));
    let out = wrapt(addr, Some(TOKEN), &["thread", "usage", "TH-1"]).await;
    let body = out.json();
    assert_eq!(body["thread"], "TH-1");
    assert_eq!(body["machine_seconds"], 5400);
    assert_eq!(body["models"][0]["output"], 4500);
    let missing = wrapt(addr, Some(TOKEN), &["thread", "usage", "TH-404"]).await;
    assert_eq!(missing.code, 4);
}

// ---- brief ----

#[tokio::test]
async fn brief_prints_the_context_text_through_the_mcp_tool() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "thread", "brief", "TH-1"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "# Fix the login redirect\n\n## Goal\n\nKeep the return path.\n"
    );
    assert_eq!(
        seen.all(),
        ["MCP tools/call threads_get_context key=TH-1 auth=true"]
    );
    let out = wrapt(addr, Some(TOKEN), &["thread", "brief", "TH-1"]).await;
    let body = out.json();
    assert_eq!(body["refs"][0]["ref"], "N-9");
    assert!(body["context_md"].as_str().unwrap().contains("Goal"));
    let missing = wrapt(addr, Some(TOKEN), &["thread", "brief", "TH-9"]).await;
    assert_eq!(missing.code, 4);
    assert_eq!(missing.error()["code"], "not_found");
}

// ---- pool ----

#[tokio::test]
async fn pool_list_prints_the_buckets() {
    let (addr, _) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["--format", "table", "pool", "list"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        ["LABEL", "PROVIDER", "PLAN", "STATUS", "SLOTS", "5H", "WEEK"]
    );
    assert!(lines[1].contains("claude-pool-01") && lines[1].contains("1/2"));
    assert!(lines[1].contains("42%") && lines[1].contains("11.5%"));
    assert!(lines[2].contains("cooling"));
    let out = wrapt(addr, Some(TOKEN), &["pool", "list", "--json"]).await;
    assert_eq!(out.json()["items"].as_array().unwrap().len(), 2);
    let out = wrapt(addr, Some(TOKEN), &["--format", "ndjson", "pool", "list"]).await;
    assert_eq!(out.stdout.lines().count(), 2);
    let out = wrapt(addr, None, &["pool", "list"]).await;
    // The fake serves the pool without auth; a real server answers 401 (exit 3), covered by list.
    assert_eq!(out.code, 0);
}
