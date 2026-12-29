//! Fictional callers and real module wiring for Campaigns integration tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod http;
pub mod spec;
pub mod tasks;

use std::sync::Mutex;

use async_trait::async_trait;
use wrapt_shell_api::{
    GateOutcome, InboxDraft, InboxService, Proposal, ProposalDraft, ProposalService, RaiseOutcome,
    ShellError, Submitted,
};

/// An Inbox that records what was raised and resolved.
#[derive(Default)]
pub struct FakeInbox {
    pub raised: Mutex<Vec<InboxDraft>>,
    pub resolved: Mutex<Vec<(String, String)>>,
}

impl FakeInbox {
    pub fn drafts(&self) -> Vec<InboxDraft> {
        self.raised.lock().unwrap().clone()
    }
}

#[async_trait]
impl InboxService for FakeInbox {
    async fn raise(&self, _cx: &Ctx, draft: InboxDraft) -> Result<RaiseOutcome, ShellError> {
        self.raised.lock().unwrap().push(draft);
        Ok(RaiseOutcome::default())
    }

    async fn resolve(&self, _cx: &Ctx, type_id: &str, dedupe_key: &str) -> Result<u32, ShellError> {
        self.resolved
            .lock()
            .unwrap()
            .push((type_id.to_owned(), dedupe_key.to_owned()));
        Ok(0)
    }
}

/// What the fake gate answers for a draft it files.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
pub enum GateMode {
    /// `Proposed`, as a `review` grant.
    #[default]
    Proposed,
    /// `Recorded`, as a `record_only` grant.
    Recorded,
}

/// A proposal gate that files what it is given and answers `Proposed`, numbering the proposals.
/// A draft with an idempotency key already seen answers the same proposal (as the shell's gate);
/// `get` answers the state set with `set_state`, `NotFound` otherwise.
#[derive(Default)]
pub struct FakeGate {
    pub drafts: Mutex<Vec<ProposalDraft>>,
    pub mode: Mutex<GateMode>,
    keys: Mutex<std::collections::HashMap<String, String>>,
    states: Mutex<std::collections::HashMap<String, wrapt_shell_api::ProposalState>>,
}

impl FakeGate {
    pub fn filed(&self) -> Vec<ProposalDraft> {
        self.drafts.lock().unwrap().clone()
    }

    pub fn set_mode(&self, mode: GateMode) {
        *self.mode.lock().unwrap() = mode;
    }

    /// Makes `get` of `key` answer `state`.
    pub fn set_state(&self, key: &str, state: wrapt_shell_api::ProposalState) {
        self.states.lock().unwrap().insert(key.to_owned(), state);
    }
}

#[async_trait]
impl ProposalService for FakeGate {
    async fn submit(&self, _cx: &Ctx, _draft: ProposalDraft) -> Result<Submitted, ShellError> {
        Err(ShellError::Internal("not used in these tests".into()))
    }

    async fn gate(&self, _cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        let mut keys = self.keys.lock().unwrap();
        let mut drafts = self.drafts.lock().unwrap();
        let known = keys.get(&draft.idempotency_key).cloned();
        let key = match known {
            Some(key) => key,
            None => {
                drafts.push(draft.clone());
                let key = format!("PC-{}", drafts.len());
                keys.insert(draft.idempotency_key.clone(), key.clone());
                key
            }
        };
        let key = key.parse().unwrap();
        Ok(match *self.mode.lock().unwrap() {
            GateMode::Proposed => GateOutcome::Proposed(key),
            GateMode::Recorded => GateOutcome::Recorded(key),
        })
    }

    async fn get(
        &self,
        _cx: &Ctx,
        key: &wrapt_core::refs::HumanKey,
    ) -> Result<Proposal, ShellError> {
        let state = *self
            .states
            .lock()
            .unwrap()
            .get(&key.to_string())
            .ok_or(ShellError::NotFound)?;
        let at: wrapt_core::time::Timestamp = "2030-01-01T00:00:00Z".parse().unwrap();
        Ok(Proposal {
            id: wrapt_shell_api::ProposalId::new(),
            key: *key,
            reference: key.to_string().parse().unwrap(),
            kind: "campaigns.access_grant".into(),
            class: wrapt_shell_api::ProposalClass::EntityPatch,
            state,
            target_ref: None,
            base_version: None,
            stale_at: None,
            rationale_md: None,
            sources: None,
            confidence: None,
            redacted: false,
            source_ref: String::new(),
            proposer: Actor::User { user_id: user(1) },
            created_by: user(1),
            reviewers: Vec::new(),
            decided_by: None,
            decision: None,
            policy_outcome: None,
            applied: None,
            error: None,
            op: None,
            test: false,
            expires_at: at,
            version: Version::INITIAL,
            created_at: at,
            updated_at: at,
            diff: None,
            transitions: None,
            project_id: None,
        })
    }
}

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_campaigns::CampaignsDeps;
use wrapt_campaigns::ports::testing::{
    FakeAnnotations, FakeCatalog, FakeErasure, FakeEvaluator, FakeExperiments, FakeFunnel,
    FakeImpact, FakeKeys, FakeNotes, FakePeople, FakePersonByEmail, FakeShape, FakeTouches,
    FakeTraffic, ScriptedCodes,
};
use wrapt_campaigns_api::{Campaign, CampaignsService, CreateCampaign, PartnersService};
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, PolicyKey, PolicyMode, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_core::refs::Prefix;
use wrapt_core::time::{Clock, ManualClock};
use wrapt_core::{Actor, Ctx, Version};
use wrapt_db::Schema;
use wrapt_events::{AclSnapshot, EventSpec, Events, ModuleEvents};
use wrapt_graph::{Graph, GraphRegistry, ModuleGraph, OutboxSink, PrefixSpec};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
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

/// A thread agent acting for user `n`; a `direct` grant writes without review.
pub fn agent(n: u128, kind: AgentKind, direct: bool) -> (Actor, Principal) {
    let reference = match kind {
        AgentKind::Thread => "TH-1",
        AgentKind::LoopRun => "L-3/run-42",
        AgentKind::Ask => "ask:0192f000-0000-7000-8000-00000000a5c1",
    };
    let info = AgentInfo {
        kind,
        reference: reference.parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "codex".to_owned(),
    };
    let policies = if direct {
        WritePolicies::new().with(
            PolicyKey::Scope("campaigns:write".parse().unwrap()),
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

/// A graph module that only owns a prefix, standing in for a module that is not built here.
fn stand_in_graph(
    schema: &'static str,
    prefix: &'static str,
    entity_type: &'static str,
) -> ModuleGraph {
    ModuleGraph {
        schema: Schema::new(schema),
        module: schema,
        prefixes: Box::leak(Box::new([PrefixSpec {
            prefix: Prefix::new(prefix),
            module: schema,
            entity_type,
            children: &[],
            autodetect: false,
            route: Box::leak(format!("/{schema}/{{key}}").into_boxed_str()),
            previous_owner: None,
        }])),
        namespaces: &[],
        link_kinds: &[],
    }
}

/// The payload of the stand-in task events: the consumer reads the task itself, not the event.
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct StandInPayload {}

/// The task events the `campaigns.tasks` consumer listens to, as Tasks would register them.
fn stand_in_task_events() -> ModuleEvents {
    ModuleEvents {
        schema: Schema::new("tasks"),
        module: "tasks",
        emitter: wrapt_events::Emitter::Module,
        events: [
            "tasks.task.created",
            "tasks.task.suggested",
            "tasks.task.updated",
            "tasks.task.status_changed",
            "tasks.task.assigned",
            "tasks.task.suggestion_accepted",
            "tasks.task.suggestion_dismissed",
            "tasks.task.archived",
            "tasks.task.unarchived",
            "tasks.task.deleted",
            "tasks.task.restored",
        ]
        .into_iter()
        .map(|e| EventSpec::new(e).version::<StandInPayload>(1))
        .collect(),
        describer: None,
    }
}

/// The CRM event the `campaigns.touch` consumer listens to, registered as the CRM would with its
/// real payload type.
fn stand_in_crm_events() -> ModuleEvents {
    ModuleEvents {
        schema: Schema::new("crm"),
        module: "crm",
        emitter: wrapt_events::Emitter::Module,
        events: vec![
            EventSpec::new("crm.person.touch_recorded")
                .version::<wrapt_crm_api::PersonTouchRecordedV1>(1),
        ],
        describer: None,
    }
}

/// One `campaigns.merge_move` row: `(table, row id, action, before, after)`.
pub type Logged = (String, String, String, Option<Value>, Option<Value>);

/// The Directory's person merge event the merge consumers listen to, registered as the Directory
/// does with its real payload type (a module does not depend on another module's implementation).
fn stand_in_directory_events() -> ModuleEvents {
    ModuleEvents {
        schema: Schema::new("directory"),
        module: "directory",
        emitter: wrapt_events::Emitter::Module,
        events: vec![
            EventSpec::new("directory.person.merged")
                .version::<wrapt_directory_api::EntityMergedV1>(1),
        ],
        describer: None,
    }
}

/// The two ad-report events the `campaigns.ad_import` consumer listens to, registered as the
/// integrations service would, with the real payload types.
fn stand_in_ad_events() -> ModuleEvents {
    ModuleEvents {
        schema: Schema::new("integrations"),
        module: "integrations",
        emitter: wrapt_events::Emitter::Module,
        events: vec![
            EventSpec::new(wrapt_integrations_api::events::AD_REPORT_DAY_SYNCED)
                .version::<wrapt_integrations_api::ads::AdReportDayV1>(1),
            EventSpec::new(wrapt_integrations_api::events::AD_REPORT_RUN_COMPLETED)
                .version::<wrapt_integrations_api::ads::AdReportRunV1>(1),
        ],
        describer: None,
    }
}

pub const HALCYON: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0b01);
pub const MERIDIAN: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0b02);

/// The projects directory the tests resolve through: the Default project, and the ones a test
/// adds with [`Fx::two_projects`].
#[derive(Default)]
pub struct TestProjects {
    projects: Mutex<Vec<wrapt_projects_api::Project>>,
    /// The registry's table: a project's currency is the one stored there, as the real registry
    /// answers.
    pool: Mutex<Option<sqlx::PgPool>>,
}

impl TestProjects {
    fn project(
        id: Uuid,
        slug: &str,
        status: wrapt_projects_api::ProjectStatus,
    ) -> wrapt_projects_api::Project {
        let t = wrapt_core::Timestamp::from_microsecond(1_700_000_000_000_000).unwrap();
        wrapt_projects_api::Project {
            id: wrapt_projects_api::ProjectId::from_uuid(id),
            slug: slug.to_owned(),
            name: slug.to_owned(),
            description: String::new(),
            currency: "USD".to_owned(),
            status,
            archived_at: None,
            version: Version::INITIAL,
            created_at: t,
            updated_at: t,
        }
    }

    pub fn add(&self, id: Uuid, slug: &str) {
        self.projects.lock().unwrap().push(Self::project(
            id,
            slug,
            wrapt_projects_api::ProjectStatus::Active,
        ));
    }

    pub fn archive(&self, id: Uuid) {
        for p in self.projects.lock().unwrap().iter_mut() {
            if p.id.as_uuid() == id {
                p.status = wrapt_projects_api::ProjectStatus::Archived;
            }
        }
    }
}

#[async_trait]
impl wrapt_projects_api::ProjectDirectory for TestProjects {
    async fn find(
        &self,
        key: &str,
    ) -> Result<Option<wrapt_projects_api::ResolvedProject>, wrapt_projects_api::ProjectsError>
    {
        let found = if key == wrapt_projects_api::DEFAULT_PROJECT_ID.to_string() || key == "default"
        {
            Some(Self::project(
                wrapt_projects_api::DEFAULT_PROJECT_ID,
                "default",
                wrapt_projects_api::ProjectStatus::Active,
            ))
        } else {
            self.projects
                .lock()
                .unwrap()
                .iter()
                .find(|p| p.slug == key || p.id.as_uuid().to_string() == key)
                .cloned()
        };
        let pool = self.pool.lock().unwrap().clone();
        let Some(mut project) = found else {
            return Ok(None);
        };
        if let Some(pool) = pool {
            let stored: Option<String> =
                sqlx::query_scalar("SELECT currency FROM projects.project WHERE id = $1")
                    .bind(project.id.as_uuid())
                    .fetch_optional(&pool)
                    .await
                    .unwrap();
            match stored {
                Some(c) => project.currency = c,
                None => return Ok(None),
            }
        }
        Ok(Some(wrapt_projects_api::ResolvedProject {
            project,
            renamed_from: None,
        }))
    }
}

/// A member of the given projects (isolation on).
pub fn member_in(n: u128, projects: &[Uuid]) -> Principal {
    member(n).with_projects(wrapt_core::principal::ProjectSet::list(
        projects.iter().copied(),
    ))
}

/// A workspace admin with isolation on: every project.
pub fn admin_all(n: u128) -> Principal {
    admin(n).with_projects(wrapt_core::principal::ProjectSet::All)
}

pub struct Fx {
    pub test: TestDb,
    pub graph: Graph,
    pub events: Events,
    pub clock: Arc<ManualClock>,
    pub deps: CampaignsDeps,
    pub service: Arc<dyn CampaignsService>,
    pub partners: Arc<dyn PartnersService>,
    pub people: Arc<FakePeople>,
    pub traffic: Arc<FakeTraffic>,
    pub notes: Arc<FakeNotes>,
    pub emails: Arc<FakePersonByEmail>,
    pub experiments: Arc<FakeExperiments>,
    pub keys: Arc<FakeKeys>,
    pub catalog: Arc<FakeCatalog>,
    pub annotations: Arc<FakeAnnotations>,
    pub evaluator: Arc<FakeEvaluator>,
    pub touches: Arc<FakeTouches>,
    pub funnel: Arc<FakeFunnel>,
    pub erasure: Arc<FakeErasure>,
    pub shape: Arc<FakeShape>,
    pub impact: Arc<FakeImpact>,
    pub tasks: Arc<tasks::FakeTasks>,
    pub codes: Arc<ScriptedCodes>,
    pub jobs: wrapt_jobs::Jobs,
    pub inbox: Arc<FakeInbox>,
    pub gate: Arc<FakeGate>,
    pub late: wrapt_campaigns::LateCampaigns,
    /// The project registry stand-in the module resolves `project` through (ADR-0112).
    pub projects: Arc<TestProjects>,
    /// The registry's currency change the deprecated route forwards to.
    pub change: Arc<FakeCurrencyChange>,
}

/// The registry's `change_currency` stand-in: records the calls and, unless told to refuse,
/// writes the new currency to the registry row as the real registry would.
#[derive(Default)]
pub struct FakeCurrencyChange {
    pub calls: Mutex<Vec<(Uuid, String)>>,
    pub refuse: Mutex<Option<wrapt_projects_api::ProjectsError>>,
    pub db: Mutex<Option<sqlx::PgPool>>,
}

#[async_trait]
impl wrapt_campaigns::ports::ProjectCurrencyChange for FakeCurrencyChange {
    async fn change(
        &self,
        _cx: &wrapt_core::Ctx,
        project: Uuid,
        currency: &str,
    ) -> Result<(), wrapt_projects_api::ProjectsError> {
        self.calls
            .lock()
            .unwrap()
            .push((project, currency.to_owned()));
        if let Some(e) = self.refuse.lock().unwrap().clone() {
            return Err(e);
        }
        let pool = self.db.lock().unwrap().clone().unwrap();
        sqlx::query("UPDATE projects.project SET currency = $2 WHERE id = $1")
            .bind(project)
            .bind(currency)
            .execute(&pool)
            .await
            .unwrap();
        Ok(())
    }
}

impl Fx {
    /// Sets a project's currency in the registry's table, as `:changeCurrency` would after its
    /// guards passed.
    pub async fn set_project_currency(&self, project: Uuid, currency: &str) {
        sqlx::query("UPDATE projects.project SET currency = $2 WHERE id = $1")
            .bind(project)
            .bind(currency)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    pub async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        // The composition root owns deploy-time grants; reproduce the settings audit grant that
        // the currency change (a settings write) needs.
        sqlx::raw_sql("GRANT USAGE ON SCHEMA audit TO harness_settings; GRANT INSERT ON audit.entry TO harness_settings")
            .execute(test.admin())
            .await
            .unwrap();
        let clock = manual_clock();
        let mut config = IdentityConfig::new("https://wrapt.example".parse().unwrap());
        config.workspace_domains = vec!["wrapt.example".to_owned()];
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            config,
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
                role: match n {
                    3 => Role::Guest,
                    9 => Role::Admin,
                    _ => Role::Member,
                },
            })
            .collect();
        identity.seed_users(&seeds).await.unwrap();
        let late = wrapt_campaigns::LateCampaigns::new();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_campaigns::module_events())
            .module(stand_in_task_events())
            .module(stand_in_crm_events())
            .module(stand_in_directory_events())
            .module(stand_in_ad_events())
            .consumer(wrapt_campaigns::tasks_consumer(late.clone()))
            .consumer(wrapt_campaigns::touch_consumer(late.clone()))
            .consumer(wrapt_campaigns::merged_consumer(late.clone()))
            .consumer(wrapt_campaigns::partner_merge_consumer(late.clone()))
            .consumer(wrapt_campaigns::ad_import_consumer(late.clone()))
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_campaigns::module_graph())
                .module(stand_in_graph("crm", "P", "person"))
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("campaigns.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_campaigns::settings()
                    .into_iter()
                    .map(|s| ("campaigns".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let catalog = Arc::new(FakeCatalog::standard());
        let annotations = Arc::new(FakeAnnotations::default());
        let evaluator = Arc::new(FakeEvaluator::new(None));
        let touches = Arc::new(FakeTouches::default());
        let funnel = Arc::new(FakeFunnel::default());
        let erasure = Arc::new(FakeErasure::default());
        let keys = Arc::new(FakeKeys::default());
        let shape = Arc::new(FakeShape::default());
        let impact = Arc::new(FakeImpact::default());
        let fake_tasks = Arc::new(tasks::FakeTasks::default());
        let codes = Arc::new(ScriptedCodes::default());
        let inbox = Arc::new(FakeInbox::default());
        let late_inbox: wrapt_campaigns::Late<dyn InboxService> = wrapt_campaigns::Late::new();
        late_inbox.set(inbox.clone());
        let late_jobs = wrapt_jobs::LateJobs::new();
        let gate = Arc::new(FakeGate::default());
        let late_gate: wrapt_campaigns::Late<dyn ProposalService> = wrapt_campaigns::Late::new();
        late_gate.set(gate.clone());
        let people = Arc::new(FakePeople::default());
        let traffic = Arc::new(FakeTraffic::default());
        let notes = Arc::new(FakeNotes::default());
        let by_email = Arc::new(FakePersonByEmail::default());
        let experiments = Arc::new(FakeExperiments::default());
        let projects = Arc::new(TestProjects::default());
        *projects.pool.lock().unwrap() = Some(test.admin().clone());
        let change = Arc::new(FakeCurrencyChange::default());
        *change.db.lock().unwrap() = Some(test.admin().clone());
        let deps = CampaignsDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            events: events.clone(),
            identity,
            tasks: wrapt_plugins_api::Optional::bound(
                "tasks",
                Arc::new(wrapt_plugins_api::AlwaysOn),
                fake_tasks.clone(),
            ),
            jobs: late_jobs.clone(),
            codes: codes.clone(),
            settings,
            clock: clock.clone(),
            keys: keys.clone(),
            metrics: catalog.clone(),
            annotations: annotations.clone(),
            evaluator: evaluator.clone(),
            touches: touches.clone(),
            funnel: funnel.clone(),
            erasure: erasure.clone(),
            shape: shape.clone(),
            impact: impact.clone(),
            inbox: late_inbox,
            gate: late_gate,
            people: people.clone(),
            traffic: traffic.clone(),
            notes: notes.clone(),
            person_by_email: by_email.clone(),
            experiments: wrapt_plugins_api::Optional::bound(
                "ab",
                Arc::new(wrapt_plugins_api::AlwaysOn),
                experiments.clone(),
            ),
            projects: Some(projects.clone()),
            currency_change: Some(change.clone()),
            ad_connectors: wrapt_integrations_api::ads::AdConnectorHandle::new(),
            directory_reads: None,
        };
        late.set(deps.clone());
        let service = wrapt_campaigns::service(deps.clone());
        let partners = wrapt_campaigns::partners_service(deps.clone());
        let mut builder = wrapt_jobs::Jobs::builder(clock.clone());
        for (spec, handler) in [
            wrapt_campaigns::propagate_acl_job(deps.clone()),
            wrapt_campaigns::cancel_tasks_job(deps.clone()),
            wrapt_campaigns::date_reminders_job(deps.clone()),
            wrapt_campaigns::annotate_launch_job(deps.clone()),
            wrapt_campaigns::readouts_due_job(deps.clone()),
            wrapt_campaigns::pacing_job(deps.clone()),
            wrapt_campaigns::access_reminders_job(deps.clone()),
            wrapt_campaigns::spend_import_tick_job(deps.clone()),
        ] {
            builder = builder.job_kind(spec, handler);
        }
        let jobs = builder.build().unwrap();
        late_jobs.bind(&jobs);
        jobs.sync(test.db(), &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        Self {
            test,
            graph,
            events,
            clock,
            deps,
            service,
            partners,
            people,
            traffic,
            notes,
            emails: by_email,
            experiments,
            keys,
            catalog,
            annotations,
            evaluator,
            touches,
            funnel,
            erasure,
            shape,
            impact,
            tasks: fake_tasks,
            codes,
            jobs,
            inbox,
            gate,
            late,
            projects,
            change,
        }
    }

    /// Registers two projects, in the database (foreign keys) and in the directory.
    pub async fn two_projects(&self) -> (Uuid, Uuid) {
        for (id, slug) in [(HALCYON, "halcyon"), (MERIDIAN, "meridian")] {
            sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(slug)
                .execute(self.test.admin())
                .await
                .unwrap();
            self.projects.add(id, slug);
        }
        (HALCYON, MERIDIAN)
    }

    /// Runs the due jobs; with `clock`, advances the manual clock to later `run_at`s.
    pub async fn run_jobs(&self, clock: bool) -> wrapt_testkit::jobs::DrainReport {
        let opts = wrapt_testkit::jobs::DrainOptions::new();
        let opts = if clock {
            opts.with_clock(self.clock.clone())
        } else {
            opts
        };
        wrapt_testkit::jobs::drain_until_idle(&self.jobs, self.test.db(), opts)
            .await
            .unwrap()
    }

    /// Enqueues a job without arguments (a daily job) and runs it to completion.
    pub async fn run_daily(&self, kind: &str) -> wrapt_testkit::jobs::DrainReport {
        let cx = Ctx::system("campaigns.tests", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_campaigns::SCHEMA, &cx)
            .await
            .unwrap();
        self.jobs
            .enqueue(&mut tx, wrapt_jobs::JobDraft::new(kind, &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        self.run_jobs(false).await
    }

    /// The `annotation_id` stored on a campaign.
    pub async fn annotation_id(&self, key: &str) -> Option<Uuid> {
        sqlx::query_scalar("SELECT annotation_id FROM campaigns.campaign WHERE number = $1")
            .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    /// Every job of `kind`, newest first.
    pub async fn jobs_of(&self, kind: &str) -> Vec<wrapt_jobs::JobRow> {
        wrapt_testkit::jobs::jobs_of_kind(&self.jobs, self.test.db(), kind)
            .await
            .unwrap()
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
        let (a, p) = agent(1, AgentKind::Thread, direct);
        Ctx::builder(a, p, self.clock.clone()).build().unwrap()
    }

    /// Turns the module gate on or off for everyone.
    pub async fn gate(&self, on: bool) {
        let value = json!({"all":on,"groups":[],"users":[],"percentage":0});
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('campaigns.enabled', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(value)
            .bind(json!({"type":"user","user_id":user(1)}))
            .bind(self.cx(member(1)).now())
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    /// Writes a runtime setting as the platform and reloads the settings.
    pub async fn setting(&self, key: &str, value: Value) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, $4) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(key)
            .bind(value)
            .bind(json!({"type":"user","user_id":user(1)}))
            .bind(self.cx(member(1)).now())
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    /// Sets a campaign's status directly, for states a test cannot reach quickly.
    pub async fn force_status(&self, key: &str, status: &str) {
        sqlx::query("UPDATE campaigns.campaign SET status = $2 WHERE number = $1")
            .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
            .bind(status)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    /// Moves the manual clock forward by whole days.
    pub fn days(&self, n: i64) {
        self.clock
            .advance(jiff::SignedDuration::from_secs(86_400 * n));
    }

    /// Puts a Tasks event for `key` into the outbox (as Tasks would) and runs the consumers to
    /// the head of the feed: the `campaigns.tasks` consumer then reads the fake task and indexes
    /// or drops it.
    pub async fn task_event(&self, event: &str, key: &str) {
        let task = self.tasks.task(key).unwrap();
        let acl = serde_json::to_value(AclSnapshot {
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: wrapt_events::Visibility::Org,
            principals: Vec::new(),
            data_class: None,
        })
        .unwrap();
        sqlx::query(
            "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
             subject_ref, subject_id, payload, acl, correlation_id) \
             VALUES ($1, $2, $3, 1, 'tasks', $4, $5, $6, '{}', $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(self.clock.now())
        .bind(event)
        .bind(
            serde_json::to_value(Ctx::system("campaigns.tests", self.clock.clone()).actor())
                .unwrap(),
        )
        .bind(key)
        .bind(task.id)
        .bind(acl)
        .bind(Uuid::now_v7())
        .execute(self.test.admin())
        .await
        .unwrap();
        wrapt_testkit::events::drain(&self.events, self.test.db())
            .await
            .unwrap();
    }

    /// Puts an event into the outbox as module `module` would and runs the consumers to the head.
    pub async fn outbox_event(&self, module: &str, event: &str, subject: &str, payload: Value) {
        self.outbox_event_in(None, module, event, subject, payload)
            .await;
    }

    /// [`outbox_event`](Self::outbox_event) for an event of `project` (its ACL snapshot names it).
    pub async fn outbox_event_in(
        &self,
        project: Option<Uuid>,
        module: &str,
        event: &str,
        subject: &str,
        payload: Value,
    ) {
        let acl = serde_json::to_value(AclSnapshot {
            project_id: project,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
            data_classes: Vec::new(),
            visibility: wrapt_events::Visibility::Org,
            principals: Vec::new(),
            data_class: None,
        })
        .unwrap();
        sqlx::query(
            "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
             subject_ref, subject_id, payload, acl, correlation_id) \
             VALUES ($1, $2, $3, 1, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(Uuid::now_v7())
        .bind(self.clock.now())
        .bind(event)
        .bind(module)
        .bind(
            serde_json::to_value(Ctx::system("campaigns.tests", self.clock.clone()).actor())
                .unwrap(),
        )
        .bind(subject)
        .bind(Uuid::now_v7())
        .bind(payload)
        .bind(acl)
        .bind(Uuid::now_v7())
        .execute(self.test.admin())
        .await
        .unwrap();
        wrapt_testkit::events::drain(&self.events, self.test.db())
            .await
            .unwrap();
    }

    /// A `crm.person.touch_recorded` event for `person`: the first and last touch as
    /// `(campaign slug, rfc3339 time)` and the self-reported answer.
    pub async fn touch(
        &self,
        person: &str,
        first: Option<(&str, &str)>,
        last: Option<(&str, &str)>,
        answer: Option<&str>,
    ) {
        self.touch_in(None, person, first, last, answer).await;
    }

    /// [`touch`](Self::touch) of a person of `project`.
    pub async fn touch_in(
        &self,
        project: Option<Uuid>,
        person: &str,
        first: Option<(&str, &str)>,
        last: Option<(&str, &str)>,
        answer: Option<&str>,
    ) {
        let touch = |t: Option<(&str, &str)>| {
            t.map(|(campaign, at)| wrapt_crm_api::PersonTouchV1 {
                channel: "Paid Search".to_owned(),
                source: Some("search".to_owned()),
                medium: Some("cpc".to_owned()),
                campaign: Some(campaign.to_owned()),
                at: Some(at.parse().unwrap()),
            })
        };
        let payload = wrapt_crm_api::PersonTouchRecordedV1 {
            person: person.to_owned(),
            person_id: Uuid::now_v7(),
            first_touch: touch(first),
            last_touch: touch(last),
            self_reported: answer.map(str::to_owned),
            event_id: Uuid::now_v7(),
        };
        self.outbox_event_in(
            project,
            "crm",
            "crm.person.touch_recorded",
            person,
            serde_json::to_value(payload).unwrap(),
        )
        .await;
    }

    /// A `directory.person.merged` event: `loser` was merged into `winner`. Returns the merge
    /// record the event names (what the moved-row log is keyed by).
    pub async fn merged(&self, loser: &str, winner: &str) -> Uuid {
        let record = Uuid::now_v7();
        self.merged_record(loser, winner, record).await;
        record
    }

    /// [`merged`](Self::merged) with the merge record named by the caller (the same record twice
    /// is a redelivery).
    pub async fn merged_record(&self, loser: &str, winner: &str, record: Uuid) {
        self.merged_ids(loser, winner, record, Uuid::now_v7(), Uuid::now_v7())
            .await;
    }

    /// [`merged_record`](Self::merged_record) with the two entity ids named by the caller.
    pub async fn merged_ids(
        &self,
        loser: &str,
        winner: &str,
        record: Uuid,
        from_id: Uuid,
        into_id: Uuid,
    ) {
        let payload = wrapt_directory_api::EntityMergedV1 {
            from_id,
            from_ref: loser.to_owned(),
            into_id,
            into_ref: winner.to_owned(),
            merge_record_id: record,
            source_plugin: "crm".to_owned(),
        };
        self.outbox_event(
            "directory",
            "directory.person.merged",
            winner,
            serde_json::to_value(payload).unwrap(),
        )
        .await;
    }

    /// The moved-row log of a merge record as `(table, row id, action, before, after)`, ordered
    /// by table, action and row.
    pub async fn moves(&self, record: Uuid) -> Vec<Logged> {
        sqlx::query_as(
            "SELECT table_name, row_id, action, before, after FROM campaigns.merge_move \
             WHERE merge_record_id = $1 ORDER BY table_name, action, row_id",
        )
        .bind(record)
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    /// The campaign's headline.
    pub async fn headline(&self, cx: &Ctx, key: &str) -> wrapt_campaigns_api::Headline {
        wrapt_campaigns::campaigns_reads(self.deps.clone())
            .headline(cx, key)
            .await
            .unwrap()
    }

    /// The link rows of a campaign as `(person, basis, models, retracted)`, in insertion order.
    pub async fn links_of(&self, key: &str) -> Vec<(String, String, Vec<String>, bool)> {
        sqlx::query_as(
            "SELECT l.person_key, l.basis, l.models, l.retracted_at IS NOT NULL \
             FROM campaigns.lead_link l JOIN campaigns.campaign c ON c.id = l.campaign_id \
             WHERE c.number = $1 ORDER BY l.created_at, l.person_key, l.basis, l.retracted_at NULLS FIRST",
        )
        .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    /// The keys the task index holds for the campaign `key`, sorted.
    pub async fn indexed(&self, key: &str) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT i.task_key FROM campaigns.task_index i JOIN campaigns.campaign c ON c.id = i.campaign_id \
             WHERE c.number = $1 ORDER BY i.task_key",
        )
        .bind(key.trim_start_matches("MC-").parse::<i64>().unwrap())
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    /// Enqueues a campaign job by hand, as a platform component would.
    pub async fn enqueue(&self, kind: &str, key: &str) {
        let mut tx = wrapt_db::Tx::begin(
            self.test.db(),
            wrapt_campaigns::SCHEMA,
            &wrapt_core::Ctx::system("campaigns.tests", self.clock.clone()),
        )
        .await
        .unwrap();
        self.jobs
            .enqueue(
                &mut tx,
                wrapt_jobs::JobDraft::new(kind, &json!({"key": key})),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// The outbox rows of one event type, oldest first.
    pub async fn events(&self, kind: &str) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn event_count(&self, kind: &str) -> usize {
        self.events(kind).await.len()
    }

    /// A draft by `creator` with the given name and nothing else.
    pub async fn draft(&self, creator: &Principal, name: &str) -> Campaign {
        self.service
            .create(&self.cx(creator.clone()), create(json!({"name": name})))
            .await
            .unwrap()
    }

    /// A campaign made ready to launch by its owner: dates, channels, a goal and a reason for
    /// not tracking, planned. Returns it planned.
    pub async fn planned(&self, owner: &Principal, name: &str) -> Campaign {
        let cx = self.cx(owner.clone());
        let c = self
            .service
            .create(
                &cx,
                create(json!({
                    "name": name, "type": "webinar", "start": "2026-11-01", "end": "2026-11-30",
                    "channels": ["linkedin"],
                    "goal": {"metric_key": "MET-1", "target": 100.0, "due_date": "2026-12-15"}
                })),
            )
            .await
            .unwrap();
        self.service
            .update(
                &cx,
                &c.key,
                patch(json!({"not_trackable_reason": "Printed flyers only"})),
                None,
            )
            .await
            .unwrap();
        self.service
            .act(
                &cx,
                &c.key,
                wrapt_campaigns_api::LifecycleCommand::Plan,
                None,
            )
            .await
            .unwrap()
            .applied()
            .unwrap()
    }

    pub async fn live(&self, owner: &Principal, name: &str) -> Campaign {
        let c = self.planned(owner, name).await;
        self.service
            .act(
                &self.cx(owner.clone()),
                &c.key,
                wrapt_campaigns_api::LifecycleCommand::Launch,
                None,
            )
            .await
            .unwrap()
            .applied()
            .unwrap()
    }
}

/// Parses a JSON value into a command.
pub fn cmd<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

pub fn create(v: Value) -> CreateCampaign {
    cmd(v)
}

pub fn patch(v: Value) -> wrapt_campaigns_api::CampaignPatch {
    cmd(v)
}

pub fn version(c: &Campaign) -> Option<Version> {
    Some(c.version)
}

/// An agent acting for user `n` with a `campaigns:write` grant that writes directly (or not).
pub fn agent_member(fx: &Fx, n: u128, direct: bool) -> (Ctx, Principal) {
    let (a, p) = agent(n, AgentKind::Thread, direct);
    (
        Ctx::builder(a, p.clone(), fx.clock.clone())
            .build()
            .unwrap(),
        p,
    )
}
