//! Test doubles shared by the connector tests: a gate that records, a key source, a host with one
//! connection, and a rig that wires the connector to the fake Granola API.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    ConnectorError, Host, NormalizedItem, SyncMode, SyncPage, TokenSource,
};
use wrapt_integrations_granola::fake::{FakeGranola, Fixtures, ids};
use wrapt_integrations_granola::{GranolaConnector, ReadLimits};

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

    pub fn admissions(&self) -> usize {
        self.admitted.lock().unwrap().len()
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

/// Always the same key.
pub struct Key(pub String);

#[async_trait]
impl TokenSource for Key {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(SecretString::from(self.0.clone()))
    }

    async fn rejected(&self, _used: &SecretString) {}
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
        assert_eq!(provider, "granola");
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
    pub fake: Arc<FakeGranola>,
    pub connector: Arc<GranolaConnector>,
    pub gate: Arc<Gate>,
    pub clock: Arc<ManualClock>,
    pub host: Arc<TestHost>,
}

/// Waits of a millisecond: the suite never sleeps for seconds.
pub fn quick_limits() -> ReadLimits {
    ReadLimits {
        max_wait: Duration::from_millis(2),
        ..ReadLimits::default()
    }
}

impl Rig {
    pub async fn new() -> Self {
        Self::with_limits(quick_limits()).await
    }

    pub async fn with_limits(limits: ReadLimits) -> Self {
        let fake = Arc::new(FakeGranola::start(Fixtures::load_default()).await);
        let connector =
            GranolaConnector::with_limits(fake.base_url(), limits).expect("a loopback URL");
        let clock = Arc::new(ManualClock::new(fake.now()));
        let host = Arc::new(TestHost {
            conn: Mutex::new(None),
        });
        let rig = Self {
            fake,
            connector,
            gate: Arc::new(Gate::default()),
            clock,
            host,
        };
        rig.connector.bind_host(rig.host.clone());
        rig.install(json!({"folder_id": ids::WRAPT_FOLDER}));
        rig
    }

    pub fn key(&self) -> String {
        self.fake.api_key()
    }

    pub fn now(&self) -> Timestamp {
        self.fake.now()
    }

    pub fn conn(&self, config: Value) -> ConnCtx {
        self.conn_at(config, self.now())
    }

    pub fn conn_at(&self, config: Value, now: Timestamp) -> ConnCtx {
        ConnCtx {
            connection: ConnectionInfo {
                id: ConnectionId::new(),
                provider: "granola".to_owned(),
                scope_kind: ScopeKind::Org,
                external_account_id: "workspace".to_owned(),
                owner_user_id: None,
                status: Status::Active,
                config,
                metadata: json!({}),
                granted_scopes: vec![],
            },
            tokens: Arc::new(Key(self.key())),
            gate: self.gate.clone(),
            now,
        }
    }

    /// Makes `config` the active connection of the host.
    pub fn install(&self, config: Value) -> ConnCtx {
        let conn = self.conn(config);
        *self.host.conn.lock().unwrap() = Some(conn.clone());
        conn
    }

    pub fn ctx(&self) -> ConnCtx {
        self.conn(json!({"folder_id": ids::WRAPT_FOLDER}))
    }

    pub async fn connect(
        &self,
        config: Value,
        key: &str,
    ) -> Result<wrapt_integrations_api::sdk::Discovered, ConnectorError> {
        use wrapt_integrations_api::sdk::Connector as _;
        let cx = Ctx::system("test", self.clock.clone());
        let ctx = ConnectCtx {
            cx: &cx,
            scope_kind: ScopeKind::Org,
            gate: self.gate.clone(),
            now: self.now(),
        };
        let config: Map<String, Value> = config.as_object().cloned().unwrap_or_default();
        let secrets = BTreeMap::from([("api_key".to_owned(), SecretString::from(key))]);
        self.connector
            .connect()
            .connect(&ctx, &ConnectInput { config, secrets })
            .await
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

    /// One `sync` call.
    pub async fn sync(
        &self,
        conn: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        cursor: Option<Value>,
        budget: Budget,
    ) -> Result<SyncPage, ConnectorError> {
        use wrapt_integrations_api::sdk::Connector as _;
        self.connector
            .sync()
            .expect("a sync source")
            .sync(conn, stream, mode, cursor, budget)
            .await
    }

    /// Runs a stream to its end in calls of `max_pages` pages; returns every item and the calls.
    pub async fn drain(
        &self,
        conn: &ConnCtx,
        stream: &str,
        mode: SyncMode,
        max_pages: u32,
        since: Option<Timestamp>,
    ) -> (Vec<NormalizedItem>, usize) {
        let mut items = Vec::new();
        let mut cursor = None;
        let mut calls = 0;
        loop {
            let page = self
                .sync(conn, stream, mode, cursor, self.budget(max_pages, since))
                .await
                .unwrap();
            calls += 1;
            items.extend(page.items);
            if page.done {
                return (items, calls);
            }
            cursor = page.cursor;
            assert!(cursor.is_some(), "a page that is not done carries a cursor");
            assert!(calls < 50, "the run does not end");
        }
    }

    /// The requests to `/v1/notes`.
    pub fn listings(&self) -> Vec<wrapt_integrations_granola::fake::LoggedRequest> {
        self.fake
            .requests()
            .into_iter()
            .filter(|r| r.path == "/v1/notes")
            .collect()
    }
}

pub fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

pub fn ts_plus(t: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(t.as_jiff() + jiff::SignedDuration::from_secs(secs))
}

/// The note ids of sync items, in order.
pub fn note_ids(items: &[NormalizedItem]) -> Vec<String> {
    items
        .iter()
        .map(|i| {
            i.payload_json().unwrap()["note_id"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

/// Adds `n` notes to the Wrapt folder, copies of an existing one with distinct ids and times
/// (one a minute from 2026-10-01T00:00:00Z), so a listing needs more than one page.
pub fn add_bulk_notes(fake: &FakeGranola, n: usize) -> Vec<String> {
    let template = fake.wire_note(ids::ADHOC_NOTE).unwrap();
    let start = ts("2026-10-01T00:00:00Z");
    (0..n)
        .map(|i| {
            let id = format!("not_bulk{:010}", i + 1);
            let at = ts_plus(start, i64::try_from(i).unwrap() * 60);
            let mut note = template.clone();
            note["id"] = json!(id);
            note["created_at"] = json!(at.to_string());
            note["updated_at"] = json!(at.to_string());
            fake.add_note(note);
            id
        })
        .collect()
}

pub fn secret_text(s: &SecretString) -> String {
    s.expose_secret().to_owned()
}
