//! Support for the connector tests (DT7c C2, C3): a host with one connection, a fixed key, a
//! recording `StripeEvents` and the settings that point the connector at the fake.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use secrecy::SecretString;
use serde_json::{Value, json};
use url::Url;
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, SystemClock, Timestamp};
use wrapt_integrations_api::IntegrationsError;
use wrapt_integrations_api::StripeEvents;
use wrapt_integrations_api::dto::{ConnectionId, ScopeKind, Status};
use wrapt_integrations_api::sdk::{
    CallGate, ConnCtx, ConnSelector, ConnectionInfo, Connector, ConnectorError, Host, TokenSource,
};
use wrapt_integrations_api::stripe::{EventVia, StripeEventEnvelope};
use wrapt_integrations_stripe::{LateStripeEvents, RetryPolicy, StripeConnector, StripeSettings};

use super::MemGate;

pub const ACCOUNT: &str = "acct_DT7cToucan01";

pub fn at(secs: i64) -> Timestamp {
    Timestamp::from_microsecond(secs * 1_000_000).unwrap()
}

pub fn system_cx() -> Ctx {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    Ctx::system("test", clock)
}

pub struct FixedKey(pub String);

#[async_trait]
impl TokenSource for FixedKey {
    async fn access_token(&self) -> Result<SecretString, ConnectorError> {
        Ok(SecretString::from(self.0.clone()))
    }

    async fn rejected(&self, _used: &SecretString) {}
}

/// A host that knows the connections the test registered.
#[derive(Default)]
pub struct TestHost {
    conns: Mutex<HashMap<ConnectionId, ConnCtx>>,
}

impl TestHost {
    pub fn add(&self, conn: ConnCtx) {
        self.conns
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(conn.connection.id, conn);
    }
}

#[async_trait]
impl Host for TestHost {
    async fn conn_ctx(
        &self,
        _cx: &Ctx,
        provider: &str,
        selector: ConnSelector,
    ) -> Result<Option<ConnCtx>, IntegrationsError> {
        assert_eq!(provider, "stripe");
        let conns = self.conns.lock().unwrap_or_else(PoisonError::into_inner);
        Ok(match selector {
            ConnSelector::Id(id) => conns.get(&id).cloned(),
            _ => conns.values().next().cloned(),
        })
    }

    async fn active_connections(
        &self,
        _cx: &Ctx,
        _provider: &str,
    ) -> Result<Vec<ConnectionInfo>, IntegrationsError> {
        Ok(Vec::new())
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

/// The config a connection of the tests has.
pub fn connection_config() -> Value {
    json!({"source_key": "toucan", "label": "Toucan", "account_id": ACCOUNT})
}

pub fn conn_ctx(key: &str, now: Timestamp, gate: Arc<dyn CallGate>) -> ConnCtx {
    ConnCtx {
        connection: ConnectionInfo {
            id: ConnectionId::new(),
            provider: "stripe".to_owned(),
            scope_kind: ScopeKind::Org,
            external_account_id: ACCOUNT.to_owned(),
            owner_user_id: None,
            status: Status::Active,
            config: connection_config(),
            metadata: json!({}),
            granted_scopes: vec![],
        },
        tokens: Arc::new(FixedKey(key.to_owned())),
        gate,
        now,
    }
}

/// What the recorder saw.
#[derive(Debug, Clone, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum Seen {
    Event(StripeEventEnvelope, EventVia),
    Gap(Timestamp),
}

/// A `StripeEvents` that records, and fails from the `fail_at`-th event on when told to.
#[derive(Default)]
pub struct Recorder {
    seen: Mutex<Vec<Seen>>,
    fail_at: Mutex<Option<usize>>,
}

impl Recorder {
    pub fn seen(&self) -> Vec<Seen> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    pub fn event_ids(&self) -> Vec<String> {
        self.seen()
            .into_iter()
            .filter_map(|s| match s {
                Seen::Event(e, _) => Some(e.id),
                Seen::Gap(_) => None,
            })
            .collect()
    }

    pub fn fail_from(&self, index: usize) {
        *self.fail_at.lock().unwrap_or_else(PoisonError::into_inner) = Some(index);
    }
}

#[async_trait]
impl StripeEvents for Recorder {
    async fn event(
        &self,
        _cx: &Ctx,
        _connection: &ConnectionInfo,
        event: StripeEventEnvelope,
        via: EventVia,
    ) -> Result<(), IntegrationsError> {
        let mut seen = self.seen.lock().unwrap_or_else(PoisonError::into_inner);
        let index = seen.len();
        if self
            .fail_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_some_and(|at| index >= at)
        {
            return Err(IntegrationsError::Unavailable);
        }
        seen.push(Seen::Event(event, via));
        Ok(())
    }

    async fn gap_exceeded(
        &self,
        _cx: &Ctx,
        _connection: &ConnectionInfo,
        since: Timestamp,
    ) -> Result<(), IntegrationsError> {
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Seen::Gap(since));
        Ok(())
    }
}

pub struct World {
    pub connector: Arc<StripeConnector>,
    /// The same connector as the SDK's trait object.
    pub dynamic: Arc<dyn Connector>,
    pub host: Arc<TestHost>,
    pub events: Arc<Recorder>,
    pub gate: Arc<MemGate>,
}

pub fn settings(base: &str) -> StripeSettings {
    let mut s = StripeSettings::new(Url::parse(base).unwrap());
    s.retry = RetryPolicy {
        max_retries: 0,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(2),
    };
    s
}

/// A connector against `settings`, a host, a recorder bound as Revenue's events and a gate.
pub fn world(settings: StripeSettings) -> World {
    let clock: Arc<dyn Clock> = Arc::new(SystemClock);
    let late = Arc::new(LateStripeEvents::new());
    let events = Arc::new(Recorder::default());
    late.bind(events.clone());
    let connector = StripeConnector::new(settings, clock.clone(), late);
    let host = Arc::new(TestHost::default());
    connector.bind_host(host.clone());
    World {
        dynamic: connector.connector(),
        connector,
        host,
        events,
        gate: MemGate::new(clock),
    }
}
