//! In-memory fakes of the module's seams (plan DT7c D1), behind the `testing` feature.
//!
//! [`FakeStripe`] is a [`StripeApi`] over objects held in memory. It follows Stripe's list
//! semantics as far as Revenue uses them: newest first, `starting_after`, a `created` window,
//! `limit`, invoice lines and subscription items embedded in their parent up to a page size and
//! continued through the line and item endpoints. It records its calls, the most calls that were
//! in flight at once, and can be told to fail.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use bytes::Bytes;
use serde_json::{Map, Value, json};
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_integrations_api::stripe::{
    RateProfile, StripeApiError, StripeListParams, StripeObjectKind, StripePage, StripeRaw,
};
use wrapt_integrations_api::{ConnectionId, StripeApi};

/// One call the fake served.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Call {
    /// `list`, `retrieve`, `invoice_lines`, `subscription_items` or `refunds`.
    pub op: &'static str,
    /// The kind, for `list` and `retrieve`.
    pub kind: Option<StripeObjectKind>,
    /// The object id, for `retrieve` and the continuation calls.
    pub id: Option<String>,
    /// `starting_after`.
    pub starting_after: Option<String>,
    /// `created[gte]`.
    pub created_gte: Option<i64>,
    /// `created[lt]`.
    pub created_lt: Option<i64>,
    /// The expand names asked for (`retrieve`: as given; `list`: `expand[]` values as given, with
    /// their `data.` prefix).
    pub expand: Vec<String>,
    /// The other list filters (`active`, `status`).
    pub extra: Vec<(String, String)>,
}

struct Fault {
    kind: Option<StripeObjectKind>,
    error: StripeApiError,
    remaining: usize,
    /// Applies only to the continuation pages of invoice lines and subscription items.
    pages_only: bool,
}

#[derive(Default)]
struct State {
    objects: HashMap<StripeObjectKind, Vec<Value>>,
    lines: HashMap<String, Vec<Value>>,
    items: HashMap<String, Vec<Value>>,
    faults: VecDeque<Fault>,
    calls: Vec<Call>,
}

/// A fake Stripe. Clone it freely; clones share their state.
#[derive(Clone)]
pub struct FakeStripe {
    clock: Arc<dyn Clock>,
    state: Arc<Mutex<State>>,
    embedded_page: Arc<AtomicUsize>,
    in_flight: Arc<AtomicUsize>,
    max_in_flight: Arc<AtomicUsize>,
}

impl FakeStripe {
    /// An empty fake whose responses are stamped by `clock`.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            state: Arc::default(),
            embedded_page: Arc::new(AtomicUsize::new(10)),
            in_flight: Arc::default(),
            max_in_flight: Arc::default(),
        }
    }

    /// How many invoice lines and subscription items a parent embeds, and the page size of the
    /// continuation endpoints (default 10).
    pub fn set_embedded_page(&self, size: usize) {
        self.embedded_page.store(size.max(1), Ordering::SeqCst);
    }

    /// Adds or replaces an object. An invoice's `lines.data` and a subscription's `items.data` are
    /// kept apart and served in pages.
    ///
    /// # Panics
    /// When `object` is not a JSON object with an `id`.
    pub fn insert(&self, kind: StripeObjectKind, mut object: Value) {
        let id = object["id"].as_str().expect("an id").to_owned();
        let mut state = self.state.lock().unwrap();
        let taken = |object: &mut Value, field: &str| -> Option<Vec<Value>> {
            let list = object.as_object_mut()?.remove(field)?;
            list.get("data")?.as_array().cloned()
        };
        match kind {
            StripeObjectKind::Invoice => {
                if let Some(lines) = taken(&mut object, "lines") {
                    state.lines.insert(id.clone(), lines);
                }
            }
            StripeObjectKind::Subscription => {
                if let Some(items) = taken(&mut object, "items") {
                    state.items.insert(id.clone(), items);
                }
            }
            _ => {}
        }
        let list = state.objects.entry(kind).or_default();
        list.retain(|o| o["id"] != id.as_str());
        list.push(object);
    }

    /// Removes an object (Stripe forgets it: the next retrieve answers `None`).
    pub fn remove(&self, kind: StripeObjectKind, id: &str) {
        let mut state = self.state.lock().unwrap();
        if let Some(list) = state.objects.get_mut(&kind) {
            list.retain(|o| o["id"] != id);
        }
        state.lines.remove(id);
        state.items.remove(id);
    }

    /// Fails the next `times` calls (of `kind` only, when given) with `error`.
    pub fn fail_next(&self, kind: Option<StripeObjectKind>, error: StripeApiError, times: usize) {
        self.state.lock().unwrap().faults.push_back(Fault {
            kind,
            error,
            remaining: times,
            pages_only: false,
        });
    }

    /// Fails the next `times` calls for a continuation page of invoice lines or subscription
    /// items (not the retrieve of the parent) with `error`.
    pub fn fail_next_page(&self, error: StripeApiError, times: usize) {
        self.state.lock().unwrap().faults.push_back(Fault {
            kind: None,
            error,
            remaining: times,
            pages_only: true,
        });
    }

    /// Every call served so far, in order.
    #[must_use]
    pub fn calls(&self) -> Vec<Call> {
        self.state.lock().unwrap().calls.clone()
    }

    /// The most calls that were in flight at the same moment.
    #[must_use]
    pub fn max_in_flight(&self) -> usize {
        self.max_in_flight.load(Ordering::SeqCst)
    }

    fn fault(&self, kind: Option<StripeObjectKind>, page: bool) -> Option<StripeApiError> {
        let mut state = self.state.lock().unwrap();
        let at = state
            .faults
            .iter()
            .position(|f| (page || !f.pages_only) && (f.kind.is_none() || f.kind == kind))?;
        let fault = state.faults.get_mut(at)?;
        fault.remaining -= 1;
        let error = fault.error.clone();
        if fault.remaining == 0 {
            state.faults.remove(at);
        }
        Some(error)
    }

    fn record(&self, call: Call) {
        self.state.lock().unwrap().calls.push(call);
    }

    /// Marks a call in flight across one yield, so concurrent calls overlap.
    async fn flight(&self) -> Flight {
        let now = self.in_flight.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_in_flight.fetch_max(now, Ordering::SeqCst);
        tokio::task::yield_now().await;
        Flight(self.in_flight.clone())
    }

    fn raw(&self, value: &Value) -> StripeRaw {
        StripeRaw {
            bytes: Bytes::from(serde_json::to_vec(value).unwrap_or_default()),
            id: value["id"].as_str().unwrap_or_default().to_owned(),
            object: value["object"].as_str().unwrap_or_default().to_owned(),
            fetched_at: self.clock.now(),
            api_version: "2024-11-20.acacia".to_owned(),
            request_id: None,
        }
    }

    /// The object as served: with the first page of its lines or items.
    fn serve(
        &self,
        state: &State,
        kind: StripeObjectKind,
        object: &Value,
        expand: &[String],
    ) -> Value {
        let mut out = object.clone();
        let page = self.embedded_page.load(Ordering::SeqCst);
        let id = object["id"].as_str().unwrap_or_default();
        let embed = |all: Option<&Vec<Value>>, url: String| -> Value {
            let all = all.map_or(&[][..], Vec::as_slice);
            let mut list = Map::new();
            list.insert("object".to_owned(), json!("list"));
            list.insert("url".to_owned(), json!(url));
            list.insert(
                "data".to_owned(),
                Value::Array(all.iter().take(page).cloned().collect()),
            );
            list.insert("has_more".to_owned(), json!(all.len() > page));
            Value::Object(list)
        };
        if let Some(map) = out.as_object_mut() {
            match kind {
                StripeObjectKind::Invoice => {
                    map.insert(
                        "lines".to_owned(),
                        embed(state.lines.get(id), format!("/v1/invoices/{id}/lines")),
                    );
                }
                StripeObjectKind::Subscription => {
                    map.insert(
                        "items".to_owned(),
                        embed(state.items.get(id), "/v1/subscription_items".to_owned()),
                    );
                }
                StripeObjectKind::Price => hide_unexpanded_price_fields(map, expand),
                _ => {}
            }
        }
        out
    }

    fn continuation(&self, all: Option<&Vec<Value>>, after: Option<&str>) -> StripePage {
        let page = self.embedded_page.load(Ordering::SeqCst);
        let all = all.map_or(&[][..], Vec::as_slice);
        let start = after.map_or(0, |a| {
            all.iter()
                .position(|l| l["id"] == a)
                .map_or(all.len(), |p| p + 1)
        });
        let rest = all.get(start..).unwrap_or_default();
        StripePage {
            items: rest.iter().take(page).map(|v| self.raw(v)).collect(),
            has_more: rest.len() > page,
        }
    }
}

struct Flight(Arc<AtomicUsize>);

impl Drop for Flight {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Prices are served without `tiers` and `currency_options` unless expanded, and a currency
/// option without its `tiers` unless `currency_options.<code>.tiers` is expanded (as Stripe).
fn hide_unexpanded_price_fields(map: &mut Map<String, Value>, expand: &[String]) {
    let asked = |name: &str| expand.iter().any(|e| e == name);
    if !asked("tiers") {
        map.remove("tiers");
    }
    let nested = expand.iter().any(|e| e.starts_with("currency_options."));
    if !asked("currency_options") && !nested {
        map.remove("currency_options");
        return;
    }
    if let Some(Value::Object(options)) = map.get_mut("currency_options") {
        for (code, option) in options.iter_mut() {
            if !asked(&format!("currency_options.{code}.tiers"))
                && let Some(o) = option.as_object_mut()
            {
                o.remove("tiers");
            }
        }
    }
}

fn created_of(v: &Value) -> i64 {
    v["created"].as_i64().unwrap_or(0)
}

#[async_trait]
impl StripeApi for FakeStripe {
    async fn retrieve(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        kind: StripeObjectKind,
        id: &str,
        expand: &[&str],
    ) -> Result<Option<StripeRaw>, StripeApiError> {
        let expand: Vec<String> = expand.iter().map(|e| (*e).to_owned()).collect();
        self.record(Call {
            op: "retrieve",
            kind: Some(kind),
            id: Some(id.to_owned()),
            starting_after: None,
            created_gte: None,
            created_lt: None,
            expand: expand.clone(),
            extra: Vec::new(),
        });
        let _flight = self.flight().await;
        if let Some(error) = self.fault(Some(kind), false) {
            return Err(error);
        }
        let state = self.state.lock().unwrap();
        let found = state
            .objects
            .get(&kind)
            .and_then(|all| all.iter().find(|o| o["id"] == id));
        Ok(found.map(|o| self.raw(&self.serve(&state, kind, o, &expand))))
    }

    async fn list_page(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        kind: StripeObjectKind,
        params: StripeListParams,
        _profile: RateProfile,
    ) -> Result<StripePage, StripeApiError> {
        self.record(Call {
            op: "list",
            kind: Some(kind),
            id: None,
            starting_after: params.starting_after.clone(),
            created_gte: params.created_gte,
            created_lt: params.created_lt,
            expand: params
                .extra
                .iter()
                .filter(|(k, _)| k == "expand[]")
                .map(|(_, v)| v.clone())
                .collect(),
            extra: params
                .extra
                .iter()
                .filter(|(k, _)| k != "expand[]")
                .cloned()
                .collect(),
        });
        let _flight = self.flight().await;
        if let Some(error) = self.fault(Some(kind), false) {
            return Err(error);
        }
        let state = self.state.lock().unwrap();
        let mut all: Vec<&Value> = state
            .objects
            .get(&kind)
            .map(|v| v.iter().collect())
            .unwrap_or_default();
        all.sort_by(|a, b| {
            (created_of(b), b["id"].as_str().unwrap_or_default())
                .cmp(&(created_of(a), a["id"].as_str().unwrap_or_default()))
        });
        let start = match &params.starting_after {
            None => 0,
            Some(after) => all
                .iter()
                .position(|o| o["id"] == after.as_str())
                .map_or(all.len(), |p| p + 1),
        };
        let limit = usize::try_from(params.limit.unwrap_or(100)).unwrap_or(100);
        let active = params
            .extra
            .iter()
            .find(|(k, _)| k == "active")
            .map(|(_, v)| v.as_str());
        let expand: Vec<String> = params
            .extra
            .iter()
            .filter(|(k, _)| k == "expand[]")
            .map(|(_, v)| v.strip_prefix("data.").unwrap_or(v).to_owned())
            .collect();
        let mut matching = all.into_iter().skip(start).filter(|o| {
            let created = created_of(o);
            active.is_none_or(|want| o["active"].as_bool().unwrap_or(true).to_string() == want)
                && params.created_gte.is_none_or(|g| created >= g)
                && params.created_lt.is_none_or(|l| created < l)
        });
        let page: Vec<&Value> = matching.by_ref().take(limit).collect();
        let has_more = matching.next().is_some();
        Ok(StripePage {
            items: page
                .into_iter()
                .map(|o| self.raw(&self.serve(&state, kind, o, &expand)))
                .collect(),
            has_more,
        })
    }

    async fn invoice_lines_page(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        invoice_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        self.record(Call {
            op: "invoice_lines",
            kind: None,
            id: Some(invoice_id.to_owned()),
            starting_after: starting_after.map(str::to_owned),
            created_gte: None,
            created_lt: None,
            expand: Vec::new(),
            extra: Vec::new(),
        });
        let _flight = self.flight().await;
        if let Some(error) = self.fault(Some(StripeObjectKind::Invoice), true) {
            return Err(error);
        }
        let state = self.state.lock().unwrap();
        Ok(self.continuation(state.lines.get(invoice_id), starting_after))
    }

    async fn subscription_items_page(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        subscription_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        self.record(Call {
            op: "subscription_items",
            kind: None,
            id: Some(subscription_id.to_owned()),
            starting_after: starting_after.map(str::to_owned),
            created_gte: None,
            created_lt: None,
            expand: Vec::new(),
            extra: Vec::new(),
        });
        let _flight = self.flight().await;
        if let Some(error) = self.fault(Some(StripeObjectKind::Subscription), true) {
            return Err(error);
        }
        let state = self.state.lock().unwrap();
        Ok(self.continuation(state.items.get(subscription_id), starting_after))
    }

    async fn refunds_for_charge_page(
        &self,
        _cx: &Ctx,
        _connection: ConnectionId,
        charge_id: &str,
        starting_after: Option<&str>,
    ) -> Result<StripePage, StripeApiError> {
        self.record(Call {
            op: "refunds",
            kind: Some(StripeObjectKind::Refund),
            id: Some(charge_id.to_owned()),
            starting_after: starting_after.map(str::to_owned),
            created_gte: None,
            created_lt: None,
            expand: Vec::new(),
            extra: Vec::new(),
        });
        let _flight = self.flight().await;
        if let Some(error) = self.fault(Some(StripeObjectKind::Refund), false) {
            return Err(error);
        }
        let state = self.state.lock().unwrap();
        let refunds: Vec<Value> = state
            .objects
            .get(&StripeObjectKind::Refund)
            .map(|all| {
                all.iter()
                    .filter(|r| r["charge"] == charge_id)
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        Ok(self.continuation(Some(&refunds), starting_after))
    }
}

/// A fake integrations service that lists the connections it was given.
#[derive(Clone)]
pub struct FakeIntegrations {
    clock: Arc<dyn Clock>,
    connections: Arc<Mutex<Vec<wrapt_integrations_api::Connection>>>,
}

impl FakeIntegrations {
    /// A service without connections.
    #[must_use]
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        Self {
            clock,
            connections: Arc::default(),
        }
    }

    /// Adds an active Stripe organisation connection with the given non-secret config.
    pub fn add_stripe(&self, id: uuid::Uuid, account_id: &str, config: &Value) -> ConnectionId {
        let now = self.clock.now();
        let id = ConnectionId::from_uuid(id);
        self.connections
            .lock()
            .unwrap()
            .push(wrapt_integrations_api::Connection {
                id,
                provider: "stripe".to_owned(),
                provider_name: "Stripe".to_owned(),
                scope_kind: wrapt_integrations_api::ScopeKind::Org,
                owner: None,
                external_account_id: account_id.to_owned(),
                display_name: account_id.to_owned(),
                granted_scopes: Vec::new(),
                status: wrapt_integrations_api::Status::Active,
                status_detail: None,
                last_error: None,
                streams: Vec::new(),
                webhook_path: None,
                config: config.as_object().cloned().unwrap_or_default(),
                configured_by_environment: false,
                email: None,
                created_at: now,
                updated_at: now,
            });
        id
    }

    /// Adds an active connection of another provider.
    pub fn add_other(&self, id: uuid::Uuid, provider: &str) {
        let now = self.clock.now();
        self.connections
            .lock()
            .unwrap()
            .push(wrapt_integrations_api::Connection {
                id: ConnectionId::from_uuid(id),
                provider: provider.to_owned(),
                provider_name: provider.to_owned(),
                scope_kind: wrapt_integrations_api::ScopeKind::Org,
                owner: None,
                external_account_id: "1".to_owned(),
                display_name: provider.to_owned(),
                granted_scopes: Vec::new(),
                status: wrapt_integrations_api::Status::Active,
                status_detail: None,
                last_error: None,
                streams: Vec::new(),
                webhook_path: None,
                config: Map::new(),
                configured_by_environment: false,
                email: None,
                created_at: now,
                updated_at: now,
            });
    }
}

#[async_trait]
impl wrapt_integrations_api::IntegrationsService for FakeIntegrations {
    async fn catalog(
        &self,
        _cx: &Ctx,
    ) -> Result<Vec<wrapt_integrations_api::CatalogEntry>, wrapt_integrations_api::IntegrationsError>
    {
        Err(wrapt_integrations_api::IntegrationsError::Unavailable)
    }

    async fn list_connections(
        &self,
        _cx: &Ctx,
    ) -> Result<Vec<wrapt_integrations_api::Connection>, wrapt_integrations_api::IntegrationsError>
    {
        Ok(self.connections.lock().unwrap().clone())
    }

    async fn connect(
        &self,
        _cx: &Ctx,
        _req: wrapt_integrations_api::ConnectRequest,
    ) -> Result<wrapt_integrations_api::Connection, wrapt_integrations_api::IntegrationsError> {
        Err(wrapt_integrations_api::IntegrationsError::Unavailable)
    }

    async fn reconnect(
        &self,
        _cx: &Ctx,
        _id: ConnectionId,
        _req: wrapt_integrations_api::ReconnectRequest,
    ) -> Result<wrapt_integrations_api::Connection, wrapt_integrations_api::IntegrationsError> {
        Err(wrapt_integrations_api::IntegrationsError::Unavailable)
    }

    async fn disconnect(
        &self,
        _cx: &Ctx,
        _id: ConnectionId,
    ) -> Result<wrapt_integrations_api::Connection, wrapt_integrations_api::IntegrationsError> {
        Err(wrapt_integrations_api::IntegrationsError::Unavailable)
    }
}

// ---- the archive seams (plan D1, D8) ----------------------------------------------------------

use std::collections::BTreeMap;

use crate::archive::{ArchiveError, KeyError, KeyWrapper, LocalKeyWrapper, RawArchive, WrappedKey};

/// An in-memory [`RawArchive`]: objects by key, with a switch that makes writes fail.
#[derive(Clone, Default)]
pub struct FakeRawArchive {
    objects: Arc<Mutex<BTreeMap<String, Vec<u8>>>>,
    failing: Arc<std::sync::atomic::AtomicBool>,
}

impl FakeRawArchive {
    /// An empty archive.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Every key, sorted.
    #[must_use]
    pub fn keys(&self) -> Vec<String> {
        self.objects.lock().unwrap().keys().cloned().collect()
    }

    /// The bytes of an object.
    #[must_use]
    pub fn bytes(&self, key: &str) -> Option<Vec<u8>> {
        self.objects.lock().unwrap().get(key).cloned()
    }

    /// Makes `put` fail (or work again).
    pub fn fail_writes(&self, on: bool) {
        self.failing.store(on, Ordering::SeqCst);
    }
}

#[async_trait]
impl RawArchive for FakeRawArchive {
    async fn put(&self, key: &str, bytes: Vec<u8>) -> Result<(), ArchiveError> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(ArchiveError::Unavailable("the fake archive is down".into()));
        }
        self.objects.lock().unwrap().insert(key.to_owned(), bytes);
        Ok(())
    }

    async fn get(&self, key: &str) -> Result<Vec<u8>, ArchiveError> {
        self.objects
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or(ArchiveError::NotFound)
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, ArchiveError> {
        Ok(self
            .objects
            .lock()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with(prefix))
            .cloned()
            .collect())
    }

    async fn delete(&self, key: &str) -> Result<(), ArchiveError> {
        if self.failing.load(Ordering::SeqCst) {
            return Err(ArchiveError::Unavailable("the fake archive is down".into()));
        }
        self.objects.lock().unwrap().remove(key);
        Ok(())
    }
}

/// A [`KeyWrapper`] with a fixed development master key, counting its calls.
#[derive(Clone)]
pub struct FakeKeyWrapper {
    inner: Arc<LocalKeyWrapper>,
    wraps: Arc<AtomicUsize>,
}

impl Default for FakeKeyWrapper {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeKeyWrapper {
    /// A wrapper under a fixed, public test key.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(LocalKeyWrapper::new(*b"DT7c-fake-master-key-0123456789!")),
            wraps: Arc::default(),
        }
    }

    /// How many keys were wrapped.
    #[must_use]
    pub fn wraps(&self) -> usize {
        self.wraps.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl KeyWrapper for FakeKeyWrapper {
    async fn wrap(&self, key: &[u8; 32], aad: &[u8]) -> Result<WrappedKey, KeyError> {
        self.wraps.fetch_add(1, Ordering::SeqCst);
        self.inner.wrap(key, aad).await
    }

    async fn unwrap(
        &self,
        key_ref: &str,
        blob: &[u8],
        aad: &[u8],
    ) -> Result<zeroize::Zeroizing<[u8; 32]>, KeyError> {
        self.inner.unwrap(key_ref, blob, aad).await
    }
}

// --- Builds (plan DT7c D11, D12) ---

use crate::builds::{BuildStarter, QueuedBuild};
use crate::runner::{Artefacts, DbtInvocation, DbtRunner, RunnerError, RunnerHandle, RunnerState};

/// A [`BuildStarter`] that records the builds it was asked to start.
#[derive(Clone, Default)]
pub struct FakeStarter {
    started: Arc<Mutex<Vec<QueuedBuild>>>,
}

impl FakeStarter {
    /// A starter with no calls yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The builds started, oldest first.
    #[must_use]
    pub fn started(&self) -> Vec<QueuedBuild> {
        self.started.lock().unwrap().clone()
    }
}

#[async_trait]
impl BuildStarter for FakeStarter {
    async fn start(
        &self,
        _tx: &mut wrapt_db::Tx,
        build: &QueuedBuild,
    ) -> Result<(), wrapt_revenue_api::RevenueError> {
        self.started.lock().unwrap().push(build.clone());
        Ok(())
    }
}

/// What one scripted invocation does.
#[derive(Debug, Clone)]
pub struct RunScript {
    /// `poll` answers `Running` this many times before the exit.
    pub running_polls: usize,
    /// The invocation is gone after those polls instead of exiting (the runner restarted).
    pub lost: bool,
    /// The exit code.
    pub code: i32,
    /// `manifest.json`.
    pub manifest: Vec<u8>,
    /// `run_results.json`.
    pub run_results: Vec<u8>,
}

impl Default for RunScript {
    fn default() -> Self {
        Self {
            running_polls: 0,
            lost: false,
            code: 0,
            manifest: b"{}".to_vec(),
            run_results: br#"{"results":[]}"#.to_vec(),
        }
    }
}

/// The SQL hook of [`FakeRunner`]: runs when an invocation starts, before it is scripted to exit.
/// F3 uses it to create fixture marts in the build database.
pub type StartHook = Arc<
    dyn Fn(DbtInvocation) -> futures_core::future::BoxFuture<'static, Result<(), String>>
        + Send
        + Sync,
>;

struct Running {
    polls_left: usize,
    lost: bool,
    code: i32,
    artefacts: Artefacts,
}

#[derive(Default)]
struct RunnerInner {
    scripts: VecDeque<RunScript>,
    hook: Option<StartHook>,
    invocations: Vec<DbtInvocation>,
    live: HashMap<String, Running>,
    cleaned: Vec<String>,
    next: usize,
    fail_start: bool,
    fail_stop: bool,
    stopped: Vec<String>,
}

/// A scripted [`DbtRunner`]. Each `start` takes the next script (the default script when none is
/// left): an exit code, a number of `Running` polls and the artefacts. Clones share state.
#[derive(Clone)]
pub struct FakeRunner {
    inner: Arc<Mutex<RunnerInner>>,
}

impl Default for FakeRunner {
    fn default() -> Self {
        Self::new()
    }
}

impl FakeRunner {
    /// A configured runner with no scripts: every invocation exits 0 at once with empty results.
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(RunnerInner::default())),
        }
    }

    /// Queues the script of the next `start`.
    pub fn script(&self, script: RunScript) {
        self.inner.lock().unwrap().scripts.push_back(script);
    }

    /// Runs `hook` on every `start`; a hook error fails the start.
    pub fn on_start(&self, hook: StartHook) {
        self.inner.lock().unwrap().hook = Some(hook);
    }

    /// Makes the next `start` fail with [`RunnerError::Failed`].
    pub fn fail_next_start(&self) {
        self.inner.lock().unwrap().fail_start = true;
    }

    /// The invocations started, oldest first.
    #[must_use]
    pub fn invocations(&self) -> Vec<DbtInvocation> {
        self.inner.lock().unwrap().invocations.clone()
    }

    /// Makes the next `stop` fail with [`RunnerError::Failed`] (the invocation did not end).
    pub fn fail_next_stop(&self) {
        self.inner.lock().unwrap().fail_stop = true;
    }

    /// The build databases whose invocations were stopped.
    #[must_use]
    pub fn stopped(&self) -> Vec<String> {
        self.inner.lock().unwrap().stopped.clone()
    }

    /// Whether an invocation of `build_db` is still known to the runner.
    #[must_use]
    pub fn is_live(&self, build_db: &str) -> bool {
        let prefix = format!("fake-dbt-{build_db}-");
        self.inner
            .lock()
            .unwrap()
            .live
            .keys()
            .any(|name| name.starts_with(&prefix))
    }

    /// The handles that were cleaned up.
    #[must_use]
    pub fn cleaned(&self) -> Vec<String> {
        self.inner.lock().unwrap().cleaned.clone()
    }
}

#[async_trait]
impl DbtRunner for FakeRunner {
    fn configured(&self) -> bool {
        true
    }

    async fn start(&self, invocation: DbtInvocation) -> Result<RunnerHandle, RunnerError> {
        let hook = {
            let mut inner = self.inner.lock().unwrap();
            if std::mem::take(&mut inner.fail_start) {
                return Err(RunnerError::Failed("scripted start failure".to_owned()));
            }
            inner.hook.clone()
        };
        if let Some(hook) = hook {
            hook(invocation.clone())
                .await
                .map_err(RunnerError::Failed)?;
        }
        let mut inner = self.inner.lock().unwrap();
        let script = inner.scripts.pop_front().unwrap_or_default();
        inner.next += 1;
        let name = format!("fake-dbt-{}-{}", invocation.build_db, inner.next);
        inner.invocations.push(invocation);
        inner.live.insert(
            name.clone(),
            Running {
                polls_left: script.running_polls,
                lost: script.lost,
                code: script.code,
                artefacts: Artefacts {
                    manifest: script.manifest,
                    run_results: script.run_results,
                },
            },
        );
        Ok(RunnerHandle(name))
    }

    async fn poll(&self, handle: &RunnerHandle) -> Result<RunnerState, RunnerError> {
        let mut inner = self.inner.lock().unwrap();
        let run = inner.live.get_mut(&handle.0).ok_or(RunnerError::Lost)?;
        if run.polls_left > 0 {
            run.polls_left -= 1;
            return Ok(RunnerState::Running);
        }
        if run.lost {
            inner.live.remove(&handle.0);
            return Err(RunnerError::Lost);
        }
        Ok(RunnerState::Exited { code: run.code })
    }

    async fn artefacts(&self, handle: &RunnerHandle) -> Result<Artefacts, RunnerError> {
        let inner = self.inner.lock().unwrap();
        inner
            .live
            .get(&handle.0)
            .map(|r| r.artefacts.clone())
            .ok_or_else(|| RunnerError::Failed("unknown invocation".to_owned()))
    }

    async fn cleanup(&self, handle: &RunnerHandle) -> Result<(), RunnerError> {
        let mut inner = self.inner.lock().unwrap();
        inner.live.remove(&handle.0);
        inner.cleaned.push(handle.0.clone());
        Ok(())
    }

    async fn stop(&self, build_db: &str) -> Result<(), RunnerError> {
        let mut inner = self.inner.lock().unwrap();
        if std::mem::take(&mut inner.fail_stop) {
            return Err(RunnerError::Failed("scripted stop failure".to_owned()));
        }
        let prefix = format!("fake-dbt-{build_db}-");
        inner.live.retain(|name, _| !name.starts_with(&prefix));
        inner.stopped.push(build_db.to_owned());
        Ok(())
    }
}

/// An in-memory CRM for the mapping job: companies by key, the domains the resolver knows (with
/// the rule it answers with) and a name search. It records every `resolve` hint.
#[derive(Clone, Default)]
pub struct FakeCrm {
    inner: Arc<Mutex<CrmState>>,
}

#[derive(Default)]
struct CrmState {
    companies: Vec<crate::CompanyInfo>,
    /// `domain` to (company key, rule).
    domains: HashMap<String, (Option<String>, wrapt_crm_api::MatchRule)>,
    resolved: Vec<String>,
    down: bool,
    /// The CRM is switched off (`CompanyDirectory::available` answers `false`, `by_key` `None`).
    off: bool,
    /// Runs inside every `search`, before it answers (a seam for races with the mapping job).
    on_search: Option<SearchHook>,
}

/// A hook of [`FakeCrm`]'s `search`.
pub type SearchHook = Arc<dyn Fn() -> futures_util::future::BoxFuture<'static, ()> + Send + Sync>;

impl FakeCrm {
    /// A CRM without companies.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a company with a fresh id.
    pub fn add_company(&self, key: &str, name: &str) -> crate::CompanyInfo {
        let info = crate::CompanyInfo {
            id: uuid::Uuid::now_v7(),
            key: key.to_owned(),
            name: name.to_owned(),
        };
        self.inner.lock().unwrap().companies.push(info.clone());
        info
    }

    /// Adds a company that exists elsewhere too (for example in the graph) under its own id.
    pub fn add(&self, company: crate::CompanyInfo) {
        self.inner.lock().unwrap().companies.push(company);
    }

    /// The resolver answers `rule` for `domain`, naming the company `key` (if any).
    pub fn set_domain(&self, domain: &str, key: Option<&str>, rule: wrapt_crm_api::MatchRule) {
        self.inner
            .lock()
            .unwrap()
            .domains
            .insert(domain.to_owned(), (key.map(str::to_owned), rule));
    }

    /// Switches the CRM off: `available()` is `false` and `by_key` finds nothing, as with the
    /// CRM plugin disabled.
    pub fn switch_off(&self, off: bool) {
        self.inner.lock().unwrap().off = off;
    }

    /// Makes every call fail like an unreachable CRM.
    pub fn go_down(&self, down: bool) {
        self.inner.lock().unwrap().down = down;
    }

    /// Runs `hook` inside every `search`, before it answers: a test commits something (an erasure)
    /// between the mapping job's reads and its write.
    pub fn on_search(&self, hook: SearchHook) {
        self.inner.lock().unwrap().on_search = Some(hook);
    }

    /// The hints `resolve` was called with, in order.
    #[must_use]
    pub fn resolved(&self) -> Vec<String> {
        self.inner.lock().unwrap().resolved.clone()
    }
}

#[async_trait]
impl crate::CompanyDirectory for FakeCrm {
    fn available(&self) -> bool {
        !self.inner.lock().unwrap().off
    }

    async fn resolve(
        &self,
        _cx: &Ctx,
        hint: &str,
    ) -> Result<wrapt_crm_api::CompanyResolution, wrapt_revenue_api::RevenueError> {
        let mut inner = self.inner.lock().unwrap();
        if inner.down {
            return Err(wrapt_revenue_api::RevenueError::Unavailable);
        }
        inner.resolved.push(hint.to_owned());
        let (key, rule) = inner
            .domains
            .get(hint)
            .cloned()
            .unwrap_or((None, wrapt_crm_api::MatchRule::NoMatch));
        let company = key.and_then(|k| {
            inner
                .companies
                .iter()
                .find(|c| c.key == k)
                .map(|c| wrapt_crm_api::EntityRef {
                    key: c.key.clone(),
                    name: c.name.clone(),
                })
        });
        Ok(wrapt_crm_api::CompanyResolution {
            company,
            rule,
            relationship: None,
        })
    }

    async fn by_key(
        &self,
        _cx: &Ctx,
        key: &str,
    ) -> Result<Option<crate::CompanyInfo>, wrapt_revenue_api::RevenueError> {
        let inner = self.inner.lock().unwrap();
        if inner.down {
            return Err(wrapt_revenue_api::RevenueError::Unavailable);
        }
        if inner.off {
            return Ok(None);
        }
        Ok(inner.companies.iter().find(|c| c.key == key).cloned())
    }

    async fn by_keys(
        &self,
        _cx: &Ctx,
        keys: &[String],
    ) -> Result<Vec<crate::CompanyInfo>, wrapt_revenue_api::RevenueError> {
        let inner = self.inner.lock().unwrap();
        if inner.down {
            return Err(wrapt_revenue_api::RevenueError::Unavailable);
        }
        Ok(inner
            .companies
            .iter()
            .filter(|c| keys.contains(&c.key))
            .cloned()
            .collect())
    }

    async fn search(
        &self,
        _cx: &Ctx,
        name: &str,
    ) -> Result<Vec<crate::CompanyInfo>, wrapt_revenue_api::RevenueError> {
        let hook = self.inner.lock().unwrap().on_search.clone();
        if let Some(hook) = hook {
            hook().await;
        }
        let inner = self.inner.lock().unwrap();
        if inner.down {
            return Err(wrapt_revenue_api::RevenueError::Unavailable);
        }
        let wanted = name.trim().to_lowercase();
        Ok(inner
            .companies
            .iter()
            .filter(|c| {
                let n = c.name.to_lowercase();
                n == wanted || n.contains(&wanted)
            })
            .take(5)
            .cloned()
            .collect())
    }
}
