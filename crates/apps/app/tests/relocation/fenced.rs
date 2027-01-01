//! The fenced target (OV4f Group D, plan D8): a server that accepted a claim serves the static
//! page, health, the version and the move, and nothing else; the restart into it is requested at
//! the claim; the startup dispatch picks the server by the instance mode and refuses the commands
//! that would work on a moved or receiving server.

use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tokio_util::sync::CancellationToken;
use wrapt_app::cli::{Dispatch, Intent, dispatch};
use wrapt_app::config::AppConfig;
use wrapt_app::relocation::MoveHooks;
use wrapt_app::relocation::host_cli::host_services;
use wrapt_app::relocation::serve::{
    MiniRuntime, RestartSignal, fenced_router, http_app, moved_router, serve_fenced,
};
use wrapt_app::relocation::startup;
use wrapt_http::HttpApp;
use wrapt_relocation::client::{ClientError, HttpTransport, MemorySeqStore, ProtocolClient, Reply};
use wrapt_relocation::target::{DiscardHooks, Reexec, ReexecReason};
use wrapt_relocation_api::Mode;
use wrapt_relocation_api::protocol::{DiscardRequestV1, DiscardThen};

use crate::support::realtime::free_addr;
use crate::support::{body_json, body_text, config, send};
use crate::tgt::Target;

pub fn web_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("index.html"),
        "<!doctype html><title>Wrapt</title>",
    )
    .unwrap();
    let headers =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../apps/web/security-headers.json");
    std::fs::copy(headers, dir.path().join("security-headers.json")).unwrap();
    dir
}

/// The configuration of the target's database as a fresh process loads it, with the web app.
pub fn fenced_config(t: &Target, web: &Path) -> AppConfig {
    let pairs: Vec<(&str, &str)> = t
        .settings
        .iter()
        .map(|(k, v)| (k.as_str(), v.as_str()))
        .collect();
    let mut cfg = config(&t.t.test, &pairs);
    cfg.web.dir = Some(web.to_path_buf());
    // The fixture's files are in memory; a fresh process here has no store of its own.
    cfg.files = None;
    cfg
}

/// The fenced server's application as `serve` builds it, over the target's database.
pub async fn fenced_app(t: &Target, web: &Path) -> HttpApp {
    let mut cfg = fenced_config(t, web);
    let state = startup::prepare(&mut cfg).await.unwrap();
    assert_eq!(state.mode, Mode::Receiving);
    let (runtime, services) = host_services(&mut cfg, &MoveHooks::default())
        .await
        .unwrap();
    let router = fenced_router(
        services,
        runtime.identity.clone(),
        runtime.db.clone(),
        cfg.release.clone(),
    );
    http_app(&cfg, &runtime, router).unwrap()
}

pub async fn get(app: &HttpApp, path: &str) -> axum::http::Response<Body> {
    send(
        app,
        Request::builder().uri(path).body(Body::empty()).unwrap(),
        Some("203.0.113.5"),
    )
    .await
}

#[tokio::test]
async fn a_claimed_target_serves_the_page_health_version_and_the_move_and_nothing_else() {
    let t = Target::new().await;
    t.connect().await;
    assert_eq!(t.mode().await, "receiving");
    assert_eq!(
        t.restarts.all(),
        vec![ReexecReason::Claimed],
        "the restart is requested at the claim"
    );
    let web = web_dir();
    let app = fenced_app(&t, web.path()).await;

    // The page: the single-page app answers outside the reserved prefixes.
    let page = get(&app, "/").await;
    assert_eq!(page.status(), StatusCode::OK);
    assert!(body_text(page).await.contains("Wrapt"));
    let deep = get(&app, "/settings/move").await;
    assert_eq!(deep.status(), StatusCode::OK);

    // Health and the version.
    assert_eq!(get(&app, "/api/health").await.status(), StatusCode::OK);
    assert_eq!(
        get(&app, "/api/health/ready").await.status(),
        StatusCode::OK
    );
    let version = body_json(get(&app, "/api/v1/version").await).await;
    assert_eq!(version["server_version"], t.t.app.platform.release.version);

    // The move: the public status shows the phase only.
    let status = body_json(get(&app, "/api/move/v1/status").await).await;
    assert_eq!(status["state"], "claimed");

    // Everything else answers 503 `receiving`: bootstrap, sign-in options, module routes, MCP.
    for path in [
        "/api/v1/bootstrap",
        "/auth/options",
        "/api/v1/tasks",
        "/api/v1/admin/move",
        "/auth/password/sign-in",
        "/mcp",
    ] {
        let res = get(&app, path).await;
        assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE, "{path}");
        let problem: Value = body_json(res).await;
        assert_eq!(problem["reason"], "receiving", "{path}: {problem}");
        assert_eq!(problem["code"], "service_unavailable", "{path}: {problem}");
    }
    // A write is refused the same way.
    let post = send(
        &app,
        Request::builder()
            .method("POST")
            .uri("/api/v1/tasks")
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap(),
        Some("203.0.113.5"),
    )
    .await;
    assert_eq!(post.status(), StatusCode::SERVICE_UNAVAILABLE);

    // The target takes no second claim: it is not fresh any more.
    let again = wrapt_relocation::client::connect(&t.wire, &t.code, &t.params()).await;
    assert!(again.is_err());
}

/// Sends the release of a cancelled move.
async fn release(client: &ProtocolClient, receive: uuid::Uuid) -> Result<Reply, ClientError> {
    client
        .write(
            "POST",
            &wrapt_relocation::wire::receive_path(&receive.to_string(), ":discard"),
            serde_json::to_vec(&DiscardRequestV1 {
                then: DiscardThen::Release,
            })
            .unwrap()
            .into(),
            &[],
        )
        .await
}

#[tokio::test]
async fn a_receiving_server_does_not_cut_off_the_moves_requests() {
    // As on the whole application (`the_move_routes_are_not_cut_off_by_the_ordinary_handler_
    // timeout`): this server is the one that a cancelled move empties. 1 ms stands in for the
    // slow machine.
    let t = Target::with(&[("WRAPT__HTTP__HANDLER_TIMEOUT_MS", "1")]).await;
    let connected = t.connect().await;
    let web = web_dir();
    *t.wire.0.lock().unwrap() = fenced_app(&t, web.path()).await;
    let client = t.client(&connected, &MemorySeqStore::default());
    let reply = release(&client, connected.receive_id).await.unwrap();
    assert!(reply.is_ok(), "{:?}", reply.error_code());
    assert_eq!(t.mode().await, "normal");
}

/// An emptying that says when it starts, and never ends.
struct EndlessEmpty(Arc<tokio::sync::Notify>);

#[async_trait]
impl DiscardHooks for EndlessEmpty {
    async fn empty(&self, _receive_id: uuid::Uuid) -> Result<(), String> {
        self.0.notify_one();
        std::future::pending().await
    }
}

#[tokio::test]
async fn a_receiving_server_that_stops_does_not_wait_until_it_is_empty() {
    let t = Target::new().await;
    let connected = t.connect().await;
    let web = web_dir();
    let mut cfg = fenced_config(&t, web.path());
    let listen = free_addr();
    cfg.server.listen = listen;
    startup::prepare(&mut cfg).await.unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let hooks = MoveHooks {
        discard: Arc::new(EndlessEmpty(started.clone())),
        ..MoveHooks::default()
    };
    let (runtime, services) = host_services(&mut cfg, &hooks).await.unwrap();
    let token = CancellationToken::new();
    let restart = RestartSignal::new(token.clone());
    let server = tokio::spawn({
        let token = token.clone();
        async move { serve_fenced(&cfg, runtime, services, restart, token).await }
    });

    let transport =
        HttpTransport::new(&format!("http://{listen}"), Duration::from_secs(60)).unwrap();
    let client = ProtocolClient::new(
        Arc::new(transport),
        connected.receive_id,
        connected.keys.clone(),
        Arc::new(MemorySeqStore::default()),
    );
    let asked = tokio::spawn(async move { release(&client, connected.receive_id).await });
    tokio::time::timeout(Duration::from_secs(60), started.notified())
        .await
        .expect("the emptying started");

    token.cancel();
    tokio::time::timeout(Duration::from_secs(25), server)
        .await
        .expect("the stop waits for the emptying")
        .unwrap()
        .unwrap();
    assert_eq!(t.receive_state().await, "claimed", "nothing is recorded");
    asked.abort();
}

#[tokio::test]
async fn the_moved_server_says_moved_with_where_and_serves_the_page() {
    let t = Target::new().await;
    let web = web_dir();
    let mut cfg = fenced_config(&t, web.path());
    let runtime = MiniRuntime::open(&mut cfg).await.unwrap();
    let router = moved_router(
        runtime.db.clone(),
        cfg.release.clone(),
        Some("https://new.example".to_owned()),
    );
    let app = http_app(&cfg, &runtime, router).unwrap();
    assert_eq!(get(&app, "/").await.status(), StatusCode::OK);
    assert_eq!(get(&app, "/api/health").await.status(), StatusCode::OK);
    assert_eq!(get(&app, "/api/v1/version").await.status(), StatusCode::OK);
    for path in [
        "/api/v1/bootstrap",
        "/auth/options",
        "/api/v1/tasks",
        "/mcp",
    ] {
        let res = get(&app, path).await;
        assert_eq!(res.status(), StatusCode::GONE, "{path}");
        let problem = body_json(res).await;
        assert_eq!(problem["code"], "moved", "{problem}");
        assert_eq!(problem["moved_to"], "https://new.example", "{problem}");
    }
}

#[test]
fn the_dispatch_picks_the_server_by_mode_and_refuses_what_would_work_on_a_moved_or_receiving_server()
 {
    for (mode, serve) in [
        (Mode::Normal, Dispatch::App),
        (Mode::Moving, Dispatch::App),
        (Mode::Receiving, Dispatch::Fenced),
        (Mode::Moved, Dispatch::Moved),
    ] {
        assert_eq!(dispatch(mode, Intent::Serve), serve, "{mode}");
        assert_eq!(dispatch(mode, Intent::Move), Dispatch::Bare, "{mode}");
    }
    for name in [
        "wrapt-worker",
        "wrapt-server migrate",
        "wrapt-server seed",
        "wrapt-server admin",
        "wrapt-server setup-token",
        "wrapt-server privacy",
    ] {
        for mode in [Mode::Normal, Mode::Moving] {
            assert_eq!(
                dispatch(mode, Intent::Other(name)),
                Dispatch::App,
                "{name} in {mode}"
            );
        }
        for mode in [Mode::Receiving, Mode::Moved] {
            match dispatch(mode, Intent::Other(name)) {
                Dispatch::Refuse(message) => {
                    assert!(message.contains(name), "{message}");
                    assert!(message.contains("move "), "{message}");
                }
                other => panic!("{name} in {mode}: {other:?}"),
            }
        }
    }
    // A refusal ends the process with exit code 2.
    let error = wrapt_app::cli::CliError::refused("no".into());
    assert_eq!(format!("{error}"), "no");
}

#[test]
fn the_restart_signal_remembers_the_first_reason_and_stops_the_serve_loop() {
    let token = tokio_util::sync::CancellationToken::new();
    let signal = RestartSignal::new(token.clone());
    assert!(signal.requested().is_none() && !token.is_cancelled());
    signal.request(ReexecReason::Claimed);
    signal.request(ReexecReason::Committed);
    assert_eq!(signal.requested(), Some(ReexecReason::Claimed));
    assert!(token.is_cancelled());
}
