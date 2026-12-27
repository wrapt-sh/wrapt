//! Request context (plan D5): the request id, trace id, client and operation of every request,
//! the `http.request` span, and the shared [`HttpContext`] the layers and extractors read.

use std::sync::Arc;
use std::time::Instant;

use axum::extract::{FromRequestParts, MatchedPath, OriginalUri, Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue};
use axum::middleware::Next;
use axum::response::Response;
use tracing::Instrument;
use wrapt_core::ErrorCode;
use wrapt_core::auth::{Authenticated, Authenticator, SESSION_COOKIE};
use wrapt_core::id::{CorrelationId, RequestId};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_db::Db;

use crate::config::HttpConfig;
use crate::error::{ApiError, Pending, finish};
use crate::idempotency::{IdempotencyState, ReplayGuard};
use crate::layers::Shared;
use crate::proxied::ProxiedPaths;
use crate::ratelimit::{LimiterClock, RateLimits, RateRefusal};
use crate::router::{OperationPath, UNMATCHED_OPERATION};

/// The header carrying the request id.
pub(crate) const X_REQUEST_ID: &str = "x-request-id";

/// The longest `Harness-Client` value kept.
const MAX_CLIENT_LEN: usize = 64;

/// Everything the HTTP layers and extractors share: configuration, the authenticator and the
/// injected clock.
pub struct HttpContext {
    config: HttpConfig,
    authenticator: Arc<dyn Authenticator>,
    clock: Arc<dyn Clock>,
    session_cookie: String,
    idempotency: Option<IdempotencyState>,
    rate_limits: RateLimits,
    csrf_delegated: Vec<String>,
    route_timeouts: Vec<(String, std::time::Duration)>,
    route_body_limits: Vec<(String, usize)>,
    proxied: Option<ProxiedPaths>,
    #[cfg(feature = "testing")]
    panic_on_late_render: bool,
}

impl HttpContext {
    /// A context from its parts.
    #[must_use]
    pub fn new(
        config: HttpConfig,
        authenticator: Arc<dyn Authenticator>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let rate_limits = RateLimits::new(&config.rate_limits, LimiterClock::real());
        Self {
            config,
            authenticator,
            clock,
            session_cookie: SESSION_COOKIE.to_owned(),
            idempotency: None,
            rate_limits,
            csrf_delegated: Vec::new(),
            route_timeouts: Vec::new(),
            route_body_limits: Vec::new(),
            proxied: None,
            #[cfg(feature = "testing")]
            panic_on_late_render: false,
        }
    }

    /// Sets the name of the session cookie the authentication layer reads (default
    /// [`SESSION_COOKIE`], `__Host-wrapt_session`). Only this name and its pre-rename twins are read. It is
    /// not configuration: the composition root passes the identity module's value, which is
    /// `wrapt_session` only for a development `http://localhost` origin.
    #[must_use]
    pub fn with_session_cookie(mut self, name: impl Into<String>) -> Self {
        self.session_cookie = name.into();
        self
    }

    /// The session cookie name the authentication layer reads.
    #[must_use]
    pub fn session_cookie(&self) -> &str {
        &self.session_cookie
    }

    /// Turns the idempotency layer on: keys are stored in `api.idempotency` through `db`, and
    /// `guard` authorizes replays of responses that carry entity content (plan D10). Without a
    /// guard such replays are refused with `409 conflict`. Without this call the layer is a
    /// pass-through.
    #[must_use]
    pub fn with_idempotency(mut self, db: Db, guard: Option<Arc<dyn ReplayGuard>>) -> Self {
        self.idempotency = Some(IdempotencyState { db, guard });
        self
    }

    /// Delegates the CSRF check of the request paths under `prefixes` to their handlers.
    ///
    /// The authentication layer skips **only** its CSRF check (the `X-CSRF-Token`, `Origin` and
    /// JSON-body conditions of ADR-0009) for a path that equals a prefix or continues it at a
    /// segment boundary: with `/auth`, `/auth` and `/auth/logout` are delegated, `/authx` and
    /// `/api/v1/auth` are not. Authentication, the body limit, rate limits and idempotency are
    /// unchanged. It exists for the identity module's browser forms, whose handlers verify the
    /// origin and their own token. The path compared is the one the client sent, before any
    /// action rewrite.
    #[must_use]
    pub fn with_csrf_delegated<I, S>(mut self, prefixes: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.csrf_delegated = prefixes
            .into_iter()
            .map(|p| p.into().trim_end_matches('/').to_owned())
            .filter(|p| !p.is_empty())
            .collect();
        self
    }

    /// Sets a handler timeout for one path prefix, replacing `[http] handler_timeout_ms` there.
    ///
    /// Both the handler-timeout layer and the deadline of the [`Ctx`](crate::Ctx) extractor use
    /// it. A path matches a prefix when it equals it or continues it at a segment boundary
    /// (`/mcp` matches `/mcp` and `/mcp/x`, not `/mcpx`); the longest matching prefix wins. The
    /// path compared is the one the client sent. Every other route keeps the default.
    #[must_use]
    pub fn with_route_timeout(mut self, path_prefix: &str, timeout: std::time::Duration) -> Self {
        let prefix = path_prefix.trim_end_matches('/').to_owned();
        if !prefix.is_empty() {
            self.route_timeouts.retain(|(p, _)| *p != prefix);
            self.route_timeouts.push((prefix, timeout));
        }
        self
    }

    /// Sets the request body limit for one path prefix, replacing `[http] body_limit_bytes`
    /// there (the move protocol's part uploads, OV4f). A path matches a prefix when it equals it
    /// or continues it at a segment boundary; the longest matching prefix wins. The route's
    /// handler still bounds what it reads.
    #[must_use]
    pub fn with_route_body_limit(mut self, path_prefix: &str, limit: usize) -> Self {
        let prefix = path_prefix.trim_end_matches('/').to_owned();
        if !prefix.is_empty() {
            self.route_body_limits.retain(|(p, _)| *p != prefix);
            self.route_body_limits.push((prefix, limit));
        }
        self
    }

    /// Lets a listener with `trusted_proxy_hops = 0` take the forwarded client address from a
    /// proven proxy on exactly the paths in `proxied` (OV4g-P D4). Ignored when
    /// `trusted_proxy_hops` is set.
    #[must_use]
    pub fn with_proxied_paths(mut self, proxied: ProxiedPaths) -> Self {
        self.proxied = Some(proxied);
        self
    }

    /// The proxied-paths option, if set.
    pub(crate) fn proxied(&self) -> Option<&ProxiedPaths> {
        self.proxied.as_ref()
    }

    /// The body limit that applies to `path`.
    pub(crate) fn body_limit_for(&self, path: &str) -> usize {
        self.route_body_limits
            .iter()
            .filter(|(prefix, _)| {
                path.strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
            .max_by_key(|(prefix, _)| prefix.len())
            .map_or(self.config.body_limit_bytes, |(_, limit)| *limit)
    }

    /// The handler timeout that applies to `path`.
    pub(crate) fn handler_timeout_for(&self, path: &str) -> std::time::Duration {
        self.route_timeouts
            .iter()
            .filter(|(prefix, _)| {
                path.strip_prefix(prefix.as_str())
                    .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
            })
            .max_by_key(|(prefix, _)| prefix.len())
            .map_or_else(
                || std::time::Duration::from_millis(self.config.handler_timeout_ms),
                |(_, timeout)| *timeout,
            )
    }

    /// Whether `path` is under a prefix given to [`with_csrf_delegated`](Self::with_csrf_delegated).
    pub(crate) fn csrf_delegated(&self, path: &str) -> bool {
        self.csrf_delegated.iter().any(|prefix| {
            path.strip_prefix(prefix.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }

    /// Test-only: drives the rate-limit buckets with a fake `governor` clock, so a test advances
    /// time without sleeping. The daily write cap still reads the injected [`Clock`].
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn with_rate_limit_clock(mut self, clock: governor::clock::FakeRelativeClock) -> Self {
        self.rate_limits = RateLimits::new(&self.config.rate_limits, LimiterClock::Fake(clock));
        self
    }

    /// Charges one write of an agent against the limits of ADR-0004's table: a token of the
    /// agent-write bucket and one count of the daily per-grant write cap, as a write-class
    /// request would be, but without charging the "all calls" bucket again. The MCP gateway
    /// calls it for each write tool call, because `POST /mcp` itself is read-class. Any other
    /// principal is not charged and the call is `Ok`.
    ///
    /// # Errors
    /// [`RateRefusal`] with the seconds to wait when a bucket or the daily cap is exhausted.
    pub fn charge_agent_write(
        &self,
        who: &Authenticated,
        now: Timestamp,
    ) -> Result<(), RateRefusal> {
        self.rate_limits.charge_agent_write(who, now)
    }

    /// Charges one call of an `expensive` tool against the REST `expensive` class (ADR-0004: 5/s
    /// per principal, the bucket `GET /api/v1/search` uses), so REST and MCP share it. The
    /// gateway calls it for each call of a tool flagged `expensive`, because `POST /mcp` itself
    /// is not under an expensive prefix. Every principal kind is charged, as on the REST class.
    ///
    /// # Errors
    /// [`RateRefusal`] with the seconds to wait when the bucket is exhausted.
    pub fn charge_expensive(
        &self,
        who: &Authenticated,
        _now: Timestamp,
    ) -> Result<(), RateRefusal> {
        self.rate_limits.charge_expensive(who)
    }

    pub(crate) const fn rate_limits(&self) -> &RateLimits {
        &self.rate_limits
    }

    pub(crate) const fn idempotency(&self) -> Option<&IdempotencyState> {
        self.idempotency.as_ref()
    }

    /// Test-only switch: when on, the request-context layer panics instead of rendering a
    /// problem that no inner layer rendered, so a test proves nothing relies on that fallback.
    #[cfg(feature = "testing")]
    #[must_use]
    pub const fn panic_on_late_render(mut self, on: bool) -> Self {
        self.panic_on_late_render = on;
        self
    }

    /// The configuration.
    #[must_use]
    pub const fn config(&self) -> &HttpConfig {
        &self.config
    }

    /// The authenticator.
    #[must_use]
    pub fn authenticator(&self) -> &Arc<dyn Authenticator> {
        &self.authenticator
    }

    /// The injected clock.
    #[must_use]
    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }
}

impl std::fmt::Debug for HttpContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HttpContext")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

/// Who asked for what: set on every request by the request-context layer and an extractor for
/// every handler, authenticated or not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestInfo {
    /// The request id (`X-Request-Id`, or generated).
    pub request_id: RequestId,
    /// The correlation id; the request id until a workflow run overrides it.
    pub correlation_id: CorrelationId,
    /// The W3C trace id from a valid `traceparent`.
    pub trace_id: Option<String>,
    /// The `Harness-Client` header (at most 64 visible ASCII characters).
    pub client: Option<String>,
    /// The public route template, or [`UNMATCHED_OPERATION`] when no route matched; never a raw
    /// path, so it is safe in telemetry.
    pub operation: OperationPath,
    instance: String,
}

impl RequestInfo {
    /// Info for a request to `path` (no trace id, no client; the operation is [`UNMATCHED_OPERATION`] until a route matches).
    #[must_use]
    pub fn new(request_id: RequestId, path: impl Into<String>) -> Self {
        let instance = path.into();
        Self {
            request_id,
            correlation_id: CorrelationId::from(request_id),
            trace_id: None,
            client: None,
            operation: OperationPath(UNMATCHED_OPERATION.to_owned()),
            instance,
        }
    }

    /// The request path without the query string: a problem's `instance`.
    #[must_use]
    pub fn instance(&self) -> &str {
        &self.instance
    }

    /// What the rate limiter and the idempotency layer classify on: the public template, or for
    /// an unmatched request its raw path. Never log or record the result.
    pub(crate) fn classify_path(&self) -> &str {
        if self.operation.0 == UNMATCHED_OPERATION {
            &self.instance
        } else {
            &self.operation.0
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for RequestInfo {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        parts
            .extensions
            .get::<Self>()
            .cloned()
            .ok_or_else(|| ApiError::from_code(ErrorCode::Internal))
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name)?.to_str().ok()
}

/// `00-<32 hex>-<16 hex>-<2 hex>`, lowercase, neither id all zeros; returns the trace id.
fn parse_traceparent(value: &str) -> Option<String> {
    let mut parts = value.split('-');
    let (version, trace, parent, flags) =
        (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if parts.next().is_some() || version != "00" {
        return None;
    }
    let hex = |s: &str, len: usize| {
        s.len() == len && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    };
    let nonzero = |s: &str| s.bytes().any(|b| b != b'0');
    (hex(trace, 32) && hex(parent, 16) && hex(flags, 2) && nonzero(trace) && nonzero(parent))
        .then(|| trace.to_owned())
}

fn parse_client(value: &str) -> Option<String> {
    (!value.is_empty()
        && value.len() <= MAX_CLIENT_LEN
        && value.bytes().all(|b| (0x20..=0x7e).contains(&b)))
    .then(|| value.to_owned())
}

fn operation_path(req: &Request, shared: &Shared) -> OperationPath {
    match req.extensions().get::<MatchedPath>() {
        Some(matched) => OperationPath(
            shared
                .routes
                .public_template(matched.as_str())
                .unwrap_or_else(|| matched.as_str())
                .to_owned(),
        ),
        None => OperationPath(UNMATCHED_OPERATION.to_owned()),
    }
}

/// The path the client sent, before any rewrite.
pub(crate) fn request_path(req: &Request) -> &str {
    req.extensions()
        .get::<OriginalUri>()
        .map_or_else(|| req.uri().path(), |u| u.0.path())
}

/// The outermost layer: the request id, the span and the last-resort problem rendering.
pub(crate) async fn request_context(
    State(shared): State<Shared>,
    mut req: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let headers = req.headers();
    let request_id = header_str(headers, X_REQUEST_ID)
        .and_then(|v| v.parse::<RequestId>().ok())
        .unwrap_or_else(RequestId::new);
    let trace_id = header_str(headers, "traceparent").and_then(parse_traceparent);
    let client = header_str(headers, "harness-client").and_then(parse_client);
    let operation = operation_path(&req, &shared);
    let mut info = RequestInfo::new(request_id, request_path(&req));
    info.trace_id = trace_id;
    info.client = client;
    info.operation = operation;

    let span = tracing::info_span!(
        "http.request",
        method = %req.method(),
        operation = %info.operation,
        request_id = %request_id,
        trace_id = info.trace_id.as_deref(),
        client = info.client.as_deref(),
        status = tracing::field::Empty,
        latency_ms = tracing::field::Empty,
    );
    req.extensions_mut().insert(info.clone());
    req.extensions_mut().insert(shared.cx.clone());

    let mut response = next.run(req).instrument(span.clone()).await;

    if let Some(Pending(err)) = response.extensions_mut().remove::<Pending>() {
        #[cfg(feature = "testing")]
        assert!(
            !shared.cx.panic_on_late_render,
            "a problem reached the request-context layer unrendered: {err:?}"
        );
        response = span.in_scope(|| finish(response, err, &info));
    }
    if let Ok(value) = HeaderValue::from_str(&request_id.to_string()) {
        response.headers_mut().insert(X_REQUEST_ID, value);
    }
    span.record("status", response.status().as_u16());
    span.record(
        "latency_ms",
        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    );
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use rstest::rstest;

    #[rstest]
    #[case(
        "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01",
        Some("0af7651916cd43dd8448eb211c80319c")
    )]
    #[case(
        "00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-00",
        Some("0af7651916cd43dd8448eb211c80319c")
    )]
    #[case("01-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01", None)]
    #[case("00-00000000000000000000000000000000-b7ad6b7169203331-01", None)]
    #[case("00-0af7651916cd43dd8448eb211c80319c-0000000000000000-01", None)]
    #[case("00-0AF7651916CD43DD8448EB211C80319C-b7ad6b7169203331-01", None)]
    #[case("00-0af7651916cd43dd8448eb211c80319-b7ad6b7169203331-01", None)]
    #[case("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331", None)]
    #[case("00-0af7651916cd43dd8448eb211c80319c-b7ad6b7169203331-01-extra", None)]
    #[case("garbage", None)]
    fn traceparent(#[case] value: &str, #[case] expected: Option<&str>) {
        assert_eq!(parse_traceparent(value).as_deref(), expected);
    }

    #[test]
    fn client_is_visible_ascii_up_to_64() {
        assert_eq!(
            parse_client("wrapt-cli/1.2.0").as_deref(),
            Some("wrapt-cli/1.2.0")
        );
        assert!(parse_client(&"a".repeat(64)).is_some());
        assert!(parse_client(&"a".repeat(65)).is_none());
        assert!(parse_client("").is_none());
        assert!(parse_client("tab\there").is_none());
        assert!(parse_client("caf\u{e9}").is_none());
    }

    // --- the last-resort rendering and its test-only switch ---

    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::middleware::from_fn_with_state;
    use axum::routing::get;
    use tower::ServiceExt as _;
    use wrapt_core::time::SystemClock;

    use crate::config::HttpConfig;
    use crate::testing::StaticAuthenticator;

    /// A router with the request-context layer only: nothing renders a handler's error before it.
    fn bare(panic_on_late_render: bool) -> Router {
        async fn fail() -> ApiError {
            ApiError::from_code(ErrorCode::Forbidden)
        }
        let cx = Arc::new(
            HttpContext::new(
                HttpConfig::new("https://wrapt.example"),
                Arc::new(StaticAuthenticator::new()),
                Arc::new(SystemClock),
            )
            .panic_on_late_render(panic_on_late_render),
        );
        let shared = Shared {
            cx,
            routes: Arc::new(crate::router::RouteTable::new()),
        };
        Router::new()
            .route("/fail", get(fail))
            .layer(from_fn_with_state(shared, request_context))
    }

    fn request() -> Request<Body> {
        Request::builder().uri("/fail").body(Body::empty()).unwrap()
    }

    #[tokio::test]
    async fn the_last_resort_renders_an_unrendered_problem() {
        let res = bare(false).oneshot(request()).await.unwrap();
        assert_eq!(res.status(), StatusCode::FORBIDDEN);
        assert_eq!(res.headers()["content-type"], "application/problem+json");
        assert!(res.headers().contains_key(X_REQUEST_ID));
    }

    #[tokio::test]
    #[should_panic(expected = "reached the request-context layer unrendered")]
    async fn the_test_switch_makes_the_last_resort_panic() {
        let _ = bare(true).oneshot(request()).await;
    }
}
