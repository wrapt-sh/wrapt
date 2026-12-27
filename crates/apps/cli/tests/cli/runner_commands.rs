//! `wrapt runner list|show|add|enable|set-default|disable` (plan OS4b G5): argument parsing, the
//! requests sent, table and JSON output, the exit codes, and that no secret value is ever taken
//! or echoed. The server is a small in-process fake with fictional data.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use clap::Parser;
use serde_json::{Value, json};
use wrapt_cli::cli::{Cli, Command, RunnerCommand};
use wrapt_cli::{Env, Io, MemoryStore, run_code};

const TOKEN: &str = "hrn_pat_fictional-cli-token";
const ADA: &str = "019a0000-0000-7000-8000-0000000000a2";

#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<String>>>);

impl Seen {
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

fn reply(status: u16, body: &Value) -> Response {
    (
        StatusCode::from_u16(status).unwrap(),
        axum::Json(body.clone()),
    )
        .into_response()
}

fn profile(name: &str, kind: &str, enabled: bool, is_default: bool, shared: bool) -> Value {
    json!({
        "name": name, "kind": kind, "enabled": enabled, "implicit": name == "default",
        "is_default": is_default, "project_override_count": 0,
        "allowed_for": {"mode": "everyone", "users": []},
        "cross_thread": if shared { "shared" } else { "isolated" },
        "acknowledged": false, "acknowledged_at": null, "acknowledged_by": null,
        "acknowledgement_missing": shared && enabled,
        "capabilities": {"isolation": "container", "persistence": "volume", "snapshots": true,
            "snapshot_kind": "copy", "docker_in_thread": "unprivileged", "console": "tunnel",
            "egress": null, "reachability": "lan", "guest_transport": "exec", "secrets": "tmpfs",
            "image": "oci", "max_session_hours": null},
        "egress_badge": "open",
        "config": {"host": "build-host.example"},
        "secret_refs": {"kubeconfig": "env:BUILD_KUBECONFIG"},
        "backend_identity": null, "version": 2, "updated_at": "2026-11-23T10:00:00Z"
    })
}

async fn serve(State(seen): State<Seen>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body: Bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&body).into_owned();
    let path = parts.uri.path().to_owned();
    let auth = parts.headers.contains_key(header::AUTHORIZATION);
    let idem = parts.headers.contains_key("idempotency-key");
    seen.0.lock().unwrap().push(format!(
        "{} {path} auth={auth} idem={idem} body={}",
        parts.method,
        if text.is_empty() { "-" } else { &text }
    ));
    if !auth {
        return problem(401, "unauthenticated");
    }
    let json_body: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    let rest = path.strip_prefix("/api/v1/admin/runners");
    match (&parts.method, rest) {
        (&Method::GET, Some("")) => reply(
            200,
            &json!({"items": [
                profile("default", "docker", true, true, false),
                profile("build-k8s", "k8s", false, false, true)
            ], "instance_default": "default"}),
        ),
        (&Method::POST, Some("")) => match json_body["name"].as_str().unwrap_or("") {
            "taken" => problem(409, "conflict"),
            "locked" => problem(403, "forbidden"),
            "bad-kind" => problem(422, "validation_failed"),
            name => reply(
                201,
                &profile(
                    name,
                    json_body["kind"].as_str().unwrap_or("docker"),
                    json_body["enabled"].as_bool().unwrap_or(false),
                    false,
                    false,
                ),
            ),
        },
        (&Method::POST, Some(":setDefault")) => reply(200, &json!({"name": json_body["name"]})),
        (&Method::POST, Some(":setProjectDefault")) => {
            if json_body["project"] == "ghost" {
                return problem(404, "not_found");
            }
            reply(200, &json!({"project": ADA, "name": json_body["name"]}))
        }
        (&Method::GET, Some(r)) if r.starts_with('/') => match &r[1..] {
            "missing" => problem(404, "not_found"),
            "build-k8s" => reply(200, &profile("build-k8s", "k8s", false, false, true)),
            name => reply(
                200,
                &profile(name, "docker", true, name == "default", false),
            ),
        },
        (&Method::POST, Some(r)) if r.starts_with('/') => {
            let (name, verb) = r[1..].split_once(':').unwrap_or((&r[1..], ""));
            match (name, verb) {
                ("missing", _) => problem(404, "not_found"),
                ("locked", _) => problem(403, "forbidden"),
                ("build-k8s", "enable") if json_body["acknowledge"] != true => {
                    problem(409, "conflict")
                }
                (n, "enable") => reply(200, &profile(n, "k8s", true, false, true)),
                (n, "disable") => reply(200, &profile(n, "docker", false, false, false)),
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

async fn run(addr: SocketAddr, token: Option<&str>, args: &[&str]) -> Out {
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

fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
    Cli::try_parse_from(std::iter::once("harness").chain(args.iter().copied()))
}

// ---- parsing ----

#[test]
fn the_group_answers_to_runner_and_runners() {
    for group in ["runner", "runners"] {
        let cli = parse(&[group, "list"]).unwrap();
        assert!(matches!(
            cli.command,
            Command::Runner(RunnerCommand::List(_))
        ));
    }
}

#[test]
fn a_secret_is_never_a_command_line_value() {
    // No flag takes a secret value.
    for flag in ["--secret", "--token", "--password", "--kubeconfig"] {
        let err = parse(&["runner", "add", "x", "--kind", "k8s", flag, "v"]).unwrap_err();
        assert_eq!(
            err.kind(),
            clap::error::ErrorKind::UnknownArgument,
            "{flag}"
        );
    }
    assert!(parse(&["runner", "add", "x", "--kind", "host"]).is_err());
    assert!(parse(&["runner", "set-default"]).is_err());
    assert!(parse(&["runner", "set-default", "a", "--none"]).is_err());
}

// ---- list and show ----

#[tokio::test]
async fn list_prints_a_table_with_the_markers_and_the_egress_badge() {
    let (addr, seen) = fake().await;
    let out = run(addr, Some(TOKEN), &["--format", "table", "runner", "list"]).await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let lines: Vec<&str> = out.stdout.lines().collect();
    for header in [
        "NAME",
        "KIND",
        "STATUS",
        "DEFAULT",
        "ISOLATION",
        "SNAPSHOTS",
        "EGRESS",
        "SHARED",
    ] {
        assert!(lines[0].contains(header), "{header} in {}", lines[0]);
    }
    let default = lines.iter().find(|l| l.starts_with("default")).unwrap();
    for expected in ["docker", "enabled", "*", "container", "yes", "open"] {
        assert!(default.contains(expected), "{expected} in {default}");
    }
    assert!(!default.contains("shared"));
    let build = lines.iter().find(|l| l.starts_with("build-k8s")).unwrap();
    for expected in ["k8s", "disabled", "shared"] {
        assert!(build.contains(expected), "{expected} in {build}");
    }
    assert!(!build.contains('*'));
    assert!(out.stdout.contains("default: default"));
    assert_eq!(
        seen.all(),
        ["GET /api/v1/admin/runners auth=true idem=false body=-"]
    );
}

#[tokio::test]
async fn list_json_is_the_document_whatever_the_format() {
    let (addr, _) = fake().await;
    for args in [
        &["runner", "list", "--json"][..],
        &["--format", "table", "runners", "list", "--json"][..],
    ] {
        let out = run(addr, Some(TOKEN), args).await;
        assert_eq!(out.code, 0, "{}", out.stderr);
        let doc = out.json();
        assert_eq!(doc["instance_default"], "default");
        assert_eq!(doc["items"].as_array().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn show_prints_the_fields_and_never_a_value_for_a_secret() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        Some(TOKEN),
        &["--format", "table", "runner", "show", "build-k8s"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    for expected in [
        "build-k8s",
        "k8s",
        "disabled",
        "shared",
        "host=build-host.example",
        "kubeconfig=env:BUILD_KUBECONFIG",
        "egress",
        "open",
    ] {
        assert!(
            out.stdout.contains(expected),
            "{expected} in\n{}",
            out.stdout
        );
    }
    assert_eq!(
        seen.all(),
        ["GET /api/v1/admin/runners/build-k8s auth=true idem=false body=-"]
    );
    let out = run(addr, Some(TOKEN), &["runner", "show", "default", "--json"]).await;
    assert_eq!(out.json()["name"], "default");
    let missing = run(addr, Some(TOKEN), &["runner", "show", "missing"]).await;
    assert_eq!(missing.code, 4);
    assert_eq!(missing.error()["code"], "not_found");
}

// ---- add ----

#[tokio::test]
async fn add_posts_the_profile_with_references_and_creates_it_disabled() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        Some(TOKEN),
        &[
            "--format",
            "table",
            "runner",
            "add",
            "build-docker",
            "--kind",
            "docker",
            "--config",
            "workdir=/srv/threads",
            "--config",
            "max_threads=4",
            "--secret-ref",
            "host=env:BUILD_DOCKER_HOST",
            "--secret-ref",
            "ca=file:build-ca.pem",
            "--allowed-for",
            "admins",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("build-docker"), "{}", out.stdout);
    assert!(out.stdout.contains("disabled"), "{}", out.stdout);
    let sent = seen.all();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(sent[0].starts_with("POST /api/v1/admin/runners auth=true idem=true body="));
    let body: Value = serde_json::from_str(sent[0].split("body=").nth(1).unwrap()).unwrap();
    assert_eq!(body["name"], "build-docker");
    assert_eq!(body["kind"], "docker");
    assert_eq!(
        body["config"],
        json!({"workdir": "/srv/threads", "max_threads": 4})
    );
    assert_eq!(
        body["secret_refs"],
        json!({"host": "env:BUILD_DOCKER_HOST", "ca": "file:build-ca.pem"})
    );
    assert_eq!(body["allowed_for"], json!({"mode": "admins", "users": []}));
    assert_eq!(body["enabled"], false);
}

#[tokio::test]
async fn add_allowed_for_lists_people_by_id() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        Some(TOKEN),
        &[
            "runner",
            "add",
            "ada-box",
            "--kind",
            "docker",
            "--allowed-for",
            &format!("{ADA},019a0000-0000-7000-8000-0000000000a3"),
            "--json",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    let sent = seen.all();
    let body: Value = serde_json::from_str(sent[0].split("body=").nth(1).unwrap()).unwrap();
    assert_eq!(body["allowed_for"]["mode"], "listed");
    assert_eq!(body["allowed_for"]["users"][0], ADA);
    let bad = run(
        addr,
        Some(TOKEN),
        &[
            "runner",
            "add",
            "x",
            "--kind",
            "docker",
            "--allowed-for",
            "ada",
        ],
    )
    .await;
    assert_eq!(bad.code, 2);
}

#[tokio::test]
async fn add_with_enable_and_acknowledge_enables_in_a_second_call() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        Some(TOKEN),
        &[
            "runner",
            "add",
            "build-k8s",
            "--kind",
            "k8s",
            "--secret-ref",
            "kubeconfig=env:BUILD_KUBECONFIG",
            "--enable",
            "--acknowledge",
            "--json",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.json()["enabled"], true);
    let sent = seen.all();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent[0].starts_with("POST /api/v1/admin/runners auth=true idem=true"));
    assert_eq!(
        sent[1],
        "POST /api/v1/admin/runners/build-k8s:enable auth=true idem=true body={\"acknowledge\":true}"
    );
}

#[tokio::test]
async fn add_enable_without_the_acknowledgement_names_the_way_forward() {
    let (addr, _) = fake().await;
    let out = run(
        addr,
        Some(TOKEN),
        &["runner", "add", "build-k8s", "--kind", "k8s", "--enable"],
    )
    .await;
    assert_eq!(out.code, 6);
    let hint = out.error()["hint"].as_str().unwrap_or("").to_owned();
    assert!(
        hint.contains("build-k8s") && hint.contains("--acknowledge"),
        "{hint}"
    );
    // `--acknowledge` without `--enable` is a usage error.
    let out = run(
        addr,
        Some(TOKEN),
        &["runner", "add", "x", "--kind", "k8s", "--acknowledge"],
    )
    .await;
    assert_eq!(out.code, 2);
}

#[tokio::test]
async fn an_inline_secret_is_rejected_before_any_request_and_never_echoed() {
    let (addr, seen) = fake().await;
    let secret = "sk-ant-FICTIONAL-inline-value";
    for args in [
        vec!["--secret-ref", &format!("host={secret}")],
        vec!["--secret-ref", "host=tcp://user:pass@host.example"],
        vec!["--secret-ref", &format!("kubeconfig=env:{secret}=1")],
        vec!["--secret-ref", "kubeconfig"],
        vec!["--secret-ref", "kubeconfig=file:../etc/passwd"],
        vec!["--secret-ref", "kubeconfig=file:/etc/passwd"],
        vec!["--config", &format!("note={secret}")],
        vec!["--config", "api_token=abc"],
        vec!["--config", "password=abc"],
        vec!["--config", "kubeconfig=-----BEGIN CERTIFICATE-----"],
    ] {
        let mut argv = vec!["runner", "add", "x", "--kind", "k8s"];
        argv.extend(args.iter().map(|a| &**a));
        let out = run(addr, Some(TOKEN), &argv).await;
        assert_eq!(out.code, 2, "{argv:?}: {}", out.stderr);
        assert_eq!(out.error()["code"], "malformed_request");
        for text in [&out.stdout, &out.stderr] {
            assert!(!text.contains(secret), "{argv:?}");
            assert!(!text.contains("pass@"), "{argv:?}");
            assert!(!text.contains("abc"), "{argv:?}");
        }
    }
    assert!(seen.all().is_empty(), "{:?}", seen.all());
}

#[tokio::test]
async fn add_failures_use_the_exit_code_table() {
    let (addr, _) = fake().await;
    let case = |name: &'static str| ["runner", "add", name, "--kind", "docker"];
    assert_eq!(run(addr, Some(TOKEN), &case("taken")).await.code, 6);
    assert_eq!(run(addr, Some(TOKEN), &case("locked")).await.code, 5);
    assert_eq!(run(addr, Some(TOKEN), &case("bad-kind")).await.code, 2);
    assert_eq!(run(addr, None, &case("fresh")).await.code, 3);
}

// ---- set-default, enable, disable ----

#[tokio::test]
async fn set_default_names_a_profile_or_none() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        Some(TOKEN),
        &["--format", "table", "runner", "set-default", "build-docker"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout.trim(), "default runner: build-docker");
    let out = run(
        addr,
        Some(TOKEN),
        &["--format", "table", "runner", "set-default", "--none"],
    )
    .await;
    assert_eq!(out.stdout.trim(), "default runner: none");
    let out = run(addr, Some(TOKEN), &["runner", "set-default", "a", "--json"]).await;
    assert_eq!(out.json()["name"], "a");
    assert_eq!(
        seen.all(),
        [
            r#"POST /api/v1/admin/runners:setDefault auth=true idem=true body={"name":"build-docker"}"#,
            r#"POST /api/v1/admin/runners:setDefault auth=true idem=true body={"name":null}"#,
            r#"POST /api/v1/admin/runners:setDefault auth=true idem=true body={"name":"a"}"#,
        ]
    );
}

#[tokio::test]
async fn set_default_for_a_project_uses_the_project_route() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        Some(TOKEN),
        &[
            "--format",
            "table",
            "runner",
            "set-default",
            "build-docker",
            "--project",
            "web",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(
        out.stdout.trim(),
        "default runner of project web: build-docker"
    );
    let out = run(
        addr,
        Some(TOKEN),
        &[
            "runner",
            "set-default",
            "--none",
            "--project",
            "web",
            "--json",
        ],
    )
    .await;
    assert!(out.json()["name"].is_null());
    assert_eq!(
        seen.all(),
        [
            r#"POST /api/v1/admin/runners:setProjectDefault auth=true idem=true body={"name":"build-docker","project":"web"}"#,
            r#"POST /api/v1/admin/runners:setProjectDefault auth=true idem=true body={"name":null,"project":"web"}"#,
        ]
    );
    // The project comes from the flag only: the environment never turns an instance default
    // into a project one.
    let (addr, seen) = fake().await;
    let mut env = Env::empty()
        .with_var("WRAPT_URL", &format!("http://{addr}"))
        .with_var("WRAPT_TOKEN", TOKEN)
        .with_var("WRAPT_PROJECT", "web");
    env = env.with_var("WRAPT_FORMAT", "json");
    let (io, _) = Io::capture();
    let code = run_code(
        ["harness", "runner", "set-default", "a"],
        env,
        io,
        &MemoryStore::new(),
    )
    .await;
    assert_eq!(code, 0);
    assert!(seen.all()[0].contains(":setDefault"), "{:?}", seen.all());
    let ghost = run(
        addr,
        Some(TOKEN),
        &["runner", "set-default", "a", "--project", "ghost"],
    )
    .await;
    assert_eq!(ghost.code, 4);
}

#[tokio::test]
async fn disable_and_enable_post_the_custom_method() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        Some(TOKEN),
        &["--format", "table", "runner", "disable", "build-docker"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert_eq!(out.stdout.trim(), "build-docker disabled");
    let out = run(
        addr,
        Some(TOKEN),
        &["runner", "enable", "build-k8s", "--acknowledge", "--json"],
    )
    .await;
    assert_eq!(out.json()["enabled"], true);
    assert_eq!(
        seen.all(),
        [
            "POST /api/v1/admin/runners/build-docker:disable auth=true idem=true body=-",
            r#"POST /api/v1/admin/runners/build-k8s:enable auth=true idem=true body={"acknowledge":true}"#,
        ]
    );
    assert_eq!(
        run(addr, Some(TOKEN), &["runner", "disable", "missing"])
            .await
            .code,
        4
    );
    assert_eq!(
        run(addr, Some(TOKEN), &["runner", "disable", "locked"])
            .await
            .code,
        5
    );
    assert_eq!(run(addr, None, &["runner", "disable", "x"]).await.code, 3);
    assert_eq!(
        run(addr, Some(TOKEN), &["runner", "disable", "Bad Name"])
            .await
            .code,
        2
    );
    assert_eq!(
        run(addr, Some(TOKEN), &["runner", "enable", "build-k8s"])
            .await
            .code,
        6
    );
}
