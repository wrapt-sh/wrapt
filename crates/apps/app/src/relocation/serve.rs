//! The server modes of a move (OV4f Group D, plan D8): the fenced target, the moved source, the
//! restart seam and the OIDC relay.
//!
//! * [`serve_fenced`]: a server that accepted a claim (`receiving`). It serves the static web app,
//!   health, the version, the move protocol and the OIDC relay; everything else answers
//!   `503 service_unavailable` with `reason: "receiving"`. It builds no application: no module
//!   routes, no worker, no migrations. "The target serves nothing before the cutover."
//! * [`serve_moved`]: a source whose switch committed. It serves the static web app, health and
//!   the version; everything under `/api`, `/auth` and `/mcp` answers `410 moved` with
//!   `moved_to`. [`MovedHooks`] is where Group E adds the commit retry loop and the fallback
//!   timer.
//! * [`RestartSignal`]: the [`Reexec`] the server installs. It asks the serve loop to drain and
//!   stop; the caller then replaces the process with [`exec_self`], so the next mode starts from a
//!   clean process.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get};
use tokio_util::sync::CancellationToken;
use wrapt_core::ErrorCode;
use wrapt_core::time::{Clock, SystemClock};
use wrapt_db::{Db, ProcessKind};
use wrapt_http::{ApiError, HttpContext, RouteTable};
use wrapt_identity::{Identity, IdentityDeps, RuntimeEnv, TracingSink};
use wrapt_relocation::protocol::{TargetServices, record_test_result, registered_test};
use wrapt_relocation::target::{Reexec, ReexecReason};
use wrapt_relocation_api::Mode;

use crate::config::AppConfig;

/// A request to start again, and which mode asked for it.
#[derive(Clone)]
pub struct RestartSignal {
    requested: Arc<Mutex<Option<ReexecReason>>>,
    token: CancellationToken,
}

impl std::fmt::Debug for RestartSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RestartSignal")
            .field("requested", &self.requested())
            .finish()
    }
}

impl RestartSignal {
    /// A signal that cancels `token` (the serve loop's shutdown token) when a restart is asked.
    #[must_use]
    pub fn new(token: CancellationToken) -> Self {
        Self {
            requested: Arc::new(Mutex::new(None)),
            token,
        }
    }

    /// Why a restart was asked for, if one was.
    #[must_use]
    pub fn requested(&self) -> Option<ReexecReason> {
        *self
            .requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

impl Reexec for RestartSignal {
    fn request(&self, why: ReexecReason) {
        self.requested
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get_or_insert(why);
        tracing::info!(reason = ?why, "move: restarting into the next server mode");
        self.token.cancel();
    }
}

/// Replaces this process with `current_exe` and the same arguments (Unix; the server is not built
/// for Windows, ADR-0116 D6). Returns only when the replacement failed, with the reason.
#[must_use]
pub fn exec_self() -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let exe = match std::env::current_exe() {
            Ok(exe) => exe,
            Err(error) => return format!("cannot find the server binary to restart: {error}"),
        };
        let error = std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .exec();
        format!("cannot restart the server: {error}")
    }
    #[cfg(not(unix))]
    {
        "restarting is not supported on this platform".to_owned()
    }
}

// ---- the pieces a fenced or moved server builds without an app ----

/// What a fenced or moved server holds: a database, an identity (for the relay's exchange only),
/// and the configuration the routes read.
pub struct MiniRuntime {
    /// The application pool.
    pub db: Db,
    /// The clock.
    pub clock: Arc<dyn Clock>,
    /// The identity handle: it reads its providers and exchanges codes; nobody signs in here.
    pub identity: Identity,
}

impl MiniRuntime {
    /// Opens the pool and builds an identity over it.
    ///
    /// # Errors
    /// A message without credentials.
    pub async fn open(config: &mut AppConfig) -> Result<Self, String> {
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let db = Db::connect(&config.db, ProcessKind::Server)
            .await
            .map_err(|e| e.to_string())?;
        // Identity takes its configuration by value; nothing else reads `[identity]` afterwards.
        let origin = config.identity.public_origin.clone();
        let identity_config = std::mem::replace(
            &mut config.identity,
            wrapt_identity::IdentityConfig::new(origin),
        );
        let identity = Identity::new(
            IdentityDeps {
                db: db.clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            identity_config,
            &RuntimeEnv {
                env_name: config.env_name().to_owned(),
                listen_addrs: vec![config.server.listen],
                in_container: wrapt_identity::guard::running_in_container(),
            },
        )
        .map_err(|e| e.to_string())?;
        Ok(Self {
            db,
            clock,
            identity,
        })
    }
}

fn spa_unavailable(mode: &'static str) -> Response {
    ApiError::from_code(ErrorCode::ServiceUnavailable)
        .with_detail("This server is receiving a move and serves nothing else yet")
        .with_extension("reason", mode)
        .with_header(header::RETRY_AFTER, HeaderValue::from_static("30"))
        .into_response()
}

/// The 410 `moved` answer: where Wrapt moved, whether the new server confirmed and when the copy
/// kept here is deleted (read now, so the moved page shows the truth).
async fn gone(db: &Db, moved_to: Option<&str>) -> Response {
    let mut error =
        ApiError::from_code(ErrorCode::Moved).with_detail("Wrapt moved to another server");
    if let Some(to) = moved_to {
        error = error.with_extension("moved_to", to);
    }
    let (delete_at, acked) = wrapt_relocation::serve::moved_extra(db).await;
    if let Some(at) = delete_at {
        error = error.with_extension("fallback_delete_at", at);
    }
    error.with_extension("commit_acked", acked).into_response()
}

async fn health() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({"status": "ok"}))
}

async fn ready(State(db): State<Db>) -> Response {
    let reachable = tokio::time::timeout(Duration::from_secs(1), async {
        sqlx::query("SELECT 1").execute(db.pool()).await
    })
    .await;
    if matches!(reachable, Ok(Ok(_))) {
        axum::Json(serde_json::json!({"status": "ready"})).into_response()
    } else {
        ApiError::from_code(ErrorCode::ServiceUnavailable).into_response()
    }
}

async fn version(
    State(config): State<crate::config::ReleaseConfig>,
) -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "server_version": config.version,
        "min_desktop_version": config.min_desktop_version,
    }))
}

fn base_routes(db: Db, release: crate::config::ReleaseConfig) -> Router {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/health/ready", get(ready).with_state(db))
        .route("/api/v1/version", get(version).with_state(release))
}

fn context(config: &AppConfig, rt: &MiniRuntime) -> HttpContext {
    let cx = HttpContext::new(
        config.http.clone(),
        Arc::new(rt.identity.clone()),
        rt.clock.clone(),
    )
    .with_session_cookie(rt.identity.session_cookie_name())
    .with_csrf_delegated(["/auth"]);
    super::protocol_limits(cx)
}

/// The served application around `router`: the standard stack (request ids, security headers,
/// rate limits, problem answers) and the static web app as the fallback.
///
/// # Errors
/// The web app's directory cannot be read.
pub fn http_app(
    config: &AppConfig,
    runtime: &MiniRuntime,
    router: Router,
) -> Result<wrapt_http::HttpApp, String> {
    let site = crate::http::static_site_from(&config.web)?;
    Ok(wrapt_http::layers::apply_with_site(
        router,
        &RouteTable::new(),
        Arc::new(context(config, runtime)),
        site,
    ))
}

async fn listen(
    config: &AppConfig,
    router: Router,
    runtime: &MiniRuntime,
    token: CancellationToken,
) -> Result<(), String> {
    wrapt_http::install_panic_hook();
    let app = http_app(config, runtime, router)?;
    let listen = config.server.listen;
    let listener = tokio::net::TcpListener::bind(listen)
        .await
        .map_err(|e| format!("cannot listen on {listen}: {e}"))?;
    let bound = listener.local_addr().map_err(|e| e.to_string())?;
    tracing::info!(address = %bound, "serving");
    crate::http::serve(listener, app, token).await
}

// ---- the fenced target ----

/// What the relay routes read.
#[derive(Clone)]
struct RelayState {
    services: Arc<TargetServices>,
    identity: Identity,
}

/// The fenced target's router: the protocol, the relay, health and version, and 503 for every
/// other API, auth and MCP path (the static web app answers outside those prefixes).
pub fn fenced_router(
    services: Arc<TargetServices>,
    identity: Identity,
    db: Db,
    release: crate::config::ReleaseConfig,
) -> Router {
    let relay_identity = identity.clone();
    let relay = RelayState {
        services: services.clone(),
        identity,
    };
    let refused = || any(|| async { spa_unavailable("receiving") });
    let dials = wrapt_relocation::reverse::Dials::new(db.clone(), services.clock().clone());
    base_routes(db, release)
        .merge(wrapt_relocation::protocol::router(services))
        .merge(
            Router::new()
                .route("/auth/callback", get(relay_google))
                .route("/auth/oidc/{slug}/callback", get(relay_oidc))
                .with_state(relay),
        )
        .merge(
            // The computer's setup entry reads how the dialer goes while it receives.
            Router::new()
                .route("/auth/setup/move-in", get(fenced_move_in))
                .with_state((relay_identity, dials)),
        )
        .route("/api/{*rest}", refused())
        .route("/auth/{*rest}", refused())
        .route("/mcp", refused())
        .route("/mcp/{*rest}", refused())
}

/// `GET /auth/setup/move-in` on the fenced target: the dialer's state, for the computer's own
/// browser only.
async fn fenced_move_in(
    State((identity, dials)): State<(Identity, wrapt_relocation::reverse::Dials)>,
    parts: axum::http::request::Parts,
) -> Response {
    if !identity.proven_local(&parts) {
        return gone_json(StatusCode::FORBIDDEN, "not_local");
    }
    super::reverse::move_in_view(&dials).await
}

fn gone_json(status: StatusCode, code: &str) -> Response {
    let mut response = (status, format!("{{\"error\":\"{code}\"}}")).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

/// How long a fenced server that stops waits for the requests under way.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// Serves the fenced target until `token` is cancelled (a restart, or the signal that stops the
/// process). A change of the instance mode made by another process (`move discard`, a commit by
/// `move accept`) asks for a restart through `restart`.
///
/// # Errors
/// A bind error or the server's failure, as text.
pub async fn serve_fenced(
    config: &AppConfig,
    runtime: MiniRuntime,
    services: Arc<TargetServices>,
    restart: RestartSignal,
    token: CancellationToken,
) -> Result<(), String> {
    // A restore that was running when the process stopped cannot be resumed: it is over, and the
    // source sees `failed{<step>, interrupted}`.
    match wrapt_relocation::target::mark_interrupted(&runtime.db, &runtime.clock).await {
        Ok(Some(receive)) => {
            tracing::warn!(%receive, "move: a restore was interrupted by a restart");
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "move: interrupted receives could not be checked"),
    }
    let router = fenced_router(
        services.clone(),
        runtime.identity.clone(),
        runtime.db.clone(),
        config.release.clone(),
    );
    // Another process can leave the fence (`move discard`, `move accept`): poll the mode and
    // ask for the restart into the mode it chose.
    let watcher = wrapt_relocation::mode::ModeWatcher::new(
        runtime.db.clone(),
        runtime.clock.clone(),
        wrapt_relocation::mode::ProcessKind::Server,
    );
    let watch = {
        let (token, restart) = (token.clone(), restart.clone());
        tokio::spawn(async move {
            loop {
                if let Ok(snapshot) = watcher.refresh().await
                    && snapshot.mode != Mode::Receiving
                {
                    restart.request(match snapshot.mode {
                        Mode::Normal => ReexecReason::Released,
                        _ => ReexecReason::Committed,
                    });
                    break;
                }
                tokio::select! {
                    () = token.cancelled() => break,
                    () = tokio::time::sleep(wrapt_relocation::mode::POLL_INTERVAL) => {}
                }
            }
        })
    };
    // The computer that dials its server keeps dialing while it is fenced (OV4g plan D8).
    let dialer = super::reverse::start_fenced_dialer(
        wrapt_relocation::reverse::Dials::new(runtime.db.clone(), runtime.clock.clone()),
        wrapt_relocation::protocol::router(services.clone()),
        token.clone(),
        wrapt_relocation::reverse::DialTuning::default(),
    );
    // A stop waits for the requests under way, but not for one that waits for the emptying of this
    // server: that breaks off. Nobody can take what is left into use, and the next start goes on
    // with it when it is asked again.
    let stop = async {
        token.cancelled().await;
        tokio::time::sleep(STOP_GRACE).await;
    };
    let result = tokio::select! {
        result = listen(config, router, &runtime, token.clone()) => result,
        () = stop => Ok(()),
    };
    watch.abort();
    // The dialer finishes the request it is answering (a claim's answer) before it lets go.
    let _ = tokio::time::timeout(Duration::from_secs(6), dialer).await;
    result
}

fn page(status: StatusCode, title: &str, text: &str) -> Response {
    let body = format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><title>{title}</title>\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"></head>\
         <body style=\"font-family: system-ui, sans-serif; margin: 3rem auto; max-width: 32rem; \
         padding: 0 1rem\"><h1>{title}</h1><p>{text}</p></body></html>"
    );
    let mut response = (status, body).into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn relay_google(
    State(state): State<RelayState>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    relay(&state, None, &q).await
}

async fn relay_oidc(
    State(state): State<RelayState>,
    Path(slug): Path<String>,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    relay(&state, Some(slug), &q).await
}

/// The OIDC relay of a fenced target (plan D7): a **database provider** test is forwarded to the
/// source's callback (only `code` and `state`, at the origin recorded at claim: never an open
/// redirect); a test of a **target file-configured provider** is exchanged here, with this
/// server's own credentials, and the result is recorded for the source to read.
async fn relay(state: &RelayState, slug: Option<String>, q: &HashMap<String, String>) -> Response {
    let Some(test_state) = q.get("state").filter(|s| !s.is_empty()) else {
        return page(
            StatusCode::BAD_REQUEST,
            "Test not accepted",
            "The answer did not say which test it belongs to. Start the test again from the old server.",
        );
    };
    let services = &state.services;
    let Ok(sealer) = services.sealer() else {
        return page(
            StatusCode::SERVICE_UNAVAILABLE,
            "Test not available",
            "This server cannot run sign-in tests: its seal key is missing.",
        );
    };
    let registered = registered_test(services.db(), services.clock(), sealer, test_state).await;
    match registered {
        Ok(Some(test)) => {
            if slug.as_deref().is_some_and(|s| s != test.provider_slug)
                || (slug.is_none() && test.provider_slug != "google")
            {
                return page(
                    StatusCode::BAD_REQUEST,
                    "Test not accepted",
                    "This answer belongs to another provider.",
                );
            }
            let (passed, detail) = match q.get("code").filter(|c| !c.is_empty()) {
                Some(code) if !q.contains_key("error") => {
                    let origin = services.host().origin();
                    match state
                        .identity
                        .move_test_exchange_own(&test.provider_slug, &origin, code, &test.verifier)
                        .await
                    {
                        Ok(()) => (true, None),
                        Err(failure) => (false, Some(failure.detail())),
                    }
                }
                _ => (false, Some("The provider did not accept the sign-in.")),
            };
            if let Err(error) =
                record_test_result(services.db(), services.clock(), test_state, passed, detail)
                    .await
            {
                tracing::warn!(%error, "move: the provider test result was not recorded");
                return page(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Test not recorded",
                    "Try the test again.",
                );
            }
            if passed {
                page(
                    StatusCode::OK,
                    "Sign-in provider tested",
                    "The provider accepts this server's address and credentials. You can close this page and go back to the old server.",
                )
            } else {
                page(
                    StatusCode::OK,
                    "Sign-in test failed",
                    detail.unwrap_or("The test failed."),
                )
            }
        }
        Ok(None) => forward_to_source(services, q).await,
        Err(error) => {
            tracing::warn!(%error, "move: the relay could not look the test up");
            page(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Test not available",
                "Try the test again.",
            )
        }
    }
}

/// A 302 to the source's provider-test callback with `code` and `state` only.
async fn forward_to_source(services: &TargetServices, q: &HashMap<String, String>) -> Response {
    let open = wrapt_relocation::target::open_receive(services.db(), services.clock()).await;
    let Ok(Some(receive)) = open else {
        return page(
            StatusCode::NOT_FOUND,
            "No move in progress",
            "This server is not receiving a move.",
        );
    };
    let Ok(mut url) = url::Url::parse(&receive.source_origin) else {
        return page(
            StatusCode::BAD_GATEWAY,
            "Test not forwarded",
            "The old server's address is not usable.",
        );
    };
    url.set_path("/auth/move/provider-test/callback");
    url.set_query(None);
    {
        let mut pairs = url.query_pairs_mut();
        for key in ["code", "state"] {
            if let Some(value) = q.get(key) {
                pairs.append_pair(key, value);
            }
        }
    }
    let mut response = StatusCode::FOUND.into_response();
    if let Ok(value) = HeaderValue::from_str(url.as_str()) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

// ---- the moved source ----

/// What the moved server starts with: the commit retry loop (plan D10) and the fallback timer
/// (plan D12), see `relocation::moved`. Each runs until the token is cancelled.
pub trait MovedHooks: Send + Sync {
    /// Background tasks of the moved server, started with it.
    fn spawn(&self, db: Db, clock: Arc<dyn Clock>, token: CancellationToken);

    /// The runner follow the moved router serves the upgrade route of (OV4g); `spawn` starts it.
    fn follow(&self) -> Option<super::follow::Follow> {
        None
    }

    /// The route a computer dials to reach this moved server for its commit retries (OV4g plan
    /// D8, the way back); `None` for a server that did not move to a computer.
    fn reverse(&self) -> Option<Arc<wrapt_relocation::reverse::ReverseRoute>> {
        None
    }
}

/// No background work (the hook before Group E fills it).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoMovedTasks;

impl MovedHooks for NoMovedTasks {
    fn spawn(&self, _db: Db, _clock: Arc<dyn Clock>, _token: CancellationToken) {}
}

/// The moved server's router: health and version, and 410 `moved` for everything under `/api`,
/// `/auth` and `/mcp`.
pub fn moved_router(
    db: Db,
    release: crate::config::ReleaseConfig,
    moved_to: Option<String>,
) -> Router {
    moved_router_with(db, release, moved_to, None)
}

/// [`moved_router`] with the runner follow: `GET /api/internal/runner-link/v1` hands the runners
/// that still dial this server to it (OV4g). Without a follow, or once it stopped, that path is
/// the ordinary 410 like the rest of `/api`.
pub fn moved_router_with(
    db: Db,
    release: crate::config::ReleaseConfig,
    moved_to: Option<String>,
    follow: Option<super::follow::Follow>,
) -> Router {
    moved_router_full(db, release, moved_to, follow, None)
}

/// [`moved_router_with`] with the reverse route: `GET /api/move/v1/reverse` lets the computer a
/// move went to (the way back) dial this server for the commit retries (OV4g plan D8). Without it
/// that path is the ordinary 410 like the rest of `/api`.
pub fn moved_router_full(
    db: Db,
    release: crate::config::ReleaseConfig,
    moved_to: Option<String>,
    follow: Option<super::follow::Follow>,
    reverse: Option<Arc<wrapt_relocation::reverse::ReverseRoute>>,
) -> Router {
    let to = Arc::new(moved_to);
    let reads = db.clone();
    let link = {
        let (to, db) = (Arc::clone(&to), reads.clone());
        any(move |request: axum::extract::Request| {
            let (to, db, follow) = (Arc::clone(&to), db.clone(), follow.clone());
            async move {
                match follow.and_then(|f| f.route(request)) {
                    Some(response) => response,
                    None => gone(&db, to.as_deref()).await,
                }
            }
        })
    };
    let answer = move || {
        let (to, db) = (Arc::clone(&to), reads.clone());
        any(move || {
            let (to, db) = (Arc::clone(&to), db.clone());
            async move { gone(&db, to.as_deref()).await }
        })
    };
    let routes = base_routes(db, release)
        .route("/api/internal/runner-link/v1", link)
        .route("/api/{*rest}", answer())
        .route("/auth/{*rest}", answer())
        .route("/mcp", answer())
        .route("/mcp/{*rest}", answer());
    match reverse {
        Some(route) => routes.merge(wrapt_relocation::reverse::reverse_router(route)),
        None => routes,
    }
}

/// Serves the moved source until `token` is cancelled.
///
/// # Errors
/// A bind error or the server's failure, as text.
pub async fn serve_moved(
    config: &AppConfig,
    runtime: MiniRuntime,
    moved_to: Option<String>,
    hooks: &dyn MovedHooks,
    restart: RestartSignal,
    token: CancellationToken,
) -> Result<(), String> {
    hooks.spawn(runtime.db.clone(), runtime.clock.clone(), token.clone());
    // `move reopen` (another process) changes the mode: ask for the restart into the next one.
    let watch = {
        let (db, token, restart) = (runtime.db.clone(), token.clone(), restart);
        tokio::spawn(async move {
            loop {
                if let Some(mode) = wrapt_relocation::serve::current_mode(&db).await
                    && mode != Mode::Moved
                {
                    restart.request(ReexecReason::Reopened);
                    break;
                }
                tokio::select! {
                    () = token.cancelled() => break,
                    () = tokio::time::sleep(wrapt_relocation::mode::POLL_INTERVAL) => {}
                }
            }
        })
    };
    let router = moved_router_full(
        runtime.db.clone(),
        config.release.clone(),
        moved_to,
        hooks.follow(),
        hooks.reverse(),
    );
    let result = listen(config, router, &runtime, token).await;
    watch.abort();
    result
}
