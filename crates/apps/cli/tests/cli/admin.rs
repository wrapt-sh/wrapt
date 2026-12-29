//! Search reindex command over REST, including the PAT scope hint.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use wrapt_cli::{Env, Io, MemoryStore};
#[tokio::test]
async fn reindex_sends_repeatable_kinds_and_explains_admin_scope() {
    for (status, body) in [
        (202, r#"{"job_id":"00000000-0000-7000-8000-000000000001"}"#),
        (403, r#"{"code":"forbidden","detail":"admin required"}"#),
    ] {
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
        let (io, out) = Io::capture();
        let env = Env::empty()
            .with_var("WRAPT_URL", &format!("http://{addr}"))
            .with_var("WRAPT_TOKEN", "fictional-test-token");
        let code = wrapt_cli::run_code(
            [
                "harness", "admin", "search", "reindex", "--kind", "widget", "--kind", "gadget",
                "--mode", "missing",
            ],
            env,
            io,
            &MemoryStore::new(),
        )
        .await;
        // Abort on parser failure as no request will reach the listener.
        if code == 2 {
            server.abort();
            panic!("command missing: {}", out.stderr());
        }
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /api/v1/admin/search:reindex "));
        let (_, data) = request.split_once("\r\n\r\n").unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(data).unwrap(),
            serde_json::json!({"kinds":["widget","gadget"],"mode":"missing"})
        );
        if status == 403 {
            assert_eq!(code, 5);
            assert!(out.stderr().contains("PAT with the `harness:admin` scope"));
        } else {
            assert_eq!(code, 0);
        }
    }
}

/// Serves one canned response and returns the request it received.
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
            if String::from_utf8_lossy(&bytes).contains("\r\n\r\n") {
                break;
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

const ROPA: &str = r#"{"modules":[
  {"module":"mail","phase":"source","has_handler":true,"no_handler_reason":null,
   "categories":[{"category":"contact","purpose":"Send and keep messages | with pipes","legal_basis":"contract","grant_class":"crm_pii","stores":["mail.message","mail.outbox"]}],
   "not_personal":["mail.template"],
   "retention":[{"rule":"mail.message","category":"contact","data":"sent messages","default":"90 days","enforcement":"job: mail.purge","overridable":false,"hold_exempt_reason":null}]},
  {"module":"settings","phase":"source","has_handler":false,"no_handler_reason":"actor ids only",
   "categories":[],"not_personal":[],"retention":[]}],
  "activities":[{"id":"mail.guests","module":"mail","label":"Mail guests","purpose":"Know who writes","legal_basis":"legitimate_interest","data":["Email","Name"],"grant_class":"crm.pii","state":"off","since":null}]}"#;

#[tokio::test]
async fn privacy_ropa_renders_markdown_by_default() {
    let (url, server) = serve_once(200, ROPA).await;
    let (io, out) = Io::capture();
    let env = Env::empty()
        .with_var("WRAPT_URL", &url)
        .with_var("WRAPT_TOKEN", "fictional-test-token");
    let code = wrapt_cli::run_code(
        ["harness", "admin", "privacy", "ropa"],
        env,
        io,
        &MemoryStore::new(),
    )
    .await;
    assert_eq!(code, 0, "{}", out.stderr());
    let request = server.await.unwrap();
    assert!(
        request.starts_with("GET /api/v1/admin/privacy/registry "),
        "{request}"
    );
    let text = out.stdout();
    assert!(
        text.starts_with("# Record of Processing Activities\n"),
        "{text}"
    );
    assert!(text.contains("\n## mail\n"));
    assert!(text.contains("\n### Data categories\n"));
    assert!(text.contains(
        "| contact | Send and keep messages \\| with pipes | contract | crm_pii | `mail.message`, `mail.outbox` |"
    ), "{text}");
    assert!(text.contains("Holds no personal data: `mail.template`."));
    assert!(
        text.contains(
            "| mail.message | contact | sent messages | 90 days | job: mail.purge | no |"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "| Mail guests | mail | Know who writes | legitimate_interest | `Email`, `Name` | crm.pii | off |"
        ),
        "{text}"
    );
    assert!(text.contains("\n## settings\n"));
    assert!(text.contains("Privacy handler: no (actor ids only)."));
}

#[tokio::test]
async fn privacy_ropa_passes_json_through_and_accepts_the_markdown_spelling() {
    let (url, server) = serve_once(200, ROPA).await;
    let (io, out) = Io::capture();
    let env = Env::empty()
        .with_var("WRAPT_URL", &url)
        .with_var("WRAPT_TOKEN", "fictional-test-token");
    let code = wrapt_cli::run_code(
        ["harness", "admin", "privacy", "ropa", "--format", "json"],
        env,
        io,
        &MemoryStore::new(),
    )
    .await;
    assert_eq!(code, 0, "{}", out.stderr());
    server.await.unwrap();
    let printed: serde_json::Value = serde_json::from_str(&out.stdout()).unwrap();
    assert_eq!(
        printed,
        serde_json::from_str::<serde_json::Value>(ROPA).unwrap()
    );

    let (url, server) = serve_once(200, ROPA).await;
    let (io, out) = Io::capture();
    let env = Env::empty()
        .with_var("WRAPT_URL", &url)
        .with_var("WRAPT_TOKEN", "fictional-test-token");
    let code = wrapt_cli::run_code(
        [
            "harness", "admin", "privacy", "ropa", "--format", "markdown",
        ],
        env,
        io,
        &MemoryStore::new(),
    )
    .await;
    assert_eq!(code, 0, "{}", out.stderr());
    server.await.unwrap();
    assert!(
        out.stdout()
            .starts_with("# Record of Processing Activities")
    );
}

#[tokio::test]
async fn privacy_ropa_explains_the_admin_scope_when_refused() {
    let (url, server) = serve_once(403, r#"{"code":"forbidden","detail":"admin required"}"#).await;
    let (io, out) = Io::capture();
    let env = Env::empty()
        .with_var("WRAPT_URL", &url)
        .with_var("WRAPT_TOKEN", "fictional-test-token");
    let code = wrapt_cli::run_code(
        ["harness", "admin", "privacy", "ropa"],
        env,
        io,
        &MemoryStore::new(),
    )
    .await;
    server.await.unwrap();
    assert_eq!(code, 5);
    assert!(out.stderr().contains("PAT with the `harness:admin` scope"));
}
