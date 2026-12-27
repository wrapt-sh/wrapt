//! A world with an installed service plugin for the PL8 tests of the outbound client, health,
//! webhooks and plugin events: a fake plugin on loopback, the plugin installed through a git
//! marketplace (so its token, signing secret and approval are the real ones the install makes),
//! an events registry with the plugins service's registrations and a fictional core event type,
//! and a configurable authorization of deliveries. Fictional data only.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::Timestamp;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::refs::Ref;
use wrapt_events::{
    AclSnapshot, Emitter, Event, EventDraft, EventId, EventSpec, Events, ModuleEvents, Subject,
};
use wrapt_plugins::{ServiceRuntime, WebhookAccess};
use wrapt_plugins_api::{
    AddMarketplace, InstallOutcome, InstallRequest, MarketplacesService, PlanRequest,
    PluginInstallService, PluginView, PluginsError, ServiceAccountSpec, ServiceCredentials,
    UpgradeRequest,
};

use super::fake_service::FakeService;
use super::market::{Fixture, IndexOpts, Release, Released};
use super::{MAYA, World};

pub const MARKET: &str = "example-market";
pub const ID: &str = "acme-sync";
/// A public core event type the fictional module "gadgets" emits.
pub const GADGET_UPDATED: &str = "gadgets.gadget.updated";
/// A core event type that is not public (never offered to webhooks).
pub const GADGET_PRIVATE: &str = "gadgets.gadget.audited";

#[derive(Serialize, JsonSchema)]
pub struct GadgetPayload {
    pub title: String,
}

/// How a test decides whether a plugin may be told about an event.
type Rule = Box<dyn Fn(&ServiceAccountSpec, &Event) -> bool + Send + Sync>;

/// A [`WebhookAccess`] the test controls: it counts calls, can fail, and answers by a rule.
pub struct FakeAccess {
    pub rule: Mutex<Rule>,
    pub calls: AtomicUsize,
    pub fail: AtomicBool,
    pub grants: Mutex<Vec<ServiceAccountSpec>>,
}

impl FakeAccess {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            rule: Mutex::new(Box::new(|_, _| true)),
            calls: AtomicUsize::new(0),
            fail: AtomicBool::new(false),
            grants: Mutex::new(Vec::new()),
        })
    }
    pub fn set(&self, rule: impl Fn(&ServiceAccountSpec, &Event) -> bool + Send + Sync + 'static) {
        *self.rule.lock().unwrap() = Box::new(rule);
    }
    pub fn allow_all(&self) {
        self.set(|_, _| true);
    }
    pub fn deny_all(&self) {
        self.set(|_, _| false);
    }
}

#[async_trait]
impl WebhookAccess for FakeAccess {
    async fn may_receive(
        &self,
        grant: &ServiceAccountSpec,
        event: &Event,
    ) -> Result<bool, PluginsError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.grants.lock().unwrap().push(grant.clone());
        if self.fail.load(Ordering::SeqCst) {
            return Err(PluginsError::Unavailable);
        }
        Ok((self.rule.lock().unwrap())(grant, event))
    }
}

pub struct Sw {
    pub w: World,
    pub fx: Fixture,
    pub svc: FakeService,
    pub events: Events,
    pub access: Arc<FakeAccess>,
    pub view: PluginView,
    pub creds: ServiceCredentials,
    pub released: Vec<Released>,
    pub extra: Vec<(String, Released)>,
}

/// The permissions the tests approve unless they say otherwise: read tasks and notes, consume the
/// public gadget event, publish and consume plugin events.
pub fn perms(consume: &[&str], publish: &[&str]) -> Value {
    json!({
        "scopes": ["notes:read"],
        "data_classes": ["internal"],
        "events_publish": publish,
        "events_consume": consume,
        "data_collections": [{"name": "state", "data_class": "internal"}],
    })
}

pub fn release(version: &str, endpoint: &str, p: Value) -> Release {
    Release::service(ID, version, endpoint).permissions(p)
}

fn events_registry(plugins: &wrapt_plugins::Plugins) -> Events {
    let source = {
        let plugins = plugins.clone();
        Arc::new(move || Some(plugins.clone()))
    };
    Events::builder()
        .module(wrapt_plugins::module_events())
        .module(ModuleEvents {
            schema: wrapt_plugins::SCHEMA,
            module: "gadgets",
            emitter: Emitter::Platform,
            events: vec![
                EventSpec::new(GADGET_UPDATED)
                    .version::<GadgetPayload>(1)
                    .webhook_public(),
                EventSpec::new(GADGET_PRIVATE).version::<GadgetPayload>(1),
            ],
            describer: None,
        })
        .consumer(wrapt_plugins::webhook_consumer(source))
        .build()
        .unwrap()
}

impl Sw {
    /// Installs `acme-sync` 1.0.0 with `perms` against a fresh fake service.
    pub async fn start(perms: Value) -> Self {
        Self::start_with(perms, false, None).await
    }

    /// As [`start`](Self::start), with eager delivery tasks on or off and an optional gate they
    /// pass (the move's admission barrier, OV4f).
    pub async fn start_with(
        perms: Value,
        eager: bool,
        gate: Option<wrapt_plugins::DeliveryGate>,
    ) -> Self {
        let w = World::with_service().await;
        // The consumer that queues deliveries runs on the system clock; the tests drive a manual
        // one. Start it ten minutes ahead of the real time so what the consumer stamps is already
        // due, and move it forward only.
        {
            use wrapt_core::time::Clock as _;
            let real = wrapt_core::time::SystemClock.now();
            w.clock
                .set(Timestamp::from_microsecond(real.as_microsecond() + 600_000_000).unwrap());
        }
        sqlx::raw_sql(
            "GRANT USAGE ON SCHEMA events TO harness_plugins; \
             GRANT INSERT ON events.outbox TO harness_plugins",
        )
        .execute(w.test.admin())
        .await
        .unwrap();
        w.policy
            .allow_local
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let svc = FakeService::start().await;
        let fx = Fixture::new();
        let v1 = fx.release(release("1.0.0", &svc.endpoint(), perms));
        let opts = IndexOpts::signed(MARKET, &fx.key);
        fx.publish(&opts, vec![fx.entry(&[&v1])]);
        w.plugins
            .marketplace_add(
                &w.admin(),
                AddMarketplace {
                    url: fx.market_url(),
                    ref_name: None,
                    subdir: None,
                    approved_fingerprints: vec![fx.key.fingerprint.clone()],
                    accept_unsigned: false,
                },
            )
            .await
            .unwrap();
        let events = events_registry(&w.plugins);
        let access = FakeAccess::new();
        let mut runtime = ServiceRuntime::new(events.clone(), access.clone(), eager);
        if let Some(gate) = gate {
            runtime = runtime.with_delivery_gate(gate);
        }
        assert!(w.plugins.bind_service_runtime(runtime));
        let mut sw = Self {
            w,
            fx,
            svc,
            events,
            access,
            view: placeholder_view(),
            creds: placeholder_creds(),
            released: vec![v1],
            extra: Vec::new(),
        };
        let view = sw.install(Vec::new()).await;
        sw.creds = view.credentials.clone().expect("credentials shown once");
        sw.view = view;
        sw.svc.set_secret(&sw.creds.signing_secret);
        sw.sync_fake_clock();
        sw.svc.clear();
        sw
    }

    /// Installs a second service plugin `id` (a publisher, for instance) with its own fake
    /// service, next to `acme-sync`, in the same marketplace. Returns its fake, its credentials
    /// and its install projects.
    pub async fn add_plugin(
        &mut self,
        id: &str,
        perms: Value,
        projects: Vec<Uuid>,
    ) -> (FakeService, ServiceCredentials) {
        self.add_plugin_panels(id, perms, projects, Value::Null, None)
            .await
    }

    /// [`add_plugin`](Self::add_plugin) whose `service` block also declares `panels` (a JSON
    /// array; `Null` declares none) and, with `endpoint`, names that endpoint instead of its own
    /// fake's.
    pub async fn add_plugin_panels(
        &mut self,
        id: &str,
        perms: Value,
        projects: Vec<Uuid>,
        panels: Value,
        endpoint: Option<String>,
    ) -> (FakeService, ServiceCredentials) {
        self.add_plugin_full(id, perms, projects, panels, endpoint, &[])
            .await
    }

    /// [`add_plugin`](Self::add_plugin) whose manifest also `requires` the plugins named, each
    /// with a version range (`(id, range)`).
    pub async fn add_plugin_requiring(
        &mut self,
        id: &str,
        perms: Value,
        requires: &[(&str, &str)],
    ) -> (FakeService, ServiceCredentials) {
        self.add_plugin_full(id, perms, Vec::new(), Value::Null, None, requires)
            .await
    }

    async fn add_plugin_full(
        &mut self,
        id: &str,
        perms: Value,
        projects: Vec<Uuid>,
        panels: Value,
        endpoint: Option<String>,
        requires: &[(&str, &str)],
    ) -> (FakeService, ServiceCredentials) {
        let svc = FakeService::start().await;
        let endpoint = endpoint.unwrap_or_else(|| svc.endpoint());
        let mut release = Release::service(id, "1.0.0", &endpoint)
            .repo(id)
            .permissions(perms);
        for (req, range) in requires {
            release = release.requires(req, range);
        }
        if !panels.is_null() {
            release = release.service_block(json!({
                "endpoint": endpoint,
                "health": "/healthz",
                "mcp": "/mcp",
                "webhooks": "/webhooks",
                "panels": panels,
            }));
        }
        let r = self.fx.release(release);
        self.extra.push((id.to_owned(), r));
        let refs: Vec<&Released> = self.released.iter().collect();
        let mut entries = vec![self.fx.entry(&refs)];
        for (_, r) in &self.extra {
            entries.push(self.fx.entry(&[r]));
        }
        let opts = IndexOpts::signed(MARKET, &self.fx.key);
        self.fx.publish(&opts, entries);
        self.w
            .plugins
            .marketplace_refresh(&self.w.admin(), MARKET, Default::default())
            .await
            .unwrap();
        let digest = self
            .w
            .plugins
            .plugin_plan(
                &self.w.admin(),
                PlanRequest {
                    marketplace: MARKET.into(),
                    id: id.into(),
                    version: None,
                },
            )
            .await
            .unwrap()
            .plan_digest;
        let view = match self
            .w
            .plugins
            .plugin_install(
                &self.w.admin(),
                InstallRequest {
                    marketplace: MARKET.into(),
                    id: id.into(),
                    version: None,
                    approve: Some(digest),
                    projects,
                },
            )
            .await
            .unwrap()
        {
            InstallOutcome::Installed { plugin } => plugin,
            other @ InstallOutcome::NeedsAdminBuild { .. } => panic!("{other:?}"),
        };
        let creds = view.credentials.expect("credentials shown once");
        svc.set_secret(&creds.signing_secret);
        svc.set_now(Some(self.now_secs()));
        (svc, creds)
    }

    /// A context as the token of plugin `id`.
    pub fn cx_of(&self, id: &str) -> Ctx {
        let p = Principal::new(MAYA, Role::Member, PrincipalKind::ServiceAccount).with_plugin(id);
        wrapt_testkit::ctx_for(p, self.w.clock.clone())
    }

    /// The fake plugin checks signatures against the manual clock.
    pub fn sync_fake_clock(&self) {
        self.svc.set_now(Some(self.now_secs()));
    }

    pub fn now(&self) -> Timestamp {
        use wrapt_core::time::Clock as _;
        self.w.clock.now()
    }

    pub fn now_secs(&self) -> i64 {
        self.now().as_microsecond().div_euclid(1_000_000)
    }

    /// Moves the manual clock forward and keeps the fake's signature clock with it.
    pub fn advance(&self, secs: i64) {
        let to =
            Timestamp::from_microsecond(self.now().as_microsecond() + secs * 1_000_000).unwrap();
        self.w.clock.set(to);
        self.sync_fake_clock();
    }

    /// Moves the manual clock to `to` (microsecond precision), keeping the fake's signature clock
    /// with it.
    pub fn advance_to(&self, to: Timestamp) {
        self.w.clock.set(to);
        self.sync_fake_clock();
    }

    async fn plan_digest(&self, version: Option<&str>) -> Result<String, PluginsError> {
        Ok(self
            .w
            .plugins
            .plugin_plan(
                &self.w.admin(),
                PlanRequest {
                    marketplace: MARKET.into(),
                    id: ID.into(),
                    version: version.map(str::to_owned),
                },
            )
            .await?
            .plan_digest)
    }

    pub async fn install(&self, projects: Vec<Uuid>) -> PluginView {
        let digest = self.plan_digest(None).await.unwrap();
        match self
            .w
            .plugins
            .plugin_install(
                &self.w.admin(),
                InstallRequest {
                    marketplace: MARKET.into(),
                    id: ID.into(),
                    version: None,
                    approve: Some(digest),
                    projects,
                },
            )
            .await
            .unwrap()
        {
            InstallOutcome::Installed { plugin } => plugin,
            other @ InstallOutcome::NeedsAdminBuild { .. } => panic!("{other:?}"),
        }
    }

    /// Publishes version `version` (endpoint unchanged) with new permissions and upgrades to it.
    pub async fn upgrade(&mut self, version: &str, p: Value) -> PluginView {
        let v = self.fx.release(release(version, &self.svc.endpoint(), p));
        self.released.push(v);
        let refs: Vec<&Released> = self.released.iter().collect();
        let mut entries = vec![self.fx.entry(&refs)];
        for (_, r) in &self.extra {
            entries.push(self.fx.entry(&[r]));
        }
        let opts = IndexOpts::signed(MARKET, &self.fx.key);
        self.fx.publish(&opts, entries);
        self.w
            .plugins
            .marketplace_refresh(&self.w.admin(), MARKET, Default::default())
            .await
            .unwrap();
        let digest = self.plan_digest(Some(version)).await.unwrap();
        match self
            .w
            .plugins
            .plugin_upgrade(
                &self.w.admin(),
                ID,
                UpgradeRequest {
                    version: Some(version.to_owned()),
                    approve: Some(digest),
                },
            )
            .await
            .unwrap()
        {
            InstallOutcome::Installed { plugin } => plugin,
            other @ InstallOutcome::NeedsAdminBuild { .. } => panic!("{other:?}"),
        }
    }

    /// Emits a public gadget event in a committed transaction and returns its id.
    pub async fn emit_gadget(&self, event_type: &str, project: Option<Uuid>) -> EventId {
        let mut tx = self.begin().await;
        let id = self.emit_in(&mut tx, event_type, project).await;
        tx.commit().await.unwrap();
        id
    }

    pub async fn begin(&self) -> wrapt_db::Tx {
        wrapt_db::Tx::begin(&self.w.db, wrapt_plugins::SCHEMA, &self.w.admin())
            .await
            .unwrap()
    }

    pub async fn emit_in(
        &self,
        tx: &mut wrapt_db::Tx,
        event_type: &str,
        project: Option<Uuid>,
    ) -> EventId {
        let subject = Subject {
            reference: "G-1".parse::<Ref>().unwrap(),
            id: Uuid::from_u128(0x0192_cccc_0000_7000_8000_0000_0000_0001),
            version: None,
        };
        let draft = EventDraft::new(
            event_type,
            subject,
            &GadgetPayload {
                title: "Gadget one".into(),
            },
            AclSnapshot::org().in_project(project),
        )
        .unwrap();
        self.events.emit_platform(tx, draft).await.unwrap()
    }

    /// Publishes the outbox and runs the consumers to the head (queues the deliveries).
    pub async fn drain(&self) {
        wrapt_testkit::events::drain(&self.events, &self.w.db)
            .await
            .unwrap();
    }

    /// Attempts every due delivery as of the manual clock.
    pub async fn deliver(&self) -> u32 {
        self.w.plugins.deliver_due(&self.w.admin()).await.unwrap()
    }

    pub async fn deliveries(&self, status: Option<&str>) -> Vec<wrapt_plugins_api::DeliveryView> {
        use wrapt_plugins_api::PluginServiceTier as _;
        self.w
            .plugins
            .deliveries(&self.w.admin(), ID, status, None, 100)
            .await
            .unwrap()
            .items
    }

    pub async fn statuses(&self) -> Vec<String> {
        let mut v: Vec<String> = self
            .deliveries(None)
            .await
            .into_iter()
            .map(|d| d.status)
            .collect();
        v.sort();
        v
    }

    /// A context as the plugin's own token.
    pub fn plugin_cx(&self) -> Ctx {
        let p = Principal::new(MAYA, Role::Member, PrincipalKind::ServiceAccount).with_plugin(ID);
        wrapt_testkit::ctx_for(p, self.w.clock.clone())
    }
}

fn placeholder_view() -> PluginView {
    serde_json::from_value(json!({
        "id": ID, "name": "x", "version": "0", "tier": "service", "kind": "connector",
        "state": "enabled", "removable": true, "core": false, "requires": [],
        "marketplace": MARKET, "updated_at": "2026-10-20T13:06:11Z"
    }))
    .unwrap()
}

fn placeholder_creds() -> ServiceCredentials {
    serde_json::from_value(json!({
        "token": "", "token_prefix": "", "signing_secret": "", "expires_at": "2026-10-20T13:06:11Z"
    }))
    .unwrap()
}
