//! `wrapt api` never sends the stored token to another origin: a path that
//! `Url::join` would read as a host (`//host`, `/\host`, `\\host`) or an absolute URL is refused,
//! and whatever is joined must stay on the configured origin. No database needed.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use wrapt_cli::{Env, Io, MemoryStore};

/// A listener that records every request it receives and answers `200 {}`.
struct Recorder {
    port: u16,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Recorder {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let log = Arc::clone(&log);
                tokio::spawn(async move {
                    let mut buf = vec![0_u8; 8192];
                    let n = socket.read(&mut buf).await.unwrap_or(0);
                    log.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&buf[..n]).into_owned());
                    let _ = socket
                        .write_all(
                            b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{}",
                        )
                        .await;
                });
            }
        });
        Self { port, seen }
    }

    fn requests(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }
}

#[tokio::test]
async fn a_path_that_names_another_host_never_reaches_it_and_never_carries_the_token() {
    let server = Recorder::start().await;
    let attacker = Recorder::start().await;
    let a = attacker.port;
    let paths = [
        format!("//127.0.0.1:{a}/collect"),
        format!("/\\127.0.0.1:{a}/collect"),
        format!("\\\\127.0.0.1:{a}/collect"),
        format!("/%2F%2F127.0.0.1:{a}/collect"),
        format!("http://127.0.0.1:{a}/x"),
    ];
    for path in &paths {
        let (io, captured) = Io::capture();
        let env = Env::empty()
            .with_var("WRAPT_URL", &format!("http://127.0.0.1:{}", server.port))
            .with_var("WRAPT_TOKEN", "hrn_secret_token_example");
        let store = MemoryStore::new();
        let code =
            wrapt_cli::run_code(["harness", "api", "GET", path.as_str()], env, io, &store).await;
        assert!(
            attacker.requests().is_empty(),
            "{path}: the attacker saw {:?}",
            attacker.requests()
        );
        if !path.contains("%2F") {
            assert_eq!(code, 2, "{path}: {}", captured.stderr());
            assert!(captured.stderr().contains("malformed_request"), "{path}");
        }
    }
    for request in server.requests() {
        // Whatever stayed on the configured server is allowed to carry the token.
        assert!(request.starts_with("GET /"), "{request}");
    }
}
