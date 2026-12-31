//! Fictional callers and real module wiring for Tasks integration tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod directory;
pub mod files;
pub mod github;
pub mod http;
pub mod jobs;
pub mod query;
pub mod spec;

use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};
use uuid::Uuid;
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_core::time::ManualClock;
use wrapt_core::{Actor, Ctx};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_shell_api::{ShellError, TimeZones};
use wrapt_tasks::{SCHEMA, TasksDeps};
use wrapt_tasks_api::{CreateTask, TasksService};
use wrapt_testkit::{TestDb, manual_clock};

pub fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}
pub fn member(n: u128) -> Principal {
    Principal::new(user(n), Role::Member, PrincipalKind::Session)
}
pub fn admin(n: u128) -> Principal {
    Principal::new(user(n), Role::Admin, PrincipalKind::Session)
}
pub fn guest(n: u128) -> Principal {
    Principal::new(user(n), Role::Guest, PrincipalKind::Session)
}
/// An event envelope's `acl` as the payload's copy has it: the payload never carries the
/// project, which rides on the envelope only (ADR-0112).
pub fn without_project(mut acl: Value) -> Value {
    if let Some(object) = acl.as_object_mut() {
        object.remove("project_id");
    }
    acl
}
pub fn create(title: &str) -> CreateTask {
    serde_json::from_value(json!({"title": title, "type": "dev"})).unwrap()
}
pub fn agent(n: u128, direct: bool) -> (Actor, Principal) {
    let info = AgentInfo {
        kind: AgentKind::Thread,
        reference: "TH-1".parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "codex".to_owned(),
    };
    let policies = if direct {
        WritePolicies::new().with(
            wrapt_core::principal::PolicyKey::Scope("tasks:write".parse().unwrap()),
            PolicyMode::Direct,
        )
    } else {
        WritePolicies::new()
    };
    let principal = Principal::new(user(n), Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(policies),
    );
    (
        Actor::Agent {
            user_id: user(n),
            agent: info,
        },
        principal,
    )
}

/// Identity's zone by default, with test-controlled preferences and dependency failures.
pub struct TestZones {
    identity: Identity,
    overrides: Mutex<HashMap<UserId, Result<String, ShellError>>>,
    calls: Mutex<HashMap<UserId, usize>>,
}

impl TestZones {
    fn new(identity: Identity) -> Self {
        Self {
            identity,
            overrides: Mutex::new(HashMap::new()),
            calls: Mutex::new(HashMap::new()),
        }
    }

    pub fn set(&self, user: UserId, zone: &str) {
        self.overrides.lock().unwrap().insert(user, Ok(zone.into()));
    }

    pub fn fail(&self, user: UserId) {
        self.overrides.lock().unwrap().insert(
            user,
            Err(ShellError::Unavailable(
                "fictional time-zone failure".into(),
            )),
        );
    }

    pub fn lookups(&self, user: UserId) -> usize {
        self.calls.lock().unwrap().get(&user).copied().unwrap_or(0)
    }
}

#[async_trait::async_trait]
impl TimeZones for TestZones {
    async fn time_zone(&self, user: UserId) -> Result<String, ShellError> {
        *self.calls.lock().unwrap().entry(user).or_default() += 1;
        if let Some(zone) = self.overrides.lock().unwrap().get(&user).cloned() {
            return zone;
        }
        let person = self.identity.user(user).await.map_err(|_| {
            ShellError::Unavailable("the fictional identity store is unavailable".into())
        })?;
        Ok(person
            .and_then(|p| jiff::tz::TimeZone::get(&p.timezone).ok())
            .and_then(|z| z.iana_name().map(str::to_owned))
            .unwrap_or_else(|| "UTC".into()))
    }
}

type Planted = Result<
    Option<wrapt_integrations_api::events::GithubPullRequestSyncedV1>,
    wrapt_integrations_api::IntegrationsError,
>;

/// A fictional GitHub for manual links: pull requests the test planted, `None` for the rest.
#[derive(Default)]
pub struct StubGithub {
    prs: Mutex<HashMap<(String, u64), Planted>>,
    unavailable: Mutex<bool>,
    failures: Mutex<u32>,
    calls: Mutex<Vec<(String, u64)>>,
    users: Mutex<std::collections::BTreeMap<String, uuid::Uuid>>,
    user_failures: Mutex<u32>,
    user_calls: Mutex<Vec<Vec<String>>>,
    pause: Mutex<Option<Pause>>,
}

/// A hook that runs inside the next pull-request read, before it answers.
pub type Pause = Box<dyn FnOnce() -> futures_util::future::BoxFuture<'static, ()> + Send>;

impl StubGithub {
    /// Runs `hook` inside the next `pull_request` call, before it answers: the call is paused in
    /// its provider read while the hook runs.
    pub fn pause_next_read(&self, hook: Pause) {
        *self.pause.lock().unwrap() = Some(hook);
    }

    /// Plants who connected which GitHub login (the key is lower-case).
    pub fn set_user(&self, login: &str, user: uuid::Uuid) {
        self.users
            .lock()
            .unwrap()
            .insert(login.to_lowercase(), user);
    }

    /// The next `n` mapping reads fail with `Internal`, then they work again.
    pub fn fail_users_next(&self, n: u32) {
        *self.user_failures.lock().unwrap() = n;
    }

    /// The login lists asked of `users_by_login` so far, one entry per call.
    pub fn user_calls(&self) -> Vec<Vec<String>> {
        self.user_calls.lock().unwrap().clone()
    }

    /// Plants a pull request from a fixture-shaped JSON value (read as a direct fetch).
    pub fn set(&self, repository: &str, number: u64, mut item: Value) {
        item["origin"] = json!("fetch");
        item["action"] = Value::Null;
        item["number"] = json!(number);
        let parsed = serde_json::from_value(item).unwrap();
        self.prs
            .lock()
            .unwrap()
            .insert((repository.to_owned(), number), Ok(Some(parsed)));
    }

    /// Every read answers `ProviderUnavailable` until `available` is called.
    pub fn unavailable(&self) {
        *self.unavailable.lock().unwrap() = true;
    }

    /// The next `n` reads answer `ProviderUnavailable`, then reads work again.
    pub fn fail_next(&self, n: u32) {
        *self.failures.lock().unwrap() = n;
    }

    pub fn available(&self) {
        *self.unavailable.lock().unwrap() = false;
    }

    /// The `(repository, number)` pairs read so far.
    pub fn calls(&self) -> Vec<(String, u64)> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl wrapt_integrations_api::domain::GithubApi for StubGithub {
    async fn pull_request(
        &self,
        _cx: &Ctx,
        repository: &str,
        number: u64,
    ) -> Result<
        Option<wrapt_integrations_api::events::GithubPullRequestSyncedV1>,
        wrapt_integrations_api::IntegrationsError,
    > {
        self.calls
            .lock()
            .unwrap()
            .push((repository.to_owned(), number));
        let pause = self.pause.lock().unwrap().take();
        if let Some(pause) = pause {
            pause().await;
        }
        let mut failures = self.failures.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return Err(wrapt_integrations_api::IntegrationsError::ProviderUnavailable);
        }
        drop(failures);
        if *self.unavailable.lock().unwrap() {
            return Err(wrapt_integrations_api::IntegrationsError::ProviderUnavailable);
        }
        self.prs
            .lock()
            .unwrap()
            .get(&(repository.to_owned(), number))
            .cloned()
            .unwrap_or(Ok(None))
    }

    async fn users_by_login(
        &self,
        _cx: &Ctx,
        logins: &[String],
    ) -> Result<
        std::collections::BTreeMap<String, uuid::Uuid>,
        wrapt_integrations_api::IntegrationsError,
    > {
        self.user_calls.lock().unwrap().push(logins.to_vec());
        let mut failures = self.user_failures.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return Err(wrapt_integrations_api::IntegrationsError::Internal);
        }
        drop(failures);
        let users = self.users.lock().unwrap();
        Ok(logins
            .iter()
            .map(|l| l.to_lowercase())
            .filter_map(|l| users.get(&l).map(|u| (l, *u)))
            .collect())
    }

    async fn logins_of(
        &self,
        _cx: &Ctx,
        users: &[uuid::Uuid],
    ) -> Result<Vec<String>, wrapt_integrations_api::IntegrationsError> {
        let planted = self.users.lock().unwrap();
        Ok(planted
            .iter()
            .filter(|(_, u)| users.contains(u))
            .map(|(l, _)| l.clone())
            .collect())
    }
}

pub struct Fx {
    pub test: TestDb,
    pub graph: Graph,
    pub events: Events,
    pub clock: Arc<ManualClock>,
    pub identity: Identity,
    pub deps: TasksDeps,
    pub zones: Arc<TestZones>,
    pub files: Arc<files::TestFiles>,
    pub github: Arc<StubGithub>,
    pub directory: Arc<directory::TestDirectory>,
    pub service: Arc<dyn TasksService>,
}
impl Fx {
    pub async fn new() -> Self {
        Self::with_membership(Vec::new()).await
    }

    pub async fn with_membership(
        membership: Vec<Arc<dyn wrapt_identity::MembershipProvider>>,
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership,
            },
            IdentityConfig::new("https://wrapt.example".parse().unwrap()),
            &RuntimeEnv {
                env_name: "development".into(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        let emails: Vec<String> = (1..=9).map(|n| format!("user{n}@wrapt.example")).collect();
        let handles: Vec<String> = (1..=9).map(|n| format!("@user{n}")).collect();
        let seeds: Vec<_> = (1..=9)
            .map(|n| SeedUser {
                id: user(n),
                email: &emails[usize::try_from(n - 1).unwrap()],
                handle: &handles[usize::try_from(n - 1).unwrap()],
                display_name: "Fictional person",
                role: if n == 3 { Role::Guest } else { Role::Member },
            })
            .collect();
        identity.seed_users(&seeds).await.unwrap();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_tasks::module_events())
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_tasks::module_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("tasks.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_tasks::settings()
                    .into_iter()
                    .map(|s| ("tasks".into(), s))
                    // The projects module owns this key; Tasks only reads it (ADR-0112).
                    .chain([(
                        "projects".into(),
                        wrapt_settings::SettingKey::<bool>::new("projects.isolation", || false)
                            .spec()
                            .guarded()
                            .build(),
                    )])
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let zones = Arc::new(TestZones::new(identity.clone()));
        let files = Arc::new(files::TestFiles::default());
        let github = Arc::new(StubGithub::default());
        let directory = Arc::new(directory::TestDirectory::default());
        let deps = TasksDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            events: events.clone(),
            people: Arc::new(identity.clone()),
            zones: zones.clone(),
            files: files.clone(),
            settings,
            clock: clock.clone(),
            github: github.clone(),
            directory: directory.clone(),
            directory_reads: None,
        };
        let service = wrapt_tasks::service(deps.clone());
        Self {
            test,
            graph,
            events,
            clock,
            identity,
            deps,
            zones,
            files,
            github,
            directory,
            service,
        }
    }
    pub fn cx(&self, principal: Principal) -> Ctx {
        Ctx::builder(
            Actor::User {
                user_id: principal.user_id,
            },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }
    pub fn agent_cx(&self, direct: bool) -> Ctx {
        let (a, p) = agent(1, direct);
        Ctx::builder(a, p, self.clock.clone()).build().unwrap()
    }
    pub async fn events(&self, kind: &str) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }
    pub async fn gate(&self, on: bool) {
        let value = json!({"all":on,"groups":[],"users":[],"percentage":0});
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('tasks.enabled', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(value).bind(json!({"type":"user","user_id":user(1)})).bind(self.cx(member(1)).now()).execute(self.test.admin()).await.unwrap();
        self.deps.settings.load().await.unwrap();
    }
    /// A project the registry knows (a row of `projects.project`, which the new task FK points
    /// at) and the directory resolves.
    pub async fn add_project(&self, slug: &str, name: &str) -> Uuid {
        let id = self.directory.add(slug, name);
        sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $3)")
            .bind(id)
            .bind(slug)
            .bind(name)
            .execute(self.test.admin())
            .await
            .unwrap();
        id
    }
    /// Turns `projects.isolation` on or off (the guarded workspace setting the projects module
    /// owns; the fake registry cannot write it, so the row is written directly).
    pub async fn isolation(&self, on: bool) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('projects.isolation', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(json!(on)).bind(json!({"type":"user","user_id":user(1)})).bind(self.cx(member(1)).now()).execute(self.test.admin()).await.unwrap();
        self.deps.settings.load().await.unwrap();
    }
    pub async fn count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM tasks.task")
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }
    pub async fn task_json(&self, key: &str) -> Value {
        serde_json::to_value(self.service.get(&self.cx(member(1)), key).await.unwrap()).unwrap()
    }
    pub async fn tx(&self) -> wrapt_db::Tx {
        wrapt_db::Tx::begin(self.test.db(), SCHEMA, &self.cx(member(1)))
            .await
            .unwrap()
    }
}
