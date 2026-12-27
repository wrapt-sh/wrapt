//! Test support: fakes of the core's `CallGate` and `TokenSource`, a world with a fake Google on
//! loopback and a connector pointing at it, and a tiny HTTP helper.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc
)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::events::{GoogleCalendarEventSyncedV1, GoogleCalendarResyncedV1};
use wrapt_integrations_api::sdk::{
    AuthRequest, Budget, CallGate, CallOutcome, ConnCtx, ConnectCtx, ConnectionInfo, Connector,
    ConnectorError, ItemPayload, NormalizedItem, SyncMode, SyncPage, TokenSet, TokenSource,
    WebhookEndpoint,
};
use wrapt_integrations_google::fake::{FakeGoogle, Fixtures};
use wrapt_integrations_google::{GoogleConnector, GoogleSettings};

pub const REDIRECT: &str = "http://localhost:5173/api/v1/integrations/oauth/callback";
pub const SUB: &str = "110000000000000000001";
pub const OWNER: uuid::Uuid = uuid::Uuid::from_u128(0x0190_0000_0000_7000_8000_0000_0000_0001);

/// Records the admitted keys and the outcomes; can refuse once.
#[derive(Default)]
pub struct Gate {
    pub admitted: Mutex<Vec<(String, u32)>>,
    pub outcomes: Mutex<Vec<CallOutcome>>,
}

#[async_trait]
impl CallGate for Gate {
    async fn admit(&self, key: &str, per_minute: u32) -> Result<(), ConnectorError> {
        self.admitted
            .lock()
            .unwrap()
            .push((key.to_owned(), per_minute));
        Ok(())
    }

    async fn record(&self, outcome: CallOutcome) {
        self.outcomes.lock().unwrap().push(outcome);
    }
}

impl Gate {
    pub fn keys(&self) -> Vec<(String, u32)> {
        self.admitted.lock().unwrap().clone()
    }

    pub fn outcomes(&self) -> Vec<CallOutcome> {
        self.outcomes.lock().unwrap().clone()
    }
}

/// Hands out `current`; after `rejected`, the `after_reject` token when one is set.
pub struct Tokens {
    pub current: Mutex<String>,
    pub after_reject: Mutex<Option<String>>,
    pub rejected: Mutex<Vec<String>>,
    pub fetched: Mutex<u32>,
}

impl Tokens {
    pub fn new(token: &str) -> Self {
        Self {
            current: Mutex::new(token.to_owned()),
            after_reject: Mutex::new(None),
            rejected: Mutex::new(Vec::new()),
            fetched: Mutex::new(0),
        }
    }

    pub fn rejected(&self) -> Vec<String> {
        self.rejected.lock().unwrap().clone()
    }
}

#[async_trait]
impl TokenSource for Tokens {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        *self.fetched.lock().unwrap() += 1;
        Ok(SecretString::from(self.current.lock().unwrap().clone()))
    }

    async fn rejected(&self, used: &SecretString) {
        self.rejected
            .lock()
            .unwrap()
            .push(used.expose_secret().to_owned());
        if let Some(next) = self.after_reject.lock().unwrap().take() {
            *self.current.lock().unwrap() = next;
        }
    }
}

pub fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// A fake Google, a connector against it, and the fakes of the core.
pub struct World {
    pub fake: FakeGoogle,
    pub connector: Arc<GoogleConnector>,
    pub gate: Arc<Gate>,
    pub tokens: Arc<Tokens>,
    pub clock: Arc<ManualClock>,
    pub conn_id: ConnectionId,
    /// The scopes the connection reports as granted.
    pub granted_scopes: Mutex<Vec<String>>,
}

pub const MEET_STREAM: &str = "google_meet_recording";

impl World {
    pub async fn new() -> Self {
        Self::with_settings(|_| {}).await
    }

    pub async fn with_settings(tweak: impl FnOnce(&mut GoogleSettings)) -> Self {
        let fake = FakeGoogle::start(Fixtures::calendar()).await;
        let mut settings = fake.settings();
        tweak(&mut settings);
        let connector = GoogleConnector::new(settings).expect("valid settings");
        let token = fake.issue_access_token();
        Self {
            fake,
            connector,
            gate: Arc::new(Gate::default()),
            tokens: Arc::new(Tokens::new(&token)),
            clock: Arc::new(ManualClock::new(ts("2026-11-02T09:00:00Z"))),
            conn_id: ConnectionId::new(),
            granted_scopes: Mutex::new(vec![
                "openid".to_owned(),
                wrapt_integrations_google::CALENDAR_SCOPE.to_owned(),
                wrapt_integrations_google::MEET_SCOPE.to_owned(),
                wrapt_integrations_google::DRIVE_MEET_SCOPE.to_owned(),
            ]),
        }
    }

    pub async fn meet() -> Self {
        Self::new().await
    }

    pub async fn meet_with(tweak: impl FnOnce(&mut GoogleSettings)) -> Self {
        Self::with_settings(tweak).await
    }

    pub fn clock_now(&self) -> Timestamp {
        self.clock.now()
    }

    pub fn dyn_connector(&self) -> Arc<dyn Connector> {
        self.connector.connector()
    }

    pub fn ctx(&self) -> Ctx {
        Ctx::system("integrations", self.clock.clone())
    }

    pub fn connect_ctx<'a>(&self, cx: &'a Ctx) -> ConnectCtx<'a> {
        ConnectCtx {
            cx,
            scope_kind: ScopeKind::User,
            gate: self.gate.clone(),
            now: self.clock.now(),
        }
    }

    pub fn conn_ctx(&self) -> ConnCtx {
        ConnCtx {
            connection: ConnectionInfo {
                id: self.conn_id,
                provider: "google".to_owned(),
                scope_kind: ScopeKind::User,
                external_account_id: SUB.to_owned(),
                owner_user_id: Some(OWNER),
                status: Status::Active,
                config: json!({}),
                metadata: json!({"email": "maya@wrapt.example"}),
                granted_scopes: self.granted_scopes.lock().unwrap().clone(),
            },
            tokens: self.tokens.clone(),
            gate: self.gate.clone(),
            now: self.clock.now(),
        }
    }

    /// Runs the authorization step on the fake and returns the code (and the verifier used).
    pub async fn authorize(&self, state: &str) -> (String, String) {
        let verifier = format!("verifier-{state}-{}", "v".repeat(40));
        let challenge = s256(&verifier);
        let oauth = self.dyn_connector();
        let url = oauth
            .oauth()
            .expect("oauth")
            .authorize_url(&auth_request(state, &challenge));
        let reply = get(url.as_str(), None).await;
        assert_eq!(reply.status, 302, "authorize answers a redirect");
        let location = Url::parse(reply.header("location").as_deref().unwrap()).unwrap();
        let code = location
            .query_pairs()
            .find(|(k, _)| k == "code")
            .map(|(_, v)| v.into_owned())
            .expect("a code");
        (code, verifier)
    }

    /// The whole connect flow up to the token set.
    pub async fn connect_tokens(&self) -> TokenSet {
        let (code, verifier) = self.authorize("state-1").await;
        let cx = self.ctx();
        let connector = self.dyn_connector();
        connector
            .oauth()
            .unwrap()
            .exchange(
                &self.connect_ctx(&cx),
                &code,
                &verifier,
                &Url::parse(REDIRECT).unwrap(),
            )
            .await
            .expect("exchange")
    }
}

pub fn auth_request(state: &str, challenge: &str) -> AuthRequest {
    AuthRequest {
        redirect_uri: Url::parse(REDIRECT).unwrap(),
        state: state.to_owned(),
        pkce_challenge: challenge.to_owned(),
        scopes: vec![
            "openid".to_owned(),
            "email".to_owned(),
            wrapt_integrations_google::CALENDAR_SCOPE.to_owned(),
        ],
        features: vec![],
    }
}

/// As [`auth_request`] for a consent that also asks for the `email` feature.
pub fn auth_request_with_email(state: &str, challenge: &str) -> AuthRequest {
    let mut request = auth_request(state, challenge);
    request
        .scopes
        .push(wrapt_integrations_api::dto::GMAIL_SEND_SCOPE.to_owned());
    request.features = vec!["email".to_owned()];
    request
}

pub fn s256(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// What an HTTP call answered.
pub struct Answer {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Answer {
    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    pub fn header(&self, name: &str) -> Option<String> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.clone())
    }
}

pub fn client() -> reqwest::Client {
    let _ = rustls::crypto::ring::default_provider().install_default();
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn answer(request: reqwest::RequestBuilder) -> Answer {
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or_default().to_owned()))
        .collect();
    let body = response.bytes().await.unwrap().to_vec();
    Answer {
        status,
        headers,
        body,
    }
}

pub async fn get(url: &str, bearer: Option<&str>) -> Answer {
    let mut request = client().get(url);
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    answer(request).await
}

pub async fn post_form(url: &str, form: &[(&str, &str)], bearer: Option<&str>) -> Answer {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form)
        .finish();
    let mut request = client()
        .post(url)
        .header("content-type", "application/x-www-form-urlencoded")
        .body(body);
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    answer(request).await
}

pub async fn post_json(url: &str, body: &Value, bearer: Option<&str>) -> Answer {
    let mut request = client()
        .post(url)
        .header("content-type", "application/json")
        .body(serde_json::to_vec(body).unwrap());
    if let Some(token) = bearer {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    answer(request).await
}

/// Wraps [`Tokens`] and serves a webhook endpoint (`path`, `secret`) that tests can change.
pub struct PushTokens {
    pub inner: Arc<Tokens>,
    pub endpoint: Mutex<Option<(String, String)>>,
}

impl PushTokens {
    pub fn new(inner: Arc<Tokens>, path: &str, secret: &str) -> Arc<Self> {
        Arc::new(Self {
            inner,
            endpoint: Mutex::new(Some((path.to_owned(), secret.to_owned()))),
        })
    }

    pub fn set_secret(&self, secret: &str) {
        if let Some(e) = self.endpoint.lock().unwrap().as_mut() {
            e.1 = secret.to_owned();
        }
    }
}

#[async_trait]
impl TokenSource for PushTokens {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        self.inner.access_token().await
    }

    async fn rejected(&self, used: &SecretString) {
        TokenSource::rejected(&*self.inner, used).await;
    }

    async fn webhook(&self) -> Result<Option<WebhookEndpoint>, ConnectorError> {
        Ok(self
            .endpoint
            .lock()
            .unwrap()
            .clone()
            .map(|(path, secret)| WebhookEndpoint {
                path,
                secret: Some(SecretString::from(secret)),
            }))
    }
}

pub const STREAM: &str = "google_calendar_event";

impl World {
    /// A sync call at the clock's time with a one-hour deadline.
    pub async fn sync(
        &self,
        cx: &ConnCtx,
        mode: SyncMode,
        cursor: Option<Value>,
        max_pages: u32,
    ) -> Result<SyncPage, ConnectorError> {
        let connector = self.dyn_connector();
        let source = connector.sync().expect("the connector syncs");
        let budget = Budget {
            deadline: Timestamp::from_jiff(cx.now.as_jiff() + jiff::SignedDuration::from_hours(1)),
            max_pages,
            since: None,
        };
        source.sync(cx, STREAM, mode, cursor, budget).await
    }

    /// Syncs until `done`, returning every page.
    pub async fn sync_all(
        &self,
        cx: &ConnCtx,
        mode: SyncMode,
        mut cursor: Option<Value>,
        max_pages: u32,
    ) -> Vec<SyncPage> {
        let mut pages = Vec::new();
        for _ in 0..50 {
            let page = self.sync(cx, mode, cursor.take(), max_pages).await.unwrap();
            cursor.clone_from(&page.cursor);
            let done = page.done;
            pages.push(page);
            if done {
                return pages;
            }
        }
        panic!("the run did not finish");
    }

    /// A [`ConnCtx`] at `now` (the clock and the fake move together).
    pub fn conn_ctx_at(&self, now: &str) -> ConnCtx {
        self.clock.set(ts(now));
        self.fake.set_now(ts(now));
        self.conn_ctx()
    }
}

pub fn events(items: &[NormalizedItem]) -> Vec<(&NormalizedItem, &GoogleCalendarEventSyncedV1)> {
    items
        .iter()
        .filter_map(|i| match &i.payload {
            ItemPayload::GoogleCalendarEvent(p) => Some((i, &**p)),
            _ => None,
        })
        .collect()
}

pub fn markers(items: &[NormalizedItem]) -> Vec<&GoogleCalendarResyncedV1> {
    items
        .iter()
        .filter_map(|i| match &i.payload {
            ItemPayload::GoogleCalendarResynced(r) => Some(r),
            _ => None,
        })
        .collect()
}

pub fn ids(items: &[NormalizedItem]) -> Vec<String> {
    events(items)
        .iter()
        .map(|(_, p)| p.event.id.clone())
        .collect()
}

pub fn all_items(pages: &[SyncPage]) -> Vec<NormalizedItem> {
    pages.iter().flat_map(|p| p.items.clone()).collect()
}

/// The number of requests the fake saw whose path ends with `suffix`.
pub fn count_requests(fake: &FakeGoogle, suffix: &str) -> usize {
    fake.requests()
        .iter()
        .filter(|r| r.path.ends_with(suffix))
        .count()
}

pub fn recordings(
    items: &[NormalizedItem],
) -> Vec<&wrapt_integrations_api::events::GoogleMeetRecordingSyncedV1> {
    items
        .iter()
        .filter_map(|i| match &i.payload {
            ItemPayload::GoogleMeetRecording(p) => Some(&**p),
            _ => None,
        })
        .collect()
}

impl World {
    /// A `google_meet_recording` sync call at the clock's time.
    pub async fn meet_sync(
        &self,
        cx: &ConnCtx,
        mode: SyncMode,
        cursor: Option<Value>,
        max_pages: u32,
        since: Option<Timestamp>,
    ) -> Result<SyncPage, ConnectorError> {
        let connector = self.dyn_connector();
        let source = connector.sync().expect("the connector syncs");
        let budget = Budget {
            deadline: Timestamp::from_jiff(cx.now.as_jiff() + jiff::SignedDuration::from_hours(1)),
            max_pages,
            since,
        };
        source.sync(cx, MEET_STREAM, mode, cursor, budget).await
    }

    /// Runs the Meet stream until `done`, returning every page.
    pub async fn meet_sync_all(
        &self,
        cx: &ConnCtx,
        mode: SyncMode,
        mut cursor: Option<Value>,
        max_pages: u32,
        since: Option<Timestamp>,
    ) -> Vec<SyncPage> {
        let mut pages = Vec::new();
        for _ in 0..100 {
            let page = self
                .meet_sync(cx, mode, cursor.take(), max_pages, since)
                .await
                .unwrap();
            cursor.clone_from(&page.cursor);
            let done = page.done;
            pages.push(page);
            if done {
                return pages;
            }
        }
        panic!("the run did not finish");
    }

    /// Only the calendar scope is granted.
    pub fn grant_calendar_only(&self) {
        *self.granted_scopes.lock().unwrap() = vec![
            "openid".to_owned(),
            wrapt_integrations_google::CALENDAR_SCOPE.to_owned(),
        ];
    }
}
