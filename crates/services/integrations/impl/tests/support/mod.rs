//! A world for the service's tests: a migrated database, a manual clock, identity with fictional
//! users, event registry, jobs registry and the service with fake connectors.
#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_events::Events;
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_integrations::testing::{FakeConnector, OauthStub};
use wrapt_integrations::{
    Integrations, IntegrationsConfig, IntegrationsDeps, SCHEMA, module_events, poll_job,
    poll_schedule, process_delivery_job, queue_spec, reconcile_job, reconcile_schedule,
    refresh_job, refresh_sweep_job, refresh_sweep_schedule, sync_job,
};
use wrapt_integrations_api::IntegrationsService as _;
use wrapt_integrations_api::dto::{ConnectRequest, ConnectionId, ScopeKind, SecretValue};
use wrapt_integrations_api::sdk::Connector;
use wrapt_jobs::{Generation, Jobs};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

pub const MAYA: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0001));
pub const TOM: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0002));
pub const ZOE: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0003));
/// An admin who was suspended: never a recipient.
pub const GUS: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0004));
/// A guest.
pub const IVY: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0005));

/// A 32-byte master key as base64 (bytes 0..32).
pub const MASTER_KEY: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

/// The redirect URL tests bind for the OAuth flow.
pub const REDIRECT: &str = "http://localhost:5173/api/v1/integrations/oauth/callback";

pub fn config_with_key() -> IntegrationsConfig {
    serde_json::from_value(json!({"local_master_key": MASTER_KEY})).unwrap()
}

pub fn config_from(value: Value) -> IntegrationsConfig {
    serde_json::from_value(value).unwrap()
}

pub struct Connectors {
    pub fake: Arc<FakeConnector>,
    pub github: Arc<FakeConnector>,
    pub acme: Arc<FakeConnector>,
    pub granola: Arc<FakeConnector>,
    pub zoom: Arc<FakeConnector>,
    pub user_scoped: Arc<FakeConnector>,
    /// OAuth stub for user connections (id `oauthy`); registered by `World::with_oauth`.
    pub oauth: Arc<OauthStub>,
    /// OAuth stub for org and user connections (id `oauthorg`); registered by `World::with_oauth`.
    pub oauth_org: Arc<OauthStub>,
    pub with_oauth: bool,
    /// More connectors for one test (`World::with_extra`).
    pub extra: Vec<Arc<dyn Connector>>,
}

impl Connectors {
    pub fn new() -> Self {
        Self {
            fake: FakeConnector::new("fake"),
            github: FakeConnector::github_like(),
            acme: FakeConnector::acme_like(),
            granola: FakeConnector::granola_like(),
            zoom: FakeConnector::zoom_like(),
            user_scoped: FakeConnector::with_scopes("mine", &[ScopeKind::Org, ScopeKind::User]),
            oauth: OauthStub::new("oauthy", &[ScopeKind::User]),
            oauth_org: OauthStub::new("oauthorg", &[ScopeKind::Org, ScopeKind::User]),
            with_oauth: false,
            extra: Vec::new(),
        }
    }

    pub fn all(&self) -> Vec<Arc<dyn Connector>> {
        let mut all: Vec<Arc<dyn Connector>> = vec![
            self.fake.clone(),
            self.github.clone(),
            self.acme.clone(),
            self.granola.clone(),
            self.zoom.clone(),
            self.user_scoped.clone(),
        ];
        if self.with_oauth {
            all.push(self.oauth.clone());
            all.push(self.oauth_org.clone());
        }
        all.extend(self.extra.iter().cloned());
        all
    }
}

pub struct World {
    pub test: TestDb,
    pub db: Db,
    pub clock: Arc<ManualClock>,
    pub events: Events,
    pub identity: Identity,
    pub svc: Integrations,
    pub jobs: Jobs,
    pub connectors: Connectors,
}

impl World {
    /// A configured world (master key set) with every fake connector.
    pub async fn new() -> Self {
        Self::with_config(config_with_key()).await
    }

    /// As [`new`](Self::new) with the OAuth stubs registered and the redirect URL bound.
    pub async fn with_oauth() -> Self {
        Self::build(config_with_key(), true, Vec::new()).await
    }

    /// As [`new`](Self::new) with more connectors registered.
    pub async fn with_extra(extra: Vec<Arc<dyn Connector>>) -> Self {
        Self::build(config_with_key(), false, extra).await
    }

    /// As [`with_config`](Self::with_config) with more connectors registered.
    pub async fn with_config_and_extra(
        config: IntegrationsConfig,
        extra: Vec<Arc<dyn Connector>>,
    ) -> Self {
        Self::build(config, false, extra).await
    }

    pub async fn with_config(config: IntegrationsConfig) -> Self {
        Self::build(config, false, Vec::new()).await
    }

    async fn build(
        config: IntegrationsConfig,
        with_oauth: bool,
        extra: Vec<Arc<dyn Connector>>,
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        let db = test.db().with_statement_timeout(Duration::from_secs(30));
        let clock = manual_clock();
        let events = Events::builder().module(module_events()).build().unwrap();
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let identity = Identity::new(
            IdentityDeps {
                db: db.clone(),
                clock: dyn_clock,
                sink: Arc::new(TracingSink),
                membership: vec![],
            },
            IdentityConfig::new("http://localhost:5173".parse().unwrap()),
            &RuntimeEnv {
                env_name: "development".to_owned(),
                listen_addrs: vec!["127.0.0.1:8080".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        identity
            .seed_users(&[
                seed(MAYA, "maya", "Maya Lind", Role::Admin),
                seed(TOM, "tom", "Tom Becker", Role::Member),
                seed(ZOE, "zoe", "Zoe Hart", Role::Admin),
                seed(GUS, "gus", "Gus Ford", Role::Admin),
                seed(IVY, "ivy", "Ivy Moss", Role::Guest),
            ])
            .await
            .unwrap();
        sqlx::query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
            .bind(GUS.as_uuid())
            .execute(test.admin())
            .await
            .unwrap();
        let mut connectors = Connectors::new();
        connectors.with_oauth = with_oauth;
        connectors.extra = extra;
        let svc = Integrations::new(
            IntegrationsDeps {
                db: db.clone(),
                clock: clock.clone(),
                events: events.clone(),
                identity: identity.clone(),
            },
            config,
            connectors.all(),
        )
        .unwrap();
        let (sync_spec, sync_handler) = sync_job(svc.clone());
        let (delivery_spec, delivery_handler) = process_delivery_job(svc.clone());
        let (reconcile_spec, reconcile_handler) = reconcile_job(svc.clone());
        let (sweep_spec, sweep_handler) = refresh_sweep_job(svc.clone());
        let (refresh_spec, refresh_handler) = refresh_job(svc.clone());
        let (poll_spec, poll_handler) = poll_job(svc.clone());
        let jobs = Jobs::builder(clock.clone())
            .queue(queue_spec())
            .job_kind(sync_spec, sync_handler)
            .job_kind(delivery_spec, delivery_handler)
            .job_kind(reconcile_spec, reconcile_handler)
            .job_kind(sweep_spec, sweep_handler)
            .job_kind(refresh_spec, refresh_handler)
            .job_kind(poll_spec, poll_handler)
            .schedule(refresh_sweep_schedule())
            .schedule(reconcile_schedule())
            .schedule(poll_schedule())
            .build()
            .unwrap();
        jobs.sync(&db, &Ctx::system("test", clock.clone()), Generation(1))
            .await
            .unwrap();
        svc.bind_jobs(&jobs);
        if with_oauth {
            svc.bind_oauth_redirect(REDIRECT.parse().unwrap());
        }
        Self {
            test,
            db,
            clock,
            events,
            identity,
            svc,
            jobs,
            connectors,
        }
    }

    /// Another service over the same database, clock and connectors with different settings
    /// (a restart with new configuration).
    pub fn restart(&self, config: IntegrationsConfig) -> Integrations {
        let svc = Integrations::new(
            IntegrationsDeps {
                db: self.db.clone(),
                clock: self.clock.clone(),
                events: self.events.clone(),
                identity: self.identity.clone(),
            },
            config,
            self.connectors.all(),
        )
        .unwrap();
        svc.bind_jobs(&self.jobs);
        if self.connectors.with_oauth {
            svc.bind_oauth_redirect(REDIRECT.parse().unwrap());
        }
        svc
    }

    /// As [`restart`](Self::restart) but the OAuth redirect URL is not bound.
    pub fn restart_unbound(&self, config: IntegrationsConfig) -> Integrations {
        let svc = Integrations::new(
            IntegrationsDeps {
                db: self.db.clone(),
                clock: self.clock.clone(),
                events: self.events.clone(),
                identity: self.identity.clone(),
            },
            config,
            self.connectors.all(),
        )
        .unwrap();
        svc.bind_jobs(&self.jobs);
        svc
    }

    pub fn admin(&self) -> Ctx {
        self.cx(MAYA, Role::Admin)
    }

    pub fn member(&self) -> Ctx {
        self.cx(TOM, Role::Member)
    }

    pub fn guest(&self) -> Ctx {
        self.cx(IVY, Role::Guest)
    }

    pub fn cx(&self, user: UserId, role: Role) -> Ctx {
        ctx_for(
            Principal::new(user, role, PrincipalKind::Session),
            self.clock.clone(),
        )
    }

    pub fn system(&self) -> Ctx {
        self.svc.system_cx()
    }

    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    pub fn advance(&self, secs: i64) {
        self.clock.advance(jiff::SignedDuration::from_secs(secs));
    }

    pub async fn tx(&self) -> Tx {
        Tx::begin(&self.db, SCHEMA, &self.system()).await.unwrap()
    }

    /// Connects `provider` as an admin with `config` and the `token` secret.
    pub async fn connect(&self, provider: &str, config: Value) -> ConnectionId {
        let mut secrets = std::collections::BTreeMap::new();
        if provider != "github" {
            secrets.insert("token".to_owned(), SecretValue::new("tok-1"));
        }
        let req = ConnectRequest {
            provider: provider.to_owned(),
            scope_kind: ScopeKind::Org,
            config: config.as_object().cloned().unwrap_or_default(),
            secrets,
        };
        self.svc.connect(&self.admin(), req).await.unwrap().id
    }

    /// Connects `provider` with exactly these secrets.
    pub async fn connect_with(
        &self,
        provider: &str,
        config: Value,
        secrets: &[(&str, &str)],
    ) -> ConnectionId {
        let req = ConnectRequest {
            provider: provider.to_owned(),
            scope_kind: ScopeKind::Org,
            config: config.as_object().cloned().unwrap_or_default(),
            secrets: secrets
                .iter()
                .map(|(k, v)| ((*k).to_owned(), SecretValue::new(*v)))
                .collect(),
        };
        self.svc.connect(&self.admin(), req).await.unwrap().id
    }

    /// A fake connection with the webhook secret `whs-<account>` (and the token).
    pub async fn connect_hooked(&self, account: &str) -> ConnectionId {
        let secret = format!("whs-{account}");
        self.connect_with(
            "fake",
            json!({"account_id": account}),
            &[("token", "tok-1"), ("webhook_secret", &secret)],
        )
        .await
    }

    pub async fn webhook_token(&self, id: ConnectionId) -> String {
        sqlx::query_scalar("SELECT webhook_token FROM integrations.connection WHERE id = $1")
            .bind(id.as_uuid())
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    /// The ingress router.
    pub fn router(&self) -> axum::Router {
        wrapt_integrations::ingress::router(self.svc.clone())
    }

    /// POSTs `body` to `/v1/<provider>/<token>` with `headers`; returns the status and body.
    pub async fn post_raw(
        &self,
        provider: &str,
        token: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
    ) -> (u16, Vec<u8>) {
        use http_body_util::BodyExt as _;
        use tower::ServiceExt as _;
        let mut req = axum::http::Request::builder()
            .method("POST")
            .uri(format!("/v1/{provider}/{token}"));
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        let response = self
            .router()
            .oneshot(req.body(axum::body::Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, bytes.to_vec())
    }

    /// A signed fake delivery of `payload`.
    pub async fn post_signed(
        &self,
        token: &str,
        secret: &str,
        delivery: &str,
        resource: &str,
        payload: Value,
    ) -> (u16, Value) {
        self.post_event(token, secret, "fake.event", delivery, resource, payload)
            .await
    }

    pub async fn post_event(
        &self,
        token: &str,
        secret: &str,
        event: &str,
        delivery: &str,
        resource: &str,
        payload: Value,
    ) -> (u16, Value) {
        let (status, body) = self
            .post_raw(
                "fake",
                token,
                &[
                    ("x-fake-signature", secret),
                    ("x-fake-event", event),
                    ("x-fake-delivery", delivery),
                    ("x-fake-resource", resource),
                    ("content-type", "application/json"),
                ],
                serde_json::to_vec(&payload).unwrap(),
            )
            .await;
        (status, serde_json::from_slice(&body).unwrap_or(Value::Null))
    }

    /// Receives a delivery for the hooked fake connection `id` (account `account`) and returns
    /// the stored delivery's id.
    pub async fn receive(&self, token: &str, account: &str, key: &str, resource: &str) -> Uuid {
        let (status, _) = self
            .post_signed(
                token,
                &format!("whs-{account}"),
                key,
                resource,
                json!({"n": key}),
            )
            .await;
        assert_eq!(status, 202);
        self.delivery_id(key).await
    }

    pub async fn delivery_id(&self, key: &str) -> Uuid {
        sqlx::query_scalar("SELECT id FROM integrations.webhook_delivery WHERE dedupe_key = $1")
            .bind(key)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    /// `(dedupe_key, status, detail)` of every stored delivery, oldest first.
    pub async fn deliveries(&self) -> Vec<(String, String, Option<String>)> {
        sqlx::query(
            "SELECT dedupe_key, status, detail FROM integrations.webhook_delivery \
             ORDER BY received_at, dedupe_key",
        )
        .fetch_all(self.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("dedupe_key"), r.get("status"), r.get("detail")))
        .collect()
    }

    pub async fn delivery_status(&self, key: &str) -> (String, Option<String>) {
        let r = sqlx::query(
            "SELECT status, detail FROM integrations.webhook_delivery WHERE dedupe_key = $1",
        )
        .bind(key)
        .fetch_one(self.test.admin())
        .await
        .unwrap();
        (r.get("status"), r.get("detail"))
    }

    pub async fn connect_fake(&self, account: &str) -> ConnectionId {
        self.connect("fake", json!({"account_id": account})).await
    }

    pub async fn connect_github(&self, installation: &str) -> ConnectionId {
        self.connect("github", json!({"installation_id": installation}))
            .await
    }

    /// `(type, subject_ref, payload, acl)` of every outbox row, oldest first.
    pub async fn outbox(&self) -> Vec<(String, String, Value, Value)> {
        sqlx::query("SELECT type, subject_ref, payload, acl FROM events.outbox ORDER BY id")
            .fetch_all(self.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (
                    r.get("type"),
                    r.get("subject_ref"),
                    r.get("payload"),
                    r.get("acl"),
                )
            })
            .collect()
    }

    pub async fn emitted(&self, event_type: &str) -> Vec<(String, Value, Value)> {
        self.outbox()
            .await
            .into_iter()
            .filter(|(t, ..)| t == event_type)
            .map(|(_, s, p, a)| (s, p, a))
            .collect()
    }

    /// `(kind, version, active)` of the credentials of a connection, by kind and version.
    pub async fn credentials(&self, id: ConnectionId) -> Vec<(String, i32, bool)> {
        sqlx::query(
            "SELECT kind, version, active FROM integrations.credential \
             WHERE connection_id = $1 ORDER BY kind, version",
        )
        .bind(id.as_uuid())
        .fetch_all(self.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("kind"), r.get("version"), r.get("active")))
        .collect()
    }

    pub async fn status_of(&self, id: ConnectionId) -> String {
        sqlx::query_scalar("SELECT status FROM integrations.connection WHERE id = $1")
            .bind(id.as_uuid())
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn cursor_statuses(&self, id: ConnectionId) -> Vec<(String, String)> {
        sqlx::query(
            "SELECT stream, status FROM integrations.sync_cursor WHERE connection_id = $1 ORDER BY stream",
        )
        .bind(id.as_uuid())
        .fetch_all(self.test.admin())
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get("stream"), r.get("status")))
        .collect()
    }
}

fn seed(id: UserId, handle: &'static str, name: &'static str, role: Role) -> SeedUser<'static> {
    // The email and handle must outlive the call; leak the few strings of a test run.
    let email: &'static str = Box::leak(format!("{handle}@wrapt.example").into_boxed_str());
    let handle: &'static str = Box::leak(format!("@{handle}").into_boxed_str());
    SeedUser {
        id,
        email,
        handle,
        display_name: name,
        role,
    }
}
