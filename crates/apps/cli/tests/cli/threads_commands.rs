//! The rest of the Threads CLI (plan AG6a G11c): `start`, `open`, `resume`, `suspend`, `finish`,
//! `handover`, `logs`, `brief --format md`, the `threads`/`thread` and `pool`/`pools` names, and
//! `pool show|add|disable|enable|drain|rotate|check`. Argument parsing, the requests sent, the
//! output, the exit codes, and that a seat secret is never printed. The server is a small
//! in-process fake with fictional data.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use clap::Parser;
use serde_json::{Value, json};
use wrapt_cli::cli::{Cli, Command, PoolCommand, ThreadCommand};
use wrapt_cli::{Browser, Env, Io, MemoryStore, run_code};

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

fn reply_problem(status: u16, code: &str, errors: &Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        [(header::CONTENT_TYPE, "application/problem+json")],
        json!({"type": format!("/problems/{code}"), "title": code, "status": status,
            "code": code, "errors": errors})
        .to_string(),
    )
        .into_response()
}

/// What the server's JSON extractor answers for an unknown top-level field.
fn unknown_field(name: &str) -> Response {
    reply_problem(
        400,
        "unknown_field",
        &json!([{"pointer": format!("/{name}"), "code": "unknown_field",
            "message": format!("Unknown field `{name}`.")}]),
    )
}

fn reply(status: u16, body: &Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        axum::Json(body.clone()),
    )
        .into_response()
}

fn thread(key: &str, status: &str, queue_position: Option<u32>) -> Value {
    json!({
        "id": "019a0000-0000-7000-8000-000000000001", "key": key, "version": 3,
        "kind": "interactive", "title": "Fix the login redirect", "status": status,
        "pill": {"label": status, "tone": "info"}, "agent": "claude",
        "task": {"ref": "T-205", "title": "Fix login", "chip_state": "todo", "state": "active"},
        "queue_position": queue_position, "result": null,
        "created_at": "2026-10-25T10:00:00Z", "updated_at": "2026-10-25T11:30:00Z"
    })
}

const BUCKET_1: &str = "019a0000-0000-7000-8000-0000000000c1";
const BUCKET_2: &str = "019a0000-0000-7000-8000-0000000000c2";
const NEW_BUCKET: &str = "019a0000-0000-7000-8000-0000000000c9";
const WEB: &str = "019a0000-0000-7000-8000-0000000000d1";
const ADA: &str = "019a0000-0000-7000-8000-0000000000a2";

fn bucket(id: &str, label: &str, status: &str) -> Value {
    json!({"id": id, "label": label, "provider": "anthropic", "plan": "Claude Max",
        "sharing": "pooled", "slots": 2, "in_use": 1, "holders": [], "status": status,
        "five_hour_pct": 42.0, "weekly_pct": 11.5, "version": 1,
        "credential": {"credential_type": "claude_oauth_token", "fingerprint": "…wxyz",
            "created_at": "2026-10-25T10:00:00Z", "rotated_at": null}})
}

async fn serve(State(seen): State<Seen>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body: Bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&body).into_owned();
    let path = parts.uri.path().to_owned();
    let query = parts
        .uri
        .query()
        .map(|q| format!("?{q}"))
        .unwrap_or_default();
    let headers: &HeaderMap = &parts.headers;
    let auth = headers.contains_key(header::AUTHORIZATION);
    let idem = headers.contains_key("idempotency-key");
    let line = format!(
        "{} {path}{query} auth={auth} idem={idem} body={}",
        parts.method,
        if text.is_empty() { "-" } else { &text }
    );
    seen.push(line);
    if !auth {
        return problem(401, "unauthenticated");
    }
    let json_body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    match (&parts.method, path.as_str()) {
        (&Method::POST, "/mcp") => {
            let key = json_body["params"]["arguments"]["key"]
                .as_str()
                .unwrap_or("TH-7");
            reply(
                200,
                &json!({"jsonrpc": "2.0", "id": 1, "result": {"structuredContent": {
                "key": key, "context_md": "# Fix the login redirect\n\n## Goal\n\nKeep the return path.\n",
                "refs": []}}}),
            )
        }
        // The platform registry (PJ1a): the caller's projects, each a `ProjectView` (`project`, `role`,
        // `modules_off`), as `GET /api/v1/projects` answers.
        (&Method::GET, "/api/v1/projects") => reply(
            200,
            &json!({"items": [
                {"project": {"id": WEB, "slug": "web", "name": "Web", "status": "active"},
                 "role": "member", "modules_off": []},
                {"project": {"id": HALCYON, "slug": "halcyon", "name": "Halcyon Pilot", "status": "active"},
                 "role": "admin", "modules_off": []}
            ]}),
        ),
        (&Method::POST, "/api/v1/threads") => {
            let text = json_body
                .get("message")
                .or_else(|| json_body.get("goal"))
                .cloned()
                .unwrap_or(Value::Null);
            if json_body.get("message").is_some() && text == "old server" {
                // An older server: the body denies the unknown field `message`.
                unknown_field("message")
            } else if text == "too long" {
                // A real validation error of the message: not an unknown field.
                reply_problem(
                    422,
                    "validation_failed",
                    &json!([{"pointer": "/message", "code": "too_long", "message": "Too long."}]),
                )
            } else if text == "queue me" {
                reply(201, &thread("TH-6", "queued", Some(2)))
            } else if text == "no seat" {
                problem(409, "conflict")
            } else {
                reply(201, &thread("TH-5", "running", None))
            }
        }
        (&Method::GET, "/api/v1/users/@ada") => reply(
            200,
            &json!({"id": ADA, "handle": "@ada", "display_name": "Ada Example", "avatar_url": null, "active": true}),
        ),
        (&Method::GET, p) if p.starts_with("/api/v1/users/") => problem(404, "not_found"),
        (&Method::GET, "/api/v1/threads/TH-1/events") => reply(
            200,
            &json!({"head": 12, "next_from": 4, "events": [
                {"v": 1, "thread": "TH-1", "seq": 1, "at": "2026-10-25T10:00:01Z", "origin": "chat",
                 "kind": "message.user", "data": {"text": "Fix the login redirect"}},
                {"v": 1, "thread": "TH-1", "seq": 2, "at": "2026-10-25T10:00:09Z", "origin": "chat",
                 "kind": "tool.call", "data": {"name": "bash", "input": {"cmd": "cargo test"}}},
                {"v": 1, "thread": "TH-1", "seq": 3, "at": "2026-10-25T10:01:00Z", "origin": "system",
                 "kind": "status", "data": {"code": "running"}}
            ]}),
        ),
        (&Method::GET, "/api/v1/threads/pool/buckets") => reply(
            200,
            &json!([
                bucket(BUCKET_1, "claude-pool-01", "healthy"),
                bucket(BUCKET_2, "claude-pool-02", "cooling")
            ]),
        ),
        (&Method::POST, "/api/v1/threads/pool/buckets") => {
            if json_body["label"] == "taken" {
                return problem(409, "conflict");
            }
            reply(
                201,
                &bucket(
                    NEW_BUCKET,
                    json_body["label"].as_str().unwrap_or("?"),
                    "healthy",
                ),
            )
        }
        (&Method::POST, p) if p.starts_with("/api/v1/threads/pool/buckets/") => {
            let rest = p.trim_start_matches("/api/v1/threads/pool/buckets/");
            let (id, action) = rest
                .split_once(':')
                .or_else(|| rest.split_once('/'))
                .unwrap_or((rest, ""));
            if id == "019a0000-0000-7000-8000-0000000000ff" {
                return problem(404, "not_found");
            }
            if id == "019a0000-0000-7000-8000-0000000000ee" {
                return problem(403, "forbidden");
            }
            let status = match action {
                "disable" => "disabled",
                "drain" => "draining",
                _ => "healthy",
            };
            let label = if id == NEW_BUCKET {
                "claude-pool-03"
            } else {
                "claude-pool-01"
            };
            reply(200, &bucket(id, label, status))
        }
        (&Method::POST, p) if p.starts_with("/api/v1/threads/TH-") => {
            let (key, verb) = p
                .trim_start_matches("/api/v1/threads/")
                .split_once(':')
                .unwrap();
            match (key, verb) {
                ("TH-404", _) => problem(404, "not_found"),
                ("TH-8", _) => problem(403, "forbidden"),
                ("TH-3", "finish") => problem(409, "conflict"),
                (_, "resume") if key == "TH-2" => reply(200, &thread(key, "queued", Some(1))),
                (_, "resume") => reply(200, &thread(key, "running", None)),
                (_, "suspend") => reply(200, &thread(key, "suspended", None)),
                (_, "finish") => reply(200, &thread(key, "done", None)),
                (_, "handover") => reply(200, &thread(key, "running", None)),
                _ => problem(404, "not_found"),
            }
        }
        _ => problem(404, "not_found"),
    }
}

async fn fake() -> (SocketAddr, Seen) {
    let seen = Seen::default();
    let app = Router::new().fallback(serve).with_state(seen.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (addr, seen)
}

#[derive(Default)]
struct FakeBrowser(Mutex<Vec<String>>);

impl Browser for FakeBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        self.0.lock().unwrap().push(url.to_owned());
        Ok(())
    }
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

const HALCYON: &str = "019a0000-0000-7000-8000-0000000000d3";
const TOKEN: &str = "hrn_pat_fictional-cli-token";

async fn run_with(env: Env, stdin: &str, args: &[&str]) -> Out {
    let (io, captured) = Io::capture();
    let io = io.with_stdin(stdin.as_bytes().to_vec());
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

fn env_for(addr: SocketAddr, token: Option<&str>) -> Env {
    let mut env = Env::empty().with_var("WRAPT_URL", &format!("http://{addr}"));
    if let Some(token) = token {
        env = env.with_var("WRAPT_TOKEN", token);
    }
    env
}

async fn wrapt(addr: SocketAddr, token: Option<&str>, args: &[&str]) -> Out {
    run_with(env_for(addr, token), "", args).await
}

// ---- names ----

#[test]
fn the_group_answers_to_threads_and_thread_and_the_pool_to_pool_and_pools() {
    for group in ["threads", "thread"] {
        assert!(
            matches!(
                parse(&[group, "list"]).unwrap().command,
                Command::Thread(ThreadCommand::List(_))
            ),
            "{group}"
        );
        // AG4's commands stay under both names.
        assert!(
            parse(&[group, "ssh", "TH-1", "--print-config"]).is_ok(),
            "{group}"
        );
        assert!(parse(&[group, "ssh-proxy", "TH-1"]).is_ok(), "{group}");
        assert!(parse(&[group, "ssh-refresh", "TH-1"]).is_ok(), "{group}");
    }
    for group in ["pool", "pools"] {
        assert!(
            matches!(
                parse(&[group, "list"]).unwrap().command,
                Command::Pool(PoolCommand::List(_))
            ),
            "{group}"
        );
    }
}

// ---- start ----

#[test]
fn start_parses_its_flags() {
    let cli = parse(&[
        "threads",
        "start",
        "--agent",
        "codex",
        "--task",
        "T-205",
        "--project",
        "Web",
        "--branch",
        "feat/x",
        "--size",
        "8x32",
        "-m",
        "Fix it",
        "--title",
        "Login",
        "--json",
    ])
    .unwrap();
    let Command::Thread(ThreadCommand::Start(a)) = &cli.command else {
        panic!("start");
    };
    assert_eq!(a.agent.as_deref(), Some("codex"));
    assert_eq!(a.task.as_deref(), Some("T-205"));
    assert_eq!(cli.project.as_deref(), Some("Web"));
    assert_eq!(a.branch.as_deref(), Some("feat/x"));
    assert_eq!(a.size.as_deref(), Some("8x32"));
    assert_eq!(a.message.as_deref(), Some("Fix it"));
    assert_eq!(a.title.as_deref(), Some("Login"));
    assert!(a.json);
}

#[test]
fn start_refuses_an_unknown_size_or_agent_and_the_removed_flags() {
    for args in [
        &["threads", "start", "-m", "x", "--size", "3x7"][..],
        &["threads", "start", "-m", "x", "--agent", "gemini"],
        // `--data` is gone: every installed module is on and the classes are the owner's.
        &["threads", "start", "-m", "x", "--data", "tasks,notes"],
        // `--repo` is gone: a thread checks out every repo of its project.
        &["threads", "start", "-m", "x", "--repo", "app"],
        &["threads", "start", "-m", "x", "--repo", "app@feat/x"],
    ] {
        assert_eq!(parse(args).unwrap_err().exit_code(), 2, "{args:?}");
    }
}

#[tokio::test]
async fn start_sends_the_create_request_and_prints_the_key() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &[
            "--format",
            "table",
            "threads",
            "start",
            "--agent",
            "claude",
            "--task",
            "T-205",
            "--project",
            "web",
            "--branch",
            "feat/x",
            "--size",
            "8x32",
            "-m",
            "Fix the redirect",
            "--title",
            "Login",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout.trim(), "TH-5 running");
    // The name is looked up first (case-insensitive), then the slug is sent.
    let all = seen.all();
    assert!(
        all[0].starts_with("GET /api/v1/projects auth=true"),
        "{}",
        all[0]
    );
    let line = &all[1];
    assert!(
        line.starts_with("POST /api/v1/threads auth=true idem=true body="),
        "{line}"
    );
    let body: Value = serde_json::from_str(line.split("body=").nth(1).unwrap()).unwrap();
    assert_eq!(
        body,
        json!({
            "message": "Fix the redirect", "title": "Login", "task": "T-205", "agent": "claude",
            "size": "8x32",
            "project": "web", "branch": "feat/x"
        })
    );
}

fn created_body(seen: &Seen) -> Value {
    let all = seen.all();
    let line = all
        .iter()
        .find(|l| l.starts_with("POST /api/v1/threads "))
        .unwrap_or_else(|| panic!("no create request in {all:?}"));
    serde_json::from_str(line.split("body=").nth(1).unwrap()).unwrap()
}

#[tokio::test]
async fn start_takes_the_global_project_as_slug_name_or_id_and_the_environment() {
    for (project, slug) in [
        ("HALCYON", "halcyon"),
        ("halcyon pilot", "halcyon"),
        (WEB, "web"),
    ] {
        let (addr, seen) = fake().await;
        let out = wrapt(
            addr,
            Some(TOKEN),
            &["--project", project, "thread", "start", "-m", "x"],
        )
        .await;
        assert_eq!(out.code, 0, "{project}: {}", out.stderr);
        assert_eq!(created_body(&seen)["project"], slug, "{project}");
    }
    // WRAPT_PROJECT is the same flag.
    let (addr, seen) = fake().await;
    let env = env_for(addr, Some(TOKEN)).with_var("WRAPT_PROJECT", "Halcyon");
    let out = run_with(env, "", &["thread", "start", "-m", "x"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(created_body(&seen)["project"], "halcyon");
}

#[tokio::test]
async fn start_without_a_project_asks_nothing_and_sends_no_project() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "start", "-m", "x", "--branch", "feat/x"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(seen.all().len(), 1, "{:?}", seen.all());
    let body = created_body(&seen);
    assert!(body.get("project").is_none(), "{body}");
    // --branch applies to every repo, with or without a project.
    assert_eq!(body["branch"], "feat/x");
}

#[tokio::test]
async fn start_prints_the_queue_position_and_json() {
    let (addr, _) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "thread", "start", "-m", "queue me"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout.trim(), "TH-6 queued (position 2)");
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "start", "-m", "queue me", "--json"],
    )
    .await;
    assert_eq!(out.json()["queue_position"], 2);
}

#[tokio::test]
async fn start_validates_before_any_request() {
    let (addr, seen) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["thread", "start", "--task", "TH-5"]).await;
    assert_eq!(out.code, 2, "a task key looks like T-n");
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "start", "-m", "x", "--size", "1x1"],
    )
    .await;
    assert_eq!(out.code, 2);
    assert!(seen.all().is_empty(), "{:?}", seen.all());
    // A value that matches no platform project (a former Threads project name too) is
    // `project.not_found` (exit 4) naming the caller's slugs, after the lookup and before the
    // create.
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "start", "-m", "x", "--project", "Nope"],
    )
    .await;
    assert_eq!(out.code, 4, "{}", out.stderr);
    let error = out.error();
    assert_eq!(error["code"], "not_found");
    assert_eq!(error["reason"], "project.not_found");
    let hint = error["hint"].as_str().unwrap();
    assert!(hint.contains("web") && hint.contains("halcyon"), "{hint}");
    let lines = seen.all();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("GET /api/v1/projects"));
}

#[tokio::test]
async fn start_failures_use_the_exit_code_table() {
    let (addr, _) = fake().await;
    let out = wrapt(addr, None, &["thread", "start", "-m", "x"]).await;
    assert_eq!(out.code, 3);
    let out = wrapt(addr, Some(TOKEN), &["thread", "start", "-m", "no seat"]).await;
    assert_eq!(out.code, 6);
    assert_eq!(out.error()["code"], "conflict");
}

// ---- open ----

#[tokio::test]
async fn open_prints_the_url_and_opens_the_browser() {
    let (addr, seen) = fake().await;
    let browser = Arc::new(FakeBrowser::default());
    let env = env_for(addr, Some(TOKEN)).with_browser(browser.clone());
    let out = run_with(env.clone(), "", &["thread", "open", "th-1"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let url = format!("http://{addr}/threads/TH-1");
    assert_eq!(out.stdout.trim(), url);
    assert_eq!(
        browser.0.lock().unwrap().as_slice(),
        std::slice::from_ref(&url)
    );
    // `--print` only prints.
    let out = run_with(env.clone(), "", &["thread", "open", "TH-1", "--print"]).await;
    assert_eq!(out.stdout.trim(), url);
    assert_eq!(browser.0.lock().unwrap().len(), 1);
    // A bad key is a usage error and nothing opens.
    let out = run_with(env, "", &["thread", "open", "nope"]).await;
    assert_eq!(out.code, 2);
    assert_eq!(browser.0.lock().unwrap().len(), 1);
    assert!(seen.all().is_empty());
}

// ---- resume, suspend, finish, handover ----

#[tokio::test]
async fn resume_and_suspend_post_the_custom_method() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "thread", "suspend", "th-1"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout.trim(), "TH-1 suspended");
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "thread", "resume", "TH-1"],
    )
    .await;
    assert_eq!(out.stdout.trim(), "TH-1 running");
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "thread", "resume", "TH-2"],
    )
    .await;
    assert_eq!(out.stdout.trim(), "TH-2 queued (position 1)");
    let out = wrapt(addr, Some(TOKEN), &["thread", "resume", "TH-1", "--json"]).await;
    assert_eq!(out.json()["status"], "running");
    assert_eq!(
        seen.all()[..2],
        [
            "POST /api/v1/threads/TH-1:suspend auth=true idem=true body=-",
            "POST /api/v1/threads/TH-1:resume auth=true idem=true body=-"
        ]
    );
}

#[tokio::test]
async fn finish_sends_the_result_and_force() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &[
            "--format",
            "table",
            "thread",
            "finish",
            "TH-1",
            "--result",
            "Merged in #42",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout.trim(), "TH-1 done");
    let out = wrapt(addr, Some(TOKEN), &["thread", "finish", "TH-1", "--force"]).await;
    assert_eq!(out.code, 0);
    let all = seen.all();
    assert!(
        all[0].ends_with(r#"body={"result":"Merged in #42"}"#),
        "{}",
        all[0]
    );
    assert!(all[1].ends_with(r#"body={"force":true}"#), "{}", all[1]);
    let out = wrapt(addr, Some(TOKEN), &["thread", "finish", "TH-1"]).await;
    assert!(seen.all()[2].ends_with("body={}"), "the body is required");
    assert_eq!(out.code, 0);
}

#[tokio::test]
async fn handover_resolves_a_handle_and_sends_the_person() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &[
            "--format", "table", "thread", "handover", "TH-1", "--to", "@ada",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout.trim(), "TH-1 handover requested");
    assert_eq!(
        seen.all(),
        [
            "GET /api/v1/users/@ada auth=true idem=false body=-".to_owned(),
            format!(
                "POST /api/v1/threads/TH-1:handover auth=true idem=true body={{\"to\":\"{ADA}\"}}"
            )
        ]
    );
    // A bare handle and a UUID work too; a UUID needs no lookup.
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "handover", "TH-1", "--to", ADA, "--json"],
    )
    .await;
    assert_eq!(out.code, 0);
    assert_eq!(seen.all().len(), 3);
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "handover", "TH-1", "--to", "ada"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        seen.all()[3],
        "GET /api/v1/users/@ada auth=true idem=false body=-"
    );
}

#[tokio::test]
async fn handover_to_an_unknown_person_or_with_a_bad_handle_fails_early() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "handover", "TH-1", "--to", "@nobody"],
    )
    .await;
    assert_eq!(out.code, 4);
    assert_eq!(
        seen.all().len(),
        1,
        "no handover request after a failed lookup"
    );
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "handover", "TH-1", "--to", "a/../b"],
    )
    .await;
    assert_eq!(out.code, 2);
    assert_eq!(seen.all().len(), 1);
}

#[tokio::test]
async fn lifecycle_failures_use_the_exit_code_table() {
    let (addr, _) = fake().await;
    for verb in ["resume", "suspend", "finish"] {
        let missing = wrapt(addr, Some(TOKEN), &["thread", verb, "TH-404"]).await;
        assert_eq!(missing.code, 4, "{verb}");
        let forbidden = wrapt(addr, Some(TOKEN), &["thread", verb, "TH-8"]).await;
        assert_eq!(forbidden.code, 5, "{verb}");
        let anon = wrapt(addr, None, &["thread", verb, "TH-1"]).await;
        assert_eq!(anon.code, 3, "{verb}");
        let bad = wrapt(addr, Some(TOKEN), &["thread", verb, "12"]).await;
        assert_eq!(bad.code, 2, "{verb}");
    }
    let conflict = wrapt(addr, Some(TOKEN), &["thread", "finish", "TH-3"]).await;
    assert_eq!(conflict.code, 6);
    assert_eq!(conflict.error()["code"], "conflict");
}

// ---- logs ----

#[tokio::test]
async fn logs_prints_one_line_per_event_and_pages() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &[
            "--format", "table", "thread", "logs", "TH-1", "--from", "1", "--limit", "3",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    assert_eq!(
        lines[0].split_whitespace().collect::<Vec<_>>(),
        ["SEQ", "TIME", "KIND", "TEXT"]
    );
    assert!(
        lines[1].starts_with('1')
            && lines[1].contains("10:00:01")
            && lines[1].contains("message.user")
    );
    assert!(lines[1].contains("Fix the login redirect"), "{}", lines[1]);
    assert!(
        lines[2].contains("tool.call") && lines[2].contains("bash"),
        "{}",
        lines[2]
    );
    assert!(lines[3].contains("status") && lines[3].contains("running"));
    assert_eq!(lines[4], "next: --from 4");
    assert_eq!(
        seen.all(),
        ["GET /api/v1/threads/TH-1/events?from=1&limit=3 auth=true idem=false body=-"]
    );
}

#[tokio::test]
async fn logs_json_and_ndjson_carry_the_events() {
    let (addr, seen) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["thread", "logs", "TH-1", "--json"]).await;
    let body = out.json();
    assert_eq!(body["head"], 12);
    assert_eq!(body["next_from"], 4);
    assert_eq!(body["events"].as_array().unwrap().len(), 3);
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "ndjson", "thread", "logs", "TH-1"],
    )
    .await;
    assert_eq!(out.stdout.lines().count(), 3);
    assert_eq!(
        seen.all()[0],
        "GET /api/v1/threads/TH-1/events auth=true idem=false body=-"
    );
    let missing = wrapt(addr, Some(TOKEN), &["thread", "logs", "TH-404"]).await;
    assert_eq!(missing.code, 4);
    let bad = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "logs", "TH-1", "--limit", "0"],
    )
    .await;
    assert_eq!(bad.code, 2, "the limit is 1 to 500");
}

// ---- brief ----

#[tokio::test]
async fn brief_format_md_prints_the_context_text() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "md", "threads", "brief", "TH-1"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout,
        "# Fix the login redirect\n\n## Goal\n\nKeep the return path.\n"
    );
    assert!(
        seen.all()[0].contains(r#""key":"TH-1""#),
        "{}",
        seen.all()[0]
    );
}

#[tokio::test]
async fn brief_inside_a_thread_sends_no_key() {
    let (addr, seen) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["--format", "md", "threads", "brief"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.starts_with("# Fix the login redirect"));
    assert!(!seen.all()[0].contains(r#""key""#), "{}", seen.all()[0]);
    // Still validated when given, and `--json` still works.
    let bad = wrapt(addr, Some(TOKEN), &["threads", "brief", "nope"]).await;
    assert_eq!(bad.code, 2);
    let out = wrapt(addr, Some(TOKEN), &["threads", "brief", "--json"]).await;
    assert!(out.json()["context_md"].as_str().unwrap().contains("Goal"));
    // WRAPT_FORMAT=md works as the flag does.
    let env = env_for(addr, Some(TOKEN)).with_var("WRAPT_FORMAT", "md");
    let out = run_with(env, "", &["threads", "brief", "TH-1"]).await;
    assert!(out.stdout.starts_with("# Fix the login redirect"));
}

#[tokio::test]
async fn format_md_elsewhere_reads_like_a_table() {
    let (addr, _) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["--format", "md", "pool", "list"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.starts_with("LABEL"), "{}", out.stdout);
}

// ---- pool show and actions ----

#[tokio::test]
async fn pool_show_finds_a_bucket_by_id_or_label() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["--format", "table", "pool", "show", BUCKET_2],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    for expected in ["claude-pool-02", "cooling", "Claude Max", "…wxyz"] {
        assert!(
            out.stdout.contains(expected),
            "{expected} in\n{}",
            out.stdout
        );
    }
    assert!(!out.stdout.contains("claude-pool-01"));
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["pool", "show", "claude-pool-01", "--json"],
    )
    .await;
    assert_eq!(out.json()["id"], BUCKET_1);
    assert_eq!(
        seen.all()[0],
        "GET /api/v1/threads/pool/buckets auth=true idem=false body=-"
    );
    let missing = wrapt(
        addr,
        Some(TOKEN),
        &["pool", "show", "019a0000-0000-7000-8000-0000000000ff"],
    )
    .await;
    assert_eq!(missing.code, 4);
    assert_eq!(missing.error()["code"], "not_found");
}

#[tokio::test]
async fn pool_actions_post_the_custom_method() {
    let (addr, seen) = fake().await;
    for (verb, status) in [
        ("disable", "disabled"),
        ("enable", "healthy"),
        ("drain", "draining"),
        ("check", "healthy"),
    ] {
        let out = wrapt(
            addr,
            Some(TOKEN),
            &["--format", "table", "pools", verb, BUCKET_1],
        )
        .await;
        assert_eq!(out.code, 0, "{verb}: {}", out.stderr);
        assert_eq!(out.stdout.trim(), format!("claude-pool-01 {status}"));
    }
    assert_eq!(
        seen.all(),
        ["disable", "enable", "drain", "check"].map(|v| format!(
            "POST /api/v1/threads/pool/buckets/{BUCKET_1}:{v} auth=true idem=true body=-"
        ))
    );
    let out = wrapt(addr, Some(TOKEN), &["pool", "drain", BUCKET_1, "--json"]).await;
    assert_eq!(out.json()["status"], "draining");
}

#[tokio::test]
async fn pool_action_failures_use_the_exit_code_table() {
    let (addr, _) = fake().await;
    let missing = wrapt(
        addr,
        Some(TOKEN),
        &["pool", "disable", "019a0000-0000-7000-8000-0000000000ff"],
    )
    .await;
    assert_eq!(missing.code, 4);
    let forbidden = wrapt(
        addr,
        Some(TOKEN),
        &["pool", "disable", "019a0000-0000-7000-8000-0000000000ee"],
    )
    .await;
    assert_eq!(forbidden.code, 5);
    let anon = wrapt(addr, None, &["pool", "disable", BUCKET_1]).await;
    assert_eq!(anon.code, 3);
    let bad = wrapt(addr, Some(TOKEN), &["pool", "disable", "not-an-id"]).await;
    assert_eq!(bad.code, 2);
}

// ---- pool add and rotate: the secret ----

const SECRET: &str = "sk-ant-oat01-FICTIONAL-secret-value";

#[test]
fn a_secret_is_never_a_command_line_argument() {
    for args in [
        &[
            "pool",
            "add",
            "--label",
            "l",
            "--provider",
            "anthropic",
            "--sharing",
            "pooled",
            "--secret",
            "x",
        ][..],
        &["pool", "rotate", BUCKET_1, "--secret", "x"],
        &["pool", "rotate", BUCKET_1, "--credential", "x"],
    ] {
        assert_eq!(parse(args).unwrap_err().exit_code(), 2, "{args:?}");
    }
}

#[tokio::test]
async fn add_reads_the_secret_from_stdin_and_never_prints_it() {
    let (addr, seen) = fake().await;
    let out = run_with(
        env_for(addr, Some(TOKEN)),
        &format!("{SECRET}\n"),
        &[
            "--format",
            "table",
            "pool",
            "add",
            "--label",
            "claude-pool-03",
            "--provider",
            "anthropic",
            "--plan",
            "Claude Max",
            "--sharing",
            "pooled",
            "--slots",
            "3",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(!out.stdout.contains(SECRET) && !out.stderr.contains(SECRET));
    assert!(out.stdout.contains("claude-pool-03"), "{}", out.stdout);
    let all = seen.all();
    assert_eq!(all.len(), 2);
    let create: Value = serde_json::from_str(all[0].split("body=").nth(1).unwrap()).unwrap();
    assert_eq!(
        create,
        json!({"label": "claude-pool-03", "provider": "anthropic", "plan": "Claude Max",
            "sharing": "pooled", "slots": 3})
    );
    assert!(all[1].starts_with(&format!(
        "POST /api/v1/threads/pool/buckets/{NEW_BUCKET}/credential auth=true idem=true body="
    )));
    let credential: Value = serde_json::from_str(all[1].split("body=").nth(1).unwrap()).unwrap();
    // The secret is trimmed of its line end; the type follows the provider.
    assert_eq!(
        credential,
        json!({"credential_type": "claude_oauth_token", "secret": SECRET})
    );
}

#[tokio::test]
async fn add_reads_a_credential_file_and_json_never_holds_the_secret() {
    let (addr, seen) = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("auth.json");
    let auth = r#"{"tokens":{"access_token":"FICTIONAL-codex-token"}}"#;
    std::fs::write(&file, auth).unwrap();
    let out = wrapt(
        addr,
        Some(TOKEN),
        &[
            "pool",
            "add",
            "--label",
            "codex-01",
            "--provider",
            "openai",
            "--sharing",
            "personal",
            "--holder",
            ADA,
            "--credential-file",
            file.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(
        !out.stdout.contains("FICTIONAL-codex-token")
            && !out.stderr.contains("FICTIONAL-codex-token")
    );
    assert_eq!(out.json()["id"], NEW_BUCKET);
    let all = seen.all();
    assert!(
        all[0].contains(&format!(r#""holder_id":"{ADA}""#)),
        "{}",
        all[0]
    );
    let credential: Value = serde_json::from_str(all[1].split("body=").nth(1).unwrap()).unwrap();
    assert_eq!(credential["credential_type"], "codex_auth_json");
    assert_eq!(credential["secret"], auth);
}

#[tokio::test]
async fn add_without_a_secret_fails_before_any_request() {
    let (addr, seen) = fake().await;
    let out = run_with(
        env_for(addr, Some(TOKEN)),
        "  \n",
        &[
            "pool",
            "add",
            "--label",
            "x",
            "--provider",
            "anthropic",
            "--sharing",
            "pooled",
        ],
    )
    .await;
    assert_eq!(out.code, 2);
    assert_eq!(out.error()["code"], "malformed_request");
    let out = wrapt(
        addr,
        Some(TOKEN),
        &[
            "pool",
            "add",
            "--label",
            "x",
            "--provider",
            "anthropic",
            "--sharing",
            "pooled",
            "--credential-file",
            "/nonexistent/secret",
        ],
    )
    .await;
    assert_eq!(out.code, 2);
    assert!(seen.all().is_empty());
}

#[tokio::test]
async fn add_failures_never_echo_the_secret() {
    let (addr, seen) = fake().await;
    let out = run_with(
        env_for(addr, Some(TOKEN)),
        SECRET,
        &[
            "pool",
            "add",
            "--label",
            "taken",
            "--provider",
            "anthropic",
            "--sharing",
            "pooled",
        ],
    )
    .await;
    assert_eq!(out.code, 6);
    assert!(!out.stdout.contains(SECRET) && !out.stderr.contains(SECRET));
    assert_eq!(
        seen.all().len(),
        1,
        "the credential is not sent after a failed create"
    );
    let out = run_with(
        env_for(addr, None),
        SECRET,
        &[
            "pool",
            "add",
            "--label",
            "x",
            "--provider",
            "anthropic",
            "--sharing",
            "pooled",
        ],
    )
    .await;
    assert_eq!(out.code, 3);
    assert!(!out.stderr.contains(SECRET));
}

#[tokio::test]
async fn rotate_sets_a_new_credential_from_stdin() {
    let (addr, seen) = fake().await;
    let out = run_with(
        env_for(addr, Some(TOKEN)),
        SECRET,
        &["--format", "table", "pool", "rotate", BUCKET_1],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(!out.stdout.contains(SECRET) && !out.stderr.contains(SECRET));
    assert_eq!(out.stdout.trim(), "claude-pool-01 healthy");
    let all = seen.all();
    // The type comes from the bucket's provider (a lookup), unless given.
    assert_eq!(
        all[0],
        "GET /api/v1/threads/pool/buckets auth=true idem=false body=-"
    );
    assert!(all[1].starts_with(&format!(
        "POST /api/v1/threads/pool/buckets/{BUCKET_1}/credential"
    )));
    let body: Value = serde_json::from_str(all[1].split("body=").nth(1).unwrap()).unwrap();
    assert_eq!(
        body,
        json!({"credential_type": "claude_oauth_token", "secret": SECRET})
    );
    let out = run_with(
        env_for(addr, Some(TOKEN)),
        "{}",
        &[
            "pool",
            "rotate",
            BUCKET_1,
            "--credential-type",
            "codex_auth_json",
        ],
    )
    .await;
    assert_eq!(out.code, 0);
    let last = seen.all().last().unwrap().clone();
    assert!(
        last.contains(r#""credential_type":"codex_auth_json""#),
        "{last}"
    );
}

#[tokio::test]
async fn rotate_without_a_secret_or_for_a_missing_bucket_fails() {
    let (addr, _) = fake().await;
    let out = run_with(
        env_for(addr, Some(TOKEN)),
        "",
        &["pool", "rotate", BUCKET_1],
    )
    .await;
    assert_eq!(out.code, 2);
    let out = run_with(
        env_for(addr, Some(TOKEN)),
        SECRET,
        &["pool", "rotate", "019a0000-0000-7000-8000-0000000000ff"],
    )
    .await;
    assert_eq!(out.code, 4);
    assert!(!out.stderr.contains(SECRET));
}

#[tokio::test]
async fn start_needs_neither_a_goal_nor_a_task() {
    let (addr, seen) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["thread", "start"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let all = seen.all();
    let body: Value = serde_json::from_str(all[0].split("body=").nth(1).unwrap()).unwrap();
    assert_eq!(body, json!({}));
}

fn create_requests(seen: &Seen) -> Vec<Value> {
    seen.all()
        .iter()
        .filter(|l| l.starts_with("POST /api/v1/threads "))
        .map(|l| serde_json::from_str(l.split("body=").nth(1).unwrap()).unwrap())
        .collect()
}

#[tokio::test]
async fn start_sends_the_message_and_no_goal() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "start", "-m", "  Fix login  "],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let body = created_body(&seen);
    assert_eq!(body["message"], "Fix login");
    assert!(body.get("goal").is_none(), "{body}");
    assert_eq!(create_requests(&seen).len(), 1);
}

#[tokio::test]
async fn an_older_server_that_does_not_know_message_is_retried_once_with_goal() {
    let (addr, seen) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["thread", "start", "-m", "old server"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let sent = create_requests(&seen);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0]["message"], "old server");
    assert!(sent[0].get("goal").is_none());
    assert_eq!(sent[1]["goal"], "old server");
    assert!(sent[1].get("message").is_none());
    // Every other 422 (and any other failure) is returned as is, with no retry.
    let (addr, seen) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["thread", "start", "-m", "too long"]).await;
    assert_ne!(out.code, 0);
    assert!(out.stderr.contains("validation_failed"), "{}", out.stderr);
    assert_eq!(create_requests(&seen).len(), 1);
    let (addr, seen) = fake().await;
    let out = wrapt(addr, Some(TOKEN), &["thread", "start", "-m", "no seat"]).await;
    assert_ne!(out.code, 0);
    assert_eq!(create_requests(&seen).len(), 1);
}

#[tokio::test]
async fn base_branch_is_sent_and_is_refused_with_branch() {
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "start", "-m", "x", "--base-branch", "release/1.2"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let body = created_body(&seen);
    assert_eq!(body["base_branch"], "release/1.2");
    assert!(body.get("branch").is_none(), "{body}");
    let (addr, seen) = fake().await;
    let out = wrapt(
        addr,
        Some(TOKEN),
        &["thread", "start", "--branch", "a", "--base-branch", "b"],
    )
    .await;
    assert_eq!(out.code, 2, "{}", out.stderr);
    assert!(
        out.stderr
            .contains("--branch and --base-branch cannot be used together"),
        "{}",
        out.stderr
    );
    assert!(seen.all().is_empty(), "{:?}", seen.all());
}
