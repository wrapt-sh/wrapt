//! Helpers for the tests that serve the app over TCP and connect a realtime socket.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};
use tokio_util::sync::CancellationToken;
use wrapt_app::cli::{ServeOptions, serve_with};

use wrapt_app::ProcessRole;
use wrapt_testkit::TestDb;

use super::{
    MAYA, TestApp, authenticate, config, grant_platform_roles, http_app, load_fixture_people, raw,
    sign_in,
};

/// A free loopback address, found by binding port 0 and letting go of it.
pub fn free_addr() -> SocketAddr {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
}

pub async fn wait_for(addr: SocketAddr) {
    for _ in 0..200 {
        if TcpStream::connect(addr).await.is_ok() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("nothing listens on {addr}");
}

/// Polls readiness until it answers 200.
pub async fn wait_ready(addr: SocketAddr) {
    for _ in 0..200 {
        if raw(addr, "GET", "/api/health/ready", &[], "").await.status == 200 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("{addr} never became ready");
}

pub struct Ws {
    pub stream: WebSocketStream<MaybeTlsStream<TcpStream>>,
}

impl Ws {
    pub async fn connect(
        addr: SocketAddr,
        origin: Option<&str>,
        cookie: Option<&str>,
    ) -> Result<Self, tokio_tungstenite::tungstenite::Error> {
        let mut request = format!("ws://{addr}/api/v1/ws").into_client_request()?;
        if let Some(origin) = origin {
            request
                .headers_mut()
                .append("Origin", origin.parse().unwrap());
        }
        if let Some(cookie) = cookie {
            request
                .headers_mut()
                .append("Cookie", cookie.parse().unwrap());
        }
        let (stream, _) = tokio_tungstenite::connect_async(request).await?;
        Ok(Self { stream })
    }

    pub async fn send(&mut self, frame: Value) {
        self.stream
            .send(Message::Text(frame.to_string().into()))
            .await
            .unwrap();
    }

    /// The next text frame, or how the socket ended (`Err(Some(code))` for a close frame).
    pub async fn next(&mut self, wait: Duration) -> Result<Value, Option<u16>> {
        let next = tokio::time::timeout(wait, async {
            loop {
                match self.stream.next().await {
                    Some(Ok(Message::Text(text))) => {
                        return Ok(serde_json::from_str(text.as_str()).unwrap());
                    }
                    Some(Ok(Message::Close(frame))) => {
                        return Err(frame.map(|f| u16::from(f.code)));
                    }
                    Some(Ok(_)) => {}
                    Some(Err(_)) | None => return Err(None),
                }
            }
        })
        .await;
        next.expect("a frame or a close arrives in time")
    }

    pub async fn hello(&mut self, topics: &[(&str, &str)]) -> Value {
        let subs: Vec<Value> = topics
            .iter()
            .map(|(id, topic)| json!({"id": id, "topic": topic}))
            .collect();
        self.send(json!({"t": "hello", "client": "test/1", "subs": subs}))
            .await;
        self.next(Duration::from_secs(10)).await.expect("a welcome")
    }

    /// Reads frames until one satisfies `want`.
    pub async fn until(&mut self, wait: Duration, want: impl Fn(&Value) -> bool) -> Value {
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            assert!(!left.is_zero(), "the wanted frame did not arrive");
            let frame = self.next(left).await.expect("the socket stays open");
            if want(&frame) {
                return frame;
            }
        }
    }
}

/// Runs `serve` on `t` while `check` runs, then cancels and requires a clean exit.
pub async fn serving<F, Fut>(
    t: &TestApp,
    listen: SocketAddr,
    with_worker: bool,
    grace: Duration,
    check: F,
) where
    F: FnOnce(CancellationToken) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    serving_app(&t.app, listen, with_worker, grace, check).await;
}

/// As [`serving`], for an additional process on the same test database.
pub async fn serving_app<F, Fut>(
    app: &wrapt_app::App,
    listen: SocketAddr,
    with_worker: bool,
    grace: Duration,
    check: F,
) where
    F: FnOnce(CancellationToken) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let token = CancellationToken::new();
    // Boxed: the serve future is large and would otherwise sit inline in every caller's future.
    let server = Box::pin(serve_with(
        app,
        ServeOptions {
            with_worker,
            drain_grace: grace,
        },
        token.clone(),
    ));
    let client = async {
        wait_for(listen).await;
        wait_ready(listen).await;
        check(token.clone()).await;
        token.cancel();
    };
    let (result, ()) = tokio::join!(server, client);
    result.unwrap();
}

/// Another process with its own settings and identity caches, sharing the database and clock.
pub async fn second_process(t: &TestApp, settings: &[(&str, &str)]) -> wrapt_app::App {
    wrapt_app::build_with(
        config(&t.test, settings),
        ProcessRole::Server,
        wrapt_app::Overrides {
            db: Some(process_db(&t.test)),
            clock: Some(t.clock.clone()),
            ..wrapt_app::Overrides::default()
        },
    )
    .await
    .unwrap()
}

/// The maintenance state is sent immediately after every welcome, including when off.
pub async fn maintenance(ws: &mut Ws, read_only: bool, message: Option<&str>) {
    let mut expected = json!({"t": "system", "kind": "maintenance", "read_only": read_only});
    if let Some(message) = message {
        expected["message"] = json!(message);
    }
    assert_eq!(ws.next(Duration::from_secs(5)).await.unwrap(), expected);
}

pub async fn app(settings: &[(&str, &str)]) -> TestApp {
    app_with_extra(settings, vec![]).await
}

/// As [`app`], with extra registrations (fixture modules, server extensions).
pub async fn app_with_extra(settings: &[(&str, &str)], extra: Vec<super::Adapter>) -> TestApp {
    app_in(settings, extra, false, false).await
}

/// As [`app`], on the database `test`.
pub async fn app_on(test: TestDb, settings: &[(&str, &str)]) -> TestApp {
    app_in_with(test, settings, vec![], false, false, None).await
}

/// As [`app`], with an in-memory object store behind Files.
pub async fn app_with_memory_files(settings: &[(&str, &str)]) -> TestApp {
    app_in(settings, vec![], true, false).await
}

/// As [`app`], with the `expensive` rate class (`GET /search`, 5 per second per principal)
/// raised so a test that searches many times in a row is not throttled on a fast runner.
pub async fn app_relaxed(settings: &[(&str, &str)]) -> TestApp {
    app_in(settings, vec![], false, true).await
}

/// As [`app`], with the join port of laptop servers (OV4d2) set to `join_port`.
pub async fn app_with_join_port(settings: &[(&str, &str)], join_port: u16) -> TestApp {
    let test = TestDb::new().await.unwrap();
    app_in_with(test, settings, vec![], false, false, Some(join_port)).await
}

async fn app_in(
    settings: &[(&str, &str)],
    extra: Vec<super::Adapter>,
    files: bool,
    relaxed: bool,
) -> TestApp {
    let test = TestDb::new().await.unwrap();
    app_in_with(test, settings, extra, files, relaxed, None).await
}

async fn app_in_with(
    test: TestDb,
    settings: &[(&str, &str)],
    extra: Vec<super::Adapter>,
    files: bool,
    relaxed: bool,
    join_port: Option<u16>,
) -> TestApp {
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, settings);
    if relaxed {
        cfg.http.rate_limits.expensive = wrapt_http::ratelimit::RateQuota::new(1000, 1, 1000);
    }
    let db = process_db(&test);
    let t = if files {
        super::build_on_with_db_and_memory_files(test, cfg, ProcessRole::Server, extra, db).await
    } else {
        super::build_on_with_db_and_join_port(test, cfg, ProcessRole::Server, extra, db, join_port)
            .await
    };
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .jobs
        .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
        .await
        .unwrap();
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    t
}

/// A server-role app built from `cfg` on `test`, the way a process start builds it. On the first
/// start (`first_start`) the jobs, the graph registry and the fixture people are synced as
/// [`app`] does; a restart on the same database skips them.
pub async fn app_from_config(
    test: TestDb,
    cfg: wrapt_app::config::AppConfig,
    first_start: bool,
) -> TestApp {
    let db = process_db(&test);
    let t = super::build_on_with_db(test, cfg, ProcessRole::Server, vec![], db).await;
    if first_start {
        let cx = wrapt_core::Ctx::system("test", t.clock.clone());
        t.app
            .jobs
            .sync(t.test.db(), &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        t.app
            .platform
            .graph
            .sync_registry(t.test.db(), &cx)
            .await
            .unwrap();
        load_fixture_people(&t).await;
    }
    t
}

fn process_db(test: &TestDb) -> wrapt_db::Db {
    // Each process needs its own pool: its LISTEN connections remain checked out.
    let pool = wrapt_db::Db::pool_options(8, Duration::from_secs(10))
        .after_connect(|conn, _| {
            Box::pin(async move {
                sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with(test.connect_options());
    wrapt_db::Db::from_pool(pool, test.db().statement_timeout())
}

/// Signs `user` in through the in-process app: the session cookie and its CSRF token.
pub async fn login_as(t: &TestApp, user: wrapt_core::id::UserId) -> (String, String) {
    let session_app = http_app(t);
    let cookie = sign_in(&session_app, user).await;
    let csrf = authenticate(t, &cookie).await.csrf_token.unwrap();
    (cookie, csrf)
}

/// Maya's session cookie and CSRF token.
pub async fn login(t: &TestApp) -> (String, String) {
    login_as(t, MAYA).await
}
