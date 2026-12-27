//! Test doubles: a gate that records, a token source, a scripted Campaigns directory, and a rig
//! wiring the connector to a wiremock Graph API with recorded, fictional fixtures.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use secrecy::SecretString;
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
use wrapt_integrations_meta_ads::MetaAdsConnector;

pub const TOKEN: &str = "EAAB-fictional-token-0123456789";
pub const ACCOUNT_A: &str = "1110000000001";
pub const ACCOUNT_B: &str = "1110000000002";
pub const CAMPAIGN_1: &str = "2200000000001";
pub const CAMPAIGN_2: &str = "2200000000002";
pub const INSIGHT_FIELDS: &str =
    "campaign_id,campaign_name,spend,impressions,clicks,account_currency";
pub const ADSET_FIELDS: &str =
    "campaign_id,adset_id,adset_name,spend,impressions,clicks,account_currency";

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

pub struct Key(pub String);

#[async_trait]
impl TokenSource for Key {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(SecretString::from(self.0.clone()))
    }

    async fn rejected(&self, _used: &SecretString) {}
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

pub fn with_reach(mut r: AdRunRequest, object: &str) -> AdRunRequest {
    r.want_reach.push(AdReachRequest {
        object_id: object.to_owned(),
        from: r.window_from,
        to: r.window_to,
    });
    r
}

pub struct Rig {
    pub server: MockServer,
    pub connector: Arc<MetaAdsConnector>,
    pub dir: Arc<TestDir>,
    pub gate: Arc<Gate>,
    pub clock: Arc<ManualClock>,
    pub conn: ConnectionId,
    /// The `act_<id>` that `{{ACT}}` in a fixture stands for (paging links).
    pub act: Mutex<String>,
}

pub fn now() -> Timestamp {
    "2026-11-29T10:00:00Z".parse().unwrap()
}

impl Rig {
    pub async fn new() -> Self {
        let server = MockServer::start().await;
        let dir = Arc::new(TestDir::default());
        let handle = AdImportHandle::new();
        assert!(handle.set(dir.clone()));
        let clock = Arc::new(ManualClock::new(now()));
        let base = Url::parse(&server.uri()).unwrap();
        let connector =
            MetaAdsConnector::new(base, handle, clock.clone()).expect("a loopback URL is usable");
        Self {
            server,
            connector,
            dir,
            gate: Arc::new(Gate::default()),
            clock,
            conn: ConnectionId::new(),
            act: Mutex::new("act_1110000000001".to_owned()),
        }
    }

    pub fn body(&self, name: &str) -> String {
        fixture(name).replace("{{BASE}}", &self.server.uri())
    }

    /// Mounts `name` for `GET path` with the given query parameters.
    pub async fn mount(&self, p: &str, query: &[(&str, &str)], status: u16, name: &str) {
        self.mount_with(p, query, &[], status, name, &[]).await;
    }

    pub async fn mount_with(
        &self,
        p: &str,
        query: &[(&str, &str)],
        missing: &[&str],
        status: u16,
        name: &str,
        headers: &[(&str, &str)],
    ) {
        let mut mock = Mock::given(method("GET")).and(path(p.to_owned()));
        for (k, v) in query {
            mock = mock.and(query_param(*k, *v));
        }
        for k in missing {
            mock = mock.and(query_param_is_missing(*k));
        }
        let body = self
            .body(name)
            .replace("{{ACT}}", &self.act.lock().unwrap());
        let mut resp = ResponseTemplate::new(status).set_body_raw(body, "application/json");
        for (k, v) in headers {
            resp = resp.insert_header(*k, *v);
        }
        mock.respond_with(resp).mount(&self.server).await;
    }

    /// The common reads of an account: the account itself, its ads, and an insights window.
    pub async fn mount_account(&self, account: &str, from: &str, to: &str) {
        *self.act.lock().unwrap() = format!("act_{account}");
        let act = format!("/v26.0/act_{account}");
        self.mount(&act, &[], 200, "account").await;
        let range = format!(r#"{{"since":"{from}","until":"{to}"}}"#);
        self.mount_with(
            &format!("{act}/insights"),
            &[
                ("level", "campaign"),
                ("time_increment", "1"),
                ("time_range", &range),
                ("fields", INSIGHT_FIELDS),
            ],
            &["after"],
            200,
            "insights_campaign_page1",
            &[],
        )
        .await;
        self.mount(
            &format!("{act}/insights"),
            &[("level", "campaign"), ("after", "b")],
            200,
            "insights_campaign_page2",
        )
        .await;
        self.mount(&format!("{act}/ads"), &[], 200, "ads_url_tags")
            .await;
    }

    pub async fn mount_discovery(&self) {
        self.mount("/v26.0/me/adaccounts", &[], 200, "adaccounts")
            .await;
        self.mount("/v26.0/debug_token", &[], 200, "debug_token")
            .await;
    }

    pub fn ctx(&self, config: Value) -> ConnCtx {
        ConnCtx {
            connection: ConnectionInfo {
                id: self.conn,
                provider: "meta_ads".to_owned(),
                scope_kind: ScopeKind::Org,
                external_account_id: "9000000000001".to_owned(),
                owner_user_id: None,
                status: Status::Active,
                config,
                metadata: json!({}),
                granted_scopes: vec![],
            },
            tokens: Arc::new(Key(TOKEN.to_owned())),
            gate: self.gate.clone(),
            now: now(),
        }
    }

    pub fn budget() -> Budget {
        Budget {
            deadline: "2026-11-29T10:05:00Z".parse().unwrap(),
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
            .sync(&ctx, "meta_ad_report_day", mode, cursor, Self::budget())
            .await
    }

    /// As [`Self::sync_with`] with a given budget.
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
                "meta_ad_report_day",
                SyncMode::Incremental,
                cursor,
                budget,
            )
            .await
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
            secrets.insert("access_token".to_owned(), SecretString::from(s));
        }
        let config: Map<String, Value> = config.as_object().cloned().unwrap_or_default();
        self.connector
            .connect()
            .connect(&ctx, &ConnectInput { config, secrets })
            .await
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
