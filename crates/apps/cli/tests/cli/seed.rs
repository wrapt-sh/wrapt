//! `wrapt seed apply` (OS7c T5, ADR-0121 D3): what is read, what is refused before any request, and
//! what is sent. A canned server stands in for the endpoint.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wrapt_cli::{Env, Io, MemoryStore};

const REPORT: &str = r#"{"pack":"demo","sections":[{"section":"metrics","created":["demo/visitors"],"existing":[]}]}"#;

/// Serves one canned response and returns the whole request it received.
async fn serve_once(status: u16, body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut bytes = Vec::new();
        loop {
            let mut chunk = [0; 4096];
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            bytes.extend_from_slice(&chunk[..n]);
            let text = String::from_utf8_lossy(&bytes);
            if let Some((head, data)) = text.split_once("\r\n\r\n") {
                let len = head
                    .lines()
                    .find_map(|l| {
                        l.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|s| s.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                if data.len() >= len {
                    break;
                }
            }
        }
        let response = format!(
            "HTTP/1.1 {status} Response\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        String::from_utf8(bytes).unwrap()
    });
    (format!("http://{addr}"), server)
}

/// A URL nothing listens on: a command that reaches it exits 1 ("cannot reach"), so exit 2 proves
/// the command refused before any request.
async fn closed_url() -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    url
}

async fn run(url: &str, args: &[&str]) -> (u8, String, String) {
    let (io, out) = Io::capture();
    let env = Env::empty()
        .with_var("WRAPT_URL", url)
        .with_var("WRAPT_TOKEN", "fictional-test-token");
    let code = wrapt_cli::run_code(
        std::iter::once("wrapt").chain(args.iter().copied()),
        env,
        io,
        &MemoryStore::new(),
    )
    .await;
    (code, out.stdout(), out.stderr())
}

fn body_of(request: &str) -> Value {
    let (_, data) = request.split_once("\r\n\r\n").unwrap();
    serde_json::from_str(data).unwrap()
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn pack_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "pack.yaml", "format: 1\nname: acme\n");
    write(dir.path(), "analytics/metrics.yaml", "slug: x\n");
    dir
}

#[tokio::test]
async fn apply_demo_posts_the_builtin_name_and_json_is_the_response() {
    let (url, server) = serve_once(200, REPORT).await;
    let (code, out, err) = run(&url, &["seed", "apply", "demo", "--format", "json"]).await;
    assert_eq!(code, 0, "{err}");
    let request = server.await.unwrap();
    assert!(
        request.starts_with("POST /api/v1/admin/seed-packs:apply "),
        "{request}"
    );
    assert!(
        request
            .to_ascii_lowercase()
            .contains("idempotency-key: cli-"),
        "{request}"
    );
    assert_eq!(body_of(&request), json!({"builtin": "demo"}));
    assert_eq!(serde_json::from_str::<Value>(&out).unwrap()["pack"], "demo");
    assert_eq!(
        serde_json::from_str::<Value>(&out).unwrap(),
        serde_json::from_str::<Value>(REPORT).unwrap()
    );
}

#[tokio::test]
async fn apply_a_directory_sends_only_the_allowed_files_and_the_project() {
    let dir = pack_dir();
    write(dir.path(), "product/dashboards.yaml", "[]\n");
    // Never read, never sent.
    write(dir.path(), "notes.md", "# private\n");
    write(dir.path(), "product/extra.yaml", "a: 1\n");
    write(dir.path(), "secrets/token.txt", "x\n");
    let (url, server) = serve_once(200, REPORT).await;
    let path = dir.path().to_str().unwrap();
    let (code, out, err) = run(
        &url,
        &[
            "seed",
            "apply",
            path,
            "--project",
            "halcyon",
            "--format",
            "json",
        ],
    )
    .await;
    assert_eq!(code, 0, "{err}");
    let body = body_of(&server.await.unwrap());
    assert_eq!(body["project"], "halcyon");
    assert!(body.get("builtin").is_none());
    let files: Vec<&str> = body["files"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        files,
        [
            "analytics/metrics.yaml",
            "pack.yaml",
            "product/dashboards.yaml"
        ]
    );
    assert_eq!(body["files"]["pack.yaml"], "format: 1\nname: acme\n");
    assert!(out.contains("demo/visitors"));
}

#[tokio::test]
async fn the_table_format_prints_the_report() {
    let (url, server) = serve_once(200, REPORT).await;
    let (code, out, err) = run(&url, &["seed", "apply", "demo", "--format", "table"]).await;
    assert_eq!(code, 0, "{err}");
    server.await.unwrap();
    assert!(
        out.contains("metrics") && out.contains("demo/visitors"),
        "{out}"
    );
}

#[tokio::test]
async fn a_pack_the_cli_cannot_read_is_refused_before_any_request() {
    let url = closed_url().await;
    let big = "#".repeat(256 * 1024 + 1);

    // A missing pack.yaml.
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "analytics/metrics.yaml", "slug: x\n");
    let (code, _, err) = run(&url, &["seed", "apply", dir.path().to_str().unwrap()]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("pack.yaml"), "{err}");

    // An over-size file.
    let dir = pack_dir();
    write(dir.path(), "analytics/metrics.yaml", &big);
    let (code, _, err) = run(&url, &["seed", "apply", dir.path().to_str().unwrap()]).await;
    assert_eq!(code, 2, "{err}");
    assert!(
        err.contains("analytics/metrics.yaml") && err.contains("262144"),
        "{err}"
    );

    // A path that is not a directory.
    let (code, _, err) = run(&url, &["seed", "apply", "/no/such/pack"]).await;
    assert_eq!(code, 2, "{err}");

    // Text that is not UTF-8.
    let dir = pack_dir();
    std::fs::write(
        dir.path().join("analytics/metrics.yaml"),
        [0xff, 0xfe, 0x00],
    )
    .unwrap();
    let (code, _, err) = run(&url, &["seed", "apply", dir.path().to_str().unwrap()]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("UTF-8"), "{err}");
}

#[cfg(unix)]
#[tokio::test]
async fn a_symlink_in_the_pack_is_refused_before_any_request() {
    let url = closed_url().await;
    let outside = tempfile::tempdir().unwrap();
    write(outside.path(), "other.yaml", "slug: stolen\n");

    // A symlinked file.
    let dir = pack_dir();
    std::fs::remove_file(dir.path().join("analytics/metrics.yaml")).unwrap();
    std::os::unix::fs::symlink(
        outside.path().join("other.yaml"),
        dir.path().join("analytics/metrics.yaml"),
    )
    .unwrap();
    let (code, _, err) = run(&url, &["seed", "apply", dir.path().to_str().unwrap()]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("symlink"), "{err}");

    // A symlinked sub-directory.
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), "pack.yaml", "format: 1\nname: acme\n");
    std::os::unix::fs::symlink(outside.path(), dir.path().join("analytics")).unwrap();
    let (code, _, err) = run(&url, &["seed", "apply", dir.path().to_str().unwrap()]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("symlink"), "{err}");

    // A symlinked pack.yaml.
    let dir = tempfile::tempdir().unwrap();
    write(outside.path(), "pack.yaml", "format: 1\nname: x\n");
    std::os::unix::fs::symlink(
        outside.path().join("pack.yaml"),
        dir.path().join("pack.yaml"),
    )
    .unwrap();
    let (code, _, err) = run(&url, &["seed", "apply", dir.path().to_str().unwrap()]).await;
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("symlink"), "{err}");
}

#[tokio::test]
async fn a_refusal_of_the_server_keeps_its_exit_code_and_explains_the_admin_scope() {
    let (url, server) = serve_once(403, r#"{"code":"forbidden","detail":"admin required"}"#).await;
    let (code, _, err) = run(&url, &["seed", "apply", "demo"]).await;
    server.await.unwrap();
    assert_eq!(code, 5, "{err}");
    assert!(err.contains("PAT with the `harness:admin` scope"), "{err}");
    assert!(
        err.contains("`product:write`") && err.contains("`web:write`"),
        "{err}"
    );
    let (url, server) = serve_once(
        422,
        r#"{"code":"validation_failed","errors":[{"pointer":"/files/pack.yaml","code":"missing_file","message":"a pack needs pack.yaml"}]}"#,
    )
    .await;
    let (code, _, err) = run(&url, &["seed", "apply", "demo"]).await;
    server.await.unwrap();
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("/files/pack.yaml"), "{err}");
}

#[tokio::test]
async fn apply_needs_a_pack_and_help_names_the_command() {
    let (code, _, err) = run("http://127.0.0.1:1", &["seed", "apply"]).await;
    assert_eq!(code, 2, "{err}");
    let (code, out, err) = run("http://127.0.0.1:1", &["seed", "apply", "--help"]).await;
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("demo") && out.contains("--project"), "{out}");
}

#[tokio::test]
async fn apply_a_directory_uploads_both_crm_files() {
    let dir = pack_dir();
    write(dir.path(), "crm/pipelines.yaml", "- slug: partners\n");
    write(dir.path(), "crm/fields.yaml", "- key: region\n");
    // Not allowed: never read, never sent.
    write(dir.path(), "crm/other.yaml", "a: 1\n");
    let (url, server) = serve_once(200, REPORT).await;
    let (code, _, err) = run(
        &url,
        &[
            "seed",
            "apply",
            dir.path().to_str().unwrap(),
            "--format",
            "json",
        ],
    )
    .await;
    assert_eq!(code, 0, "{err}");
    let body = body_of(&server.await.unwrap());
    let files: Vec<&str> = body["files"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        files,
        [
            "analytics/metrics.yaml",
            "crm/fields.yaml",
            "crm/pipelines.yaml",
            "pack.yaml"
        ]
    );
    assert_eq!(body["files"]["crm/fields.yaml"], "- key: region\n");
}
