//! A Google on loopback for tests (feature `fake`, SV3b D15): the authorization, token,
//! revocation and `userinfo` endpoints and the slice of the Calendar API the connector uses,
//! served from the fictional fixtures in `tests/fixtures/calendar.json`.
//!
//! It keeps no real secrets: tokens are made-up strings, the request log never holds the
//! `Authorization` header (only whether one was sent), and everything lives in memory.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::SignedDuration;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use wrapt_core::time::Timestamp;

use wrapt_integrations_api::dto::GMAIL_SEND_SCOPE;

use crate::oauth::{CALENDAR_SCOPE, DRIVE_MEET_SCOPE, MEET_SCOPE};

mod gmail;
mod meet;
pub use gmail::{GmailFailure, SentMessage};
pub use meet::{MeetRecordingSeed, generated_media};

const CLIENT_ID: &str = "fake-client-id.example";
const CLIENT_SECRET: &str = "fake-client-secret-example";
const EVENTS_PATH: &str = "/calendar/v3/calendars/primary/events";
const FIXTURES: &str = include_str!("../tests/fixtures/calendar.json");

/// The fictional calendar the fake serves.
#[derive(Debug, Clone)]
pub struct Fixtures {
    now: jiff::Timestamp,
    sub: String,
    email: String,
    email_verified: bool,
    hd: Option<String>,
    events: Vec<Value>,
    meet: Value,
}

impl Fixtures {
    /// The fixtures of `tests/fixtures/calendar.json`: one account, about fifteen events around
    /// the fixed "now" of 2026-11-02T09:00:00Z.
    ///
    /// # Panics
    /// Never: the file is checked by this crate's tests.
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn calendar() -> Self {
        Self::from_json(FIXTURES).expect("the bundled fixtures parse")
    }

    /// Fixtures from JSON: `{"now", "account": {"sub", "email", "email_verified", "hd"?},
    /// "events": [...]}`.
    ///
    /// # Errors
    /// A short reason when the document does not have that shape.
    pub fn from_json(text: &str) -> Result<Self, String> {
        let doc: Value = serde_json::from_str(text).map_err(|e| e.to_string())?;
        let text_of = |pointer: &str| -> Result<String, String> {
            doc.pointer(pointer)
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| format!("missing {pointer}"))
        };
        Ok(Self {
            now: text_of("/now")?.parse().map_err(|e| format!("now: {e}"))?,
            sub: text_of("/account/sub")?,
            email: text_of("/account/email")?,
            email_verified: doc
                .pointer("/account/email_verified")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            hd: doc
                .pointer("/account/hd")
                .and_then(Value::as_str)
                .map(str::to_owned),
            events: doc
                .get("events")
                .and_then(Value::as_array)
                .cloned()
                .ok_or("missing events")?,
            meet: doc.get("meet").cloned().unwrap_or(Value::Null),
        })
    }

    /// The events as Google would send them.
    #[must_use]
    pub fn events(&self) -> Vec<Value> {
        self.events.clone()
    }

    /// The fixed "now" of the fixtures.
    #[must_use]
    pub fn now(&self) -> Timestamp {
        Timestamp::from_jiff(self.now)
    }

    /// The account's stable id.
    #[must_use]
    pub fn sub(&self) -> &str {
        &self.sub
    }

    /// The account's email address.
    #[must_use]
    pub fn email(&self) -> &str {
        &self.email
    }
}

/// One call the fake received. The bearer token is never kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RequestRecord {
    /// The method.
    pub method: String,
    /// The path.
    pub path: String,
    /// The raw query string.
    pub query: String,
    /// Whether an `Authorization` header was sent.
    pub authorized: bool,
}

impl RequestRecord {
    /// The query as pairs.
    #[must_use]
    pub fn query_pairs(&self) -> BTreeMap<String, String> {
        url::form_urlencoded::parse(self.query.as_bytes())
            .into_owned()
            .collect()
    }
}

/// One authorization request the fake received.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizeRecord {
    /// `client_id`.
    pub client_id: String,
    /// `redirect_uri`.
    pub redirect_uri: String,
    /// `scope`, as sent.
    pub scope: String,
    /// `state`.
    pub state: String,
    /// `code_challenge`.
    pub code_challenge: String,
    /// `code_challenge_method`.
    pub code_challenge_method: String,
    /// `access_type`.
    pub access_type: Option<String>,
    /// `prompt`.
    pub prompt: Option<String>,
    /// `include_granted_scopes`.
    pub include_granted_scopes: Option<String>,
}

struct Event {
    value: Value,
    changed: u64,
}

struct RefreshInfo {
    calendar: bool,
    meet: bool,
    gmail: bool,
    scopes: Vec<String>,
    revoked: bool,
}

struct AccessInfo {
    refresh: String,
    valid: bool,
}

struct CodeInfo {
    redirect_uri: String,
    challenge: String,
    scopes: Vec<String>,
    calendar: bool,
}

struct State_ {
    now: jiff::Timestamp,
    account: Fixtures,
    events: Vec<Event>,
    seq: u64,
    epoch: u64,
    counter: u64,
    access: HashMap<String, AccessInfo>,
    refresh: HashMap<String, RefreshInfo>,
    codes: HashMap<String, CodeInfo>,
    allowed_redirects: Vec<String>,
    calendar_revoked: bool,
    deny_consent: bool,
    deny_calendar_scope: bool,
    meet: meet::MeetState,
    gmail: gmail::GmailState,
    rotate_refresh: bool,
    rate_limit_left: u32,
    fail: VecDeque<u16>,
    fail_watch: VecDeque<u16>,
    fail_userinfo: VecDeque<u16>,
    fail_window: VecDeque<u16>,
    requests: Vec<RequestRecord>,
    authorizations: Vec<AuthorizeRecord>,
    watches: Vec<Value>,
    stopped: Vec<Value>,
    revoked: Vec<String>,
}

struct Shared {
    state: Mutex<State_>,
}

/// A Google on `127.0.0.1` with an ephemeral port. Dropping it stops the server.
pub struct FakeGoogle {
    shared: Arc<Shared>,
    base: Url,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeGoogle {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl std::fmt::Debug for FakeGoogle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeGoogle")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

impl FakeGoogle {
    /// Starts the server with `fixtures`.
    ///
    /// # Panics
    /// When no loopback port can be bound.
    #[allow(clippy::expect_used)]
    pub async fn start(fixtures: Fixtures) -> Self {
        let events: Vec<Event> = fixtures
            .events
            .iter()
            .enumerate()
            .map(|(i, value)| Event {
                value: value.clone(),
                changed: i as u64 + 1,
            })
            .collect();
        let seq = events.len() as u64;
        let meet_fixture = fixtures.meet.clone();
        let shared = Arc::new(Shared {
            state: Mutex::new(State_ {
                now: fixtures.now,
                account: fixtures,
                events,
                seq,
                epoch: 1,
                counter: 0,
                access: HashMap::new(),
                refresh: HashMap::new(),
                codes: HashMap::new(),
                allowed_redirects: Vec::new(),
                calendar_revoked: false,
                deny_consent: false,
                deny_calendar_scope: false,
                meet: meet::MeetState::default(),
                gmail: gmail::GmailState::default(),
                rotate_refresh: false,
                rate_limit_left: 0,
                fail: VecDeque::new(),
                fail_watch: VecDeque::new(),
                fail_userinfo: VecDeque::new(),
                fail_window: VecDeque::new(),
                requests: Vec::new(),
                authorizations: Vec::new(),
                watches: Vec::new(),
                stopped: Vec::new(),
                revoked: Vec::new(),
            }),
        });
        shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .meet
            .load(&meet_fixture);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind a loopback port");
        let addr: SocketAddr = listener.local_addr().expect("local address");
        let app = Router::new().fallback(handle).with_state(shared.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        let base = Url::parse(&format!("http://{addr}/")).expect("a URL");
        Self { shared, base, task }
    }

    fn state(&self) -> MutexGuard<'_, State_> {
        self.shared
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn at(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        url.set_path(path);
        url
    }

    /// `http://127.0.0.1:<port>/`.
    #[must_use]
    pub fn base_url(&self) -> Url {
        self.base.clone()
    }

    /// The Calendar API base to put in `GoogleSettings::api_base_url`.
    #[must_use]
    pub fn api_base_url(&self) -> Url {
        self.base.clone()
    }

    /// The authorization endpoint.
    #[must_use]
    pub fn auth_url(&self) -> Url {
        self.at("/o/oauth2/v2/auth")
    }

    /// The token endpoint.
    #[must_use]
    pub fn token_url(&self) -> Url {
        self.at("/token")
    }

    /// The revocation endpoint.
    #[must_use]
    pub fn revoke_url(&self) -> Url {
        self.at("/revoke")
    }

    /// The `userinfo` endpoint.
    #[must_use]
    pub fn userinfo_url(&self) -> Url {
        self.at("/v1/userinfo")
    }

    /// The OAuth client id the fake accepts.
    #[must_use]
    pub fn client_id(&self) -> &'static str {
        CLIENT_ID
    }

    /// The OAuth client secret the fake accepts.
    #[must_use]
    pub fn client_secret(&self) -> &'static str {
        CLIENT_SECRET
    }

    /// Settings that point a connector at this fake (no push base).
    #[must_use]
    pub fn settings(&self) -> crate::GoogleSettings {
        let mut settings =
            crate::GoogleSettings::new(CLIENT_ID, secrecy::SecretString::from(CLIENT_SECRET));
        settings.api_base_url = self.api_base_url();
        settings.meet_base_url = self.base_url();
        settings.drive_base_url = self.base_url();
        settings.auth_url = self.auth_url();
        settings.token_url = self.token_url();
        settings.revoke_url = self.revoke_url();
        settings.userinfo_url = self.userinfo_url();
        settings
    }

    /// The account's `sub`.
    #[must_use]
    pub fn account_sub(&self) -> String {
        self.state().account.sub.clone()
    }

    /// From now on the consent and `userinfo` belong to another Google account.
    pub fn switch_account(&self, sub: &str, email: &str) {
        let mut st = self.state();
        sub.clone_into(&mut st.account.sub);
        email.clone_into(&mut st.account.email);
    }

    /// The account's email address.
    #[must_use]
    pub fn account_email(&self) -> String {
        self.state().account.email.clone()
    }

    /// A valid access token with every scope, as if consent had been given.
    #[must_use]
    pub fn issue_access_token(&self) -> String {
        let mut st = self.state();
        let scopes = vec![
            "openid".to_owned(),
            "https://www.googleapis.com/auth/userinfo.email".to_owned(),
            CALENDAR_SCOPE.to_owned(),
            MEET_SCOPE.to_owned(),
            DRIVE_MEET_SCOPE.to_owned(),
            GMAIL_SEND_SCOPE.to_owned(),
        ];
        st.issue_pair(true, scopes).0
    }

    /// Only these redirect URIs are accepted by the authorization endpoint (all when none was
    /// registered).
    pub fn register_redirect(&self, uri: &str) {
        self.state().allowed_redirects.push(uri.to_owned());
    }

    // ---- observation

    /// Every call received, oldest first.
    #[must_use]
    pub fn requests(&self) -> Vec<RequestRecord> {
        self.state().requests.clone()
    }

    /// The calls whose path starts with `prefix`.
    #[must_use]
    pub fn requests_to(&self, prefix: &str) -> Vec<RequestRecord> {
        self.state()
            .requests
            .iter()
            .filter(|r| r.path.starts_with(prefix))
            .cloned()
            .collect()
    }

    /// The authorization requests received.
    #[must_use]
    pub fn authorizations(&self) -> Vec<AuthorizeRecord> {
        self.state().authorizations.clone()
    }

    /// The bodies of the `events.watch` calls.
    #[must_use]
    pub fn watches(&self) -> Vec<Value> {
        self.state().watches.clone()
    }

    /// The bodies of the `channels.stop` calls.
    #[must_use]
    pub fn stopped_channels(&self) -> Vec<Value> {
        self.state().stopped.clone()
    }

    /// The tokens posted to the revocation endpoint.
    #[must_use]
    pub fn revoked_tokens(&self) -> Vec<String> {
        self.state().revoked.clone()
    }

    /// The events as the fake holds them now (tombstones included).
    #[must_use]
    pub fn events(&self) -> Vec<Value> {
        self.state()
            .events
            .iter()
            .map(|e| e.value.clone())
            .collect()
    }

    /// One event by id.
    #[must_use]
    pub fn event(&self, id: &str) -> Option<Value> {
        self.state()
            .events
            .iter()
            .find(|e| e.value["id"] == id)
            .map(|e| e.value.clone())
    }

    // ---- scenario switches

    /// The next `n` Calendar API calls answer `403 rateLimitExceeded`.
    pub fn rate_limit_next(&self, n: u32) {
        self.state().rate_limit_left = n;
    }

    /// The next `n` calls (any endpoint but authorization) answer `status`; a `429` carries
    /// `Retry-After: 7`.
    pub fn fail_next(&self, n: usize, status: u16) {
        let mut st = self.state();
        for _ in 0..n {
            st.fail.push_back(status);
        }
    }

    /// The next `n` `userinfo` calls answer `status` (other endpoints are not affected).
    pub fn fail_userinfo_next(&self, n: usize, status: u16) {
        let mut st = self.state();
        for _ in 0..n {
            st.fail_userinfo.push_back(status);
        }
    }

    /// The next `n` `events.watch` calls answer `status` (other endpoints are not affected).
    pub fn fail_watch_next(&self, n: usize, status: u16) {
        let mut st = self.state();
        for _ in 0..n {
            st.fail_watch.push_back(status);
        }
    }

    /// The next `n` window reads (`singleEvents=true` listings) answer `status`.
    pub fn fail_window_read_next(&self, n: usize, status: u16) {
        let mut st = self.state();
        for _ in 0..n {
            st.fail_window.push_back(status);
        }
    }

    /// Edits an event with `f`, stamps `updated` and the entity tag, and records the change for
    /// sync tokens.
    ///
    /// # Panics
    /// When the event does not exist.
    #[allow(clippy::expect_used)]
    pub fn edit_event(&self, id: &str, f: impl FnOnce(&mut Value)) {
        let mut st = self.state();
        st.seq += 1;
        let seq = st.seq;
        let now = st.now.to_string();
        let event = st
            .events
            .iter_mut()
            .find(|e| e.value["id"] == id)
            .expect("the event exists");
        f(&mut event.value);
        event.value["updated"] = json!(now);
        event.value["etag"] = json!(format!("\"{id}-{seq}\""));
        event.changed = seq;
    }

    /// Adds an event (it needs an `id`).
    pub fn add_event(&self, mut event: Value) {
        let mut st = self.state();
        st.seq += 1;
        let seq = st.seq;
        if event.get("updated").is_none() {
            event["updated"] = json!(st.now.to_string());
        }
        st.events.push(Event {
            value: event,
            changed: seq,
        });
    }

    /// Cancels an event: its status becomes `cancelled`, its other members stay.
    pub fn cancel_event(&self, id: &str) {
        self.edit_event(id, |e| e["status"] = json!("cancelled"));
    }

    /// Replaces an event by a bare tombstone, `{id, status: "cancelled"}`, as Google may send.
    ///
    /// # Panics
    /// When the event does not exist.
    pub fn delete_event_tombstone_without_dates(&self, id: &str) {
        self.edit_event(id, |e| {
            *e = json!({"id": e["id"].clone(), "status": "cancelled"});
        });
        // `edit_event` stamps `updated`; a bare tombstone carries none.
        let mut st = self.state();
        if let Some(event) = st.events.iter_mut().find(|e| e.value["id"] == id) {
            event.value = json!({"id": id, "status": "cancelled"});
        }
    }

    /// The person removes the app's access: every issued token ends (a new consent works).
    pub fn revoke_grant(&self) {
        let mut st = self.state();
        for refresh in st.refresh.values_mut() {
            refresh.revoked = true;
        }
        for access in st.access.values_mut() {
            access.valid = false;
        }
    }

    /// The grant stays valid but the Calendar API answers `403 insufficientPermissions`.
    pub fn revoke_calendar_access(&self) {
        self.state().calendar_revoked = true;
    }

    /// Calendar access is back.
    pub fn restore_calendar_access(&self) {
        self.state().calendar_revoked = false;
    }

    /// Every sync token handed out so far answers `410 Gone`.
    pub fn expire_sync_tokens(&self) {
        self.state().epoch += 1;
    }

    /// Every access token issued so far answers `401` (refresh still works).
    pub fn expire_access_tokens(&self) {
        for access in self.state().access.values_mut() {
            access.valid = false;
        }
    }

    /// The next authorization request ends in `error=access_denied`.
    pub fn deny_consent(&self) {
        self.state().deny_consent = true;
    }

    /// Grants issued from now on lack the calendar scope.
    pub fn deny_calendar_scope(&self) {
        self.state().deny_calendar_scope = true;
    }

    /// Refresh grants return a new refresh token and end the old one.
    pub fn rotate_refresh_tokens(&self, on: bool) {
        self.state().rotate_refresh = on;
    }

    /// Sets the fake's clock (stamps `updated`, channel expirations).
    pub fn set_now(&self, now: Timestamp) {
        self.state().now = now.as_jiff();
    }
}

impl State_ {
    fn next(&mut self) -> u64 {
        self.counter += 1;
        self.counter
    }

    /// A new refresh token and its first access token.
    fn issue_pair(&mut self, calendar: bool, scopes: Vec<String>) -> (String, String) {
        let refresh = format!("1//fake-refresh-{}", self.next());
        let meet = !self.meet.deny_scopes
            && [MEET_SCOPE, DRIVE_MEET_SCOPE]
                .iter()
                .all(|s| scopes.iter().any(|g| g == s));
        let gmail = !self.gmail.deny_scope && scopes.iter().any(|g| g == GMAIL_SEND_SCOPE);
        self.refresh.insert(
            refresh.clone(),
            RefreshInfo {
                calendar,
                meet,
                gmail,
                scopes,
                revoked: false,
            },
        );
        let access = self.issue_access(&refresh);
        (access, refresh)
    }

    fn issue_access(&mut self, refresh: &str) -> String {
        let access = format!("ya29.fake-access-{}", self.next());
        self.access.insert(
            access.clone(),
            AccessInfo {
                refresh: refresh.to_owned(),
                valid: true,
            },
        );
        access
    }
}

// ---------------------------------------------------------------- HTTP

async fn handle(
    State(shared): State<Arc<Shared>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let mut st = shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    route(&mut st, &method, &uri, &headers, &body)
}

fn route(
    st: &mut State_,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    body: &[u8],
) -> Response {
    let path = uri.path();
    let query = uri.query().unwrap_or("");
    st.requests.push(RequestRecord {
        method: method.to_string(),
        path: path.to_owned(),
        query: query.to_owned(),
        authorized: headers.contains_key(header::AUTHORIZATION),
    });
    let q: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if path != "/o/oauth2/v2/auth"
        && let Some(status) = st.fail.pop_front()
    {
        return failure(status);
    }
    match (method.as_str(), path) {
        ("GET", "/o/oauth2/v2/auth") => authorize(st, &q),
        ("POST", "/token") => token(st, body),
        ("POST", "/revoke") => revoke(st, body),
        ("GET", "/v1/userinfo") if st.fail_userinfo.front().is_some() => {
            failure(st.fail_userinfo.pop_front().unwrap_or(503))
        }
        ("GET", "/v1/userinfo") => match bearer(st, headers) {
            Ok(_) => json_response(
                200,
                &json!({
                    "sub": st.account.sub,
                    "email": st.account.email,
                    "email_verified": st.account.email_verified,
                    "hd": st.account.hd,
                }),
            ),
            Err(response) => *response,
        },
        ("GET", EVENTS_PATH) => match calendar_guard(st, headers) {
            Ok(()) => list_events(st, &q),
            Err(response) => *response,
        },
        ("POST", "/calendar/v3/calendars/primary/events/watch") => {
            match calendar_guard(st, headers) {
                Ok(()) => match st.fail_watch.pop_front() {
                    Some(status) => failure(status),
                    None => watch(st, body),
                },
                Err(response) => *response,
            }
        }
        ("POST", "/calendar/v3/channels/stop") => match calendar_guard(st, headers) {
            Ok(()) => {
                if let Ok(value) = serde_json::from_slice::<Value>(body) {
                    st.stopped.push(value);
                }
                StatusCode::NO_CONTENT.into_response()
            }
            Err(response) => *response,
        },
        ("GET", p) if instances_id(p).is_some() => match calendar_guard(st, headers) {
            Ok(()) => instances(st, &instances_id(p).unwrap_or_default(), &q),
            Err(response) => *response,
        },
        ("POST", gmail::SEND_PATH) => gmail::send(st, headers, body),
        _ => meet::route(st, method.as_str(), path, &q, headers)
            .unwrap_or_else(|| google_error(404, "notFound", "Not Found")),
    }
}

fn json_response(status: u16, body: &Value) -> Response {
    let mut response = (
        StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
        body.to_string(),
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=UTF-8"),
    );
    response
}

fn google_error(status: u16, reason: &str, message: &str) -> Response {
    json_response(
        status,
        &json!({"error": {
            "code": status,
            "message": message,
            "errors": [{"message": message, "domain": "global", "reason": reason}],
        }}),
    )
}

fn oauth_error(status: u16, error: &str, description: &str) -> Response {
    json_response(
        status,
        &json!({"error": error, "error_description": description}),
    )
}

fn failure(status: u16) -> Response {
    let mut response = json_response(
        status,
        &json!({"error": {"code": status, "message": "injected failure"}}),
    );
    if status == 429 {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("7"));
    }
    response
}

/// The access token of the request, when valid: whether its grant covers the calendar.
fn bearer(st: &State_, headers: &HeaderMap) -> Result<(bool, bool), Box<Response>> {
    let unauthorized = || {
        Box::new(json_response(
            401,
            &json!({"error": {"code": 401, "message": "Invalid Credentials",
                "errors": [{"reason": "authError", "domain": "global",
                    "message": "Invalid Credentials", "locationType": "header",
                    "location": "Authorization"}]}}),
        ))
    };
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(unauthorized)?;
    let access = st
        .access
        .get(token)
        .filter(|a| a.valid)
        .ok_or_else(unauthorized)?;
    let refresh = st.refresh.get(&access.refresh).ok_or_else(unauthorized)?;
    if refresh.revoked {
        return Err(unauthorized());
    }
    Ok((refresh.calendar, refresh.meet))
}

fn calendar_guard(st: &mut State_, headers: &HeaderMap) -> Result<(), Box<Response>> {
    let (has_calendar, _) = bearer(st, headers)?;
    if !has_calendar || st.calendar_revoked {
        return Err(Box::new(google_error(
            403,
            "insufficientPermissions",
            "Insufficient Permission",
        )));
    }
    if st.rate_limit_left > 0 {
        st.rate_limit_left -= 1;
        return Err(Box::new(google_error(
            403,
            "rateLimitExceeded",
            "Calendar usage limits exceeded.",
        )));
    }
    Ok(())
}

// ---------------------------------------------------------------- OAuth

fn authorize(st: &mut State_, q: &HashMap<String, String>) -> Response {
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    let bad = |message: &str| (StatusCode::BAD_REQUEST, message.to_owned()).into_response();
    if get("client_id") != CLIENT_ID {
        return bad("unknown client");
    }
    let redirect = get("redirect_uri");
    if redirect.is_empty()
        || (!st.allowed_redirects.is_empty() && !st.allowed_redirects.contains(&redirect))
    {
        return bad("redirect_uri_mismatch");
    }
    let Ok(mut target) = Url::parse(&redirect) else {
        return bad("redirect_uri_mismatch");
    };
    if get("response_type") != "code" {
        return bad("response_type must be code");
    }
    st.authorizations.push(AuthorizeRecord {
        client_id: get("client_id"),
        redirect_uri: redirect,
        scope: get("scope"),
        state: get("state"),
        code_challenge: get("code_challenge"),
        code_challenge_method: get("code_challenge_method"),
        access_type: q.get("access_type").cloned(),
        prompt: q.get("prompt").cloned(),
        include_granted_scopes: q.get("include_granted_scopes").cloned(),
    });
    if st.deny_consent {
        st.deny_consent = false;
        target
            .query_pairs_mut()
            .append_pair("error", "access_denied")
            .append_pair("state", &get("state"));
    } else {
        if get("code_challenge").is_empty() || get("code_challenge_method") != "S256" {
            return bad("PKCE with S256 is required");
        }
        let mut scopes: Vec<String> = get("scope")
            .split(' ')
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        if q.get("include_granted_scopes").is_some_and(|v| v == "true") {
            // Incremental authorization: the grant keeps what the account already granted.
            let earlier: Vec<String> = st
                .refresh
                .values()
                .filter(|r| !r.revoked)
                .flat_map(|r| granted_scopes(&r.scopes, r.calendar, r.meet, r.gmail))
                .collect();
            for scope in earlier {
                if !scopes.contains(&scope) {
                    scopes.push(scope);
                }
            }
        }
        let calendar = scopes.iter().any(|s| s == CALENDAR_SCOPE) && !st.deny_calendar_scope;
        let code = format!("fake-code-{}", st.next());
        st.codes.insert(
            code.clone(),
            CodeInfo {
                redirect_uri: get("redirect_uri"),
                challenge: get("code_challenge"),
                scopes,
                calendar,
            },
        );
        target
            .query_pairs_mut()
            .append_pair("code", &code)
            .append_pair("state", &get("state"));
    }
    let mut response = StatusCode::FOUND.into_response();
    if let Ok(value) = HeaderValue::from_str(target.as_str()) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
}

fn token(st: &mut State_, body: &[u8]) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(body).into_owned().collect();
    let get = |k: &str| form.get(k).map_or("", String::as_str);
    if get("client_id") != CLIENT_ID || get("client_secret") != CLIENT_SECRET {
        return oauth_error(401, "invalid_client", "The OAuth client was not found.");
    }
    match get("grant_type") {
        "authorization_code" => {
            let Some(code) = st.codes.remove(get("code")) else {
                return oauth_error(400, "invalid_grant", "Bad Request");
            };
            let verifier_digest =
                URL_SAFE_NO_PAD.encode(Sha256::digest(get("code_verifier").as_bytes()));
            if code.redirect_uri != get("redirect_uri") || code.challenge != verifier_digest {
                return oauth_error(400, "invalid_grant", "Bad Request");
            }
            let (access, refresh) = st.issue_pair(code.calendar, code.scopes.clone());
            let (meet, gmail) = st
                .refresh
                .get(&refresh)
                .map_or((false, false), |r| (r.meet, r.gmail));
            let granted = granted_scopes(&code.scopes, code.calendar, meet, gmail);
            json_response(
                200,
                &json!({
                    "access_token": access,
                    "expires_in": 3599,
                    "refresh_token": refresh,
                    "scope": granted.join(" "),
                    "token_type": "Bearer",
                }),
            )
        }
        "refresh_token" => {
            let presented = get("refresh_token").to_owned();
            let Some(info) = st.refresh.get(&presented).filter(|r| !r.revoked) else {
                return oauth_error(400, "invalid_grant", "Token has been expired or revoked.");
            };
            let (calendar, meet, gmail, scopes) =
                (info.calendar, info.meet, info.gmail, info.scopes.clone());
            let granted = granted_scopes(&scopes, calendar, meet, gmail);
            let mut answer = json!({
                "expires_in": 3599,
                "scope": granted.join(" "),
                "token_type": "Bearer",
            });
            if st.rotate_refresh {
                if let Some(old) = st.refresh.get_mut(&presented) {
                    old.revoked = true;
                }
                let rotated = format!("1//fake-refresh-{}", st.next());
                st.refresh.insert(
                    rotated.clone(),
                    RefreshInfo {
                        calendar,
                        meet,
                        gmail,
                        scopes,
                        revoked: false,
                    },
                );
                answer["refresh_token"] = json!(rotated);
                answer["access_token"] = json!(st.issue_access(&rotated));
            } else {
                answer["access_token"] = json!(st.issue_access(&presented));
            }
            json_response(200, &answer)
        }
        _ => oauth_error(400, "unsupported_grant_type", "Invalid grant_type"),
    }
}

/// The scopes Google reports for a grant: `email` becomes the userinfo scope, the calendar
/// scope is left out when it was not granted.
fn granted_scopes(requested: &[String], calendar: bool, meet: bool, gmail: bool) -> Vec<String> {
    requested
        .iter()
        .filter(|s| gmail || s.as_str() != GMAIL_SEND_SCOPE)
        .filter(|s| calendar || s.as_str() != CALENDAR_SCOPE)
        .filter(|s| meet || (s.as_str() != MEET_SCOPE && s.as_str() != DRIVE_MEET_SCOPE))
        .map(|s| {
            if s == "email" {
                "https://www.googleapis.com/auth/userinfo.email".to_owned()
            } else {
                s.clone()
            }
        })
        .collect()
}

fn revoke(st: &mut State_, body: &[u8]) -> Response {
    let form: HashMap<String, String> = url::form_urlencoded::parse(body).into_owned().collect();
    let token = form.get("token").cloned().unwrap_or_default();
    let known_refresh = st.refresh.get(&token).is_some_and(|r| !r.revoked);
    let known_access = st.access.get(&token).is_some_and(|a| a.valid);
    if !known_refresh && !known_access {
        return oauth_error(400, "invalid_token", "Token expired or revoked");
    }
    st.revoked.push(token);
    // Google's revocation is grant-wide: any token of the account's grant with this client
    // ends every refresh and access token of it (the fake serves one account).
    for info in st.refresh.values_mut() {
        info.revoked = true;
    }
    for access in st.access.values_mut() {
        access.valid = false;
    }
    json_response(200, &json!({}))
}

// ---------------------------------------------------------------- Calendar

fn when(time: &Value) -> Option<jiff::Timestamp> {
    if let Some(text) = time.get("dateTime").and_then(Value::as_str) {
        return text.parse().ok();
    }
    let date: jiff::civil::Date = time.get("date")?.as_str()?.parse().ok()?;
    date.to_zoned(jiff::tz::TimeZone::UTC)
        .ok()
        .map(|z| z.timestamp())
}

fn overlaps(
    start: Option<jiff::Timestamp>,
    end: Option<jiff::Timestamp>,
    min: Option<jiff::Timestamp>,
    max: Option<jiff::Timestamp>,
) -> bool {
    let Some(start) = start else { return false };
    let end = end.unwrap_or(start);
    max.is_none_or(|max| start < max)
        && min.is_none_or(|min| end > min || (end == start && start >= min))
}

fn is_cancelled(event: &Value) -> bool {
    event["status"] == "cancelled"
}

fn param_time(q: &HashMap<String, String>, key: &str) -> Option<jiff::Timestamp> {
    q.get(key).and_then(|v| v.parse().ok())
}

/// The instances of one weekly or daily series in a window, with the series' own exceptions
/// (moved and cancelled instances) applied.
fn expand_series(
    st: &State_,
    master: &Value,
    min: Option<jiff::Timestamp>,
    max: Option<jiff::Timestamp>,
    show_deleted: bool,
) -> Vec<Value> {
    let step = master["recurrence"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .find_map(|line| {
            if line.starts_with("RRULE:FREQ=WEEKLY") {
                Some(SignedDuration::from_hours(24 * 7))
            } else if line.starts_with("RRULE:FREQ=DAILY") {
                Some(SignedDuration::from_hours(24))
            } else {
                None
            }
        });
    let (Some(step), Some(first)) = (step, when(&master["start"])) else {
        return Vec::new();
    };
    let length = when(&master["end"]).map_or(SignedDuration::from_mins(30), |end| {
        end.duration_since(first)
    });
    let zone = master["start"]["timeZone"].clone();
    let overrides: Vec<&Value> = st
        .events
        .iter()
        .map(|e| &e.value)
        .filter(|v| v["recurringEventId"] == master["id"])
        .collect();
    let horizon = max.unwrap_or_else(|| st.now + SignedDuration::from_hours(24 * 800));
    let mut out = Vec::new();
    let mut k = 0_i64;
    // Start a little before the window so a moved instance still shows.
    if let Some(min) = min {
        let behind = min.duration_since(first).as_secs() / step.as_secs();
        k = (behind - 2).max(0);
    }
    for _ in 0..3000 {
        let Ok(original) = first.checked_add(step * i32::try_from(k).unwrap_or(i32::MAX)) else {
            break;
        };
        if original >= horizon + step {
            break;
        }
        k += 1;
        let exception = overrides
            .iter()
            .find(|o| when(&o["originalStartTime"]) == Some(original));
        let instance = exception.map_or_else(
            || {
                let mut copy = master.clone();
                if let Some(object) = copy.as_object_mut() {
                    object.remove("recurrence");
                }
                let stamp = original.to_string();
                copy["id"] = json!(format!(
                    "{}_{}",
                    master["id"].as_str().unwrap_or_default(),
                    original.strftime("%Y%m%dT%H%M%SZ")
                ));
                copy["recurringEventId"] = master["id"].clone();
                copy["originalStartTime"] = json!({"dateTime": stamp, "timeZone": zone});
                copy["start"] = json!({"dateTime": stamp, "timeZone": zone});
                copy["end"] =
                    json!({"dateTime": (original + length).to_string(), "timeZone": zone});
                copy
            },
            |o| (*o).clone(),
        );
        let (start, end) = if is_cancelled(&instance) {
            (
                when(&instance["start"]).or(Some(original)),
                when(&instance["end"]).or(Some(original + length)),
            )
        } else {
            (when(&instance["start"]), when(&instance["end"]))
        };
        if is_cancelled(&instance) && !show_deleted {
            continue;
        }
        if overlaps(start, end, min, max) {
            out.push(instance);
        }
    }
    out
}

fn single_events(st: &State_, q: &HashMap<String, String>) -> Vec<Value> {
    let (min, max) = (param_time(q, "timeMin"), param_time(q, "timeMax"));
    let show_deleted = q.get("showDeleted").is_some_and(|v| v == "true");
    let mut out: Vec<(jiff::Timestamp, Value)> = Vec::new();
    for event in st.events.iter().map(|e| &e.value) {
        if event.get("recurringEventId").is_some() {
            continue; // reached through its series
        }
        if event.get("recurrence").is_some() {
            for instance in expand_series(st, event, min, max, show_deleted) {
                let at = when(&instance["start"])
                    .or_else(|| when(&instance["originalStartTime"]))
                    .unwrap_or(jiff::Timestamp::MIN);
                out.push((at, instance));
            }
        } else if is_cancelled(event) {
            if show_deleted && let Some(at) = when(&event["start"]) {
                out.push((at, event.clone()));
            }
        } else if overlaps(when(&event["start"]), when(&event["end"]), min, max) {
            out.push((
                when(&event["start"]).unwrap_or(jiff::Timestamp::MIN),
                event.clone(),
            ));
        }
    }
    out.sort_by_key(|(at, _)| *at);
    out.into_iter().map(|(_, v)| v).collect()
}

fn gone() -> Response {
    google_error(
        410,
        "fullSyncRequired",
        "Sync token is no longer valid, a full sync is required.",
    )
}

fn page(
    st: &State_,
    items: &[Value],
    q: &HashMap<String, String>,
    sync_token: Option<String>,
) -> Response {
    let max = q
        .get("maxResults")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(250)
        .clamp(1, 2500);
    let offset = q
        .get("pageToken")
        .and_then(|t| t.strip_prefix("pt-"))
        .and_then(|t| t.split('-').next())
        .and_then(|t| t.parse::<usize>().ok())
        .unwrap_or(0)
        .min(items.len());
    let end = (offset + max).min(items.len());
    let mut body = json!({
        "kind": "calendar#events",
        "summary": st.account.email,
        "timeZone": "UTC",
        "accessRole": "owner",
        "updated": st.now.to_string(),
        "items": items[offset..end],
    });
    if end < items.len() {
        body["nextPageToken"] = json!(format!("pt-{end}-{}", st.epoch));
    } else if let Some(token) = sync_token {
        body["nextSyncToken"] = json!(token);
    }
    json_response(200, &body)
}

fn list_events(st: &mut State_, q: &HashMap<String, String>) -> Response {
    let show_deleted = q.get("showDeleted").is_some_and(|v| v == "true");
    if let Some(token) = q.get("syncToken") {
        let mut parts = token.strip_prefix("st-").unwrap_or("").splitn(2, '-');
        let (epoch, seq) = (
            parts.next().and_then(|p| p.parse::<u64>().ok()),
            parts.next().and_then(|p| p.parse::<u64>().ok()),
        );
        let (Some(epoch), Some(seq)) = (epoch, seq) else {
            return gone();
        };
        if epoch != st.epoch {
            return gone();
        }
        let mut changed: Vec<&Event> = st.events.iter().filter(|e| e.changed > seq).collect();
        changed.sort_by_key(|e| e.changed);
        let items: Vec<Value> = changed.iter().map(|e| e.value.clone()).collect();
        return page(st, &items, q, Some(format!("st-{}-{}", st.epoch, st.seq)));
    }
    if q.get("singleEvents").is_some_and(|v| v == "true") {
        if let Some(status) = st.fail_window.pop_front() {
            return failure(status);
        }
        return page(st, &single_events(st, q), q, None);
    }
    let items: Vec<Value> = st
        .events
        .iter()
        .map(|e| &e.value)
        .filter(|v| show_deleted || !is_cancelled(v))
        .cloned()
        .collect();
    page(st, &items, q, Some(format!("st-{}-{}", st.epoch, st.seq)))
}

fn instances_id(path: &str) -> Option<String> {
    let rest = path.strip_prefix(EVENTS_PATH)?.strip_prefix('/')?;
    let id = rest.strip_suffix("/instances")?;
    if id.is_empty() || id.contains('/') {
        return None;
    }
    url::form_urlencoded::parse(format!("x={id}").as_bytes())
        .next()
        .map(|(_, v)| v.into_owned())
}

fn instances(st: &State_, id: &str, q: &HashMap<String, String>) -> Response {
    let master = st
        .events
        .iter()
        .map(|e| &e.value)
        .find(|v| v["id"] == id && v.get("recurrence").is_some());
    let Some(master) = master else {
        return google_error(404, "notFound", "Not Found");
    };
    let show_deleted = q.get("showDeleted").is_some_and(|v| v == "true");
    let items = expand_series(
        st,
        master,
        param_time(q, "timeMin"),
        param_time(q, "timeMax"),
        show_deleted,
    );
    page(st, &items, q, None)
}

fn watch(st: &mut State_, body: &[u8]) -> Response {
    let Ok(request) = serde_json::from_slice::<Value>(body) else {
        return google_error(400, "invalid", "Invalid JSON");
    };
    let ttl = request
        .pointer("/params/ttl")
        .and_then(|t| {
            t.as_str()
                .map(str::to_owned)
                .or_else(|| t.as_i64().map(|n| n.to_string()))
        })
        .and_then(|t| t.parse::<i64>().ok())
        .unwrap_or(604_800);
    let expiration = (st.now + SignedDuration::from_secs(ttl)).as_millisecond();
    let resource = format!("fake-resource-{}", st.next());
    let answer = json!({
        "kind": "api#channel",
        "id": request["id"],
        "resourceId": resource,
        "resourceUri": "https://www.googleapis.com/calendar/v3/calendars/primary/events?alt=json",
        "expiration": expiration.to_string(),
    });
    st.watches.push(request);
    json_response(200, &answer)
}
