//! Test doubles: a gate that records, token sources, a scripted Campaigns directory, and a rig
//! wiring the connector to a wiremock LinkedIn API with recorded, fictional fixtures.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, Value, json};
use url::Url;
use uuid::Uuid;
use wiremock::matchers::{method, path, query_param, query_param_is_missing};
use wiremock::{Mock, MockServer, ResponseTemplate};
use wrapt_core::Ctx;
use wrapt_core::time::{Date, ManualClock, Timestamp};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::ads::{
    AdImportDirectory, AdImportHandle, AdReachRequest, AdReportDayV1, AdReportRunV1, AdRequestKind,
    AdRunRequest, FailureKind,
};
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    Budget, CallGate, CallOutcome, ConnCtx, ConnectCtx, ConnectInput, ConnectionInfo, Connector,
    ConnectorError, Discovered, ItemPayload, NormalizedItem, SyncMode, SyncPage, TokenSource,
};
use wrapt_integrations_linkedin_ads::sync::{CAMPAIGN_SEARCH, DAILY_FIELDS};
use wrapt_integrations_linkedin_ads::{LinkedinAdsConnector, LinkedinSettings};

pub const TOKEN: &str = "AQX-fictional-access-0123456789";
pub const REFRESH: &str = "AQX-fictional-refresh-9876543210";
pub const CLIENT_ID: &str = "client-fictional-1";
pub const CLIENT_SECRET: &str = "secret-fictional-1";
pub const ACCOUNT_A: &str = "5100000001";
pub const ACCOUNT_B: &str = "5100000002";
pub const CAMPAIGN_1: &str = "7100000001";
pub const CAMPAIGN_2: &str = "7100000002";
pub const STREAM: &str = "linkedin_ad_report_day";

pub fn fixture(name: &str) -> String {
    std::fs::read_to_string(format!(
        "{}/tests/fixtures/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap_or_else(|e| panic!("fixture {name}: {e}"))
}

pub fn date(s: &str) -> Date {
    s.parse().unwrap()
}

pub fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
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

/// A static token.
pub struct Key(pub String);

#[async_trait]
impl TokenSource for Key {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(SecretString::from(self.0.clone()))
    }

    async fn rejected(&self, _used: &SecretString) {}
}

/// A token source that, like the core's, hands out a new token after `rejected` (a refresh), or
/// fails with the scripted error.
pub struct Refreshing {
    tokens: Vec<String>,
    index: AtomicUsize,
    pub rejected_calls: AtomicUsize,
    pub refresh_error: Mutex<Option<ConnectorError>>,
    /// A failure the next `rejected_checked` reports once (a refresh that could not run), with
    /// the token unchanged.
    pub refresh_hiccup: Mutex<Option<ConnectorError>>,
}

impl Refreshing {
    pub fn new(tokens: &[&str]) -> Arc<Self> {
        Arc::new(Self {
            tokens: tokens.iter().map(|t| (*t).to_owned()).collect(),
            index: AtomicUsize::new(0),
            rejected_calls: AtomicUsize::new(0),
            refresh_error: Mutex::new(None),
            refresh_hiccup: Mutex::new(None),
        })
    }
}

#[async_trait]
impl TokenSource for Refreshing {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        let i = self.index.load(Ordering::SeqCst);
        if i > 0
            && let Some(error) = self.refresh_error.lock().unwrap().clone()
        {
            return Err(error);
        }
        Ok(SecretString::from(
            self.tokens[i.min(self.tokens.len() - 1)].clone(),
        ))
    }

    async fn rejected(&self, used: &SecretString) {
        let _ = self.rejected_checked(used).await;
    }

    async fn rejected_checked(&self, _used: &SecretString) -> Result<(), ConnectorError> {
        self.rejected_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = self.refresh_hiccup.lock().unwrap().take() {
            return Err(error);
        }
        self.index.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}

/// A scripted Campaigns directory.
#[derive(Default)]
pub struct TestDir {
    pub requests: Mutex<Vec<AdRunRequest>>,
    pub plan_calls: AtomicUsize,
    pub failures: Mutex<Vec<(Uuid, FailureKind, String)>>,
    pub seen: Mutex<Vec<(String, ConnectionId)>>,
}

impl TestDir {
    pub fn set(&self, requests: Vec<AdRunRequest>) {
        *self.requests.lock().unwrap() = requests;
    }

    pub fn failures(&self) -> Vec<(Uuid, FailureKind, String)> {
        self.failures.lock().unwrap().clone()
    }
}

#[async_trait]
impl AdImportDirectory for TestDir {
    async fn plan(
        &self,
        cx: &Ctx,
        provider: &str,
        connection_id: ConnectionId,
    ) -> Result<Vec<AdRunRequest>, IntegrationsError> {
        assert!(cx.principal().is_system(), "plan is a system call");
        self.plan_calls.fetch_add(1, Ordering::SeqCst);
        self.seen
            .lock()
            .unwrap()
            .push((provider.to_owned(), connection_id));
        Ok(self.requests.lock().unwrap().clone())
    }

    async fn report_failure(
        &self,
        cx: &Ctx,
        run_id: Uuid,
        kind: FailureKind,
        detail: &str,
    ) -> Result<(), IntegrationsError> {
        assert!(
            cx.principal().is_system(),
            "report_failure is a system call"
        );
        self.failures
            .lock()
            .unwrap()
            .push((run_id, kind, detail.to_owned()));
        Ok(())
    }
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

pub fn with_reach(mut r: AdRunRequest, object: &str, from: &str, to: &str) -> AdRunRequest {
    r.want_reach.push(AdReachRequest {
        object_id: object.to_owned(),
        from: date(from),
        to: date(to),
    });
    r
}

pub fn now() -> Timestamp {
    ts("2026-11-29T10:00:00Z")
}

/// `{"year":..,"month":..,"day":..}` of a date string.
pub fn side(day: &str) -> Value {
    let d = date(day).as_jiff();
    json!({"year": d.year(), "month": d.month(), "day": d.day()})
}

/// One daily analytics element.
pub fn element(campaign: &str, day: &str, cost: &str) -> Value {
    json!({"dateRange": {"start": side(day), "end": side(day)},
        "pivotValues": [format!("urn:li:sponsoredCampaign:{campaign}")],
        "costInLocalCurrency": cost, "impressions": 10, "clicks": 1})
}

pub fn elements_body(elements: &[Value]) -> String {
    json!({"paging": {"start": 0, "count": elements.len(), "links": []}, "elements": elements})
        .to_string()
}

/// A reach answer over `from..=to` for one campaign.
pub fn reach_body(campaign: &str, from: &str, to: &str, reach: i64) -> String {
    json!({"elements": [{"dateRange": {"start": side(from), "end": side(to)},
        "pivotValues": [format!("urn:li:sponsoredCampaign:{campaign}")],
        "approximateMemberReach": reach}]})
    .to_string()
}

pub fn restli_range(from: &str, to: &str) -> String {
    let (f, t) = (date(from).as_jiff(), date(to).as_jiff());
    format!(
        "(start:(year:{},month:{},day:{}),end:(year:{},month:{},day:{}))",
        f.year(),
        f.month(),
        f.day(),
        t.year(),
        t.month(),
        t.day()
    )
}

pub struct Rig {
    pub server: MockServer,
    pub connector: Arc<LinkedinAdsConnector>,
    pub dir: Arc<TestDir>,
    pub gate: Arc<Gate>,
    pub clock: Arc<ManualClock>,
    pub conn: ConnectionId,
}

impl Rig {
    pub async fn new() -> Self {
        Self::build(false).await
    }

    /// A rig whose server settings hold the LinkedIn app's credentials.
    pub async fn with_client() -> Self {
        Self::build(true).await
    }

    async fn build(client: bool) -> Self {
        let server = MockServer::start().await;
        let dir = Arc::new(TestDir::default());
        let handle = AdImportHandle::new();
        assert!(handle.set(dir.clone()));
        let clock = Arc::new(ManualClock::new(now()));
        let base = Url::parse(&server.uri()).unwrap();
        let settings = LinkedinSettings {
            token_url: base.join("/oauth/v2/accessToken").unwrap(),
            base_url: base,
            client_id: client.then(|| CLIENT_ID.to_owned()),
            client_secret: client.then(|| SecretString::from(CLIENT_SECRET)),
        };
        let connector = LinkedinAdsConnector::new(settings, handle, clock.clone())
            .expect("loopback URLs are usable");
        Self {
            server,
            connector,
            dir,
            gate: Arc::new(Gate::default()),
            clock,
            conn: ConnectionId::new(),
        }
    }

    pub fn body(&self, name: &str) -> String {
        fixture(name)
    }

    /// Mounts `name` for `GET path` with the given decoded query parameters.
    pub async fn mount(&self, p: &str, query: &[(&str, &str)], status: u16, name: &str) {
        self.mount_body(p, query, &[], status, self.body(name), &[])
            .await;
    }

    pub async fn mount_body(
        &self,
        p: &str,
        query: &[(&str, &str)],
        missing: &[&str],
        status: u16,
        body: String,
        headers: &[(&str, &str)],
    ) {
        let mut mock = Mock::given(method("GET")).and(path(p.to_owned()));
        for (k, v) in query {
            mock = mock.and(query_param(*k, *v));
        }
        for k in missing {
            mock = mock.and(query_param_is_missing(*k));
        }
        let mut resp = ResponseTemplate::new(status).set_body_raw(body, "application/json");
        for (k, v) in headers {
            resp = resp.insert_header(*k, *v);
        }
        mock.respond_with(resp).mount(&self.server).await;
    }

    /// `POST path` answers `status` with a fixture.
    pub async fn mount_post(&self, p: &str, status: u16, name: &str) {
        Mock::given(method("POST"))
            .and(path(p.to_owned()))
            .respond_with(
                ResponseTemplate::new(status).set_body_raw(self.body(name), "application/json"),
            )
            .mount(&self.server)
            .await;
    }

    /// The account read and the two name pages of an account.
    pub async fn mount_account(&self, account: &str) {
        let p = format!("/rest/adAccounts/{account}");
        self.mount(&p, &[], 200, "adaccount").await;
        self.mount_names(account).await;
    }

    pub async fn mount_names(&self, account: &str) {
        let p = format!("/rest/adAccounts/{account}/adCampaigns");
        let base = [
            ("q", "search"),
            ("search", CAMPAIGN_SEARCH),
            ("pageSize", "1000"),
        ];
        self.mount_body(
            &p,
            &base,
            &["pageToken"],
            200,
            self.body("adcampaigns_page1"),
            &[],
        )
        .await;
        let mut second = base.to_vec();
        second.push(("pageToken", "camp=two/token+2"));
        self.mount(&p, &second, 200, "adcampaigns_page2").await;
    }

    /// Mounts a daily analytics chunk of `account` over `from..=to`.
    pub async fn mount_chunk(
        &self,
        account: &str,
        from: &str,
        to: &str,
        status: u16,
        body: String,
    ) {
        self.mount_body(
            "/rest/adAnalytics",
            &[
                ("q", "analytics"),
                ("pivot", "CAMPAIGN"),
                ("timeGranularity", "DAILY"),
                ("dateRange", &restli_range(from, to)),
                (
                    "accounts",
                    &format!("List(urn:li:sponsoredAccount:{account})"),
                ),
                ("fields", DAILY_FIELDS),
            ],
            &[],
            status,
            body,
            &[],
        )
        .await;
    }

    pub async fn mount_reach(&self, campaign: &str, from: &str, to: &str, body: String) {
        self.mount_body(
            "/rest/adAnalytics",
            &[
                ("q", "analytics"),
                ("pivot", "CAMPAIGN"),
                ("timeGranularity", "ALL"),
                ("dateRange", &restli_range(from, to)),
                (
                    "campaigns",
                    &format!("List(urn:li:sponsoredCampaign:{campaign})"),
                ),
            ],
            &[],
            200,
            body,
            &[],
        )
        .await;
    }

    pub async fn mount_discovery(&self) {
        let p = "/rest/adAccounts";
        self.mount_body(
            p,
            &[("q", "search"), ("pageSize", "1000")],
            &["pageToken"],
            200,
            self.body("adaccounts_page1"),
            &[],
        )
        .await;
        self.mount(
            p,
            &[
                ("q", "search"),
                ("pageSize", "1000"),
                ("pageToken", "page=two/token+1"),
            ],
            200,
            "adaccounts_page2",
        )
        .await;
    }

    pub fn ctx_with(
        &self,
        config: Value,
        metadata: Value,
        tokens: Arc<dyn TokenSource>,
    ) -> ConnCtx {
        ConnCtx {
            connection: ConnectionInfo {
                id: self.conn,
                provider: "linkedin_ads".to_owned(),
                scope_kind: ScopeKind::Org,
                external_account_id: "linkedin-ads".to_owned(),
                owner_user_id: None,
                status: Status::Active,
                config,
                metadata,
                granted_scopes: vec![],
            },
            tokens,
            gate: self.gate.clone(),
            now: now(),
        }
    }

    pub fn ctx(&self, config: Value) -> ConnCtx {
        self.ctx_with(
            config,
            json!({"refresh_token": false, "access_expires_at": "2027-01-15T08:00:00Z"}),
            Arc::new(Key(TOKEN.to_owned())),
        )
    }

    pub fn budget() -> Budget {
        Budget {
            deadline: ts("2026-11-29T10:05:00Z"),
            max_pages: 1000,
            since: None,
        }
    }

    pub async fn sync_with(
        &self,
        config: Value,
        mode: SyncMode,
        cursor: Option<Value>,
    ) -> Result<SyncPage, ConnectorError> {
        let ctx = self.ctx(config);
        self.connector
            .sync()
            .expect("a sync source")
            .sync(&ctx, STREAM, mode, cursor, Self::budget())
            .await
    }

    /// An incremental poll with a given budget and context.
    pub async fn sync_ctx(
        &self,
        ctx: &ConnCtx,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        self.connector
            .sync()
            .expect("a sync source")
            .sync(ctx, STREAM, SyncMode::Incremental, cursor, budget)
            .await
    }

    pub async fn sync_budget(
        &self,
        config: Value,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        let ctx = self.ctx(config);
        self.sync_ctx(&ctx, cursor, budget).await
    }

    /// An incremental poll with the default config and no cursor.
    pub async fn poll(&self) -> Result<SyncPage, ConnectorError> {
        self.sync_with(json!({}), SyncMode::Incremental, None).await
    }

    /// Runs the day's discovery on an empty plan and returns the resting cursor, so the next
    /// poll of the same day skips discovery. The plan is restored afterwards.
    pub async fn discovered_cursor(&self) -> Option<Value> {
        let saved = self.dir.requests.lock().unwrap().clone();
        self.dir.set(Vec::new());
        self.mount_discovery().await;
        let page = self.poll().await.expect("the discovery poll");
        self.dir.set(saved);
        page.cursor
    }

    pub async fn calls(&self) -> Vec<wiremock::Request> {
        self.server.received_requests().await.unwrap_or_default()
    }

    pub async fn calls_to(&self, p: &str) -> Vec<wiremock::Request> {
        self.calls()
            .await
            .into_iter()
            .filter(|r| r.url.path() == p)
            .collect()
    }

    pub async fn connect_with(
        &self,
        secrets: &[(&str, &str)],
        config: Value,
    ) -> Result<Discovered, ConnectorError> {
        let cx = Ctx::system("test", self.clock.clone());
        let ctx = ConnectCtx {
            cx: &cx,
            scope_kind: ScopeKind::Org,
            gate: self.gate.clone(),
            now: now(),
        };
        let secrets: BTreeMap<String, SecretString> = secrets
            .iter()
            .map(|(k, v)| ((*k).to_owned(), SecretString::from(*v)))
            .collect();
        let config: Map<String, Value> = config.as_object().cloned().unwrap_or_default();
        self.connector
            .connect()
            .connect(&ctx, &ConnectInput { config, secrets })
            .await
    }

    pub async fn connect(
        &self,
        secret: Option<&str>,
        config: Value,
    ) -> Result<Discovered, ConnectorError> {
        let secrets: Vec<(&str, &str)> = secret.map(|s| ("access_token", s)).into_iter().collect();
        self.connect_with(&secrets, config).await
    }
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

/// Whether `text` holds none of the secrets of the fixtures.
pub fn no_secret(text: &str) -> bool {
    [TOKEN, REFRESH, CLIENT_SECRET, "fictional-new"]
        .iter()
        .all(|s| !text.contains(s))
}

pub fn expose(s: &SecretString) -> String {
    s.expose_secret().to_owned()
}
