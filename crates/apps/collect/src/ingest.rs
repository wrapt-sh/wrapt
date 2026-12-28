//! The ingestion routes (plan DT3 D5, D6, D13; ADR-0063 status codes):
//!
//! - `POST /v1/batch`: server SDKs; Basic auth with a server write key; waits for durability.
//! - `POST /v1/e` and `POST /_hx/e`: the browser tracker; the browser key is in the body; cookies
//!   are set per D10; CORS echoes an origin on the property's host list.
//! - `GET /_hx/s.js`, `/_hx/sx.js`: the tracker prefixed with the visitor's region policy;
//!   `/_hx/a.js`, `/_hx/f.js`, `/_hx/x.js`: served as built; `GET /_hx/policy`: the signed policy.
//!
//! [`edge_router`] serves the separate edge; [`installation_router`] the server of an installation,
//! which sites reach through their own host ([`crate::way`], ADR-0133 section 3).

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{ConnectInfo, Request, State};
use axum::http::header::{
    ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS, ACCESS_CONTROL_ALLOW_METHODS,
    ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_MAX_AGE, AUTHORIZATION, CACHE_CONTROL,
    CONTENT_LENGTH, CONTENT_TYPE, COOKIE, ORIGIN, RETRY_AFTER, SET_COOKIE, USER_AGENT, VARY,
};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, post};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::{BodyExt as _, LengthLimitError, Limited};
use sha2::{Digest as _, Sha256};
use wrapt_analytics_api::{CollectSnapshot, PropertyKind, SnapshotProperty};

use crate::batch::{BrowserAdmission, Ingestor, OVERLOAD_RETRY_AFTER_SECS, Rows, ServerAck};
use crate::clock::Clock;
use crate::config::{CollectConfig, ScriptsConfig};
use crate::cookies::{RequestCookies, new_uuid_v7};
use crate::enrich::url::find_host;
use crate::enrich::{Whereabouts, country_code, region_code};
use crate::http::{Readiness, router as health_router};
use crate::pipeline::{Endpoint, Outcome, Pipeline, RequestContext};
use crate::policy::PolicySigner;
use crate::snapshot::SnapshotHandle;
use crate::way::{self, Visitor, Way};
use crate::wire::{self, BodyError, MAX_BROWSER_REQUEST_BYTES, MAX_SERVER_REQUEST_BYTES};

/// `Retry-After` of a request refused because the snapshot or a sink is not available, seconds.
const UNAVAILABLE_RETRY_AFTER_SECS: u32 = 5;
/// How long the scripts and the policy may be cached, seconds.
const CACHE_SECS: u32 = 300;
const JS_TYPE: &str = "text/javascript; charset=utf-8";

/// How the routes read requests (from `[collect]`).
#[derive(Debug, Clone)]
pub struct HttpSettings {
    /// The CDN's country header.
    pub country_header: String,
    /// The CDN's region header.
    pub region_header: String,
    /// The edge is only reachable through the CDN, so its country headers are trusted.
    pub trust_country_header: bool,
    /// `X-Forwarded-Host` is trusted to name the site's host (a proxy sits in front).
    pub trust_forwarded_host: bool,
    /// Where the collector stands: how it learns the site, the visitor and the country.
    pub way: Way,
}

impl HttpSettings {
    /// Inside the server of an installation, behind `own_proxies` proxies of its own: no header
    /// names the country.
    #[must_use]
    pub fn installation(own_proxies: u8) -> Self {
        Self {
            country_header: String::new(),
            region_header: String::new(),
            trust_country_header: false,
            trust_forwarded_host: false,
            way: Way::Installation { own_proxies },
        }
    }
}

impl From<&CollectConfig> for HttpSettings {
    fn from(c: &CollectConfig) -> Self {
        Self {
            country_header: c.country_header.clone(),
            region_header: c.region_header.clone(),
            trust_country_header: c.trust_country_header,
            trust_forwarded_host: c.trusted_proxy_hops > 0,
            way: Way::Edge,
        }
    }
}

/// The built tracker files, read once at startup.
#[derive(Debug, Default, Clone)]
pub struct ScriptFiles {
    files: std::collections::HashMap<&'static str, Bytes>,
}

impl ScriptFiles {
    /// Reads `s.js`, `a.js` and `f.js` from `cfg.dir` and `sx.js` and `x.js` from
    /// `cfg.flags_dir`; a missing file is a warning and a 404 later.
    #[must_use]
    pub fn load(cfg: &ScriptsConfig) -> Self {
        let mut files = std::collections::HashMap::new();
        for (dir, names) in [
            (&cfg.dir, ["s.js", "a.js", "f.js"].as_slice()),
            (&cfg.flags_dir, ["sx.js", "x.js"].as_slice()),
        ] {
            for name in names {
                match std::fs::read(dir.join(name)) {
                    Ok(bytes) => {
                        files.insert(*name, Bytes::from(bytes));
                    }
                    Err(_) => tracing::warn!(
                        file = *name,
                        dir = %dir.display(),
                        "a tracker file is missing: its route answers 404"
                    ),
                }
            }
        }
        Self { files }
    }

    /// The file `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&Bytes> {
        self.files.get(name)
    }
}

/// Everything the routes share. Cheap to clone.
#[derive(Clone)]
pub struct EdgeState {
    /// Set once the first snapshot has loaded.
    pub readiness: Readiness,
    /// The current configuration snapshot.
    pub snapshot: SnapshotHandle,
    /// Parsing, enrichment, consent and identity.
    pub pipeline: Arc<Pipeline>,
    /// Batching and the sinks.
    pub ingestor: Arc<Ingestor>,
    /// The edge's clock.
    pub clock: Clock,
    /// Header names and trust.
    pub settings: Arc<HttpSettings>,
    /// The policy signer; `None` answers 503 on `/_hx/policy`.
    pub policy: Option<Arc<PolicySigner>>,
    /// The built tracker files.
    pub scripts: Arc<ScriptFiles>,
}

impl std::fmt::Debug for EdgeState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EdgeState").finish_non_exhaustive()
    }
}

/// The edge's whole router: the health routes and the ingestion routes.
pub fn edge_router(state: EdgeState) -> Router {
    let health = health_router(state.readiness.clone());
    let ingest = Router::new()
        .route("/v1/batch", post(server_batch))
        .route("/v1/e", post(browser_events).options(browser_preflight))
        .route("/_hx/e", post(browser_events).options(browser_preflight))
        .route("/_hx/s.js", get(script_s))
        .route("/_hx/sx.js", get(script_sx))
        .route("/_hx/a.js", get(script_a))
        .route("/_hx/f.js", get(script_f))
        .route("/_hx/x.js", get(script_x))
        .route("/_hx/policy", get(policy_route))
        .with_state(state);
    health.merge(ingest)
}

/// The routes the server of an installation serves next to its own (ADR-0133 section 3). Whatever
/// else begins with `/_hx/` is answered 404 here, so the web app never answers for it.
pub fn installation_router(state: EdgeState) -> Router {
    Router::new()
        .route("/v1/batch", post(server_batch))
        .route("/_hx/e", post(browser_events).options(browser_preflight))
        .route("/_hx/s.js", get(script_s))
        .route("/_hx/sx.js", get(script_sx))
        .route("/_hx/a.js", get(script_a))
        .route("/_hx/f.js", get(script_f))
        .route("/_hx/x.js", get(script_x))
        .route("/_hx/policy", get(policy_route))
        .route("/_hx/{*other}", any(nothing_here))
        .with_state(state)
}

/// The same paths while the server does not collect: 404.
pub fn closed_router() -> Router {
    Router::new()
        .route("/v1/batch", any(nothing_here))
        .route("/_hx/{*other}", any(nothing_here))
}

async fn nothing_here() -> Response {
    error(StatusCode::NOT_FOUND, "not found")
}

// ---------------------------------------------------------------------------------------------
// Small helpers

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

fn json_response(status: StatusCode, body: &serde_json::Value) -> Response {
    let mut response = (status, body.to_string()).into_response();
    response
        .headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn error(status: StatusCode, message: &str) -> Response {
    json_response(status, &serde_json::json!({"error": message}))
}

fn with_retry_after(mut response: Response, secs: u32) -> Response {
    response
        .headers_mut()
        .insert(RETRY_AFTER, HeaderValue::from(secs));
    response
}

fn not_ready() -> Response {
    with_retry_after(
        error(StatusCode::SERVICE_UNAVAILABLE, "the edge is not ready"),
        UNAVAILABLE_RETRY_AFTER_SECS,
    )
}

fn socket_ip(req: &Request) -> Option<IpAddr> {
    req.extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|c| c.0.ip())
}

/// The visitor's address as the way in names it.
fn visitor(state: &EdgeState, headers: &HeaderMap, socket: Option<IpAddr>) -> Visitor {
    match state.settings.way {
        Way::Edge => Visitor {
            ip: state
                .pipeline
                .enricher()
                .client_ip(socket, header(headers, "x-forwarded-for")),
            hint: None,
        },
        Way::Installation { own_proxies } => way::visitor(headers, own_proxies),
    }
}

/// What the request says about where its visitor is. No header names the country to an
/// installation: anybody could send it.
fn whereabouts<'a>(
    state: &EdgeState,
    headers: &'a HeaderMap,
    socket: Option<IpAddr>,
) -> Whereabouts<'a> {
    let Visitor { ip, hint } = visitor(state, headers, socket);
    let from_cdn = |name: &str| {
        (state.settings.way == Way::Edge)
            .then(|| header(headers, name))
            .flatten()
    };
    Whereabouts {
        ip,
        hint,
        country_header: from_cdn(&state.settings.country_header),
        region_header: from_cdn(&state.settings.region_header),
    }
}

fn sha256_hex(text: &str) -> String {
    use std::fmt::Write as _;
    Sha256::digest(text.as_bytes())
        .iter()
        .fold(String::with_capacity(64), |mut out, b| {
            let _ = write!(out, "{b:02x}");
            out
        })
}

/// Reads a body of at most `limit` bytes.
#[allow(clippy::result_large_err)]
async fn read_body(headers: &HeaderMap, body: Body, limit: usize) -> Result<Bytes, Response> {
    let declared = header(headers, CONTENT_LENGTH.as_str()).and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|n| n > limit) {
        return Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request body too large",
        ));
    }
    match Limited::new(body, limit).collect().await {
        Ok(collected) => Ok(collected.to_bytes()),
        Err(e) if e.downcast_ref::<LengthLimitError>().is_some() => Err(error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "request body too large",
        )),
        Err(_) => Err(error(
            StatusCode::BAD_REQUEST,
            "the request body could not be read",
        )),
    }
}

fn body_error(e: &BodyError) -> Response {
    match e {
        BodyError::TooLarge | BodyError::TooManyMessages => {
            error(StatusCode::PAYLOAD_TOO_LARGE, &e.to_string())
        }
        BodyError::Malformed(_) => error(StatusCode::BAD_REQUEST, "malformed request body"),
    }
}

fn peak_rate(snapshot: &CollectSnapshot, property_id: u16) -> f64 {
    snapshot
        .peak_rates
        .iter()
        .find(|p| p.property_id == property_id)
        .map_or(0.0, |p| p.events_per_second)
}

fn too_many_requests(secs: u32) -> Response {
    with_retry_after(
        error(StatusCode::TOO_MANY_REQUESTS, "too many requests"),
        secs,
    )
}

fn accept_body(outcome: &Outcome) -> serde_json::Value {
    serde_json::json!({
        "accepted": outcome.accepted(),
        "rejected": outcome.rejected.iter().map(|r| serde_json::json!({
            "index": r.index,
            "messageId": r.message_id,
            "reason": r.reason.as_str(),
        })).collect::<Vec<_>>(),
    })
}

fn parse_sent_at(sent_at: Option<&str>) -> Option<jiff::Timestamp> {
    sent_at.and_then(|s| s.parse().ok())
}

// ---------------------------------------------------------------------------------------------
// POST /v1/batch

/// The key of `Authorization: Basic base64(key:)` (the Segment convention).
fn basic_key(headers: &HeaderMap) -> Option<String> {
    let value = header(headers, AUTHORIZATION.as_str())?;
    let (scheme, encoded) = value.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("basic") {
        return None;
    }
    let decoded = STANDARD.decode(encoded.trim()).ok()?;
    let text = String::from_utf8(decoded).ok()?;
    let key = text.split_once(':').map_or(text.as_str(), |(user, _)| user);
    (!key.is_empty()).then(|| key.to_owned())
}

fn property_by_write_key<'a>(
    snapshot: &'a CollectSnapshot,
    hash: &str,
) -> Option<&'a SnapshotProperty> {
    snapshot.properties.iter().find(|p| {
        p.write_key_hashes
            .iter()
            .any(|h| h.eq_ignore_ascii_case(hash))
    })
}

async fn server_batch(State(state): State<EdgeState>, req: Request) -> Response {
    let Some(snapshot) = state
        .snapshot
        .current()
        .filter(|_| state.readiness.is_ready())
    else {
        return not_ready();
    };
    let headers = req.headers().clone();
    let socket = socket_ip(&req);
    let Some(key) = basic_key(&headers) else {
        return error(StatusCode::UNAUTHORIZED, "a server write key is required");
    };
    let key_hash = sha256_hex(&key);
    let Some(property) = property_by_write_key(&snapshot, &key_hash) else {
        return error(StatusCode::UNAUTHORIZED, "unknown write key");
    };
    let bytes = match read_body(&headers, req.into_body(), MAX_SERVER_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let body = match wire::parse_server_body(&bytes) {
        Ok(b) => b,
        Err(e) => return body_error(&e),
    };
    let events = u32::try_from(body.batch.len()).unwrap_or(u32::MAX);
    if !state.ingestor.check_rate(
        &format!("s:{key_hash}"),
        peak_rate(&snapshot, property.id),
        events,
    ) {
        state.ingestor.stats().record_rate_limited(property.id);
        return too_many_requests(OVERLOAD_RETRY_AFTER_SECS);
    }
    let now = state.clock.now();
    let cookies = RequestCookies::default();
    let ctx = RequestContext {
        endpoint: Endpoint::Server,
        property,
        snapshot: &snapshot,
        client_ip: visitor(&state, &headers, socket).ip,
        hint_ip: None,
        user_agent: header(&headers, USER_AGENT.as_str()).unwrap_or(""),
        cookies: &cookies,
        country_header: None,
        region_header: None,
        received_at: now,
        sent_at: parse_sent_at(body.sent_at.as_deref()),
        batch_id: new_uuid_v7(now),
    };
    let mut outcome = state.pipeline.process(&ctx, body.batch);
    state.ingestor.stats().record_outcome(property.id, &outcome);
    let answer = accept_body(&outcome);
    let rows = Rows::from_outcome(&mut outcome);
    match state.ingestor.submit_server(rows).await {
        ServerAck::Durable => json_response(StatusCode::OK, &answer),
        ServerAck::Unavailable => with_retry_after(
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "the rows are not durable yet",
            ),
            UNAVAILABLE_RETRY_AFTER_SECS,
        ),
        ServerAck::Overloaded { retry_after_secs } => {
            state.ingestor.stats().record_rate_limited(property.id);
            too_many_requests(retry_after_secs)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// POST /v1/e and /_hx/e

fn property_by_browser_key<'a>(
    snapshot: &'a CollectSnapshot,
    key: &str,
    now: jiff::Timestamp,
) -> Option<&'a SnapshotProperty> {
    snapshot.properties.iter().find(|p| {
        p.browser_keys
            .iter()
            .any(|k| k.key == key && k.expires_at.is_none_or(|e| e.as_jiff() > now))
    })
}

fn origin_host(origin: &str) -> Option<String> {
    url::Url::parse(origin)
        .ok()
        .and_then(|u| u.host_str().map(str::to_owned))
}

fn origin_allowed(property: &SnapshotProperty, origin: &str) -> bool {
    origin_host(origin).is_some_and(|host| find_host(&property.hosts, &host).is_some())
}

fn add_cors(response: &mut Response, origin: &str) {
    if let Ok(value) = HeaderValue::from_str(origin) {
        let headers = response.headers_mut();
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, value);
        headers.insert(
            ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        headers.append(VARY, HeaderValue::from_static("Origin"));
    }
}

async fn browser_preflight(State(state): State<EdgeState>, req: Request) -> Response {
    let mut response = StatusCode::NO_CONTENT.into_response();
    let origin = header(req.headers(), ORIGIN.as_str());
    if let (Some(origin), Some(snapshot)) = (origin, state.snapshot.current())
        && snapshot
            .properties
            .iter()
            .any(|p| origin_allowed(p, origin))
    {
        add_cors(&mut response, origin);
        let headers = response.headers_mut();
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("POST, OPTIONS"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("content-type"),
        );
        headers.insert(ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("600"));
    }
    response
}

async fn browser_events(State(state): State<EdgeState>, req: Request) -> Response {
    let Some(snapshot) = state
        .snapshot
        .current()
        .filter(|_| state.readiness.is_ready())
    else {
        return not_ready();
    };
    let origin = header(req.headers(), ORIGIN.as_str()).map(str::to_owned);
    let (mut response, property_id) = browser_inner(&state, &snapshot, req).await;
    if let (Some(origin), Some(id)) = (origin, property_id)
        && snapshot
            .properties
            .iter()
            .find(|p| p.id == id)
            .is_some_and(|p| origin_allowed(p, &origin))
    {
        add_cors(&mut response, &origin);
    }
    response
}

/// The response and the property the key resolved to (for the CORS echo).
async fn browser_inner(
    state: &EdgeState,
    snapshot: &CollectSnapshot,
    req: Request,
) -> (Response, Option<u16>) {
    let headers = req.headers().clone();
    let socket = socket_ip(&req);
    let bytes = match read_body(&headers, req.into_body(), MAX_BROWSER_REQUEST_BYTES).await {
        Ok(b) => b,
        Err(r) => return (r, None),
    };
    let body = match wire::parse_browser_body(&bytes) {
        Ok(b) => b,
        Err(e) => return (body_error(&e), None),
    };
    let now = state.clock.now();
    let Some(property) = property_by_browser_key(snapshot, &body.write_key, now) else {
        return (error(StatusCode::UNAUTHORIZED, "unknown browser key"), None);
    };
    let id = Some(property.id);
    let events = u32::try_from(body.batch.len()).unwrap_or(u32::MAX);
    if !state.ingestor.check_rate(
        &format!("b:{}", body.write_key),
        peak_rate(snapshot, property.id),
        events,
    ) {
        state.ingestor.stats().record_rate_limited(property.id);
        return (too_many_requests(OVERLOAD_RETRY_AFTER_SECS), id);
    }
    let cookies = RequestCookies::parse(header(&headers, COOKIE.as_str()).unwrap_or(""));
    let from = whereabouts(state, &headers, socket);
    let ctx = RequestContext {
        endpoint: Endpoint::Browser,
        property,
        snapshot,
        client_ip: from.ip,
        hint_ip: from.hint,
        user_agent: header(&headers, USER_AGENT.as_str()).unwrap_or(""),
        cookies: &cookies,
        country_header: from.country_header,
        region_header: from.region_header,
        received_at: now,
        sent_at: parse_sent_at(body.sent_at.as_deref()),
        batch_id: new_uuid_v7(now),
    };
    let mut outcome = state.pipeline.process(&ctx, body.batch);
    state.ingestor.stats().record_outcome(property.id, &outcome);
    let answer = accept_body(&outcome);
    let set_cookies: Vec<String> = [outcome.set_id.as_ref(), outcome.set_sid.as_ref()]
        .into_iter()
        .flatten()
        .map(crate::cookies::SetCookie::header_value)
        .collect();
    let rows = Rows::from_outcome(&mut outcome);
    // A beacon cannot retry: a full queue drops the rows (counted) and still answers 202.
    let _admission: BrowserAdmission = state.ingestor.submit_browser(rows);
    let mut response = json_response(StatusCode::ACCEPTED, &answer);
    for cookie in set_cookies {
        if let Ok(value) = HeaderValue::from_str(&cookie) {
            response.headers_mut().append(SET_COOKIE, value);
        }
    }
    (response, id)
}

// ---------------------------------------------------------------------------------------------
// Scripts and the policy

/// The property a `/_hx/*` GET belongs to, by the page host.
fn property_by_host<'a>(
    state: &EdgeState,
    snapshot: &'a CollectSnapshot,
    headers: &HeaderMap,
) -> Option<&'a SnapshotProperty> {
    let raw = match state.settings.way {
        Way::Installation { .. } => way::site_host(headers)?,
        Way::Edge => {
            let forwarded = state
                .settings
                .trust_forwarded_host
                .then(|| header(headers, "x-forwarded-host"))
                .flatten()
                .and_then(|h| h.split(',').next());
            forwarded.or_else(|| header(headers, "host"))?.trim()
        }
    };
    let host = raw.rsplit_once(':').map_or(raw, |(h, port)| {
        if port.bytes().all(|b| b.is_ascii_digit()) {
            h
        } else {
            raw
        }
    });
    snapshot
        .properties
        .iter()
        .filter(|p| p.kind != PropertyKind::Server)
        .find(|p| find_host(&p.hosts, host).is_some())
}

fn static_script(state: &EdgeState, name: &str) -> Response {
    let Some(file) = state.scripts.get(name) else {
        return error(StatusCode::NOT_FOUND, "not found");
    };
    script_response(file.clone(), &format!("public, max-age={CACHE_SECS}"), &[])
}

fn script_response(body: impl Into<Body>, cache_control: &str, vary: &[&str]) -> Response {
    let mut response = Response::new(body.into());
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(JS_TYPE));
    if let Ok(value) = HeaderValue::from_str(cache_control) {
        headers.insert(CACHE_CONTROL, value);
    }
    if !vary.is_empty()
        && let Ok(value) = HeaderValue::from_str(&vary.join(", "))
    {
        headers.insert(VARY, value);
    }
    response
}

async fn script_a(State(state): State<EdgeState>) -> Response {
    static_script(&state, "a.js")
}

async fn script_f(State(state): State<EdgeState>) -> Response {
    static_script(&state, "f.js")
}

async fn script_x(State(state): State<EdgeState>) -> Response {
    static_script(&state, "x.js")
}

async fn script_s(State(state): State<EdgeState>, req: Request) -> Response {
    region_script(&state, &req, "s.js")
}

async fn script_sx(State(state): State<EdgeState>, req: Request) -> Response {
    region_script(&state, &req, "sx.js")
}

/// `s.js` or `sx.js` with the visitor's region policy in front. A shared cache may keep the
/// answer only when every input that chose the mode is a header the response varies on (review
/// M8): the trusted country header, plus the trusted region header when the policy has
/// subdivision entries for that country. A GeoIP fallback or an untrusted header makes it
/// `private`.
fn region_script(state: &EdgeState, req: &Request, name: &str) -> Response {
    let Some(snapshot) = state
        .snapshot
        .current()
        .filter(|_| state.readiness.is_ready())
    else {
        return not_ready();
    };
    let headers = req.headers();
    let Some(file) = state.scripts.get(name) else {
        return error(StatusCode::NOT_FOUND, "not found");
    };
    let Some(property) = property_by_host(state, &snapshot, headers) else {
        return error(StatusCode::NOT_FOUND, "unknown host");
    };
    let settings = &state.settings;
    let from = whereabouts(state, headers, socket_ip(req));
    let policy = &property.consent_policy;
    let (_, region) = state.pipeline.enricher().region(policy, &from);
    let mut body = format!(
        "self.__hxp={{\"mode\":\"{}\",\"version\":{}}};\n",
        region.mode.as_str(),
        policy.version
    )
    .into_bytes();
    body.extend_from_slice(file);

    let trusted_country = settings
        .trust_country_header
        .then(|| country_code(from.country_header))
        .flatten();
    // Which headers decided the mode: `None` means a header-independent answer is impossible.
    let vary: Option<Vec<&str>> = trusted_country.and_then(|country| {
        let prefix = format!("{country}-");
        if !policy.modes.keys().any(|k| k.starts_with(&prefix)) {
            Some(vec![settings.country_header.as_str()])
        } else if region_code(from.region_header).is_some() {
            Some(vec![
                settings.country_header.as_str(),
                settings.region_header.as_str(),
            ])
        } else {
            None
        }
    });
    let mut response = match vary {
        Some(vary) => script_response(body, &format!("public, max-age={CACHE_SECS}"), &vary),
        None => script_response(body, &format!("private, max-age={CACHE_SECS}"), &[]),
    };
    keep_out_of_caches(state, &mut response);
    response
}

/// An answer that depends on the site or the visitor: on an installation it passes through the
/// CDN of the site, which may ignore `private` and does not know what the answer depends on.
fn keep_out_of_caches(state: &EdgeState, response: &mut Response) {
    if state.settings.way != Way::Edge {
        for name in ["cdn-cache-control", "surrogate-control"] {
            response
                .headers_mut()
                .insert(name, HeaderValue::from_static("no-store"));
        }
    }
}

async fn policy_route(State(state): State<EdgeState>, req: Request) -> Response {
    let Some(signer) = &state.policy else {
        return with_retry_after(
            error(
                StatusCode::SERVICE_UNAVAILABLE,
                "no policy signing key is configured",
            ),
            60,
        );
    };
    let Some(snapshot) = state
        .snapshot
        .current()
        .filter(|_| state.readiness.is_ready())
    else {
        return not_ready();
    };
    let Some(property) = property_by_host(&state, &snapshot, req.headers()) else {
        return error(StatusCode::NOT_FOUND, "unknown host");
    };
    let token = signer.token(property.id, &property.consent_policy, state.clock.now());
    let mut response = Response::new(Body::from(token));
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/jose"));
    headers.insert(
        CACHE_CONTROL,
        // The forwarded host selects the property, and a shared cache may not know that.
        HeaderValue::from_str(&format!("private, max-age={CACHE_SECS}"))
            .unwrap_or_else(|_| HeaderValue::from_static("no-store")),
    );
    headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    keep_out_of_caches(&state, &mut response);
    response
}
