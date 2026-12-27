//! A DigitalOcean on loopback for tests (feature `fake`): the OAuth authorization, token and
//! revocation endpoints and the slice of the API the connector uses (account, regions, sizes,
//! droplets), with switches for the failures the connector must map.
//!
//! It keeps no real secrets: tokens are made-up strings, the request log never holds the
//! `Authorization` header (only whether one was sent), and everything lives in memory. All data is
//! fictional: `.example` addresses and documentation IPs (203.0.113.x).

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

const CLIENT_ID: &str = "fake-do-client-id.example";
const CLIENT_SECRET: &str = "fake-do-client-secret-example";
const ACCOUNT_UUID: &str = "0190aaaa-0000-7000-8000-00000000d001";
const TEAM_UUID: &str = "0190aaaa-0000-7000-8000-00000000d002";
const EMAIL: &str = "ops@example.com";
const TEAM_NAME: &str = "Example Team";
const REFUSAL: &str = "Size is not available in this region.";
/// 30 days, DigitalOcean's access token lifetime.
const EXPIRES_IN: i64 = 2_592_000;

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
}

/// A droplet creation the fake accepted, with what was sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Created {
    /// The droplet id.
    pub id: String,
    /// `name`.
    pub name: String,
    /// `region`.
    pub region: String,
    /// `size`.
    pub size: String,
    /// `image`.
    pub image: String,
    /// `tags`.
    pub tags: Vec<String>,
    /// `user_data`: the cloud-init block, so a test can claim the token inside it.
    pub user_data: String,
}

/// A droplet the fake holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DropletInfo {
    /// The id.
    pub id: String,
    /// The name.
    pub name: String,
    /// `new`, `active` or `off`.
    pub status: String,
    /// The tags.
    pub tags: Vec<String>,
    /// The public address, once active.
    pub public_ipv4: String,
}

/// A cloud firewall the fake holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallInfo {
    /// The id.
    pub id: String,
    /// The name.
    pub name: String,
    /// The TCP ports its inbound rules open, in the order the rules were added.
    pub inbound_ports: Vec<String>,
}

struct Droplet {
    info: DropletInfo,
    seen: bool,
}

struct CodeInfo {
    redirect_uri: String,
    challenge: String,
}

struct State_ {
    counter: u64,
    droplet_counter: u64,
    access: HashMap<String, bool>,
    refresh: HashMap<String, bool>,
    codes: HashMap<String, CodeInfo>,
    droplets: Vec<Droplet>,
    firewalls: Vec<FirewallInfo>,
    firewall_bodies: Vec<Value>,
    firewall_rule_bodies: Vec<(String, Value)>,
    firewall_counter: u64,
    firewall_page_size: Option<usize>,
    created: Vec<Created>,
    fail: VecDeque<u16>,
    fail_create: VecDeque<u16>,
    fail_token: VecDeque<u16>,
    omit_refresh: bool,
    lose_create: bool,
    keep_new: bool,
    public_ipv4: Option<String>,
    slow_create: Option<Duration>,
    has_team: bool,
    requests: Vec<RequestRecord>,
    authorizations: Vec<AuthorizeRecord>,
    revoked: Vec<String>,
}

impl State_ {
    fn next(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{prefix}-{:06}", self.counter)
    }

    fn issue_pair(&mut self, with_refresh: bool) -> (String, Option<String>) {
        let access = self.next("fake-do-access");
        self.access.insert(access.clone(), true);
        let refresh = with_refresh.then(|| {
            let r = self.next("fake-do-refresh");
            self.refresh.insert(r.clone(), true);
            r
        });
        (access, refresh)
    }
}

struct Shared {
    state: Mutex<State_>,
}

/// A DigitalOcean on `127.0.0.1` with an ephemeral port. Dropping it stops the server.
pub struct FakeDigitalOcean {
    shared: Arc<Shared>,
    base: Url,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FakeDigitalOcean {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl std::fmt::Debug for FakeDigitalOcean {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeDigitalOcean")
            .field("base", &self.base.as_str())
            .finish_non_exhaustive()
    }
}

impl FakeDigitalOcean {
    /// Starts the server.
    ///
    /// # Panics
    /// When no loopback port can be bound.
    #[allow(clippy::expect_used)]
    pub async fn start() -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State_ {
                counter: 0,
                droplet_counter: 0,
                access: HashMap::new(),
                refresh: HashMap::new(),
                codes: HashMap::new(),
                droplets: Vec::new(),
                firewalls: Vec::new(),
                firewall_bodies: Vec::new(),
                firewall_rule_bodies: Vec::new(),
                firewall_counter: 0,
                firewall_page_size: None,
                created: Vec::new(),
                fail: VecDeque::new(),
                fail_create: VecDeque::new(),
                fail_token: VecDeque::new(),
                omit_refresh: false,
                lose_create: false,
                keep_new: false,
                public_ipv4: None,
                slow_create: None,
                has_team: true,
                requests: Vec::new(),
                authorizations: Vec::new(),
                revoked: Vec::new(),
            }),
        });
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
        lock(&self.shared)
    }

    fn at(&self, path: &str) -> Url {
        let mut url = self.base.clone();
        url.set_path(path);
        url
    }

    // ---- addresses and settings

    /// `http://127.0.0.1:<port>/`.
    #[must_use]
    pub fn base_url(&self) -> Url {
        self.base.clone()
    }

    /// The API base (`.../v2`, no trailing slash).
    #[must_use]
    pub fn api_base_url(&self) -> Url {
        self.at("/v2")
    }

    /// The authorization endpoint.
    #[must_use]
    pub fn auth_url(&self) -> Url {
        self.at("/v1/oauth/authorize")
    }

    /// The token endpoint.
    #[must_use]
    pub fn token_url(&self) -> Url {
        self.at("/v1/oauth/token")
    }

    /// The revocation endpoint.
    #[must_use]
    pub fn revoke_url(&self) -> Url {
        self.at("/v1/oauth/revoke")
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

    /// Settings that point a connector at this fake.
    #[must_use]
    pub fn settings(&self) -> crate::DigitalOceanSettings {
        let mut settings =
            crate::DigitalOceanSettings::new(CLIENT_ID, secrecy::SecretString::from(CLIENT_SECRET));
        settings.auth_url = self.auth_url();
        settings.token_url = self.token_url();
        settings.revoke_url = self.revoke_url();
        settings.api_base_url = self.api_base_url();
        settings
    }

    /// The account's uuid.
    #[must_use]
    pub fn account_uuid(&self) -> &'static str {
        ACCOUNT_UUID
    }

    /// The team's uuid.
    #[must_use]
    pub fn team_uuid(&self) -> &'static str {
        TEAM_UUID
    }

    /// The message of a `422`.
    #[must_use]
    pub fn refusal_message(&self) -> &'static str {
        REFUSAL
    }

    /// A valid access token, as if consent had been given.
    #[must_use]
    pub fn issue_access_token(&self) -> String {
        self.state().issue_pair(false).0
    }

    /// Records the approval of an authorization request, as the person pressing "Authorize"
    /// would, and returns the redirect URL the browser follows back (carrying `code` and
    /// `state`). For an unknown client it returns the fake's base URL, which carries no code.
    #[must_use]
    pub fn approve_consent(&self, authorize_url: &Url) -> Url {
        let query = authorize_url.query().unwrap_or_default().to_owned();
        match authorize(&mut self.state(), &query) {
            Ok(location) => Url::parse(&location).unwrap_or_else(|_| self.base.clone()),
            Err(_) => self.base.clone(),
        }
    }

    // ---- observation

    /// Every call received, oldest first.
    #[must_use]
    pub fn requests(&self) -> Vec<RequestRecord> {
        self.state().requests.clone()
    }

    /// Every authorization request received, oldest first.
    #[must_use]
    pub fn authorizations(&self) -> Vec<AuthorizeRecord> {
        self.state().authorizations.clone()
    }

    /// The tokens sent to the revocation endpoint.
    #[must_use]
    pub fn revoked_tokens(&self) -> Vec<String> {
        self.state().revoked.clone()
    }

    /// Every droplet creation accepted, with the user data of each.
    #[must_use]
    pub fn created(&self) -> Vec<Created> {
        self.state().created.clone()
    }

    /// The droplets that exist now.
    #[must_use]
    pub fn droplets(&self) -> Vec<DropletInfo> {
        self.state()
            .droplets
            .iter()
            .map(|d| d.info.clone())
            .collect()
    }

    /// Every firewall creation body received, oldest first.
    #[must_use]
    pub fn firewall_bodies(&self) -> Vec<Value> {
        self.state().firewall_bodies.clone()
    }

    /// Every rule change received (`POST` adds, `DELETE` removes), oldest first, with its body.
    #[must_use]
    pub fn firewall_rule_bodies(&self) -> Vec<(String, Value)> {
        self.state().firewall_rule_bodies.clone()
    }

    /// The firewalls that exist now.
    #[must_use]
    pub fn firewalls(&self) -> Vec<FirewallInfo> {
        self.state().firewalls.clone()
    }

    /// Adds a firewall named `name` as if made in the console; returns its id.
    pub fn seed_firewall(&self, name: &str) -> String {
        add_firewall(&mut self.state(), name, Vec::new())
    }

    /// Lists of firewalls hold at most `n` items a page, whatever `per_page` asks.
    pub fn set_firewall_page_size(&self, n: usize) {
        self.state().firewall_page_size = Some(n.max(1));
    }

    // ---- switches

    /// The next `n` API calls fail with `status`: `401`, `422`, `429` or a `5xx`.
    pub fn fail_next(&self, n: usize, status: u16) {
        self.state().fail.extend(std::iter::repeat_n(status, n));
    }

    /// The next `n` droplet creations (and only those) fail with `status`, before anything is
    /// created: the calls that come before a create (the account, the regions, the sizes) work.
    pub fn fail_create_next(&self, n: usize, status: u16) {
        self.state()
            .fail_create
            .extend(std::iter::repeat_n(status, n));
    }

    /// The next `n` token endpoint calls fail with `status`.
    pub fn fail_token_next(&self, n: usize, status: u16) {
        self.state()
            .fail_token
            .extend(std::iter::repeat_n(status, n));
    }

    /// The token endpoint answers a code exchange without a refresh token.
    pub fn omit_refresh_token(&self, on: bool) {
        self.state().omit_refresh = on;
    }

    /// The next create is carried out but its answer is lost (a gateway timeout).
    pub fn lose_next_create_answer(&self) {
        self.state().lose_create = true;
    }

    /// Droplets created from now on answer this public address instead of a documentation one
    /// (a loopback test dials it).
    pub fn set_public_ipv4(&self, ip: &str) {
        self.state().public_ipv4 = Some(ip.to_owned());
    }

    /// Created droplets stay `new` until this is turned off (they turn `active` on first read).
    pub fn keep_new(&self, on: bool) {
        self.state().keep_new = on;
    }

    /// A create answers only after `delay`.
    pub fn slow_create(&self, delay: Duration) {
        self.state().slow_create = Some(delay);
    }

    /// Sets a droplet's status (`new`, `active`, `off`).
    pub fn set_droplet_status(&self, id: &str, status: &str) {
        let mut st = self.state();
        if let Some(d) = st.droplets.iter_mut().find(|d| d.info.id == id) {
            status.clone_into(&mut d.info.status);
            d.seen = true;
        }
    }

    /// Deletes a droplet as someone in the DigitalOcean console would.
    pub fn delete_outside_wrapt(&self, id: &str) {
        self.state().droplets.retain(|d| d.info.id != id);
    }

    /// Every access token stops working (the next call is a `401`).
    pub fn expire_access_tokens(&self) {
        for valid in self.state().access.values_mut() {
            *valid = false;
        }
    }

    /// Every refresh token and access token stops working: the grant is revoked.
    pub fn revoke_grant(&self) {
        let mut st = self.state();
        for valid in st.refresh.values_mut() {
            *valid = false;
        }
        for valid in st.access.values_mut() {
            *valid = false;
        }
    }

    /// From now on the account belongs to no team.
    pub fn set_account_without_team(&self) {
        self.state().has_team = false;
    }
}

fn lock(shared: &Shared) -> MutexGuard<'_, State_> {
    shared
        .state
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn oauth_error(status: StatusCode, error: &str) -> Response {
    json_response(status, &json!({"error": error, "error_description": error}))
}

fn api_error(status: u16) -> Response {
    let code = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let (id, message) = match status {
        401 => ("unauthorized", "Unable to authenticate you"),
        422 => ("unprocessable_entity", REFUSAL),
        429 => ("too_many_requests", "API Rate limit exceeded."),
        _ => ("server_error", "Server Error"),
    };
    let mut response = json_response(code, &json!({"id": id, "message": message}));
    if status == 429 {
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    }
    response
}

fn form_of(body: &[u8], query: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(body)
        .chain(url::form_urlencoded::parse(query.as_bytes()))
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

/// Handles an authorization request: records it and answers the redirect location, or an error
/// message for the 400.
fn authorize(st: &mut State_, query: &str) -> Result<String, &'static str> {
    let q = form_of(&[], query);
    let get = |k: &str| q.get(k).cloned().unwrap_or_default();
    if get("client_id") != CLIENT_ID {
        return Err("unknown client");
    }
    if get("response_type") != "code" {
        return Err("unsupported response_type");
    }
    let redirect_uri = get("redirect_uri");
    if redirect_uri.is_empty() {
        return Err("redirect_uri is required");
    }
    st.authorizations.push(AuthorizeRecord {
        client_id: get("client_id"),
        redirect_uri: redirect_uri.clone(),
        scope: get("scope"),
        state: get("state"),
        code_challenge: get("code_challenge"),
        code_challenge_method: get("code_challenge_method"),
    });
    let code = st.next("fake-do-code");
    st.codes.insert(
        code.clone(),
        CodeInfo {
            redirect_uri: redirect_uri.clone(),
            challenge: get("code_challenge"),
        },
    );
    let mut location = Url::parse(&redirect_uri).map_err(|_| "bad redirect_uri")?;
    location
        .query_pairs_mut()
        .append_pair("code", &code)
        .append_pair("state", &get("state"));
    Ok(location.to_string())
}

fn token_body(st: &State_, access: &str, refresh: Option<&str>) -> Value {
    let mut body = json!({
        "access_token": access,
        "token_type": "bearer",
        "expires_in": EXPIRES_IN,
        "scope": "read write",
        "info": {
            "name": "Ada Example",
            "email": EMAIL,
            "uuid": ACCOUNT_UUID,
            "team_uuid": TEAM_UUID,
            "team_name": TEAM_NAME,
        },
    });
    if !st.has_team {
        body["info"]["team_uuid"] = Value::Null;
        body["info"]["team_name"] = Value::Null;
    }
    if let Some(refresh) = refresh {
        body["refresh_token"] = json!(refresh);
    }
    body
}

fn token(st: &mut State_, form: &HashMap<String, String>) -> Response {
    if let Some(status) = st.fail_token.pop_front() {
        return api_error(status);
    }
    let get = |k: &str| form.get(k).cloned().unwrap_or_default();
    if get("client_id") != CLIENT_ID
        || form
            .get("client_secret")
            .is_some_and(|s| s != CLIENT_SECRET)
    {
        return oauth_error(StatusCode::UNAUTHORIZED, "invalid_client");
    }
    match get("grant_type").as_str() {
        "authorization_code" => {
            let Some(code) = st.codes.remove(&get("code")) else {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
            };
            let verifier_ok = URL_SAFE_NO_PAD
                .encode(Sha256::digest(get("code_verifier").as_bytes()))
                == code.challenge;
            if !verifier_ok || code.redirect_uri != get("redirect_uri") {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant");
            }
            let with_refresh = !st.omit_refresh;
            let (access, refresh) = st.issue_pair(with_refresh);
            json_response(StatusCode::OK, &token_body(st, &access, refresh.as_deref()))
        }
        "refresh_token" => {
            // A refresh token works once.
            let spent = st.refresh.get_mut(&get("refresh_token"));
            match spent {
                Some(valid) if *valid => *valid = false,
                _ => return oauth_error(StatusCode::BAD_REQUEST, "invalid_grant"),
            }
            let (access, refresh) = st.issue_pair(true);
            json_response(StatusCode::OK, &token_body(st, &access, refresh.as_deref()))
        }
        _ => oauth_error(StatusCode::BAD_REQUEST, "unsupported_grant_type"),
    }
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .map(str::to_owned)
}

fn add_firewall(st: &mut State_, name: &str, inbound_ports: Vec<String>) -> String {
    st.firewall_counter += 1;
    let id = format!(
        "0190aaaa-0000-7000-8000-{:012}",
        0xf100 + st.firewall_counter
    );
    st.firewalls.push(FirewallInfo {
        id: id.clone(),
        name: name.to_owned(),
        inbound_ports,
    });
    id
}

/// The TCP ports the inbound rules of a request body open.
fn rule_ports(sent: &Value) -> Vec<String> {
    sent.get("inbound_rules")
        .and_then(Value::as_array)
        .map(|rules| {
            rules
                .iter()
                .filter(|r| r.get("protocol").and_then(Value::as_str) == Some("tcp"))
                .filter_map(|r| r.get("ports").and_then(Value::as_str).map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// One page of the firewalls, in DigitalOcean's shape (`links.pages.next`, `meta.total`).
fn firewalls_page(st: &State_, base_path: &str, q: &HashMap<String, String>) -> Value {
    let number = |k: &str| q.get(k).and_then(|v| v.parse::<usize>().ok());
    let page = number("page").unwrap_or(1).max(1);
    let size = st
        .firewall_page_size
        .unwrap_or_else(|| number("per_page").unwrap_or(20).max(1));
    let total = st.firewalls.len();
    let items: Vec<Value> = st
        .firewalls
        .iter()
        .skip((page - 1) * size)
        .take(size)
        .map(|f| {
            let rules: Vec<Value> = f
                .inbound_ports
                .iter()
                .map(|p| json!({"protocol": "tcp", "ports": p}))
                .collect();
            json!({"id": f.id, "name": f.name, "status": "succeeded", "inbound_rules": rules})
        })
        .collect();
    let next = (page * size < total).then(|| format!("{base_path}?page={}", page + 1));
    json!({"firewalls": items, "links": {"pages": {"next": next}}, "meta": {"total": total}})
}

fn droplet_json(d: &Droplet) -> Value {
    let mut v4 = Vec::new();
    if d.info.status != "new" {
        v4.push(json!({"ip_address": "10.116.0.2", "type": "private"}));
        v4.push(json!({"ip_address": d.info.public_ipv4, "type": "public"}));
    }
    json!({
        "id": d.info.id.parse::<u64>().unwrap_or_default(),
        "name": d.info.name,
        "status": d.info.status,
        "tags": d.info.tags,
        "networks": {"v4": v4},
    })
}

/// A droplet turns `active` the first time it is read, unless `keep_new` is on.
fn settle(st: &mut State_) {
    if st.keep_new {
        return;
    }
    for d in &mut st.droplets {
        if !d.seen && d.info.status == "new" {
            "active".clone_into(&mut d.info.status);
        }
        d.seen = true;
    }
}

fn catalog(path: &str) -> Value {
    if path == "/v2/regions" {
        json!({"regions": [
            {"slug": "fra1", "name": "Frankfurt 1", "available": true},
            {"slug": "nyc1", "name": "New York 1", "available": true},
            {"slug": "ams2", "name": "Amsterdam 2", "available": false},
        ]})
    } else {
        let size = |slug: &str, vcpus: u32, mem: u32, disk: u32, monthly: f64, available: bool| {
            json!({
                "slug": slug, "vcpus": vcpus, "memory": mem, "disk": disk,
                "price_monthly": monthly, "price_hourly": (monthly / 672.0 * 100_000.0).round() / 100_000.0,
                "regions": ["fra1", "nyc1", "ams2"], "available": available,
            })
        };
        json!({"sizes": [
            size("s-8vcpu-16gb", 8, 16384, 320, 96.0, false),
            size("s-4vcpu-8gb", 4, 8192, 160, 48.0, true),
            size("s-2vcpu-4gb", 2, 4096, 80, 24.0, true),
            size("s-2vcpu-2gb", 2, 2048, 60, 18.0, true),
            size("s-1vcpu-1gb", 1, 1024, 25, 6.0, true),
        ]})
    }
}

async fn handle(
    State(shared): State<Arc<Shared>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let path = uri.path().to_owned();
    let query = uri.query().unwrap_or_default().to_owned();
    let token_sent = bearer(&headers);
    lock(&shared).requests.push(RequestRecord {
        method: method.to_string(),
        path: path.clone(),
        query: query.clone(),
        authorized: token_sent.is_some(),
    });

    // ---- OAuth
    if path == "/v1/oauth/authorize" && method == Method::GET {
        let mut st = lock(&shared);
        return match authorize(&mut st, &query) {
            Ok(location) => (
                StatusCode::FOUND,
                [(header::LOCATION, location)],
                String::new(),
            )
                .into_response(),
            Err(message) => (StatusCode::BAD_REQUEST, message).into_response(),
        };
    }
    if path == "/v1/oauth/token" && method == Method::POST {
        let form = form_of(&body, &query);
        return token(&mut lock(&shared), &form);
    }
    if path == "/v1/oauth/revoke" && method == Method::POST {
        let form = form_of(&body, &query);
        let mut st = lock(&shared);
        if let Some(t) = form.get("token") {
            st.revoked.push(t.clone());
            if let Some(valid) = st.access.get_mut(t) {
                *valid = false;
            }
        }
        return json_response(StatusCode::OK, &json!({}));
    }

    // ---- API
    if !path.starts_with("/v2/") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (create_delay, response) = {
        let mut st = lock(&shared);
        if let Some(status) = st.fail.pop_front() {
            return api_error(status);
        }
        let valid = token_sent
            .as_ref()
            .is_some_and(|t| st.access.get(t).copied().unwrap_or(false));
        if !valid {
            return api_error(401);
        }
        let rest = path.trim_start_matches("/v2/").to_owned();
        let parts: Vec<&str> = rest.split('/').collect();
        match (method.clone(), parts.as_slice()) {
            (Method::GET, ["account"]) => {
                let mut account = json!({
                    "uuid": ACCOUNT_UUID, "email": EMAIL, "email_verified": true,
                    "status": "active", "droplet_limit": 10,
                });
                if st.has_team {
                    account["team"] = json!({"uuid": TEAM_UUID, "name": TEAM_NAME});
                }
                (
                    None,
                    json_response(StatusCode::OK, &json!({"account": account})),
                )
            }
            (Method::GET, ["regions" | "sizes"]) => {
                (None, json_response(StatusCode::OK, &catalog(&path)))
            }
            (Method::POST, ["droplets"]) => {
                if let Some(status) = st.fail_create.pop_front() {
                    return api_error(status);
                }
                let sent: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let text = |k: &str| {
                    sent.get(k)
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned()
                };
                let tags: Vec<String> = sent
                    .get("tags")
                    .and_then(Value::as_array)
                    .map(|a| {
                        a.iter()
                            .filter_map(|t| t.as_str().map(str::to_owned))
                            .collect()
                    })
                    .unwrap_or_default();
                st.droplet_counter += 1;
                let n = st.droplet_counter;
                let id = (400_100 + n).to_string();
                st.created.push(Created {
                    id: id.clone(),
                    name: text("name"),
                    region: text("region"),
                    size: text("size"),
                    image: text("image"),
                    tags: tags.clone(),
                    user_data: text("user_data"),
                });
                let droplet = Droplet {
                    info: DropletInfo {
                        id,
                        name: text("name"),
                        status: "new".to_owned(),
                        tags,
                        public_ipv4: st
                            .public_ipv4
                            .clone()
                            .unwrap_or_else(|| format!("203.0.113.{}", 9 + n)),
                    },
                    seen: false,
                };
                let answer = if st.lose_create {
                    st.lose_create = false;
                    StatusCode::GATEWAY_TIMEOUT.into_response()
                } else {
                    json_response(
                        StatusCode::ACCEPTED,
                        &json!({"droplet": droplet_json(&droplet)}),
                    )
                };
                st.droplets.push(droplet);
                (st.slow_create, answer)
            }
            (Method::GET, ["droplets"]) => {
                settle(&mut st);
                let q = form_of(&[], &query);
                let found: Vec<Value> = st
                    .droplets
                    .iter()
                    .filter(|d| {
                        q.get("tag_name")
                            .is_none_or(|t| d.info.tags.iter().any(|x| x == t))
                    })
                    .map(droplet_json)
                    .collect();
                (
                    None,
                    json_response(StatusCode::OK, &json!({"droplets": found})),
                )
            }
            (Method::GET, ["firewalls"]) => {
                let q = form_of(&[], &query);
                (
                    None,
                    json_response(StatusCode::OK, &firewalls_page(&st, &path, &q)),
                )
            }
            (Method::POST, ["firewalls"]) => {
                let sent: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                let name = sent
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                let ports = rule_ports(&sent);
                st.firewall_bodies.push(sent);
                let id = add_firewall(&mut st, &name, ports);
                (
                    None,
                    json_response(
                        StatusCode::ACCEPTED,
                        &json!({"firewall": {"id": id, "name": name, "status": "waiting"}}),
                    ),
                )
            }
            (Method::POST, ["firewalls", id, "rules"]) => {
                let sent: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                st.firewall_rule_bodies
                    .push(("POST".to_owned(), sent.clone()));
                let ports = rule_ports(&sent);
                let answer = match st.firewalls.iter_mut().find(|f| f.id == *id) {
                    Some(firewall) => {
                        firewall.inbound_ports.extend(ports);
                        StatusCode::NO_CONTENT.into_response()
                    }
                    None => json_response(
                        StatusCode::NOT_FOUND,
                        &json!({"id": "not_found", "message": "The resource you requested could not be found."}),
                    ),
                };
                (None, answer)
            }
            (Method::DELETE, ["firewalls", id, "rules"]) => {
                let sent: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                st.firewall_rule_bodies
                    .push(("DELETE".to_owned(), sent.clone()));
                let ports = rule_ports(&sent);
                let answer = match st.firewalls.iter_mut().find(|f| f.id == *id) {
                    Some(firewall) => {
                        firewall.inbound_ports.retain(|p| !ports.contains(p));
                        StatusCode::NO_CONTENT.into_response()
                    }
                    None => json_response(
                        StatusCode::NOT_FOUND,
                        &json!({"id": "not_found", "message": "The resource you requested could not be found."}),
                    ),
                };
                (None, answer)
            }
            (Method::DELETE, ["firewalls", id]) => {
                let before = st.firewalls.len();
                st.firewalls.retain(|f| f.id != *id);
                let answer = if st.firewalls.len() < before {
                    StatusCode::NO_CONTENT.into_response()
                } else {
                    json_response(
                        StatusCode::NOT_FOUND,
                        &json!({"id": "not_found", "message": "The resource you requested could not be found."}),
                    )
                };
                (None, answer)
            }
            (Method::GET, ["droplets", id]) => {
                settle(&mut st);
                let found = st.droplets.iter().find(|d| d.info.id == *id);
                (
                    None,
                    found.map_or_else(
                        || {
                            json_response(
                                StatusCode::NOT_FOUND,
                                &json!({"id": "not_found", "message": "The resource you requested could not be found."}),
                            )
                        },
                        |d| json_response(StatusCode::OK, &json!({"droplet": droplet_json(d)})),
                    ),
                )
            }
            (Method::DELETE, ["droplets", id]) => {
                let before = st.droplets.len();
                let gone: HashSet<&str> = std::iter::once(*id).collect();
                st.droplets.retain(|d| !gone.contains(d.info.id.as_str()));
                let answer = if st.droplets.len() < before {
                    StatusCode::NO_CONTENT.into_response()
                } else {
                    json_response(
                        StatusCode::NOT_FOUND,
                        &json!({"id": "not_found", "message": "The resource you requested could not be found."}),
                    )
                };
                (None, answer)
            }
            _ => (
                None,
                json_response(
                    StatusCode::NOT_FOUND,
                    &json!({"id": "not_found", "message": "not found"}),
                ),
            ),
        }
    };
    if let Some(delay) = create_delay {
        tokio::time::sleep(delay).await;
    }
    response
}
