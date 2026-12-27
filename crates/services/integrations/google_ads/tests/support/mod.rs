//! Test doubles: a gate that records, a token source, a scripted Campaigns directory, and a rig
//! wiring the connector to a wiremock Google Ads API and token endpoint with recorded,
//! fictional fixtures.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use secrecy::SecretString;
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use wiremock::matchers::{method, path};
use wiremock::{Match, Mock, MockServer, Request, ResponseTemplate};
use wrapt_core::Ctx;
use wrapt_core::time::{Date, ManualClock, Timestamp};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::ads::{
    AdImportDirectory, AdImportHandle, AdReachRequest, AdReportDayV1, AdReportRunV1, AdRequestKind,
    AdRunRequest, FailureKind,
};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    Budget, CallGate, CallOutcome, ConnCtx, ConnectCtx, ConnectInput, ConnectionInfo,
    ConnectorError, Discovered, ItemPayload, NormalizedItem, SyncMode, SyncPage, TokenSource,
};
use wrapt_integrations_google_ads::client::{Client, Reader, Via};
use wrapt_integrations_google_ads::oauth::TokenExchange;
use wrapt_integrations_google_ads::{GoogleAdsConnector, GoogleAdsSettings};

pub const REFRESH_TOKEN: &str = "1//fictional-refresh-token-0123456789";
pub const CLIENT_ID: &str = "fictional-client.apps.example";
pub const CLIENT_SECRET: &str = "fictional-client-secret-abcdef";
pub const ACCESS_TOKEN: &str = "ya29.fictional-access-0001";

pub fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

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

/// The stored secret of the connection: the refresh token, handed out as the "access token" of
/// the API-key token source.
pub struct Key(pub String);

#[async_trait]
impl TokenSource for Key {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(SecretString::from(self.0.clone()))
    }

    async fn rejected(&self, _used: &SecretString) {}
}

/// A scripted Campaigns directory (used by the stream tests).
#[derive(Default)]
pub struct TestDir {
    pub requests: Mutex<Vec<AdRunRequest>>,
    pub plan_calls: AtomicUsize,
    pub failures: Mutex<Vec<(Uuid, FailureKind, String)>>,
}

#[async_trait]
impl AdImportDirectory for TestDir {
    async fn plan(
        &self,
        _cx: &Ctx,
        _provider: &str,
        _connection_id: ConnectionId,
    ) -> Result<Vec<AdRunRequest>, IntegrationsError> {
        self.plan_calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.requests.lock().unwrap().clone())
    }

    async fn report_failure(
        &self,
        _cx: &Ctx,
        run_id: Uuid,
        kind: FailureKind,
        detail: &str,
    ) -> Result<(), IntegrationsError> {
        self.failures
            .lock()
            .unwrap()
            .push((run_id, kind, detail.to_owned()));
        Ok(())
    }
}

pub fn now() -> Timestamp {
    "2026-11-29T10:00:00Z".parse().unwrap()
}

pub fn later(seconds: i64) -> Timestamp {
    Timestamp::from_microsecond(now().as_microsecond() + seconds * 1_000_000).unwrap()
}

/// The settings for a server at `base` (the token endpoint is `{base}/token`).
pub fn settings(base: &str) -> GoogleAdsSettings {
    GoogleAdsSettings {
        api_base_url: Url::parse(base).unwrap(),
        token_url: Url::parse(&format!("{base}/token")).unwrap(),
        client_id: CLIENT_ID.to_owned(),
        client_secret: SecretString::from(CLIENT_SECRET),
    }
}

/// A connector without a server, after `change` was applied to default test settings.
pub fn connector_with(
    change: impl FnOnce(&mut GoogleAdsSettings),
) -> Option<Arc<GoogleAdsConnector>> {
    let mut s = settings("http://127.0.0.1:9");
    change(&mut s);
    let clock = Arc::new(ManualClock::new(now()));
    GoogleAdsConnector::new(s, AdImportHandle::new(), clock)
}

/// Matches a `searchStream` body whose GAQL ends with `suffix`.
struct QueryEnds(String);

impl Match for QueryEnds {
    fn matches(&self, request: &Request) -> bool {
        serde_json::from_slice::<Value>(&request.body)
            .ok()
            .and_then(|v| v.get("query").and_then(Value::as_str).map(str::to_owned))
            .is_some_and(|q| q.ends_with(&self.0))
    }
}

/// Matches a `searchStream` body whose GAQL contains `needle`.
struct QueryHas(String);

impl Match for QueryHas {
    fn matches(&self, request: &Request) -> bool {
        serde_json::from_slice::<Value>(&request.body)
            .ok()
            .and_then(|v| v.get("query").and_then(Value::as_str).map(str::to_owned))
            .is_some_and(|q| q.contains(&self.0))
    }
}

/// Matches `login-customer-id` exactly, or its absence.
struct Login(Option<String>);

impl Match for Login {
    fn matches(&self, request: &Request) -> bool {
        let got = request
            .headers
            .get("login-customer-id")
            .and_then(|v| v.to_str().ok());
        got == self.0.as_deref()
    }
}

pub struct Rig {
    pub server: MockServer,
    pub connector: Arc<GoogleAdsConnector>,
    pub dir: Arc<TestDir>,
    pub gate: Arc<Gate>,
    pub clock: Arc<ManualClock>,
    pub conn: ConnectionId,
    pub base: Url,
    pub client: Client,
    pub tokens: Key,
}

impl Rig {
    pub async fn new() -> Self {
        let server = MockServer::start().await;
        let dir = Arc::new(TestDir::default());
        let handle = AdImportHandle::new();
        assert!(handle.set(dir.clone()));
        let clock = Arc::new(ManualClock::new(now()));
        let s = settings(&server.uri());
        let client = Client::new(
            TokenExchange::new(
                s.token_url.clone(),
                s.client_id.clone(),
                s.client_secret.clone(),
            )
            .expect("a token exchange"),
        )
        .expect("a client");
        let base = s.api_base_url.clone();
        let connector =
            GoogleAdsConnector::new(s, handle, clock.clone()).expect("a loopback URL is usable");
        Self {
            server,
            connector,
            dir,
            gate: Arc::new(Gate::default()),
            clock,
            conn: ConnectionId::new(),
            base,
            client,
            tokens: Key(REFRESH_TOKEN.to_owned()),
        }
    }

    /// A reader for one run of calls with the rig's own client.
    pub fn reader<'a>(&'a self, login: Option<&'a str>) -> Reader<'a> {
        self.client.reader(Via {
            base: &self.base,
            gate: &*self.gate,
            tokens: &self.tokens,
            now: now(),
            gate_key: "google_ads:test",
            login_customer_id: login,
        })
    }

    pub async fn mount_token(&self, status: u16, name: &str) {
        Mock::given(method("POST"))
            .and(path("/token"))
            .respond_with(
                ResponseTemplate::new(status).set_body_raw(fixture(name), "application/json"),
            )
            .mount(&self.server)
            .await;
    }

    pub async fn mount_accessible(&self, status: u16, name: &str) {
        Mock::given(method("GET"))
            .and(path("/v26/customers:listAccessibleCustomers"))
            .respond_with(
                ResponseTemplate::new(status).set_body_raw(fixture(name), "application/json"),
            )
            .mount(&self.server)
            .await;
    }

    /// As [`Self::mount_accessible`], for the next call only.
    pub async fn mount_accessible_once(&self, status: u16, name: &str) {
        Mock::given(method("GET"))
            .and(path("/v26/customers:listAccessibleCustomers"))
            .respond_with(
                ResponseTemplate::new(status).set_body_raw(fixture(name), "application/json"),
            )
            .up_to_n_times(1)
            .mount(&self.server)
            .await;
    }

    /// `POST .../customers/{customer}/googleAds:searchStream` for a query ending with
    /// `query_ends` and the given `login-customer-id` (or none).
    pub async fn mount_search(
        &self,
        customer: &str,
        login: Option<&str>,
        query_ends: &str,
        status: u16,
        name: &str,
    ) {
        Mock::given(method("POST"))
            .and(path(format!(
                "/v26/customers/{customer}/googleAds:searchStream"
            )))
            .and(QueryEnds(query_ends.to_owned()))
            .and(Login(login.map(str::to_owned)))
            .respond_with(
                ResponseTemplate::new(status).set_body_raw(fixture(name), "application/json"),
            )
            .mount(&self.server)
            .await;
    }

    /// As [`Self::mount_search`], for a query that contains `needle` and a literal body.
    pub async fn mount_search_has(&self, customer: &str, needle: &str, status: u16, body: String) {
        Mock::given(method("POST"))
            .and(path(format!(
                "/v26/customers/{customer}/googleAds:searchStream"
            )))
            .and(QueryHas(needle.to_owned()))
            .respond_with(ResponseTemplate::new(status).set_body_raw(body, "application/json"))
            .mount(&self.server)
            .await;
    }

    pub async fn mount_search_raw(&self, customer: &str, body: &str) {
        Mock::given(method("POST"))
            .and(path(format!(
                "/v26/customers/{customer}/googleAds:searchStream"
            )))
            .respond_with(
                ResponseTemplate::new(200).set_body_raw(body.to_owned(), "application/json"),
            )
            .mount(&self.server)
            .await;
    }

    pub fn ctx_at(&self, config: Value, at: Timestamp) -> ConnCtx {
        ConnCtx {
            connection: ConnectionInfo {
                id: self.conn,
                provider: "google_ads".to_owned(),
                scope_kind: ScopeKind::Org,
                external_account_id: "9990000001".to_owned(),
                owner_user_id: None,
                status: Status::Active,
                config,
                metadata: json!({}),
                granted_scopes: vec![],
            },
            tokens: Arc::new(Key(REFRESH_TOKEN.to_owned())),
            gate: self.gate.clone(),
            now: at,
        }
    }

    pub fn ctx(&self, config: Value) -> ConnCtx {
        self.ctx_at(config, now())
    }

    pub async fn calls(&self) -> Vec<Request> {
        self.server.received_requests().await.unwrap_or_default()
    }

    pub async fn token_calls(&self) -> Vec<Request> {
        self.calls()
            .await
            .into_iter()
            .filter(|r| r.url.path() == "/token")
            .collect()
    }

    pub async fn connect(
        &self,
        secret: Option<&str>,
        config: Value,
    ) -> Result<Discovered, ConnectorError> {
        let cx = Ctx::system("test", self.clock.clone());
        let ctx = ConnectCtx {
            cx: &cx,
            scope_kind: ScopeKind::Org,
            gate: self.gate.clone(),
            now: now(),
        };
        let mut secrets = BTreeMap::new();
        if let Some(s) = secret {
            secrets.insert("ads_refresh_token".to_owned(), SecretString::from(s));
        }
        let config: Map<String, Value> = config.as_object().cloned().unwrap_or_default();
        self.connector
            .connect()
            .connect(&ctx, &ConnectInput { config, secrets })
            .await
    }
}

use wrapt_integrations_api::sdk::Connector as _;

pub const ACCOUNT: &str = "1110000001";

pub fn date(s: &str) -> Date {
    s.parse().unwrap()
}

pub fn request(account: &str, from: &str, to: &str) -> AdRunRequest {
    AdRunRequest {
        run_id: Uuid::now_v7(),
        platform_account_id: account.to_owned(),
        kind: AdRequestKind::Daily,
        window_from: date(from),
        window_to: date(to),
        want_reach: Vec::new(),
        project: None,
    }
}

pub fn with_reach(mut r: AdRunRequest, object: &str) -> AdRunRequest {
    r.want_reach.push(AdReachRequest {
        object_id: object.to_owned(),
        from: r.window_from,
        to: r.window_to,
    });
    r
}

impl TestDir {
    pub fn set(&self, requests: Vec<AdRunRequest>) {
        *self.requests.lock().unwrap() = requests;
    }
}

/// The resting cursor after today's discovery (the account is reached directly).
pub fn resting() -> Option<Value> {
    Some(json!({"v": 1, "discovery_day": "2026-11-29", "routes": {ACCOUNT: null}}))
}

pub fn days(page: &SyncPage) -> Vec<AdReportDayV1> {
    page.items
        .iter()
        .filter_map(|i: &NormalizedItem| match &i.payload {
            ItemPayload::AdReportDay(d) => Some((**d).clone()),
            _ => None,
        })
        .collect()
}

pub fn runs(page: &SyncPage) -> Vec<AdReportRunV1> {
    page.items
        .iter()
        .filter_map(|i: &NormalizedItem| match &i.payload {
            ItemPayload::AdReportRun(r) => Some((**r).clone()),
            _ => None,
        })
        .collect()
}

/// A `searchStream` body of campaign rows: `(campaign id, day, cost micros)`.
pub fn campaign_body(rows: &[(&str, &str, &str)]) -> String {
    let results: Vec<Value> = rows
        .iter()
        .map(|(id, day, micros)| {
            json!({
                "campaign": {"id": id, "name": format!("Campaign {id}")},
                "metrics": {"clicks": "1", "costMicros": micros, "impressions": "10"},
                "segments": {"date": day},
            })
        })
        .collect();
    json!([{"results": results, "requestId": "req-fictional-g1"}]).to_string()
}

impl Rig {
    pub fn budget() -> Budget {
        Budget {
            deadline: "2026-11-29T10:05:00Z".parse().unwrap(),
            max_pages: 1000,
            since: None,
        }
    }

    pub async fn sync_budget(
        &self,
        config: Value,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        let ctx = self.ctx(config);
        self.connector
            .sync()
            .expect("a sync source")
            .sync(
                &ctx,
                "google_ad_report_day",
                SyncMode::Incremental,
                cursor,
                budget,
            )
            .await
    }

    pub async fn sync_with(
        &self,
        config: Value,
        cursor: Option<Value>,
    ) -> Result<SyncPage, ConnectorError> {
        self.sync_budget(config, cursor, Self::budget()).await
    }

    /// The GAQL texts of every `searchStream` call so far.
    pub async fn queries(&self) -> Vec<String> {
        self.calls()
            .await
            .iter()
            .filter(|r| r.url.path().ends_with("searchStream"))
            .filter_map(|r| {
                serde_json::from_slice::<Value>(&r.body)
                    .ok()?
                    .get("query")?
                    .as_str()
                    .map(str::to_owned)
            })
            .collect()
    }

    /// The usual reads of an account: token and the customer facts.
    pub async fn mount_basics(&self) {
        self.mount_token(200, "token").await;
        self.mount_search(ACCOUNT, None, "FROM customer", 200, "customer_1110000001")
            .await;
    }
}
