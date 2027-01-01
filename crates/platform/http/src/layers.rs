//! The standard layer stack (plan D6) and [`HttpApp`].
//!
//! [`apply`] wraps a router so every route, the 404 fallback and the 405 fallback get, outermost
//! first:
//!
//! 0. the client address from trusted proxies (`trusted_proxy_hops`), or, on a listener with no
//!    trusted hops, from a proven proxy on exactly the paths of `with_proxied_paths` (the proxy
//!    key header is always removed here);
//! 1. request context (request id, span, last-resort problem rendering);
//! 2. security headers and the `Cache-Control: no-store` default; inside them, the 404 for a
//!    proven proxy request on any other path;
//! 3. compression (gzip and br above the configured size);
//! 4. the handler timeout (a 503 problem);
//! 5. authentication, the body limit and CSRF;
//! 6. rate limiting, then idempotency;
//! 7. the problem finalizer, which renders what handlers and extractors return;
//! 8. the panic catcher (a 500 problem);
//! 9. the route.

use std::cell::Cell;
use std::convert::Infallible;
use std::net::{IpAddr, SocketAddr};
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Once};
use std::task::{Context, Poll};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, DefaultBodyLimit, OriginalUri, Request, State};
use axum::http::header::{
    CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY,
    STRICT_TRANSPORT_SECURITY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri};
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::future::RouteFuture;
use futures_util::FutureExt;
use tower::Service;
use tower_http::compression::CompressionLayer;
use tower_http::compression::predicate::{DefaultPredicate, Predicate, SizeAbove};
use wrapt_core::ErrorCode;

use crate::auth::authenticate;
use crate::context::{HttpContext, RequestInfo, request_context, request_path};
use crate::error::{ApiError, Pending, finish};
use crate::idempotency::layer::idempotency;
use crate::problems::CSP;
use crate::proxied::OffPath;
use crate::ratelimit::rate_limit;
use crate::rewrite::Rewrite;
use crate::router::RouteTable;
use crate::static_site::{Served, StaticSite};

/// What every layer shares.
#[derive(Clone)]
pub(crate) struct Shared {
    pub(crate) cx: Arc<HttpContext>,
    pub(crate) routes: Arc<RouteTable>,
}

/// The layered router: a cloneable `tower::Service<Request<Body>>`.
///
/// Serve it with `axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>())` or, in
/// tests, call it with `tower::ServiceExt::oneshot`. It holds the pre-routing action rewrite
/// (plan D11): a public `/widgets/{key}:archive` path becomes the internal route before axum
/// routes it. A request that names the internal segment directly goes to `hidden`, a router with
/// the same layers and no routes, whose fallback answers the 404 like any other unknown path.
#[derive(Clone)]
pub struct HttpApp {
    router: Router,
    hidden: Router,
    table: Arc<RouteTable>,
}

impl HttpApp {
    /// The service as a make-service that records each connection's peer address, so the
    /// authentication layer can pass the client IP to the authenticator.
    ///
    /// The make-service produces this `HttpApp`, not the bare router, so the action rewrite and
    /// the internal-path protection apply to served requests.
    #[must_use]
    pub fn into_make_service_with_connect_info<C>(
        self,
    ) -> axum::extract::connect_info::IntoMakeServiceWithConnectInfo<Router, C> {
        Router::new()
            .fallback_service(self)
            .into_make_service_with_connect_info::<C>()
    }

    /// The service as a make-service without connection information (the client IP reaches the
    /// authenticator as `None`).
    #[must_use]
    pub fn into_make_service(self) -> axum::routing::IntoMakeService<Router> {
        Router::new().fallback_service(self).into_make_service()
    }
}

impl std::fmt::Debug for HttpApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpApp").finish_non_exhaustive()
    }
}

impl Service<Request<Body>> for HttpApp {
    type Response = Response;
    type Error = Infallible;
    type Future = RouteFuture<Infallible>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, mut req: Request<Body>) -> Self::Future {
        if req.extensions().get::<OriginalUri>().is_none() {
            let uri = req.uri().clone();
            req.extensions_mut().insert(OriginalUri(uri));
        }
        match self.table.rewrite(req.uri().path()) {
            Rewrite::Unchanged => self.router.call(req),
            Rewrite::To(path) => {
                if let Some(uri) = with_path(req.uri(), &path) {
                    *req.uri_mut() = uri;
                    self.router.call(req)
                } else {
                    self.hidden.call(req)
                }
            }
            Rewrite::Hidden => self.hidden.call(req),
        }
    }
}

/// `uri` with its path replaced by `path`; the query string, scheme and authority are kept.
fn with_path(uri: &Uri, path: &str) -> Option<Uri> {
    let mut parts = uri.clone().into_parts();
    let path_and_query = match uri.query() {
        Some(query) => format!("{path}?{query}"),
        None => path.to_owned(),
    };
    parts.path_and_query = Some(path_and_query.parse().ok()?);
    Uri::from_parts(parts).ok()
}

/// Wraps `router` in the standard stack (see the module documentation).
///
/// The fallback (a `not_found` problem) and the method fallback (`method_not_allowed`; axum adds
/// `Allow`) replace any the router had.
#[must_use]
pub fn apply(router: Router, routes: &RouteTable, cx: Arc<HttpContext>) -> HttpApp {
    apply_with_site(router, routes, cx, None)
}

/// [`apply`] with a built web app as the fallback: for `GET` and `HEAD` outside the reserved
/// prefixes the site answers (files, then `index.html`), everything else is the usual 404
/// problem. The site goes through the whole stack (request ids, compression, timeouts); its own
/// answers are not rate limited, because a first page load asks for hundreds of chunks (see
/// `rate_limit`). The first-run gate guards matched routes only, so the SPA loads before onboarding.
#[must_use]
pub fn apply_with_site(
    router: Router,
    routes: &RouteTable,
    cx: Arc<HttpContext>,
    site: Option<StaticSite>,
) -> HttpApp {
    install_panic_hook();
    let site = site.map(Arc::new);
    let table = Arc::new(routes.clone());
    let shared = Shared {
        cx,
        routes: table.clone(),
    };
    HttpApp {
        router: layered(router, &shared, site),
        hidden: layered(Router::new(), &shared, None),
        table,
    }
}

/// [`apply`] for a program that a Wrapt server stands in front of (a plugin that runs on its
/// own). The server has already checked the sign-in, CSRF, the rate limits and the idempotency
/// key, so this stack has none of them: whoever calls the returned service puts the
/// [`Authentication`](crate::auth::Authentication) the server handed over into the request's
/// extensions first. A request without one is anonymous.
///
/// The extractors, the request context, the time limit and the problem answers are the same as in
/// the server, so a module's routes do not notice where they run.
#[must_use]
pub fn apply_behind_server(router: Router, routes: &RouteTable, cx: Arc<HttpContext>) -> HttpApp {
    install_panic_hook();
    let table = Arc::new(routes.clone());
    let body_limit = cx.config().body_limit_bytes;
    let shared = Shared {
        cx,
        routes: table.clone(),
    };
    let layered = |router: Router| {
        router
            .fallback(not_found)
            .method_not_allowed_fallback(method_not_allowed)
            .layer(from_fn(catch_panic))
            .layer(from_fn(finalize_problems))
            .layer(DefaultBodyLimit::max(body_limit))
            .layer(from_fn_with_state(shared.clone(), handler_timeout))
            .layer(from_fn_with_state(shared.clone(), request_context))
    };
    HttpApp {
        router: layered(router),
        hidden: layered(Router::new()),
        table,
    }
}

/// The fallbacks and the layer stack around `router`.
fn layered(router: Router, shared: &Shared, site: Option<Arc<StaticSite>>) -> Router {
    let config = shared.cx.config();
    let body_limit = config.body_limit_bytes;
    let compression = CompressionLayer::new()
        .compress_when(DefaultPredicate::new().and(SizeAbove::new(config.compression_min_bytes)));
    let shared = shared.clone();
    let router = match site {
        Some(site) => router.fallback(move |req: Request| {
            let site = site.clone();
            async move {
                match site.serve(req.method(), req.uri().path()).await {
                    Some(mut response) => {
                        response.extensions_mut().insert(Served);
                        response
                    }
                    None => not_found().await.into_response(),
                }
            }
        }),
        None => router.fallback(not_found),
    };
    router
        .method_not_allowed_fallback(method_not_allowed)
        // Innermost first: each `layer` call wraps everything added before it.
        .layer(from_fn(catch_panic))
        .layer(from_fn(finalize_problems))
        .layer(from_fn_with_state(shared.clone(), idempotency))
        .layer(from_fn_with_state(shared.clone(), rate_limit))
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(from_fn_with_state(shared.clone(), authenticate))
        .layer(from_fn_with_state(shared.clone(), handler_timeout))
        .layer(compression)
        .layer(from_fn(refuse_off_path))
        .layer(from_fn_with_state(shared.clone(), security_headers))
        .layer(from_fn_with_state(shared.clone(), request_context))
        .layer(from_fn_with_state(shared, forwarded_client))
}

/// Replaces the peer address in `ConnectInfo` with the forwarded client address when
/// `trusted_proxy_hops` is set, so every reader of the client IP (authentication, sessions,
/// rate limits) sees the client and not the last proxy.
async fn forwarded_client(State(shared): State<Shared>, mut req: Request, next: Next) -> Response {
    let hops = shared.cx.config().trusted_proxy_hops;
    if hops > 0 {
        let peer = req
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|c| c.0);
        if let Some(ip) = forwarded_ip(req.headers(), hops) {
            let port = peer.map_or(0, |p| p.port());
            req.extensions_mut()
                .insert(ConnectInfo(SocketAddr::new(ip, port)));
        }
    } else if let Some(proxied) = shared.cx.proxied() {
        proxied.apply(&mut req);
    }
    next.run(req).await
}

/// Refuses a request the outermost layer marked as coming from a proven proxy on a path that is
/// not one of the exact paths. It runs inside the request-context and security-header layers,
/// so the answer is the ADR-0004 problem with the request id, the security headers and
/// `no-store`.
async fn refuse_off_path(req: Request, next: Next) -> Response {
    if req.extensions().get::<OffPath>().is_some() {
        let info = req.extensions().get::<RequestInfo>().cloned();
        return reject(info.as_ref(), ApiError::from_code(ErrorCode::NotFound));
    }
    next.run(req).await
}

/// The `X-Forwarded-For` entry `hops` places from the right; every header line is one part of
/// the list. `None` for fewer entries than hops or an entry that is not a bare IP address.
pub(crate) fn forwarded_ip(headers: &HeaderMap, hops: u8) -> Option<IpAddr> {
    let entries: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .map(|v| v.to_str().ok())
        .collect::<Option<Vec<_>>>()?
        .into_iter()
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect();
    let index = entries.len().checked_sub(usize::from(hops))?;
    entries.get(index)?.parse().ok()
}

async fn not_found() -> ApiError {
    ApiError::from_code(ErrorCode::NotFound)
}

async fn method_not_allowed() -> ApiError {
    ApiError::from_code(ErrorCode::MethodNotAllowed)
}

/// Renders `err` at once when the request context is known, else leaves it to an outer layer.
pub(crate) fn reject(info: Option<&RequestInfo>, err: ApiError) -> Response {
    match info {
        Some(info) => err.render(info),
        None => err.into_response(),
    }
}

fn set_if_absent(headers: &mut HeaderMap, name: HeaderName, value: &'static str) {
    headers
        .entry(name)
        .or_insert_with(|| HeaderValue::from_static(value));
}

async fn security_headers(State(shared): State<Shared>, req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    let headers = response.headers_mut();
    set_if_absent(headers, X_CONTENT_TYPE_OPTIONS, "nosniff");
    set_if_absent(headers, CONTENT_SECURITY_POLICY, CSP);
    set_if_absent(
        headers,
        HeaderName::from_static("cross-origin-resource-policy"),
        "same-origin",
    );
    set_if_absent(headers, REFERRER_POLICY, "no-referrer");
    if shared.cx.config().hsts {
        set_if_absent(
            headers,
            STRICT_TRANSPORT_SECURITY,
            "max-age=63072000; includeSubDomains; preload",
        );
    }
    set_if_absent(headers, CACHE_CONTROL, "no-store");
    response
}

async fn handler_timeout(State(shared): State<Shared>, req: Request, next: Next) -> Response {
    let info = req.extensions().get::<RequestInfo>().cloned();
    let limit = shared.cx.handler_timeout_for(request_path(&req));
    if let Ok(response) = tokio::time::timeout(limit, next.run(req)).await {
        response
    } else {
        reject(
            info.as_ref(),
            ApiError::from_code(ErrorCode::ServiceUnavailable)
                .with_detail("The request took too long to handle; retry with backoff."),
        )
    }
}

/// The status of a bare (non-problem) error response a framework produced, as a code.
fn code_for_plain_status(status: StatusCode) -> Option<ErrorCode> {
    Some(match status.as_u16() {
        400 => ErrorCode::MalformedRequest,
        401 => ErrorCode::Unauthenticated,
        403 => ErrorCode::Forbidden,
        404 => ErrorCode::NotFound,
        405 => ErrorCode::MethodNotAllowed,
        413 => ErrorCode::PayloadTooLarge,
        415 => ErrorCode::UnsupportedMediaType,
        422 => ErrorCode::ValidationFailed,
        429 => ErrorCode::RateLimited,
        500 => ErrorCode::Internal,
        503 => ErrorCode::ServiceUnavailable,
        _ => return None,
    })
}

fn is_plain(response: &Response) -> bool {
    response
        .headers()
        .get(CONTENT_TYPE)
        .is_none_or(|v| v.as_bytes().starts_with(b"text/plain"))
}

/// Renders what handlers and extractors returned: an [`ApiError`] placeholder, or a bare
/// framework rejection (axum's own plain-text 4xx/5xx, its empty 405).
async fn finalize_problems(req: Request, next: Next) -> Response {
    let info = req.extensions().get::<RequestInfo>().cloned();
    let mut response = next.run(req).await;
    let Some(info) = info else {
        return response;
    };
    if let Some(Pending(err)) = response.extensions_mut().remove::<Pending>() {
        return finish(response, err, &info);
    }
    if is_plain(&response)
        && !response.status().is_success()
        && let Some(code) = code_for_plain_status(response.status())
    {
        return finish(response, ApiError::from_code(code), &info);
    }
    response
}

thread_local! {
    /// True while this thread polls a request future inside [`catch_panic`].
    static IN_REQUEST: Cell<bool> = const { Cell::new(false) };
}

/// Sets [`IN_REQUEST`] for its lifetime and restores the previous value.
struct InRequest(bool);

impl InRequest {
    fn enter() -> Self {
        Self(IN_REQUEST.with(|f| f.replace(true)))
    }
}

impl Drop for InRequest {
    fn drop(&mut self) {
        IN_REQUEST.with(|f| f.set(self.0));
    }
}

/// Installs, once per process, a panic hook that keeps the payload of a panic raised while a
/// request is handled out of stderr (it may hold request content or personal data, ADR-0017).
///
/// For such a panic the hook emits only a `tracing` error with the location and the thread name.
/// Every other panic goes to the hook that was installed before this one, so test assertion
/// messages and start-up panics print as usual. [`apply`] calls this; the composition root may
/// call it at start-up, before it builds any app. Later calls do nothing.
pub fn install_panic_hook() {
    static INSTALL: Once = Once::new();
    INSTALL.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if IN_REQUEST.with(Cell::get) {
                let (file, line, column) = info
                    .location()
                    .map_or(("<unknown>", 0, 0), |l| (l.file(), l.line(), l.column()));
                let thread = std::thread::current();
                tracing::error!(
                    file,
                    line,
                    column,
                    thread = thread.name().unwrap_or("<unnamed>"),
                    "a request handler panicked"
                );
            } else {
                previous(info);
            }
        }));
    });
}

/// A future polled by [`guard_panics`] panicked. The payload is gone on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the guarded future panicked")]
pub struct Panicked;

/// Polls `fut` under the same in-request marker and `catch_unwind` as the panic catcher, so a
/// panic becomes `Err(Panicked)` and [`install_panic_hook`] keeps its payload out of stderr and
/// logs (it may hold request content).
///
/// For work that runs outside the layer stack, such as the MCP gateway's tool futures, which the
/// transport spawns onto its own tasks. Installs the hook if nobody has. A panic inside a task
/// that `fut` spawns is outside this guard.
pub fn guard_panics<F: Future>(fut: F) -> impl Future<Output = Result<F::Output, Panicked>> {
    install_panic_hook();
    let mut fut = Box::pin(AssertUnwindSafe(fut).catch_unwind());
    std::future::poll_fn(move |cx| {
        let _guard = InRequest::enter();
        fut.as_mut().poll(cx).map(|r| r.map_err(|_| Panicked))
    })
}

/// Turns a panic in a handler or extractor into a 500 problem (the finalizer renders it). The
/// panic payload is never logged or printed (see [`install_panic_hook`]): it may hold request
/// content. A panic inside a task the handler spawns is outside this guard.
async fn catch_panic(req: Request, next: Next) -> Response {
    let mut fut = Box::pin(AssertUnwindSafe(next.run(req)).catch_unwind());
    let outcome = std::future::poll_fn(|cx| {
        let _guard = InRequest::enter();
        fut.as_mut().poll(cx)
    })
    .await;
    match outcome {
        Ok(response) => response,
        Err(_) => {
            tracing::error!("a handler panicked");
            ApiError::from_code(ErrorCode::Internal).into_response()
        }
    }
}
