//! Test doubles shared by the connector tests: a gate that records, a token source that mints
//! through the connector's refresher and caches (as the core does), a host with one connection,
//! and a rig that wires the connector to the fake Zoom.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, Value, json};
use wrapt_core::Actor;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{ManualClock, Timestamp};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    Budget, CallGate, CallOutcome, ConnCtx, ConnSelector, ConnectCtx, ConnectInput, ConnectionInfo,
    Connector as _, ConnectorError, CredentialKind, Host, NormalizedItem, RefreshCtx, SyncMode,
    SyncPage, TokenSource,
};
use wrapt_integrations_zoom::fake::{FakeZoom, Fixtures};
use wrapt_integrations_zoom::{ZoomConnector, ZoomSettings};

type Hook = Box<dyn FnMut(usize) + Send>;

/// Records admissions and outcomes; `on_admit` runs before the n-th admission (1-based).
#[derive(Default)]
pub struct Gate {
    pub admitted: Mutex<Vec<(String, u32)>>,
    pub outcomes: Mutex<Vec<CallOutcome>>,
    hook: Mutex<Option<Hook>>,
}

impl Gate {
    pub fn on_admit(&self, hook: impl FnMut(usize) + Send + 'static) {
        *self.hook.lock().unwrap() = Some(Box::new(hook));
    }

    pub fn keys(&self) -> Vec<String> {
        self.admitted
            .lock()
            .unwrap()
            .iter()
            .map(|(k, _)| k.clone())
            .collect()
    }
}

#[async_trait]
impl CallGate for Gate {
    async fn admit(&self, key: &str, per_minute: u32) -> Result<(), ConnectorError> {
        let n = {
            let mut admitted = self.admitted.lock().unwrap();
            admitted.push((key.to_owned(), per_minute));
            admitted.len()
        };
        if let Some(hook) = self.hook.lock().unwrap().as_mut() {
            hook(n);
        }
        Ok(())
    }

    async fn record(&self, outcome: CallOutcome) {
        self.outcomes.lock().unwrap().push(outcome);
    }
}

/// Mints through the connector's refresher and caches the token, as the core's token source
/// does: one mint serves every call until a call rejects it.
pub struct Minter {
    connector: Arc<ZoomConnector>,
    gate: Arc<Gate>,
    now: Timestamp,
    info: ConnectionInfo,
    cached: Mutex<Option<SecretString>>,
    pub mints: AtomicUsize,
}

#[async_trait]
impl TokenSource for Minter {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        if let Some(token) = self.cached.lock().unwrap().clone() {
            return Ok(token);
        }
        let issued = self
            .connector
            .refresher()
            .expect("a refresher")
            .refresh(
                &RefreshCtx {
                    connection: &self.info,
                    kind: CredentialKind::AppInstallation,
                    gate: self.gate.clone(),
                    now: self.now,
                },
                None,
            )
            .await?;
        self.mints.fetch_add(1, Ordering::SeqCst);
        *self.cached.lock().unwrap() = Some(issued.token.clone());
        Ok(issued.token)
    }

    async fn rejected(&self, used: &SecretString) {
        let mut cached = self.cached.lock().unwrap();
        if cached
            .as_ref()
            .is_some_and(|c| c.expose_secret() == used.expose_secret())
        {
            *cached = None;
        }
    }
}

pub struct TestHost {
    pub conn: Mutex<Option<ConnCtx>>,
}

#[async_trait]
impl Host for TestHost {
    async fn conn_ctx(
        &self,
        _cx: &Ctx,
        provider: &str,
        selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError> {
        assert_eq!(provider, "zoom");
        assert!(matches!(selector, ConnSelector::FirstActive));
        Ok(self.conn.lock().unwrap().clone())
    }

    async fn active_connections(
        &self,
        _cx: &Ctx,
        _provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError> {
        Ok(self
            .conn
            .lock()
            .unwrap()
            .iter()
            .map(|c| c.connection.clone())
            .collect())
    }

    async fn update_metadata(
        &self,
        _cx: &Ctx,
        _id: ConnectionId,
        _metadata: Value,
    ) -> Result<(), IntegrationsError> {
        Ok(())
    }
}

pub struct Rig {
    pub fake: Arc<FakeZoom>,
    pub connector: Arc<ZoomConnector>,
    pub gate: Arc<Gate>,
    pub clock: Arc<ManualClock>,
    pub host: Arc<TestHost>,
    pub minter: Arc<Minter>,
    pub info: ConnectionInfo,
}

pub fn settings_for(fake: &FakeZoom, backfill_days: i64) -> ZoomSettings {
    let mut settings = ZoomSettings::new(
        fake.account_id(),
        fake.client_id(),
        SecretString::from(fake.client_secret()),
    );
    settings.base_url = fake.base_url();
    settings.oauth_url = fake.oauth_url();
    settings.backfill_days = backfill_days;
    settings
}

impl Rig {
    pub async fn new() -> Self {
        Self::with_backfill_days(30).await
    }

    pub async fn with_backfill_days(days: i64) -> Self {
        let fake = Arc::new(FakeZoom::start(Fixtures::load_default()).await);
        let connector = ZoomConnector::new(settings_for(&fake, days)).expect("a loopback URL");
        let clock = Arc::new(ManualClock::new(fake.now()));
        let host = Arc::new(TestHost {
            conn: Mutex::new(None),
        });
        connector.bind_host(host.clone());
        let info = ConnectionInfo {
            id: ConnectionId::new(),
            provider: "zoom".to_owned(),
            scope_kind: ScopeKind::Org,
            external_account_id: fake.account_id(),
            owner_user_id: None,
            status: Status::Active,
            config: json!({"account_id": fake.account_id()}),
            metadata: json!({}),
            granted_scopes: vec![],
        };
        let gate = Arc::new(Gate::default());
        let minter = Arc::new(Minter {
            connector: connector.clone(),
            gate: gate.clone(),
            now: fake.now(),
            info: info.clone(),
            cached: Mutex::new(None),
            mints: AtomicUsize::new(0),
        });
        let rig = Self {
            fake,
            connector,
            gate,
            clock,
            host,
            minter,
            info,
        };
        rig.install();
        rig
    }

    pub fn now(&self) -> Timestamp {
        self.fake.now()
    }

    pub fn conn(&self) -> ConnCtx {
        self.conn_at(self.now())
    }

    pub fn conn_at(&self, now: Timestamp) -> ConnCtx {
        ConnCtx {
            connection: self.info.clone(),
            tokens: self.minter.clone(),
            gate: self.gate.clone(),
            now,
        }
    }

    /// Makes the connection the host's active one.
    pub fn install(&self) {
        *self.host.conn.lock().unwrap() = Some(self.conn());
    }

    pub fn system_cx(&self) -> Ctx {
        Ctx::system("meetings", self.clock.clone())
    }

    pub fn cx_of(&self, kind: PrincipalKind) -> Ctx {
        let user = UserId::new();
        Ctx::builder(
            Actor::User { user_id: user },
            Principal::new(user, Role::Member, kind),
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    pub fn budget(&self, max_pages: u32, since: Option<Timestamp>) -> Budget {
        Budget {
            deadline: ts_plus(self.now(), 300),
            max_pages,
            since,
        }
    }

    pub async fn connect(
        &self,
        config: Value,
    ) -> Result<wrapt_integrations_api::sdk::Discovered, ConnectorError> {
        let cx = Ctx::system("test", self.clock.clone());
        let ctx = ConnectCtx {
            cx: &cx,
            scope_kind: ScopeKind::Org,
            gate: self.gate.clone(),
            now: self.now(),
        };
        let config: Map<String, Value> = config.as_object().cloned().unwrap_or_default();
        self.connector
            .connect()
            .connect(
                &ctx,
                &ConnectInput {
                    config,
                    secrets: std::collections::BTreeMap::new(),
                },
            )
            .await
    }

    /// One `sync` call.
    pub async fn sync(
        &self,
        conn: &ConnCtx,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        wrapt_integrations_api::sdk::SyncSource::sync(
            &*self.connector,
            conn,
            "zoom_recording",
            mode,
            cursor,
            budget,
        )
        .await
    }

    /// Runs the stream to its end in calls of `max_pages`, starting from `cursor`; returns every
    /// item, the number of calls and the resting cursor.
    pub async fn run(
        &self,
        conn: &ConnCtx,
        mode: SyncMode,
        max_pages: u32,
        since: Option<Timestamp>,
        cursor: Option<Value>,
    ) -> Run {
        let mut items = Vec::new();
        let mut cursor = cursor;
        let mut calls = 0;
        loop {
            let page = self
                .sync(conn, mode, cursor, self.budget(max_pages, since))
                .await
                .unwrap();
            calls += 1;
            items.extend(page.items);
            cursor = page.cursor;
            if page.done {
                return Run {
                    items,
                    calls,
                    cursor,
                };
            }
            assert!(cursor.is_some(), "a page that is not done carries a cursor");
            assert!(calls < 60, "the run does not end");
        }
    }
}

pub struct Run {
    pub items: Vec<NormalizedItem>,
    pub calls: usize,
    pub cursor: Option<Value>,
}

impl Run {
    pub fn uuids(&self) -> Vec<String> {
        uuids(&self.items)
    }
}

pub fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

pub fn ts_plus(t: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(t.as_jiff() + jiff::SignedDuration::from_secs(secs))
}

pub fn days_ago(t: Timestamp, days: i64) -> Timestamp {
    ts_plus(t, -days * 86_400)
}

/// The meeting UUIDs of sync items, sorted.
pub fn uuids(items: &[NormalizedItem]) -> Vec<String> {
    let mut out: Vec<String> = items
        .iter()
        .map(|i| {
            i.payload_json().unwrap()["meeting_uuid"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect();
    out.sort();
    out
}

pub const STD_1: &str = "std-20261027-AAA==";
pub const STD_0: &str = "/std-20261020//BBB==";
pub const DEMO: &str = "dem-20261026-CCC==";
pub const PROCESSING: &str = "pro-20261028-DDD==";
pub const OLD: &str = "old-20260920-EEE==";
