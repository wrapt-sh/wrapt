//! The sign-in smoke test (plan KR10a D19 (a)): the server as `wrapt-server serve` composes it,
//! on a `TestDb` with the development configuration, served over TCP, driven by a client that
//! speaks HTTP: development sign-in, bootstrap, sessions, and a CSRF-protected `DELETE`.
//! `dev/smoke-signin.sh` runs the same requests with `curl` against a running stack. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::Path;

use serde_json::Value;
use sqlx::{AssertSqlSafe, Executor};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;
use wrapt_app::config::AppConfig;
use wrapt_app::http::{self, HttpOptions, Readiness};
use wrapt_app::{Overrides, ProcessRole, build_with};
use wrapt_config::Loader;
use wrapt_identity::FIXTURE_PEOPLE;
use wrapt_testkit::TestDb;

/// The origin the development configuration serves the SPA from.
const ORIGIN: &str = "http://localhost:5173";

/// A response read over TCP.
struct Response {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

impl Response {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("not JSON ({e}): {}", self.body))
    }
}

/// One HTTP/1.1 request over a fresh connection.
async fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> Response {
    let mut stream = TcpStream::connect(addr).await.unwrap();
    let mut text = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        text.push_str(&format!("{k}: {v}\r\n"));
    }
    text.push_str("\r\n");
    text.push_str(body);
    stream.write_all(text.as_bytes()).await.unwrap();
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes).await.unwrap();
    let text = String::from_utf8_lossy(&bytes).into_owned();
    let (head, rest) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers: Vec<(String, String)> = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .collect();
    let chunked = headers
        .iter()
        .any(|(k, v)| k.eq_ignore_ascii_case("transfer-encoding") && v.contains("chunked"));
    let body = if chunked {
        dechunk(rest)
    } else {
        rest.to_owned()
    };
    Response {
        status,
        headers,
        body,
    }
}

fn dechunk(mut rest: &str) -> String {
    let mut out = String::new();
    while let Some((size, tail)) = rest.split_once("\r\n") {
        let n = usize::from_str_radix(size.trim(), 16).unwrap_or(0);
        if n == 0 {
            break;
        }
        out.push_str(&tail[..n]);
        rest = tail[n..].trim_start_matches("\r\n");
    }
    out
}

/// Signs the fixture person in with their committed password and returns the `name=value`
/// cookie of the answer.
async fn sign_in(addr: SocketAddr, email: &str, password: &str) -> String {
    let body = serde_json::json!({"email": email, "password": password}).to_string();
    let res = request(
        addr,
        "POST",
        "/auth/password/sign-in",
        &[("Origin", ORIGIN), ("Content-Type", "application/json")],
        &body,
    )
    .await;
    assert_eq!(res.status, 200, "sign-in: {}", res.body);
    let set = res
        .headers
        .iter()
        .find(|(k, v)| k.eq_ignore_ascii_case("set-cookie") && v.contains("wrapt_session="))
        .map(|(_, v)| v.clone())
        .expect("a session cookie");
    set.split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn sign_in_bootstrap_sessions_and_a_csrf_protected_delete() {
    // The database: a migrated clone with the identity role's events grants that
    // `wrapt-server migrate` issues.
    let test = TestDb::new().await.unwrap();
    for statement in wrapt_app::migrate::platform_grant_statements() {
        test.admin()
            .execute(AssertSqlSafe(statement))
            .await
            .unwrap();
    }

    // The development configuration of the repository, against the test database.
    let config_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config");
    let env: HashMap<String, String> =
        HashMap::from([("WRAPT__DB__URL".to_owned(), test.url_with_password())]);
    let config = AppConfig::load(&Loader::new().dir(config_dir).environment(env)).unwrap();
    let app = build_with(
        config,
        ProcessRole::Server,
        Overrides {
            db: Some(test.db().clone()),
            ..Overrides::default()
        },
    )
    .await
    .unwrap();
    app.platform
        .identity
        .load_fixture_people(&FIXTURE_PEOPLE)
        .await
        .unwrap();

    // Serve on a free port, as `serve` does.
    let readiness = Readiness::new();
    readiness.set_ready();
    let http_app = http::app(
        &app,
        HttpOptions {
            readiness,
            ..HttpOptions::default()
        },
    )
    .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let token = CancellationToken::new();
    let server = tokio::spawn(http::serve(listener, http_app, token.clone()));

    // Sign in as Maya (twice: the second session is the one we keep, the first is the "other").
    let maya = &FIXTURE_PEOPLE[0];
    let other_cookie = sign_in(addr, &maya.email, &maya.password).await;
    let cookie = sign_in(addr, &maya.email, &maya.password).await;
    assert_ne!(cookie, other_cookie);

    // Bootstrap.
    let res = request(addr, "GET", "/api/v1/bootstrap", &[("Cookie", &cookie)], "").await;
    assert_eq!(res.status, 200, "{}", res.body);
    let bootstrap = res.json();
    assert_eq!(bootstrap["user"]["email"], "maya@wrapt.example");
    assert_eq!(bootstrap["role"], "admin");
    let csrf = bootstrap["csrf_token"].as_str().unwrap().to_owned();
    assert!(!csrf.is_empty());
    assert!(res.header("x-request-id").is_some());

    // The sessions: the current one and the other one.
    let res = request(
        addr,
        "GET",
        "/api/v1/me/sessions",
        &[("Cookie", &cookie)],
        "",
    )
    .await;
    assert_eq!(res.status, 200, "{}", res.body);
    let sessions = res.json();
    let items = sessions["items"].as_array().unwrap();
    assert!(items.len() >= 2, "{sessions}");
    let other = items
        .iter()
        .find(|s| s["current"] == false)
        .expect("another session of Maya's");
    let path = format!("/api/v1/me/sessions/{}", other["id"].as_str().unwrap());

    // The DELETE without the CSRF token is refused ...
    let res = request(
        addr,
        "DELETE",
        &path,
        &[("Cookie", &cookie), ("Origin", ORIGIN)],
        "",
    )
    .await;
    assert_eq!(res.status, 403, "{}", res.body);
    // ... and with the token and the origin it succeeds.
    let res = request(
        addr,
        "DELETE",
        &path,
        &[
            ("Cookie", &cookie),
            ("Origin", ORIGIN),
            ("X-CSRF-Token", &csrf),
        ],
        "",
    )
    .await;
    assert_eq!(res.status, 204, "{}", res.body);

    // The revoked session no longer authenticates.
    let res = request(
        addr,
        "GET",
        "/api/v1/bootstrap",
        &[("Cookie", &other_cookie)],
        "",
    )
    .await;
    assert_eq!(res.status, 401, "{}", res.body);

    token.cancel();
    server.await.unwrap().unwrap();
}
