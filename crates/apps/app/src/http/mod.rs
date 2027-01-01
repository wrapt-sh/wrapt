//! The HTTP assembly (plan D7, D13): one router with the standard stack around it.
//!
//! [`app`] builds the served application:
//!
//! 1. the platform's routes ([`platform`]) and every module's [`routes_with`] router merge into
//!    one [`ApiRouter`] and `split` (a duplicate route or `operationId` is a [`BuildError`]);
//! 2. the axum router is those routes, `GET /api/v1/openapi.json`, identity's `/auth/*` router
//!    and `/problems/*`;
//! 3. [`wrapt_http::layers::apply`] wraps it in the stack: request ids, security headers,
//!    timeout, authentication, rate limits, idempotency, the problem finalizer. `/auth/*` is in
//!    the stack too, with its CSRF check delegated to identity, which verifies the origin and its
//!    own token (`HttpContext::with_csrf_delegated`).
//!
//! [`document`] builds the OpenAPI document from the same routers without a database round trip
//! (the handlers' annotations only), for `wrapt-server openapi`.
//!
//! The MCP gateway (`POST /mcp`) merges into the same router before the stack, with a 60-second
//! route timeout ([`MCP_TIMEOUT`]). [`sandbox_app`] builds the second application, for the
//! optional sandbox listener: `POST /mcp` and the `/api/internal` router (the egress tier's
//! directory, session and records routes, [`internal_sandbox`], plus the modules' `internal_routes_with` routers), under `Listener::Sandbox`. The
//! realtime WebSocket (`/api/v1/ws`) merges into the public router the same way, when
//! [`HttpOptions::realtime`] is set.
//!
//! [`hooks_app`] builds the third application, for the optional hooks listener: the webhook
//! ingress alone (`hooks.rs`).
//!
//! [`routes_with`]: crate::AppBuilder::routes_with

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use utoipa::openapi::OpenApi;
use wrapt_core::auth::Listener;
use wrapt_http::{
    ApiRouter, HttpApp, HttpContext, ProxiedPaths, RouteTable, layers, onboarding_gate, openapi,
    problems,
};
use wrapt_mcp::{McpAuditSink, McpConfig, TracingAudit};
use wrapt_plugins::CorePath;

use crate::{App, BuildError};

pub mod admin;
mod agent_audit;
mod auth_providers;
mod dto;
mod first_invite;
mod health;
mod hooks;
mod internal_console;
mod internal_sandbox;
mod internal_tickets;
mod invites;
mod maintenance;
mod move_gate;
mod platform;
pub(crate) mod plugins;
pub(crate) mod purge;
mod refs;
mod replay;
mod settings;
mod sign_in_methods;
mod signup;
mod tickets;
mod users;
mod version;

pub use health::{Health, Readiness};
pub use hooks::{HOOKS_TIMEOUT, hooks_app};

/// The path prefixes whose CSRF check identity's own handlers perform.
const CSRF_DELEGATED: [&str; 1] = ["/auth"];

/// The handler timeout of `/mcp`: the gateway's own tool deadline (ADR-0012), longer than
/// `[http] handler_timeout_ms`, which every other route keeps.
pub const MCP_TIMEOUT: Duration = Duration::from_secs(60);

/// The handler timeout of the internal sandbox API: its long polls wait up to 20 seconds.
const LONG_POLL_TIMEOUT: Duration = Duration::from_secs(30);
/// The handler deadline of `/api/v1/analytics`: pool wait plus the 30 s query limit (plan DT4 D14).
pub const ANALYTICS_TIMEOUT: Duration = Duration::from_secs(40);
/// The timeout of the move protocol's routes (`/api/move/v1`). A discard empties the database and
/// runs every migration again, and a restore start or a commit does heavy work too: more than the
/// ordinary 10 s on a slow machine, where the request was cut off and answered 503 every time it
/// was sent again. The source's own request timeout is 60 s, so the target answers before it.
const MOVE_TIMEOUT: Duration = Duration::from_secs(55);
/// The handler timeout of the move's servers (`/api/v1/admin/move/servers`): `:connect` runs a
/// home-network server's handshake, `hello` and `claim`, which the client allows 60 s each, so the
/// answer outlives both. The other server routes only gain headroom.
const MOVE_SERVERS_TIMEOUT: Duration = Duration::from_secs(130);
/// The handler timeout of `/api/v1/plugins`: an installation or update fetches a package, saves
/// and changes the plugin's data and starts its program. The command line waits 70 s.
const PLUGINS_TIMEOUT: Duration = Duration::from_secs(65);

/// What [`app`] is given besides the [`App`].
#[derive(Debug, Clone, Default)]
pub struct HttpOptions {
    /// The flag readiness reads; `serve` sets it after the startup checks pass. The default is a
    /// flag nobody sets, so readiness answers 503.
    pub readiness: Readiness,
    /// The realtime layer to mount (`GET /api/v1/ws`) and to wait for before readiness answers
    /// 200. `None` mounts no socket (the document, tests that need none).
    pub realtime: Option<wrapt_realtime::Realtime>,
    /// The built web app to serve as the router's fallback ([`static_site`]); `None` serves none.
    pub site: Option<wrapt_http::StaticSite>,
}

/// Loads the web app `[web] dir` names, with `[web] csp_extra` (and, with the local files
/// backend, the blob origin) appended to its policy; `None` when `dir` is unset.
///
/// # Errors
/// A message naming the missing or invalid file or the broken `csp_extra` rule.
pub fn static_site(app: &App) -> Result<Option<wrapt_http::StaticSite>, String> {
    let mut web = app.platform.web.clone();
    // With the local files backend the browser talks to the blob origin (another origin than the
    // app's) for uploads, images and media: admit it, next to what `csp_extra` already holds.
    if let Some(origin) = app.platform.files.config.blob_origin() {
        for directive in ["connect-src", "img-src", "media-src"] {
            let origins = web.csp_extra.entry(directive.to_owned()).or_default();
            if !origins.iter().any(|o| o == origin) {
                origins.push(origin.to_owned());
            }
        }
    }
    // With the S3 backend the browser talks to the store's public endpoint the same way.
    let files = &app.platform.files.config;
    if let Some(origin) = s3_public_origin(files, &app.platform.http.app_origin) {
        for directive in ["connect-src", "img-src", "media-src"] {
            let origins = web.csp_extra.entry(directive.to_owned()).or_default();
            if !origins.contains(&origin) {
                origins.push(origin.clone());
            }
        }
    }
    // The console gateway beside the managed local runner (LC1): the browser opens the console
    // WebSocket on its origin, not the app's.
    if let Some(origin) = app
        .platform
        .console
        .local_gateway_url
        .as_deref()
        .and_then(websocket_origin)
    {
        let origins = web.csp_extra.entry("connect-src".to_owned()).or_default();
        if !origins.contains(&origin) {
            origins.push(origin);
        }
    }
    // The panel origins of the installed service plugins go into `frame-src` (PL8-2, ADR-0115),
    // read live from the plugins service and cached for a few seconds.
    let plugins = &app.platform.plugins;
    Ok(static_site_from(&web)?.map(|site| {
        site.with_frame_sources(
            Arc::new(PanelOrigins(plugins.clone())),
            wrapt_http::DEFAULT_FRAME_SOURCE_TTL,
        )
        .with_plugins(Arc::new(Screens(plugins.clone())))
    }))
}

/// `ws[s]://host[:port]` of a gateway URL (its path dropped), `None` when it does not parse.
fn websocket_origin(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "ws" | "wss") {
        return None;
    }
    let origin = parsed.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// The plugins service as the static site's source of `frame-src` origins.
struct PanelOrigins(wrapt_plugins::Plugins);

impl wrapt_http::FrameSourceProvider for PanelOrigins {
    fn origins(&self) -> futures_util::future::BoxFuture<'_, Result<Vec<String>, String>> {
        Box::pin(async move {
            use wrapt_plugins_api::PluginServiceTier;
            self.0.panel_origins().await.map_err(|e| e.to_string())
        })
    }
}

/// The plugins service as the static site's source of the plugins' screens.
#[derive(Debug)]
struct Screens(wrapt_plugins::Plugins);

impl wrapt_http::PluginFolders for Screens {
    fn folder(&self, plugin: &str, version: &str) -> Option<std::path::PathBuf> {
        self.0.process_plugins()?.screens(plugin, version)
    }
}

/// The origin of `[files.s3] public_endpoint` (else `endpoint`) when the backend is S3, it is a
/// valid `http` or `https` origin and it differs from the app's own; `None` otherwise.
fn s3_public_origin(files: &wrapt_files::FilesConfig, app_origin: &str) -> Option<String> {
    if files.backend() != Some(wrapt_files::FilesBackend::S3) {
        return None;
    }
    let url = url::Url::parse(files.s3.as_ref()?.public_endpoint()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return None;
    }
    let origin = url.origin();
    if url::Url::parse(app_origin).is_ok_and(|app| app.origin() == origin) {
        return None;
    }
    Some(origin.ascii_serialization())
}

/// [`static_site`] for a given `[web]` section.
///
/// # Errors
/// As [`static_site`].
pub fn static_site_from(
    web: &crate::config::WebConfig,
) -> Result<Option<wrapt_http::StaticSite>, String> {
    let Some(dir) = &web.dir else {
        return Ok(None);
    };
    wrapt_http::StaticSite::load(dir, &web.csp_extra)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// The instance name for the sign-in options (OS6g): the settings store's `system.instance_name`.
struct InstanceNameFromSettings(wrapt_settings::Settings);

impl wrapt_identity::InstanceNameSource for InstanceNameFromSettings {
    fn instance_name(&self) -> futures_core::future::BoxFuture<'_, Option<String>> {
        let name = self.0.get(&crate::settings::INSTANCE_NAME).name;
        Box::pin(async move { Some(name) })
    }
}

/// The built web app as identity's SPA shell (OS6g): the entry page with the site's headers.
struct SiteShell(wrapt_http::StaticSite);

impl wrapt_identity::SpaShell for SiteShell {
    fn index(&self) -> futures_core::future::BoxFuture<'_, Option<axum::response::Response>> {
        Box::pin(self.0.index_response())
    }
}

/// Tells identity where the instance name lives and, when a web directory is served, hands it the
/// SPA's entry page so its pre-session pages hand off to the SPA.
fn install_auth_hooks(app: &App, site: Option<&wrapt_http::StaticSite>) {
    let identity = &app.platform.identity;
    identity.set_instance_name_source(Arc::new(InstanceNameFromSettings(
        app.platform.settings.clone(),
    )));
    if let Some(site) = site {
        identity.set_spa_shell(Arc::new(SiteShell(site.clone())));
    }
}

/// Every API route: the platform's, then each registered module's, merged. Not split yet, so a
/// caller can still add to it or ask for the document.
#[must_use]
pub fn api_router(app: &App, readiness: &Readiness) -> ApiRouter {
    app.routes.iter().fold(
        platform::routes(
            &app.platform,
            readiness,
            &app.modules,
            app.audit_writer.clone(),
        ),
        |all, (origin, factory)| {
            // A plugin's routes answer 404 while it is not enabled (A6); a platform or service
            // origin is never gated.
            all.merge(
                app.platform
                    .plugin_gate
                    .guard_router(factory(&app.platform), origin),
            )
        },
    )
}

/// The OpenAPI document of the routes [`app`] serves, from the handlers' annotations only.
///
/// # Errors
/// [`BuildError::Routes`] for a duplicate route or `operationId`.
pub fn document(app: &App) -> Result<OpenApi, BuildError> {
    let parts = api_router(app, &Readiness::new()).split()?;
    Ok(openapi::finish(parts.openapi))
}

/// The OpenAPI document of the server, built from code alone: no configuration file,
/// environment variable or database is read. `wrapt-server openapi` prints it, and the
/// committed `crates/apps/server/openapi.json` is it.
///
/// It is [`document`] of an [`App`] built by the same [`build_with`](crate::build_with) the
/// server uses (so the same registrations and routes), on [`AppConfig::for_document`] and a lazy
/// pool that never connects, so the two cannot differ.
///
/// # Errors
/// [`BuildError`] when the app cannot be composed (the same errors the server would report), or
/// for a duplicate route or `operationId`.
pub async fn static_document() -> Result<OpenApi, BuildError> {
    document(&crate::wiring::static_app().await?)
}

/// Assembles the served application (see the [module documentation](self)).
///
/// # Errors
/// [`BuildError::Routes`] for a duplicate route or `operationId`.
pub fn app(app: &App, options: HttpOptions) -> Result<HttpApp, BuildError> {
    app_with_extensions(app, options, Vec::new())
}

/// The first part of every path of the API (`/api/v1/threads`), which no plugin may own. The paths
/// of our plugins that are not in this build are kept for them.
fn core_paths(doc: &OpenApi) -> Vec<CorePath> {
    let own = doc.paths.paths.keys().map(|path| (path.as_str(), None));
    let mut paths: Vec<CorePath> = own
        .chain(crate::absent::paths().map(|(id, path)| (path, Some(id))))
        .filter_map(|(path, plugin)| {
            let name = path.strip_prefix("/api/v1/")?.split(['/', ':']).next()?;
            Some(CorePath {
                path: format!("/api/v1/{name}"),
                kept_for: plugin.map(str::to_owned),
            })
        })
        .collect();
    paths.sort();
    paths.dedup();
    paths
}

/// [`app`] with the routers of the server extensions
/// ([`ServerExtension::router`](crate::ServerExtension)) merged before the standard stack, like
/// the realtime socket.
///
/// # Errors
/// As [`app`].
pub fn app_with_extensions(
    app: &App,
    options: HttpOptions,
    extensions: Vec<Router>,
) -> Result<HttpApp, BuildError> {
    let HttpOptions {
        readiness,
        realtime,
        site,
    } = options;
    let readiness = match &realtime {
        Some(realtime) => readiness.with_realtime(realtime.clone()),
        None => readiness,
    };
    let platform = &app.platform;
    install_auth_hooks(app, site.as_ref());
    let parts = api_router(app, &readiness).split()?;
    let doc = openapi::finish(parts.openapi);
    platform.plugins.bind_core_paths(core_paths(&doc));

    let router = parts
        .router
        .route_layer(axum::middleware::from_fn_with_state(
            (platform.settings.clone(), parts.routes.clone()),
            maintenance::guard,
        ))
        .merge(openapi::spec_route(doc))
        .merge(platform.identity.router())
        .merge(admin::move_callback_router((**platform).clone()))
        // The move protocol (OV4f D8): a fresh instance answers `hello` and `claim`, a committed
        // target answers commit retries. Not in the OpenAPI document, like `runner.v1`.
        .merge(wrapt_relocation::protocol::router(
            crate::relocation::target::services_for(app),
        ))
        // The way back (OV4g D8): a computer dials the server it receives a move from, and the
        // server runs this protocol over the connection. Internal, outside the OpenAPI document.
        .merge(wrapt_relocation::reverse::reverse_router(
            crate::relocation::reverse::reverse_route(platform),
        ))
        // The computer's setup entry: "Bring Wrapt back from a server" (loopback only).
        .merge(crate::relocation::reverse::setup_router(
            (**platform).clone(),
        ))
        // The files that create a server which runs Wrapt (OV4g D3): the installer, the AWS
        // template and the Helm chart. Public and secret-free, outside the OpenAPI document.
        .merge(wrapt_relocation::servers::assets_router())
        // The paths of our own plugins that are not in this build say so.
        .merge(crate::absent::router(&platform.plugins))
        // The paths of plugins that are programs of their own.
        .merge(plugins::router(platform.plugins.clone()))
        .merge(problems::router());
    // The media origin is authorized by its grant token, not by a session: a plain router
    // outside the OpenAPI document. With the local backend it lives on the blob origin (OS3c D8).
    let router = if platform.files.config.blob_origin().is_some() {
        router
    } else {
        router.merge(wrapt_files::media_origin(platform.files_deps()))
    };
    // The realtime socket merges here, before `layers::apply`, so the upgrade gets the request id,
    // the security headers and the rate limits.
    let router = match &realtime {
        Some(realtime) => router.merge(realtime.router()),
        None => router,
    };
    // The terminal of an installation merges here for the same reasons.
    let router = match (&realtime, &platform.terminal) {
        (Some(realtime), Some(terminal)) => router.merge(crate::terminal::socket::router(
            crate::terminal::socket::Deps {
                gateway: terminal.gateway.clone(),
                authenticator: Arc::new(platform.identity.clone()),
                realtime: realtime.config().clone(),
                recheck: platform.user_recheck.clone(),
            },
        )),
        _ => router,
    };
    let router = extensions
        .into_iter()
        .fold(router, |router, extension| router.merge(extension));
    let router = match mcp_router(
        app,
        crate::mcp::allowed_hosts(&platform.http.app_origin, platform.server.listen),
    ) {
        Some(mcp) => router.merge(mcp),
        None => router,
    };

    // The first-run gate (ADR-0109 §4): after authentication, over every merged router, so
    // `/auth`, `/mcp` and the realtime upgrade are covered like the API.
    let router = onboarding_gate::apply(router);
    // The move gate (OV4f, plan D2): next to it, outermost of the two, so a frozen instance
    // refuses writes before anything else looks at them.
    let router = move_gate::apply(router, platform.mode.clone(), parts.routes.clone());
    let cx = crate::relocation::protocol_body_limits(
        context(app, platform.http.clone()).with_csrf_delegated(CSRF_DELEGATED),
    );
    Ok(layers::apply_with_site(
        router,
        &parts.routes,
        Arc::new(cx),
        site,
    ))
}

/// Assembles the application of the sandbox listener (`[server] sandbox_listen`, ADR-0009
/// "Listener binding"): `POST /mcp` and the `/api/internal` router (the egress tier's routes),
/// in the same stack under `Listener::Sandbox`. There is no
/// `/auth`, no API and no OpenAPI route here, and the public application never mounts
/// `/api/internal`.
///
/// # Errors
/// [`BuildError::Registration`] when no `sandbox_listen` is configured.
pub fn sandbox_app(app: &App) -> Result<HttpApp, BuildError> {
    let Some(listen) = app.platform.server.sandbox_listen else {
        return Err(BuildError::Registration {
            problems: vec!["server.sandbox_listen is not configured".to_owned()],
        });
    };
    sandbox_app_for(app, listen)
}

/// The sandbox application as [`sandbox_app`] builds it, for the listener bound at `listen`: the
/// configured `sandbox_listen`, or the managed local runner's loopback listener (OV2 G2), whose
/// address is known only once it is bound.
///
/// # Errors
/// [`BuildError`] when a registration is inconsistent.
pub fn sandbox_app_for(app: &App, listen: SocketAddr) -> Result<HttpApp, BuildError> {
    sandbox_app_accepting(app, crate::mcp::sandbox_hosts(listen))
}

/// The sandbox application as the link to a paired machine serves it: every `Host` is accepted.
/// The machine's guests call the address that the machine gives them (`10.209.255.1:8081`, or the
/// service in a cluster), and no browser reaches a link, which is what the check of the listener
/// is for.
///
/// # Errors
/// [`BuildError`] when a registration is inconsistent.
pub fn link_app(app: &App) -> Result<HttpApp, BuildError> {
    sandbox_app_accepting(app, Vec::new())
}

/// The sandbox application whose `POST /mcp` accepts `hosts`, or every `Host` when it is empty.
fn sandbox_app_accepting(app: &App, hosts: Vec<String>) -> Result<HttpApp, BuildError> {
    let platform = &app.platform;
    let mut router = Router::new().nest("/api/internal", internal_router(app));
    if let Some(mcp) = mcp_router(app, hosts) {
        router = router.merge(mcp);
    }
    let mut config = platform.http.clone();
    config.listener = Listener::Sandbox;
    // A token of a person the first-run gate still holds is refused here as well.
    let router = onboarding_gate::apply(router);
    // The runner control plane stays open until the freeze is complete; a write tool is refused
    // by the MCP gateway (OV4f, plan D2).
    let router = move_gate::apply(router, platform.mode.clone(), RouteTable::new());
    // Sandboxes reach this listener directly, never through the public proxies.
    config.trusted_proxy_hops = 0;
    let mut cx = context(app, config);
    // Behind a proxy that is proven by its key or its address, the three runner paths take the
    // client the public listener's proxy chain reports (OV4g-P D4); nothing else changes.
    let pairing = &platform.threads.pairing;
    if pairing.proxy_key_sha256.is_some() || !pairing.proxy_peers.is_empty() {
        cx = cx.with_proxied_paths(ProxiedPaths::new(
            wrapt_threads_api::internal::runner_proxy_paths(),
            pairing.proxy_key_sha256_bytes(),
            pairing.proxy_peer_nets(),
            platform.http.trusted_proxy_hops.max(1),
        ));
    }
    Ok(layers::apply(router, &RouteTable::new(), Arc::new(cx)))
}

/// The routes under `/api/internal`: the egress tier's directory, session and records calls
/// ([`internal_sandbox`], AG3) and every module's `AppBuilder::internal_routes_with` router.
fn internal_router(app: &App) -> Router {
    let base = internal_sandbox::router(app)
        .merge(internal_tickets::router(app))
        .merge(internal_console::router(app));
    // A plugin's internal routes answer 404 while it is not enabled, like its public ones (A6).
    // Analytics' is the exception (PL7, plan decision 2): the collector's snapshot is served in
    // every state, because the collector is a separate process that keeps collecting until a
    // purge quiesces it; the route answers `accepting: false` once the purge fence is set.
    app.internal_routes
        .iter()
        .fold(base, |all, (origin, factory)| {
            let routes = factory(&app.platform);
            all.merge(if origin == "analytics" {
                routes
            } else {
                app.platform.plugin_gate.guard_router(routes, origin)
            })
        })
}

/// `POST /mcp` over the app's registry, or `None` for an app built without one (the worker).
fn mcp_router(app: &App, hosts: Vec<String>) -> Option<Router> {
    let registry = app.mcp_registry.clone()?;
    let audit: Arc<dyn McpAuditSink> = match &app.audit_writer {
        Some(writer) => Arc::new(crate::mcp::AuditSink::new(
            writer.clone(),
            app.platform.clock.clone(),
        )),
        None => Arc::new(TracingAudit),
    };
    let mut config = McpConfig::builder().allowed_hosts(hosts).audit(audit);
    let late = Arc::new(crate::search::LateProjects::default());
    late.bind(app.platform.projects.clone());
    config = config.projects(Arc::new(crate::mcp::McpProjects(late)));
    if let Some(alarm) = &app.agent_alarm {
        config = config.alarm(alarm.clone());
    }
    if let Some(gate) = &app.run_tool_gate {
        config = config.run_gate(gate.clone());
    }
    Some(wrapt_mcp::router(registry, config.build()))
}

/// The HTTP context both listeners share: the authenticator, the clock, idempotency storage and
/// the longer `/mcp` timeout.
fn context(app: &App, config: wrapt_http::HttpConfig) -> HttpContext {
    let platform = &app.platform;
    HttpContext::new(
        config,
        Arc::new(platform.identity.clone()),
        platform.clock.clone(),
    )
    .with_session_cookie(platform.identity.session_cookie_name())
    .with_idempotency(
        platform.db.clone(),
        Some(Arc::new(replay::GraphReplayGuard::new(
            platform.db.clone(),
            platform.graph.clone(),
            platform.clock.clone(),
        ))),
    )
    .with_route_timeout("/mcp", MCP_TIMEOUT)
    // The internal sandbox API's long polls hold a request for up to 20 seconds.
    .with_route_timeout("/api/internal/sandbox/", LONG_POLL_TIMEOUT)
    // Analytics queries wait for a pool slot (a few seconds) and run up to the 30 s server limit
    // (plan DT4 D14, D16), so the executor's own errors reach the caller.
    .with_route_timeout("/api/v1/analytics", ANALYTICS_TIMEOUT)
    .with_route_timeout("/api/move/v1", MOVE_TIMEOUT)
    .with_route_timeout("/api/v1/admin/move/servers", MOVE_SERVERS_TIMEOUT)
    .with_route_timeout("/api/v1/plugins", PLUGINS_TIMEOUT)
    .with_route_timeout("/api/v1/plugins:plan", PLUGINS_TIMEOUT)
    .with_route_timeout("/api/v1/plugins:install", PLUGINS_TIMEOUT)
}

/// Serves `app` on `listener` until `token` is cancelled, then stops accepting and lets requests
/// in flight finish. The make-service is `HttpApp`'s own, so the action rewrite, the
/// internal-path protection and the peer address (the rate limiters' client IP) apply.
///
/// # Errors
/// The server's I/O error, as text.
pub async fn serve(
    listener: TcpListener,
    app: HttpApp,
    token: CancellationToken,
) -> Result<(), String> {
    serve_router(listener, Router::new().fallback_service(app), token).await
}

/// [`serve`] for the public listener: the app behind the collector's routes
/// ([`crate::collector::front`]).
///
/// # Errors
/// The server's I/O error, as text.
pub async fn serve_router(
    listener: TcpListener,
    app: Router,
    token: CancellationToken,
) -> Result<(), String> {
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(token.cancelled_owned())
    .await
    .map_err(|e| format!("the HTTP server failed: {e}"))
}

/// Serves the hooks application on `listener` until `token` is cancelled (see [`serve`]).
///
/// # Errors
/// The server's I/O error, as text.
pub async fn serve_hooks(
    listener: TcpListener,
    app: Router,
    token: CancellationToken,
) -> Result<(), String> {
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(token.cancelled_owned())
    .await
    .map_err(|e| format!("the hooks server failed: {e}"))
}
