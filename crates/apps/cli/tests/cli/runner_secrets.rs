//! `wrapt runner secret set|list|delete` (OS4b-4): the value comes from standard input or a file,
//! never an argument, and is never printed, echoed or kept in a Debug output. The server is a
//! small in-process fake with fictional data.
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
const MARKER: &str = "ghp_FICTIONAL-marker-value-0001";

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

async fn serve(State(seen): State<Seen>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body: Bytes = axum::body::to_bytes(body, 1 << 20).await.unwrap();
    let text = String::from_utf8_lossy(&body).into_owned();
    let path = parts.uri.path().to_owned();
    seen.0.lock().unwrap().push(format!(
        "{} {path} body={}",
        parts.method,
        if text.is_empty() { "-" } else { &text }
    ));
    let Some(rest) = path.strip_prefix("/api/v1/admin/runners/") else {
        return problem(404, "not_found");
    };
    let parts_of: Vec<&str> = rest.split('/').collect();
    match (&parts.method, parts_of.as_slice()) {
        (_, ["ghost", ..]) => problem(404, "not_found"),
        (_, ["stepped", ..]) => problem(401, "step_up_required"),
        (&Method::GET, [_, "secrets"]) => (
            StatusCode::OK,
            axum::Json(json!({"names": ["registry-token", "kubeconfig"]})),
        )
            .into_response(),
        (&Method::PATCH | &Method::DELETE, [_, "secrets", _]) => {
            StatusCode::NO_CONTENT.into_response()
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

async fn run(addr: SocketAddr, stdin: &str, args: &[&str]) -> Out {
    let env = Env::empty()
        .with_var("WRAPT_URL", &format!("http://{addr}"))
        .with_var("WRAPT_TOKEN", TOKEN);
    let (io, captured) = Io::capture();
    let io = io.with_stdin(stdin.as_bytes().to_vec());
    let argv: Vec<&str> = std::iter::once("wrapt")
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
    Cli::try_parse_from(std::iter::once("wrapt").chain(args.iter().copied()))
}

fn quiet(out: &Out) {
    assert!(
        !out.stdout.contains(MARKER) && !out.stderr.contains(MARKER),
        "the value leaked:\n{}\n{}",
        out.stdout,
        out.stderr
    );
}

#[test]
fn the_value_is_never_an_argument_or_in_debug_output() {
    for args in [
        &["runner", "secret", "set", "build", "registry-token", MARKER][..],
        &[
            "runner",
            "secret",
            "set",
            "build",
            "registry-token",
            "--value",
            MARKER,
        ],
        &[
            "runner",
            "secret",
            "set",
            "build",
            "registry-token",
            "--secret",
            MARKER,
        ],
    ] {
        assert_eq!(parse(args).unwrap_err().exit_code(), 2, "{args:?}");
    }
    let cli = parse(&["runner", "secret", "set", "build", "registry-token"]).unwrap();
    assert!(matches!(
        cli.command,
        Command::Runner(RunnerCommand::Secret(_))
    ));
    assert!(!format!("{cli:?}").contains(MARKER));
}

#[tokio::test]
async fn set_sends_the_stdin_value_trimmed_and_never_prints_it() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        &format!("{MARKER}\n"),
        &[
            "--format",
            "table",
            "runner",
            "secret",
            "set",
            "build",
            "registry-token",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    quiet(&out);
    assert!(out.stdout.contains("registry-token"), "{}", out.stdout);
    assert_eq!(
        seen.all(),
        [format!(
            "PATCH /api/v1/admin/runners/build/secrets/registry-token body={{\"value\":\"{MARKER}\"}}"
        )]
    );
}

#[tokio::test]
async fn set_reads_a_value_file_and_json_holds_no_value() {
    let (addr, seen) = fake().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token.txt");
    std::fs::write(&path, format!("{MARKER}\r\n")).unwrap();
    let out = run(
        addr,
        "",
        &[
            "runner",
            "secret",
            "set",
            "build",
            "registry-token",
            "--value-file",
            path.to_str().unwrap(),
            "--json",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    quiet(&out);
    let doc: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(doc["name"], "registry-token");
    assert!(seen.all()[0].contains(MARKER));
}

#[tokio::test]
async fn an_empty_value_or_bad_names_are_refused_before_any_request() {
    let (addr, seen) = fake().await;
    for (stdin, args) in [
        (
            "  \n",
            vec!["runner", "secret", "set", "build", "registry-token"],
        ),
        (
            MARKER,
            vec!["runner", "secret", "set", "Build", "registry-token"],
        ),
        (MARKER, vec!["runner", "secret", "set", "build", "Registry"]),
        (MARKER, vec!["runner", "secret", "set", "build", "-x"]),
        (
            MARKER,
            vec!["runner", "secret", "set", "build", &"a".repeat(65)],
        ),
        (MARKER, vec!["runner", "secret", "delete", "build", "a/b"]),
        (MARKER, vec!["runner", "secret", "list", "bad name"]),
    ] {
        let out = run(addr, stdin, &args).await;
        assert_eq!(out.code, 2, "{args:?}: {}", out.stderr);
        quiet(&out);
    }
    assert!(seen.all().is_empty());
}

#[tokio::test]
async fn list_prints_names_only() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        "",
        &["--format", "table", "runner", "secret", "list", "build"],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("NAME"));
    assert!(out.stdout.contains("registry-token") && out.stdout.contains("kubeconfig"));
    assert_eq!(
        seen.all(),
        ["GET /api/v1/admin/runners/build/secrets body=-"]
    );
    let out = run(addr, "", &["runner", "secret", "list", "build", "--json"]).await;
    let doc: Value = serde_json::from_str(&out.stdout).unwrap();
    assert_eq!(doc["names"], json!(["registry-token", "kubeconfig"]));
}

#[tokio::test]
async fn delete_confirms() {
    let (addr, seen) = fake().await;
    let out = run(
        addr,
        "",
        &[
            "--format",
            "table",
            "runner",
            "secret",
            "delete",
            "build",
            "registry-token",
        ],
    )
    .await;
    assert_eq!(out.code, 0, "{}", out.stderr);
    assert!(out.stdout.contains("deleted") && out.stdout.contains("registry-token"));
    assert_eq!(
        seen.all(),
        ["DELETE /api/v1/admin/runners/build/secrets/registry-token body=-"]
    );
}

#[tokio::test]
async fn a_step_up_refusal_is_reported_with_a_hint_and_no_value() {
    let (addr, _) = fake().await;
    let out = run(
        addr,
        MARKER,
        &["runner", "secret", "set", "stepped", "registry-token"],
    )
    .await;
    assert_eq!(out.code, 3);
    quiet(&out);
    let error: Value = serde_json::from_str(out.stderr.trim()).unwrap();
    assert_eq!(error["code"], "step_up_required");
    // A command-line token is a PAT and can never pass step-up (ADR-0009): the hint must not
    // tell the user to sign in again with `wrapt login`, which would not help.
    let hint = error["hint"].as_str().unwrap();
    assert!(!hint.contains("wrapt login"), "{hint}");
    assert!(hint.contains("browser session"), "{hint}");
    assert!(hint.contains("command-line token cannot"), "{hint}");
    assert!(hint.contains("ADR-0009"), "{hint}");
    let out = run(
        addr,
        MARKER,
        &["runner", "secret", "set", "ghost", "registry-token"],
    )
    .await;
    assert_eq!(out.code, 4);
    quiet(&out);
}

#[tokio::test]
async fn store_references_are_accepted_by_add() {
    let (addr, _) = fake().await;
    // The fake has no create route: a 404 means the reference passed the client-side check.
    let ok = run(
        addr,
        "",
        &[
            "runner",
            "add",
            "x",
            "--kind",
            "docker",
            "--secret-ref",
            "repo_token=store:registry-token",
        ],
    )
    .await;
    assert_ne!(ok.code, 2, "{}", ok.stderr);
    for bad in [
        "repo_token=store:",
        "repo_token=store:Bad",
        "repo_token=store:a b",
    ] {
        let out = run(
            addr,
            "",
            &[
                "runner",
                "add",
                "x",
                "--kind",
                "docker",
                "--secret-ref",
                bad,
            ],
        )
        .await;
        assert_eq!(out.code, 2, "{bad}");
    }
}
