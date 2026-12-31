//! Fictional callers and real module wiring for Loops integration tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::Arc;

pub mod agent;
pub mod fakes;
pub mod fixture_body;
pub mod http;
pub mod projects;
pub mod runs;
pub mod spec;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{AgentScope, DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_core::{Actor, Ctx};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_jobs::{Generation, Jobs, LateJobs};
use wrapt_loops::{Bodies, Capabilities, Hooks, LoopsDeps, SCHEMA};
use wrapt_loops_api::{
    CreateLoop, LoopDefinition, LoopDetail, LoopsError, LoopsService, PublishLoop,
};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle};
use wrapt_testkit::{TestDb, manual_clock};

pub fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

/// Member session. Users 3 is a guest and user 9 an admin in the identity store.
pub fn member(n: u128) -> Principal {
    Principal::new(user(n), Role::Member, PrincipalKind::Session)
}

pub fn guest(n: u128) -> Principal {
    Principal::new(user(n), Role::Guest, PrincipalKind::Session)
}

/// An admin session; `fresh` gives it a recent authentication (step-up).
pub fn admin(n: u128) -> Principal {
    Principal::new(user(n), Role::Admin, PrincipalKind::Session)
}

pub fn fresh(mut p: Principal, now: wrapt_core::time::Timestamp) -> Principal {
    p.auth_time = Some(now);
    p
}

/// An agent of the given kind acting for `user(n)`.
pub fn agent(n: u128, kind: AgentKind) -> (Actor, Principal) {
    let reference = match kind {
        AgentKind::Thread => "TH-1",
        AgentKind::LoopRun => "L-1/run-1",
        AgentKind::Ask => "ask:0192f000-0000-7000-8000-00000000a5c1",
    };
    let info = AgentInfo {
        kind,
        reference: reference.parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "claude_code".to_owned(),
    };
    let principal =
        Principal::new(user(n), Role::Member, PrincipalKind::Agent).with_agent(AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        ));
    (
        Actor::Agent {
            user_id: user(n),
            agent: info,
        },
        principal,
    )
}

/// A run agent of `user(n)` for the run `reference` (`L-1/run-2`).
pub fn run_agent(n: u128, reference: &str) -> (Actor, Principal) {
    let info = AgentInfo {
        kind: AgentKind::LoopRun,
        reference: reference.parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "claude_code".to_owned(),
    };
    let principal =
        Principal::new(user(n), Role::Member, PrincipalKind::Agent).with_agent(AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        ));
    (
        Actor::Agent {
            user_id: user(n),
            agent: info,
        },
        principal,
    )
}

pub fn with_class(p: Principal, class: DataClass) -> Principal {
    p.with_data_classes(DataClassSet::from_iter([class]))
}

/// A minimal valid custom (sandbox) definition.
pub fn sandbox_def(instructions: &str) -> LoopDefinition {
    LoopDefinition {
        instructions: instructions.to_owned(),
        ..LoopDefinition::default()
    }
}

/// A `workflow` loop from the test template `test_fixture`, whose body is the scripted fixture,
/// with a fictional space id.
pub fn digest_def() -> LoopDefinition {
    LoopDefinition {
        template: Some("test_fixture".to_owned()),
        inputs: json!({"space": "019a0000-0000-7000-8000-0000000000a1"})
            .as_object()
            .unwrap()
            .clone(),
        ..LoopDefinition::default()
    }
}

/// The real Weekly work digest, writing into `space`.
pub fn real_digest_def(space: &str) -> LoopDefinition {
    LoopDefinition {
        template: Some("weekly_digest".to_owned()),
        inputs: json!({"space": space}).as_object().unwrap().clone(),
        ..LoopDefinition::default()
    }
}

pub fn cron(expr: &str) -> wrapt_loops_api::TriggerDef {
    wrapt_loops_api::TriggerDef {
        kind: wrapt_loops_api::TriggerKind::Cron,
        cron: Some(expr.to_owned()),
        timezone: Some("UTC".to_owned()),
        catch_up: None,
        precondition: None,
        event_types: Vec::new(),
        event_filter: Default::default(),
    }
}

/// An `event` trigger on `types` with an equality filter.
pub fn on_event(types: &[&str], filter: &[(&str, Value)]) -> wrapt_loops_api::TriggerDef {
    wrapt_loops_api::TriggerDef {
        kind: wrapt_loops_api::TriggerKind::Event,
        cron: None,
        timezone: None,
        catch_up: None,
        precondition: None,
        event_types: types.iter().map(|t| (*t).to_owned()).collect(),
        event_filter: filter
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect(),
    }
}

/// The id of the sandbox template of the invented plugin `acme-errors`.
pub const TRIAGE: &str = "plugin:acme-errors/triage";

const TRIAGE_SOURCE: &str = r#"id = "triage"
rev = 1
name = "Triage errors"
description = "Every hour, checks Acme for new errors and starts a session that triages them."
class = "sandbox"
agent = "claude"
skill = "triage-errors"
available_in = "With the Acme connection and sandbox threads"

[trigger]
cron = "0 * * * *"
timezone = "UTC"
catch_up = "none"
precondition = "new_production_issues"

[reads]
integrations = ["acme"]

[writes]
tools = ["tasks.create"]

[output]
policy = "review"
task_mode = "suggest"

[requires]
modules = ["tasks"]
integrations = ["acme"]
host = "sandbox"
"#;

/// Everything available: all deployment capabilities on.
pub fn all_caps() -> Capabilities {
    Capabilities {
        ai_configured: true,
        sandbox_host: true,
        integrations: BTreeSet::from(["acme".to_owned()]),
        workflow_bodies: BTreeSet::from(["weekly_digest".to_owned(), "test_fixture".to_owned()]),
        not_installed: BTreeSet::new(),
    }
}

/// A module probe whose answers a test flips (every module is enabled until told otherwise).
#[derive(Default)]
pub struct TestProbe(std::sync::Mutex<BTreeSet<String>>);

impl TestProbe {
    /// Enables or disables `module`.
    pub fn set(&self, module: &str, enabled: bool) {
        let mut off = self.0.lock().unwrap();
        if enabled {
            off.remove(module);
        } else {
            off.insert(module.to_owned());
        }
    }
}

impl wrapt_plugins_api::ModuleProbe for TestProbe {
    fn enabled(&self, module_id: &str) -> bool {
        !self.0.lock().unwrap().contains(module_id)
    }
}

pub struct Fx {
    /// Which modules the deps see as enabled.
    pub probe: Arc<TestProbe>,
    pub test: TestDb,
    pub graph: Graph,
    pub events: Events,
    pub clock: Arc<ManualClock>,
    pub jobs: Jobs,
    pub deps: LoopsDeps,
    pub service: Arc<dyn LoopsService>,
    /// What the fixture run body does, scripted per test.
    pub script: Arc<fixture_body::Script>,
    /// The sandbox host runs hand their sessions to.
    pub host: Arc<fixture_body::FakeHost>,
    /// The Tasks service runs write through.
    pub tasks: Arc<fakes::FakeTasks>,
    /// The Notes service runs write through and the digest reads.
    pub notes: Arc<fakes::FakeNotes>,
    /// The proposal gate runs write through.
    pub proposals: Arc<fakes::FakeProposals>,
    /// The model the agent class calls, scripted per test.
    pub ai: Arc<agent::DrivenAi>,
    /// The gateway tools the agent class calls.
    pub tools: Arc<agent::FakeTools>,
    /// The registry in memory (project lookups and the owners' projects views).
    pub projects: Arc<projects::FakeProjects>,
    /// The tools of service plugins a loop may declare.
    pub catalog: Arc<fakes::FakeCatalog>,
}

impl Fx {
    pub async fn new() -> Self {
        Self::with_caps(all_caps()).await
    }

    pub async fn with_caps(capabilities: Capabilities) -> Self {
        Self::build(capabilities, Hooks::default()).await
    }

    /// As [`Fx::new`], with the test seams of the deps set.
    pub async fn with_hooks(hooks: Hooks) -> Self {
        Self::build(all_caps(), hooks).await
    }

    async fn build(capabilities: Capabilities, hooks: Hooks) -> Self {
        // The app registers the connector providers and the plugins' templates at start-up; the
        // fixture stands in for that with an invented plugin.
        wrapt_loops::register_integrations("fixture", &["acme".to_owned()]);
        wrapt_loops::register_plugin_templates("acme-errors", &[TRIAGE_SOURCE.to_owned()]).unwrap();
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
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
        let seeds: Vec<_> = (1..=9u128)
            .map(|n| SeedUser {
                id: user(n),
                email: &emails[usize::try_from(n - 1).unwrap()],
                handle: &handles[usize::try_from(n - 1).unwrap()],
                display_name: "Fictional person",
                role: match n {
                    3 => Role::Guest,
                    9 => Role::Admin,
                    _ => Role::Member,
                },
            })
            .collect();
        identity.seed_users(&seeds).await.unwrap();
        let projects = projects::FakeProjects::new();
        identity.set_projects_provider(projects.clone());
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_loops::module_events())
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_loops::module_graph())
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("loops.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_loops::settings()
                    .into_iter()
                    .map(|s| ("loops".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let late = LateJobs::new();
        let script = fixture_body::Script::new();
        let host = fixture_body::FakeHost::new(0);
        let probe = Arc::new(TestProbe::default());
        let tasks = fakes::FakeTasks::new();
        let notes = fakes::FakeNotes::new();
        wrapt_loops::register_test_template(include_str!("test_fixture.toml"));
        let proposals = fakes::FakeProposals::new();
        let catalog = fakes::FakeCatalog::new();
        let late_proposals = wrapt_loops::LateProposals::new();
        late_proposals.set(proposals.clone());
        let deps = LoopsDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            events: events.clone(),
            identity,
            settings,
            jobs: late.clone(),
            clock: clock.clone(),
            capabilities,
            host: host.clone(),
            bodies: Bodies::new(),
            tasks: wrapt_plugins_api::Optional::bound("tasks", probe.clone(), tasks.clone()),
            notes: wrapt_plugins_api::Optional::bound("notes", probe.clone(), notes.clone()),
            mail_probe: probe.clone(),
            plugin_tools: catalog.clone(),
            proposals: late_proposals,
            directory: projects.clone(),
            hooks,
        };
        let (sync_spec, sync_handler) = wrapt_loops::sync_job(deps.clone());
        let (fire_spec, fire_handler) = wrapt_loops::fire_job(deps.clone());
        let (reconcile_spec, reconcile_handler) = wrapt_loops::reconcile_job(deps.clone());
        let (stop_spec, stop_handler) = wrapt_loops::stop_host_job(deps.clone());
        let mut builder = Jobs::builder(clock.clone())
            .job_kind(sync_spec, sync_handler)
            .job_kind(fire_spec, fire_handler)
            .job_kind(reconcile_spec, reconcile_handler)
            .job_kind(stop_spec, stop_handler);
        // The scripted fixture body has its own id; the real digest is registered next to it.
        // A deployment without them has no bodies.
        if deps.capabilities.workflow_bodies.contains("test_fixture") {
            builder = builder.workflow_registration(
                deps.bodies
                    .add(&deps, fixture_body::FixtureBody::new(script.clone())),
            );
        }
        if deps.capabilities.workflow_bodies.contains("weekly_digest") {
            builder = builder
                .workflow_registration(deps.bodies.add(&deps, wrapt_loops::WeeklyDigest::new()));
        }
        builder =
            builder.workflow_registration(deps.bodies.add(&deps, wrapt_loops::SandboxBody::new()));
        let ai = agent::DrivenAi::new();
        let tools = agent::FakeTools::new();
        builder = builder.workflow_registration(deps.bodies.add(
            &deps,
            wrapt_loops::AgentBody::new(ai.clone(), tools.clone()),
        ));
        let jobs = builder.build().unwrap();
        late.bind(&jobs);
        jobs.sync(test.db(), &cx, Generation(1)).await.unwrap();
        let service = wrapt_loops::service(deps.clone());
        tools.bind(service.clone());
        Self {
            probe,
            test,
            graph,
            events,
            clock,
            jobs,
            deps,
            service,
            script,
            host,
            tasks,
            notes,
            proposals,
            ai,
            tools,
            projects,
            catalog,
        }
    }

    /// A platform project in the fake registry and in `projects.project` (the foreign keys of
    /// `loops.loop.project_id` and `loops.run.project_id` are real); returns its id. Its slug is
    /// `name` lower-cased.
    pub async fn pproject(&self, name: &str) -> Uuid {
        let id = Uuid::now_v7();
        let slug = name.to_lowercase();
        self.projects.add(id, &slug, name);
        sqlx::query(
            "INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $3)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(id)
        .bind(&slug)
        .bind(name)
        .execute(self.test.admin())
        .await
        .unwrap();
        id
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

    /// The context of the agent of the run `reference`.
    pub fn run_agent_cx(&self, n: u128, reference: &str) -> Ctx {
        let (a, p) = run_agent(n, reference);
        Ctx::builder(a, p, self.clock.clone()).build().unwrap()
    }

    pub fn agent_cx(&self, n: u128, kind: AgentKind) -> Ctx {
        let (a, p) = agent(n, kind);
        Ctx::builder(a, p, self.clock.clone()).build().unwrap()
    }

    /// An admin context with a recent authentication.
    pub fn admin_cx(&self) -> Ctx {
        self.cx(fresh(admin(9), self.clock.now()))
    }

    /// Creates a loop as `member(1)`.
    pub async fn create(&self, name: &str, definition: LoopDefinition) -> LoopDetail {
        self.create_as(&self.cx(member(1)), name, definition)
            .await
            .unwrap()
    }

    /// Creates a loop as `cx`.
    pub async fn create_as(
        &self,
        cx: &Ctx,
        name: &str,
        definition: LoopDefinition,
    ) -> Result<LoopDetail, LoopsError> {
        self.service
            .create(
                cx,
                CreateLoop {
                    project: None,
                    name: name.to_owned(),
                    task_ref: None,
                    definition,
                    keep_unavailable_plugin_tools: false,
                },
            )
            .await
    }

    /// Publishes the draft of `key` as `cx`, confirming its current access.
    pub async fn publish_as(
        &self,
        cx: &Ctx,
        key: &str,
    ) -> Result<wrapt_loops_api::Loop, LoopsError> {
        let access = self.service.effective_access(cx, key).await?;
        self.service
            .publish(
                cx,
                key,
                PublishLoop {
                    access_digest: access.digest,
                },
                None,
            )
            .await
    }

    /// Publishes as `member(1)`, the default owner.
    pub async fn publish(&self, key: &str) -> wrapt_loops_api::Loop {
        self.publish_as(&self.cx(member(1)), key).await.unwrap()
    }

    pub async fn gate(&self, on: bool) {
        let value = json!({"all":on,"groups":[],"users":[],"percentage":0});
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('loops.enabled', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(value)
            .bind(json!({"type":"user","user_id":user(1)}))
            .bind(self.clock.now())
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    pub async fn events_of(&self, kind: &str) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn drain(&self) -> DrainReport {
        drain_until_idle(
            &self.jobs,
            self.test.db(),
            DrainOptions::new().with_clock(self.clock.clone()),
        )
        .await
        .unwrap()
    }

    /// Runs what is due now and stops: the clock is not advanced, so sleeps and retries wait.
    pub async fn drain_now(&self) -> DrainReport {
        drain_until_idle(&self.jobs, self.test.db(), DrainOptions::new())
            .await
            .unwrap()
    }

    /// The `jobs.schedule` rows of the loop `key`, through the module schedule API.
    pub async fn schedules(&self, key: &str) -> Vec<wrapt_jobs::ModuleScheduleRow> {
        let cx = Ctx::system("loops.tests", self.clock.clone());
        self.jobs
            .module_schedules()
            .list_for_owner(self.test.db(), &cx, key)
            .await
            .unwrap()
    }

    pub async fn tx(&self) -> wrapt_db::Tx {
        wrapt_db::Tx::begin(self.test.db(), SCHEMA, &self.cx(member(1)))
            .await
            .unwrap()
    }

    /// A raw column of the loop row, read as the superuser.
    pub async fn loop_col(&self, key: &str, col: &str) -> Value {
        let number: i64 = key.trim_start_matches("L-").parse().unwrap();
        let sql = format!("SELECT to_jsonb(t.{col}) FROM loops.loop t WHERE t.number = $1");
        sqlx::query_scalar::<_, Option<Value>>(sqlx::AssertSqlSafe(sql))
            .bind(number)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
            .unwrap_or(Value::Null)
    }
}
