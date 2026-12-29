//! Fictional callers and real module wiring for CRM integration tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, PolicyKey, PolicyMode, Principal, PrincipalKind, Role,
    WritePolicies,
};
use wrapt_core::refs::Prefix;
use wrapt_core::time::{Clock, ManualClock};
use wrapt_core::{Actor, Ctx, Version};
use wrapt_crm::{CrmDeps, LateCrm};
use wrapt_crm_api::CrmService;
use wrapt_db::Schema;
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, ModuleGraph, OutboxSink, PrefixSpec};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_shell_api::{InboxDraft, InboxService, RaiseOutcome, ShellError};
use wrapt_tasks_api::{
    AcceptSuggestion, BatchUpdate, BatchUpdateResult, ChangedSince, CodeLink, CreateTask,
    DismissSuggestion, EditDescription, LinkPullRequest, MoveTask, NewRelation, OriginTask,
    Relation, RelationId, SetVisibility, SuggestionPatch, Task, TaskChange, TaskPatch, TasksError,
    TasksService,
};
use wrapt_testkit::{TestDb, manual_clock};

pub const SYSTEM: &str = "00000000-0000-7000-8000-000000000001";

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
/// A member who holds `dc:crm.pii`.
pub fn pii_member(n: u128) -> Principal {
    member(n).with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]))
}
/// A member who holds `dc:revenue`.
pub fn revenue_member(n: u128) -> Principal {
    member(n).with_data_classes(DataClassSet::from_iter([DataClass::Revenue]))
}
pub fn pii_admin(n: u128) -> Principal {
    admin(n).with_data_classes(DataClassSet::from_iter([DataClass::CrmPii]))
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
        provider: "operations".to_owned(),
    };
    let policies = if direct {
        WritePolicies::new().with(
            PolicyKey::Scope("crm:write".parse().unwrap()),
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

/// Tasks is not part of most of these tests: every call is unavailable, unless the fixture holds
/// a [`Script`], which records `create` and `update` and answers them from a small in-memory store.
#[derive(Default)]
pub struct NoTasks {
    pub script: Option<Arc<Script>>,
}

/// A recording stand-in for the three Tasks calls the CRM's write path makes.
#[derive(Default)]
pub struct Script {
    pub created: std::sync::Mutex<Vec<CreateTask>>,
    pub updated: std::sync::Mutex<Vec<(String, TaskPatch)>>,
    pub tasks: std::sync::Mutex<std::collections::BTreeMap<String, Task>>,
    /// The next `n` calls to `update` fail as if Tasks were down.
    pub fail_updates: std::sync::atomic::AtomicUsize,
    /// The next `n` calls to `update` lose a race: the task was completed meanwhile, so the
    /// call answers a version conflict.
    pub conflict_updates: std::sync::atomic::AtomicUsize,
    /// The expected version of every `update` call.
    pub expected: std::sync::Mutex<Vec<Option<Version>>>,
    /// When set, `update` applies the patch to the stored task the way Tasks does: the custom
    /// merge, the due date and the status, a new version and `updated_at`.
    pub apply_updates: std::sync::atomic::AtomicBool,
}

impl Script {
    pub fn tasks(self: &Arc<Self>) -> Arc<NoTasks> {
        Arc::new(NoTasks {
            script: Some(self.clone()),
        })
    }
    /// Completes a task the way Tasks does, bumping its version.
    pub fn finish(&self, task: &mut Task) {
        task.status = wrapt_tasks_api::TaskStatus::Done;
        task.status_category = wrapt_tasks_api::StatusCategory::Completed;
        task.version = task.version.next().unwrap();
    }
    fn make(&self, input: &CreateTask, number: usize) -> Task {
        let key = format!("T-{number}");
        let suggested = input.mode == Some(wrapt_tasks_api::Mode::Suggest);
        let actor = json!({"user_id": SYSTEM, "via": {"type": "system", "user_id": SYSTEM, "component": "crm.tests"}});
        serde_json::from_value(json!({
            "id": Uuid::now_v7(), "key": key, "ref": key, "number": number, "version": 1,
            "created_at": "2026-10-26T12:00:00Z", "updated_at": "2026-10-26T12:00:00Z",
            "created_by": actor, "updated_by": actor, "archived_at": null, "deleted_at": null,
            "url": format!("/tasks/{key}"), "type": input.type_key, "title": input.title,
            "description_md": input.description_md.clone().unwrap_or_default(), "description_rev": 1,
            "status": if suggested { "suggested" } else { "todo" },
            "status_category": if suggested { "triage" } else { "unstarted" },
            "priority": "none", "assignee_id": input.assignee_id, "rank": "a",
            "due_date": input.due_date, "started_at": null, "completed_at": null,
            "canceled_at": null, "cancel_reason": null, "custom": input.custom,
            "visibility": "org", "principals": [], "data_class": null, "origin_channel": "api",
            "ai_provenance": null, "idempotency_key": input.idempotency_key, "labels": [],
            "attachments": null, "children": {"total": 0, "done": 0}, "blocked": false,
            "subscribed": false, "parent": null,
            "source": input.source.as_ref().map(|s| json!({"ref": s.reference, "anchor": null, "meta": s.meta, "excerpt": null})),
            "suggestion": null
        }))
        .unwrap()
    }
}

fn nope<T>() -> Result<T, TasksError> {
    Err(TasksError::Unavailable)
}

#[async_trait]
impl TasksService for NoTasks {
    async fn get(&self, _: &Ctx, key: &str) -> Result<Task, TasksError> {
        match &self.script {
            Some(s) => s
                .tasks
                .lock()
                .unwrap()
                .get(key)
                .cloned()
                .ok_or(TasksError::NotFound),
            None => nope(),
        }
    }
    async fn create(&self, _: &Ctx, input: CreateTask) -> Result<Task, TasksError> {
        let Some(s) = &self.script else { return nope() };
        let mut tasks = s.tasks.lock().unwrap();
        let task = s.make(&input, tasks.len() + 1);
        tasks.insert(task.key.clone(), task.clone());
        s.created.lock().unwrap().push(input);
        Ok(task)
    }
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: TaskPatch,
        expected: Option<Version>,
    ) -> Result<Task, TasksError> {
        let Some(s) = &self.script else { return nope() };
        s.expected.lock().unwrap().push(expected);
        let lost = s.conflict_updates.load(std::sync::atomic::Ordering::SeqCst);
        if lost > 0 {
            s.conflict_updates
                .store(lost - 1, std::sync::atomic::Ordering::SeqCst);
            let mut tasks = s.tasks.lock().unwrap();
            let task = tasks.get_mut(key).ok_or(TasksError::NotFound)?;
            s.finish(task);
            return Err(TasksError::VersionConflict {
                current: task.version,
            });
        }
        let down = s.fail_updates.load(std::sync::atomic::Ordering::SeqCst);
        if down > 0 {
            s.fail_updates
                .store(down - 1, std::sync::atomic::Ordering::SeqCst);
            return nope();
        }
        let applied = s.apply_updates.load(std::sync::atomic::Ordering::SeqCst);
        let patch_json = serde_json::to_value(&patch).unwrap();
        s.updated.lock().unwrap().push((key.to_owned(), patch));
        let mut tasks = s.tasks.lock().unwrap();
        let task = tasks.get_mut(key).ok_or(TasksError::NotFound)?;
        if applied {
            let mut doc = serde_json::to_value(&*task).unwrap();
            for field in ["due_date", "status"] {
                if let Some(v) = patch_json.get(field) {
                    doc[field] = v.clone();
                }
            }
            if patch_json["status"] == "done" {
                doc["status_category"] = json!("completed");
            }
            if let Some(custom) = patch_json.get("custom").and_then(Value::as_object) {
                for (k, v) in custom {
                    doc["custom"][k] = v.clone();
                }
            }
            doc["version"] = json!(task.version.get() + 1);
            doc["updated_at"] = serde_json::to_value(cx.now()).unwrap();
            *task = serde_json::from_value(doc).unwrap();
        }
        Ok(task.clone())
    }
    async fn update_suggestion(
        &self,
        _: &Ctx,
        _: &str,
        _: SuggestionPatch,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn delete(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<(), TasksError> {
        nope()
    }
    async fn restore(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<Task, TasksError> {
        nope()
    }
    async fn archive(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<Task, TasksError> {
        nope()
    }
    async fn unarchive(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<Task, TasksError> {
        nope()
    }
    async fn move_task(
        &self,
        _: &Ctx,
        _: &str,
        _: MoveTask,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn accept(
        &self,
        _: &Ctx,
        _: &str,
        _: AcceptSuggestion,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn dismiss(
        &self,
        _: &Ctx,
        _: &str,
        _: DismissSuggestion,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn set_visibility(
        &self,
        _: &Ctx,
        _: &str,
        _: SetVisibility,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn clear_source_excerpt(
        &self,
        _: &Ctx,
        _: &str,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn edit_description(
        &self,
        _: &Ctx,
        key: &str,
        input: EditDescription,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        let Some(s) = &self.script else { return nope() };
        let mut tasks = s.tasks.lock().unwrap();
        let task = tasks.get_mut(key).ok_or(TasksError::NotFound)?;
        if input.base_rev != task.description_rev {
            return Err(TasksError::VersionConflict {
                current: task.version,
            });
        }
        task.description_md = input.markdown;
        task.description_rev += 1;
        Ok(task.clone())
    }
    async fn add_relation(
        &self,
        _: &Ctx,
        _: &str,
        _: NewRelation,
        _: Option<Version>,
    ) -> Result<Relation, TasksError> {
        nope()
    }
    async fn remove_relation(
        &self,
        _: &Ctx,
        _: &str,
        _: RelationId,
        _: Option<Version>,
    ) -> Result<(), TasksError> {
        nope()
    }
    async fn code_links(&self, _: &Ctx, _: &str) -> Result<Vec<CodeLink>, TasksError> {
        nope()
    }
    async fn link_pull_request(
        &self,
        _: &Ctx,
        _: &str,
        _: LinkPullRequest,
        _: Option<Version>,
    ) -> Result<CodeLink, TasksError> {
        nope()
    }
    async fn unlink_code(
        &self,
        _: &Ctx,
        _: &str,
        _: Uuid,
        _: Option<Version>,
    ) -> Result<(), TasksError> {
        nope()
    }
    async fn set_source_acl(
        &self,
        _: &Ctx,
        _: &str,
        _: &str,
        _: wrapt_tasks_api::SourceAcl,
    ) -> Result<wrapt_tasks_api::Task, TasksError> {
        nope()
    }
    async fn cancel_by_source(
        &self,
        _: &Ctx,
        _: &str,
        _: wrapt_core::id::UserId,
    ) -> Result<wrapt_tasks_api::CancelBySource, TasksError> {
        nope()
    }
    async fn subscribe(&self, _: &Ctx, _: &str) -> Result<(), TasksError> {
        nope()
    }
    async fn unsubscribe(&self, _: &Ctx, _: &str) -> Result<(), TasksError> {
        nope()
    }
    async fn batch_update(
        &self,
        _: &Ctx,
        _: BatchUpdate,
    ) -> Result<Vec<BatchUpdateResult>, TasksError> {
        nope()
    }
    async fn validate_origin(&self, _: &Ctx, _: &str) -> Result<OriginTask, TasksError> {
        nope()
    }
    async fn changed_since(&self, _: &Ctx, _: ChangedSince) -> Result<Vec<TaskChange>, TasksError> {
        nope()
    }
}

/// Records what the CRM raises and resolves in the Inbox; `fail` makes `raise` fail.
#[derive(Default)]
pub struct FakeInbox {
    pub raised: std::sync::Mutex<Vec<InboxDraft>>,
    pub resolved: std::sync::Mutex<Vec<(String, String)>>,
    pub fail: std::sync::atomic::AtomicBool,
    /// The next `n` calls to `resolve` fail as if the Inbox were down.
    pub fail_resolve: std::sync::atomic::AtomicUsize,
}

#[async_trait]
impl InboxService for FakeInbox {
    async fn raise(&self, _: &Ctx, draft: InboxDraft) -> Result<RaiseOutcome, ShellError> {
        if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(ShellError::Unavailable("down".into()));
        }
        self.raised.lock().unwrap().push(draft);
        Ok(RaiseOutcome::default())
    }
    async fn resolve(&self, _: &Ctx, type_id: &str, dedupe_key: &str) -> Result<u32, ShellError> {
        let down = self.fail_resolve.load(std::sync::atomic::Ordering::SeqCst);
        if down > 0 {
            self.fail_resolve
                .store(down - 1, std::sync::atomic::Ordering::SeqCst);
            return Err(ShellError::Unavailable("down".into()));
        }
        self.resolved
            .lock()
            .unwrap()
            .push((type_id.to_owned(), dedupe_key.to_owned()));
        Ok(1)
    }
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

pub struct Fx {
    pub test: TestDb,
    pub graph: Graph,
    pub events: Events,
    pub clock: Arc<ManualClock>,
    pub deps: CrmDeps,
    pub service: Arc<dyn CrmService>,
    /// The registry of the CRM's job kinds (the schedules are not fired; tests enqueue kinds).
    pub jobs: wrapt_jobs::Jobs,
    pub inbox: Arc<FakeInbox>,
    pub late: LateCrm,
    /// The Revenue price catalog stand-in the CRM reads through `CrmDeps::revenue`.
    pub catalog: Arc<FakeCatalog>,
    /// The project registry stand-in the CRM resolves `project` through (ADR-0112).
    pub projects: Arc<TestProjects>,
}

/// The row id of the fake catalog's `stripe-main` source.
pub const MAIN_SOURCE: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0c01);
pub const HALCYON: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0b01);
pub const MERIDIAN: Uuid = Uuid::from_u128(0x0193_0000_0000_7000_8000_0000_0000_0b02);

/// The projects directory the CRM tests resolve through: the Default project, and the ones a
/// test adds with [`Fx::two_projects`].
#[derive(Default)]
pub struct TestProjects {
    projects: std::sync::Mutex<Vec<wrapt_projects_api::Project>>,
    /// The registry's table: a project's currency is the one stored there, as the real registry
    /// answers (PJ6 B1).
    pool: std::sync::Mutex<Option<sqlx::PgPool>>,
    /// A pool every lookup checks a connection out of (a pool of one in `Fx::pool_of_one`).
    probe: std::sync::Mutex<Option<sqlx::PgPool>>,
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
        let probe = self.probe.lock().unwrap().clone();
        if let Some(probe) = probe {
            sqlx::query("SELECT 1")
                .execute(&probe)
                .await
                .map_err(|_| wrapt_projects_api::ProjectsError::Unavailable)?;
        }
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

impl Fx {
    pub async fn new() -> Self {
        Self::with_tasks(Arc::new(NoTasks::default())).await
    }

    /// The fixture over a given Tasks service.
    pub async fn with_tasks(tasks: Arc<dyn TasksService>) -> Self {
        Self::build(tasks, wrapt_crm_api::SignalSources::new()).await
    }

    /// The fixture with registered signal sources (the nightly restatement and the back-fill).
    pub async fn with_sources(sources: wrapt_crm_api::SignalSources) -> Self {
        Self::build(Arc::new(NoTasks::default()), sources).await
    }

    /// The fixture whose Directory writer records every call it gets (and whether it failed),
    /// then delegates it to the real writer.
    pub async fn recording() -> (Self, Arc<DirectoryCalls>) {
        let calls = Arc::new(DirectoryCalls::default());
        let wrap = calls.clone();
        let fx = Self::build_with(
            Arc::new(NoTasks::default()),
            wrapt_crm_api::SignalSources::new(),
            Some(Box::new(move |inner| {
                Arc::new(RecordingWrites { inner, calls: wrap })
            })),
        )
        .await;
        (fx, calls)
    }

    async fn build(
        tasks: Arc<dyn TasksService>,
        signal_sources: wrapt_crm_api::SignalSources,
    ) -> Self {
        Self::build_with(tasks, signal_sources, None).await
    }

    async fn build_with(
        tasks: Arc<dyn TasksService>,
        signal_sources: wrapt_crm_api::SignalSources,
        wrap: Option<WrapDirectory>,
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        count_seats(test.admin()).await;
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
                role: if n == 3 { Role::Guest } else { Role::Member },
            })
            .collect();
        identity.seed_users(&seeds).await.unwrap();
        let late = LateCrm::new();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_crm::module_events())
            .module(wrapt_directory::module_events())
            .module(revenue_stand_in_events())
            .module(projects_stand_in_events())
            .consumer(wrapt_crm::projects_consumer(late.clone()))
            .consumer(wrapt_crm::timeline_consumer(late.clone()))
            .consumer(wrapt_crm::prices_consumer(late.clone()))
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_crm::module_graph())
                // The Directory owns the person and company prefixes (DR5b).
                .module(wrapt_directory::module_graph())
                .module(stand_in_graph("tasks", "T", "task"))
                .module(stand_in_graph("meetings", "M", "meeting"))
                .module(stand_in_graph("notes", "N", "note"))
                .module(stand_in_graph("experiments", "AB", "experiment"))
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("crm.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_crm::settings()
                    .into_iter()
                    .map(|s| ("crm".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let late_jobs = wrapt_jobs::LateJobs::new();
        let projects = Arc::new(TestProjects::default());
        *projects.pool.lock().unwrap() = Some(test.admin().clone());
        let inbox = Arc::new(FakeInbox::default());
        late.inbox().set(inbox.clone());
        let catalog = Arc::new(FakeCatalog::default());
        late.revenue().set(catalog.clone());
        let directory: Arc<dyn wrapt_directory_api::DirectoryWrites> = Arc::new(
            wrapt_directory::DirectoryWriter::new(wrapt_db::Delegation::issue(
                "crm",
                [wrapt_crm::SCHEMA],
                wrapt_directory::SCHEMA,
            ))
            .with_graph(graph.clone())
            .with_events(events.clone()),
        );
        let directory = match wrap {
            Some(wrap) => wrap(directory),
            None => directory,
        };
        let deps = CrmDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            events: events.clone(),
            identity,
            tasks: wrapt_plugins_api::Optional::bound(
                "tasks",
                Arc::new(wrapt_plugins_api::AlwaysOn),
                tasks,
            ),
            // The CRM's Directory handle, from a delegation like the one the app issues.
            directory,
            jobs: late_jobs.clone(),
            inbox: late.inbox(),
            gate: late.gate(),
            revenue: late.revenue(),
            settings,
            clock: clock.clone(),
            signal_sources,
            projects: Some(projects.clone()),
            availability: Arc::new(wrapt_plugins_api::AlwaysOn),
        };
        late.set(deps.clone());
        let service = wrapt_crm::service(deps.clone());
        let mut builder = wrapt_jobs::Jobs::builder(clock.clone());
        for (spec, handler) in [
            wrapt_crm::complete_task_job(deps.clone()),
            wrapt_crm::hygiene_job(deps.clone()),
            wrapt_crm::reconcile_job(deps.clone()),
            wrapt_crm::housekeeping_job(deps.clone()),
            wrapt_crm::signal_deliver_job(deps.clone()),
            wrapt_crm::signal_resolve_job(deps.clone()),
            wrapt_crm::signals_daily_job(deps.clone()),
            wrapt_crm::signals_reconcile_job(deps.clone()),
            wrapt_crm::backfill_company_job(deps.clone()),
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
            jobs,
            inbox,
            late,
            catalog,
            projects,
        }
    }

    /// Two registered projects, `halcyon` and `meridian` (the registry's rows exist for the
    /// foreign keys); returns their ids.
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

    /// The CRM service over a pool of ONE connection (2 s checkout), with the project registry
    /// stand-in reading through that same pool: a request that holds a connection and asks for a
    /// second one cannot be served and fails with `Unavailable`.
    pub fn pool_of_one(&self) -> Arc<dyn CrmService> {
        self.small_pool_service(false)
    }

    /// As [`pool_of_one`](Self::pool_of_one), but the registry stand-in reads through a pool of
    /// its own, as the production registry does since PJ8i. The writers may then ask the
    /// registry while their transaction holds the only main-pool connection (the PJ6 lock order
    /// reads the currency after the lock, inside the transaction).
    pub fn pool_of_one_with_lookup(&self) -> Arc<dyn CrmService> {
        self.small_pool_service(true)
    }

    fn small_pool_service(&self, separate_lookup: bool) -> Arc<dyn CrmService> {
        let small = wrapt_db::Db::pool_options(1, std::time::Duration::from_secs(2))
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                        .execute(conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_lazy_with(self.test.connect_options());
        let projects = Arc::new(TestProjects::default());
        *projects.projects.lock().unwrap() = self.projects.projects.lock().unwrap().clone();
        let probe = if separate_lookup {
            wrapt_db::Db::pool_options(2, std::time::Duration::from_secs(2))
                .connect_lazy_with(self.test.connect_options())
        } else {
            small.clone()
        };
        if separate_lookup {
            // The stand-in also reads the stored currency (through the lookup pool), so a
            // currency change committed meanwhile is seen.
            *projects.pool.lock().unwrap() = Some(probe.clone());
        }
        *projects.probe.lock().unwrap() = Some(probe);
        let mut deps = self.deps.clone();
        deps.db = wrapt_db::Db::from_pool(small, std::time::Duration::from_secs(10));
        deps.projects = Some(projects);
        wrapt_crm::service(deps)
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

    pub fn agent_cx(&self, kind: AgentKind, direct: bool) -> Ctx {
        let (a, p) = agent(1, kind, direct);
        Ctx::builder(a, p, self.clock.clone()).build().unwrap()
    }

    pub fn system_cx(&self) -> Ctx {
        Ctx::system("crm.tests", self.clock.clone())
    }

    /// Turns the module gate on or off for everyone.
    pub async fn gate(&self, on: bool) {
        let value = json!({"all":on,"groups":[],"users":[],"percentage":0});
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('crm.enabled', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(value)
            .bind(json!({"type":"user","user_id":user(1)}))
            .bind(self.cx(member(1)).now())
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    /// The outbox rows of one event type, oldest first.
    pub async fn events(&self, kind: &str) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn count(&self, table: &str) -> i64 {
        let sql: &'static str = match table {
            "company" => "SELECT count(*) FROM crm.company",
            "company_domain" => "SELECT count(*) FROM crm.company_domain",
            "deal" => "SELECT count(*) FROM crm.deal",
            "person" => "SELECT count(*) FROM crm.person",
            "person_email" => "SELECT count(*) FROM crm.person_email",
            "affiliation" => "SELECT count(*) FROM crm.affiliation",
            "field_source" => "SELECT count(*) FROM crm.field_source",
            "timeline_item" => "SELECT count(*) FROM crm.timeline_item",
            "feed_event" => "SELECT count(*) FROM crm.feed_event",
            "signal_fire" => "SELECT count(*) FROM crm.signal_fire",
            "product_account" => "SELECT count(*) FROM crm.product_account",
            "account_usage" => "SELECT count(*) FROM crm.account_usage",
            "company_account" => "SELECT count(*) FROM crm.company_account",
            "revenue_customer" => "SELECT count(*) FROM crm.revenue_customer",
            other => panic!("count: unknown table {other}"),
        };
        sqlx::query_scalar(sql)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn scalar<T>(&self, sql: &'static str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(sql)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }
}

/// Parses a JSON value into a command.
pub fn cmd<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

impl Fx {
    /// Enqueues one job of `kind` as the system and runs every due job, waiting out retry delays.
    pub async fn run_job(&self, kind: &str) -> wrapt_testkit::jobs::DrainReport {
        let cx = self.system_cx();
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, wrapt_crm::SCHEMA, &cx)
            .await
            .unwrap();
        self.jobs
            .enqueue(&mut tx, wrapt_jobs::JobDraft::new(kind, &json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        wrapt_testkit::jobs::drain_until_idle(
            &self.jobs,
            self.test.db(),
            wrapt_testkit::jobs::DrainOptions::new(),
        )
        .await
        .unwrap()
    }
}

impl Fx {
    /// Runs the CRM privacy handler's `expire` as the system with a `crm.trash` cutoff 30 days
    /// before the fixture clock and the given legal holds: the sweeper path of the deal and
    /// company trash.
    pub async fn sweep_trash(
        &self,
        holds: wrapt_privacy_api::LegalHolds,
    ) -> wrapt_privacy_api::ExpireReport {
        use wrapt_privacy_api::{Cutoffs, PrivacyCtx, PrivacyHandler};
        let handler = wrapt_crm::CrmPrivacyHandler::new(wrapt_crm::privacy(self.deps.clone()));
        let now = self.system_cx().now();
        let cut = now.as_jiff() - jiff::SignedDuration::from_hours(24 * 30);
        let mut before = std::collections::BTreeMap::new();
        before.insert(
            wrapt_crm::TRASH_RULE.to_owned(),
            wrapt_core::Timestamp::from_jiff(cut),
        );
        let pcx = PrivacyCtx::system("crm", self.clock.clone(), holds.clone(), None);
        handler
            .expire(&pcx, &Cutoffs { now, before, holds })
            .await
            .unwrap()
    }
}

impl Fx {
    /// As [`run_job`](Self::run_job), with the job's arguments; waits out retry delays.
    pub async fn run_job_with(&self, kind: &str, args: &Value) -> wrapt_testkit::jobs::DrainReport {
        let cx = self.system_cx();
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, wrapt_crm::SCHEMA, &cx)
            .await
            .unwrap();
        self.jobs
            .enqueue(&mut tx, wrapt_jobs::JobDraft::new(kind, args))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        self.run_jobs(true).await
    }
}

impl Fx {
    /// Inserts a stand-in entity of another module (`T-205`, `M-40`, `N-7`) with the given ACL and
    /// returns its id.
    pub async fn entity(
        &self,
        prefix: &str,
        number: i64,
        title: &str,
        visibility: &str,
        principals: &[UserId],
    ) -> Uuid {
        self.entity_as(
            Uuid::now_v7(),
            prefix,
            number,
            title,
            visibility,
            principals,
        )
        .await
    }

    /// As [`entity`](Self::entity), with a given id (a task the Tasks stand-in already made).
    pub async fn entity_as(
        &self,
        id: Uuid,
        prefix: &str,
        number: i64,
        title: &str,
        visibility: &str,
        principals: &[UserId],
    ) -> Uuid {
        let (module, entity_type) = match prefix {
            "T" => ("tasks", "task"),
            "M" => ("meetings", "meeting"),
            "AB" => ("experiments", "experiment"),
            _ => ("notes", "note"),
        };
        let principals: Vec<Uuid> = principals.iter().map(UserId::as_uuid).collect();
        sqlx::query("INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, acl_principals) VALUES ($1,$2,$3,$4,$5,$6,'todo',$7,$8)")
            .bind(id).bind(prefix).bind(number).bind(module).bind(entity_type).bind(title).bind(visibility).bind(&principals)
            .execute(self.test.admin()).await.unwrap();
        id
    }

    /// Publishes the outbox and runs every consumer to the head of the feed.
    pub async fn drain(&self) {
        wrapt_testkit::events::drain(&self.events, self.test.db())
            .await
            .unwrap();
    }
}

impl Fx {
    /// Runs the due jobs; with `clock`, waits out retry delays.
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
}

// ------------------------------------------------------------------- the Revenue catalog

/// The event `revenue.price.changed` is registered so the `crm.prices` consumer has a type to read.
fn revenue_stand_in_events() -> wrapt_events::ModuleEvents {
    wrapt_events::ModuleEvents {
        schema: Schema::new("revenue"),
        module: "revenue",
        emitter: wrapt_events::Emitter::Module,
        events: vec![
            wrapt_events::EventSpec::new("revenue.price.changed")
                .version::<wrapt_revenue_api::PriceChangedV1>(1),
        ],
        describer: None,
    }
}

/// The event `projects.project.created` is registered so the `crm.projects` consumer has a type to
/// read.
fn projects_stand_in_events() -> wrapt_events::ModuleEvents {
    wrapt_events::ModuleEvents {
        schema: Schema::new("projects"),
        module: "projects",
        emitter: wrapt_events::Emitter::Module,
        events: vec![
            wrapt_events::EventSpec::new("projects.project.created")
                .version::<wrapt_projects_api::ProjectCreatedV1>(1),
        ],
        describer: None,
    }
}

/// A stand-in for `RevenueCatalog`: an editable price list, an "unavailable" switch, a count of
/// reads and a hold that parks the next read after it took its answer (an interleaving point).
#[derive(Default)]
pub struct FakeCatalog {
    pub prices:
        std::sync::Mutex<std::collections::BTreeMap<String, wrapt_revenue_api::CatalogPrice>>,
    /// Prices of a second source that shares a key with another project's (PJ8h), by
    /// `(project id, price id)`: read by `catalog_price_in_project` of that project first.
    pub scoped: std::sync::Mutex<
        std::collections::BTreeMap<(String, String), wrapt_revenue_api::CatalogPrice>,
    >,
    pub down: std::sync::atomic::AtomicBool,
    pub reads: std::sync::atomic::AtomicUsize,
    /// `(reached, release)`: the next `catalog_price` notifies `reached` after reading its answer
    /// and waits for `release` before returning it.
    pub hold: std::sync::Mutex<Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>>,
}

impl FakeCatalog {
    pub fn put(&self, p: wrapt_revenue_api::CatalogPrice) {
        self.prices.lock().unwrap().insert(p.price_id.clone(), p);
    }
    /// A price of the source a project holds under a key another project's source shares.
    pub fn put_in(&self, project: Uuid, p: wrapt_revenue_api::CatalogPrice) {
        self.scoped
            .lock()
            .unwrap()
            .insert((project.to_string(), p.price_id.clone()), p);
    }
    pub fn set_down(&self, down: bool) {
        self.down.store(down, std::sync::atomic::Ordering::SeqCst);
    }
    pub fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }
    /// Parks the next read; returns `(reached, release)`.
    pub fn park_next_read(&self) -> (Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>) {
        let pair = (
            Arc::new(tokio::sync::Notify::new()),
            Arc::new(tokio::sync::Notify::new()),
        );
        *self.hold.lock().unwrap() = Some(pair.clone());
        pair
    }
}

impl FakeCatalog {
    async fn answer(
        &self,
        found: Option<wrapt_revenue_api::CatalogPrice>,
        currency: Option<&str>,
    ) -> Result<wrapt_revenue_api::CatalogPrice, wrapt_revenue_api::RevenueError> {
        use wrapt_revenue_api::{NotOffered, RevenueError};
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self.down.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(RevenueError::Unavailable);
        }
        let mut price = found.ok_or(RevenueError::NotFound)?;
        if currency.is_some_and(|c| !c.eq_ignore_ascii_case(&price.currency)) {
            price.not_offered = Some(NotOffered::NoPriceInCurrency);
        }
        let hold = self.hold.lock().unwrap().take();
        if let Some((reached, release)) = hold {
            reached.notify_one();
            release.notified().await;
        }
        Ok(price)
    }
}

#[async_trait]
impl wrapt_revenue_api::RevenueCatalog for FakeCatalog {
    async fn catalog_prices(
        &self,
        _cx: &Ctx,
        _q: &wrapt_revenue_api::CatalogQuery,
    ) -> Result<wrapt_revenue_api::CatalogPage, wrapt_revenue_api::RevenueError> {
        Err(wrapt_revenue_api::RevenueError::Unavailable)
    }

    async fn catalog_price(
        &self,
        cx: &Ctx,
        _source: Option<&str>,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<wrapt_revenue_api::CatalogPrice, wrapt_revenue_api::RevenueError> {
        // A caller who reaches one project reads that project's source first, as Revenue does.
        let scoped = match &cx.principal().projects {
            wrapt_core::principal::ProjectSet::List(ids) => {
                let scoped = self.scoped.lock().unwrap();
                ids.iter()
                    .find_map(|id| scoped.get(&(id.to_string(), price_id.to_owned())).cloned())
            }
            _ => None,
        };
        let found = scoped.or_else(|| self.prices.lock().unwrap().get(price_id).cloned());
        self.answer(found, currency).await
    }

    async fn catalog_price_in_project(
        &self,
        _cx: &Ctx,
        project: Option<&str>,
        _source: Option<&str>,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<wrapt_revenue_api::CatalogPrice, wrapt_revenue_api::RevenueError> {
        let scoped = project.and_then(|p| {
            self.scoped
                .lock()
                .unwrap()
                .get(&(p.to_owned(), price_id.to_owned()))
                .cloned()
        });
        let found = scoped.or_else(|| self.prices.lock().unwrap().get(price_id).cloned());
        self.answer(found, currency).await
    }

    async fn catalog_price_by_source_id(
        &self,
        _cx: &Ctx,
        source_id: Uuid,
        price_id: &str,
        currency: Option<&str>,
    ) -> Result<wrapt_revenue_api::CatalogPrice, wrapt_revenue_api::RevenueError> {
        let found = {
            let main = self.prices.lock().unwrap().get(price_id).cloned();
            let scoped = self
                .scoped
                .lock()
                .unwrap()
                .values()
                .find(|p| p.price_id == price_id && p.source_id == Some(source_id))
                .cloned();
            main.into_iter()
                .chain(scoped)
                .find(|p| p.source_id == Some(source_id))
        };
        self.answer(found, currency).await
    }

    async fn catalog_products(
        &self,
        _cx: &Ctx,
        _source: Option<&str>,
        _q: Option<&str>,
    ) -> Result<Vec<wrapt_revenue_api::CatalogProduct>, wrapt_revenue_api::RevenueError> {
        Ok(Vec::new())
    }
}

/// A recurring, licensed, per-unit USD price of `product`, `unit` cents per unit, billed every
/// `interval` (`month`, `year`, ...). The hash changes with every field that decides an amount.
pub fn per_unit_price(
    id: &str,
    product: &str,
    unit_cents: i64,
    interval: &str,
) -> wrapt_revenue_api::CatalogPrice {
    wrapt_revenue_api::CatalogPrice {
        source_key: "stripe-main".to_owned(),
        source_id: Some(MAIN_SOURCE),
        price_id: id.to_owned(),
        product_id: product.to_owned(),
        product_name: format!("Product {product}"),
        nickname: None,
        lookup_key: None,
        currency: "usd".to_owned(),
        billing_scheme: "per_unit".to_owned(),
        tiers_mode: None,
        unit_amount_decimal: Some(unit_cents.to_string()),
        tiers: Vec::new(),
        transform_quantity: None,
        interval: Some(interval.to_owned()),
        interval_count: Some(1),
        price_type: "recurring".to_owned(),
        usage_type: Some("licensed".to_owned()),
        active: true,
        currencies: vec!["usd".to_owned()],
        snapshot_hash: format!("{id}:{unit_cents}:{interval}:active"),
        not_offered: None,
    }
}

/// A one-time USD price.
pub fn one_time_price(id: &str, product: &str, cents: i64) -> wrapt_revenue_api::CatalogPrice {
    let mut p = per_unit_price(id, product, cents, "month");
    p.interval = None;
    p.interval_count = None;
    p.price_type = "one_time".to_owned();
    p.usage_type = None;
    p.snapshot_hash = format!("{id}:{cents}:one_time");
    p
}

impl Fx {
    /// Writes `revenue.price.changed` for `price_id` into the outbox, as Revenue would, with the
    /// hash of the catalog's current price.
    pub async fn price_changed(&self, price_id: &str, change: wrapt_revenue_api::PriceChange) {
        self.price_changed_of(MAIN_SOURCE, price_id, change).await;
    }

    /// As [`price_changed`](Self::price_changed) for the source with row id `source_id`; the hash
    /// is that of the catalog price the source holds (the main one, else a project's).
    pub async fn price_changed_of(
        &self,
        source_id: Uuid,
        price_id: &str,
        change: wrapt_revenue_api::PriceChange,
    ) {
        let hash = {
            let main = self.catalog.prices.lock().unwrap().get(price_id).cloned();
            let scoped = self
                .catalog
                .scoped
                .lock()
                .unwrap()
                .values()
                .find(|p| p.price_id == price_id && p.source_id == Some(source_id))
                .cloned();
            main.into_iter()
                .chain(scoped)
                .find(|p| p.source_id == Some(source_id))
                .map(|p| p.snapshot_hash)
                .unwrap_or_default()
        };
        let payload = wrapt_revenue_api::PriceChangedV1 {
            source_id,
            source_key: "stripe-main".to_owned(),
            price_id: price_id.to_owned(),
            product_id: "prod".to_owned(),
            change,
            snapshot_hash: hash,
        };
        let acl = serde_json::to_value(wrapt_events::AclSnapshot {
            data_classes: Vec::new(),
            visibility: wrapt_events::Visibility::Org,
            principals: Vec::new(),
            data_class: None,
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
        })
        .unwrap();
        sqlx::query(
            "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
             subject_ref, subject_id, payload, acl, correlation_id) \
             VALUES ($1, $2, 'revenue.price.changed', 1, 'revenue', $3, $4, $5, $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(self.clock.now())
        .bind(serde_json::to_value(self.system_cx().actor()).unwrap())
        .bind(format!("revenue:price-{price_id}"))
        .bind(Uuid::now_v7())
        .bind(serde_json::to_value(payload).unwrap())
        .bind(acl)
        .bind(Uuid::now_v7())
        .execute(self.test.admin())
        .await
        .unwrap();
    }
}

impl Fx {
    /// Writes `projects.project.created` into the outbox, as the registry would.
    pub async fn project_created(&self, project: Uuid, slug: &str, currency: &str) {
        let payload = wrapt_projects_api::ProjectCreatedV1 {
            project_id: project,
            slug: slug.to_owned(),
            currency: currency.to_owned(),
        };
        let acl = serde_json::to_value(wrapt_events::AclSnapshot {
            data_classes: Vec::new(),
            visibility: wrapt_events::Visibility::Org,
            principals: Vec::new(),
            data_class: None,
            project_id: None,
            also_projects: Vec::new(),
            shared_projects: Vec::new(),
            contacts: Vec::new(),
            besides_contacts: None,
        })
        .unwrap();
        sqlx::query(
            "INSERT INTO events.outbox (id, occurred_at, type, schema_version, module, actor, \
             subject_ref, subject_id, payload, acl, correlation_id) \
             VALUES ($1, $2, 'projects.project.created', 1, 'projects', $3, $4, $5, $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(self.clock.now())
        .bind(serde_json::to_value(self.system_cx().actor()).unwrap())
        .bind(format!("projects:{project}"))
        .bind(project)
        .bind(serde_json::to_value(payload).unwrap())
        .bind(acl)
        .bind(Uuid::now_v7())
        .execute(self.test.admin())
        .await
        .unwrap();
    }
}

// ------------------------------------------------------------------------- the pre-drop pipeline

/// The CP3c release 2 migration (ADR-0111): drops the legacy per-unit rate and the `per_unit` mode.
pub const DROP_PER_UNIT: &str =
    include_str!("../../../migrations/20261117100000_drop_pipeline_per_unit.sql");

/// What an admin saves to price the `sales` pipeline from Stripe and count seats. A fresh database
/// assumes no pricing model; most tests here are about a pipeline that has one.
pub async fn count_seats(pool: &sqlx::PgPool) {
    sqlx::query(
        "UPDATE crm.pipeline SET value_mode = 'stripe', unit_field_key = 'seats', \
             unit_label = 'seat', unit_label_plural = 'seats' WHERE slug = 'sales'",
    )
    .execute(pool)
    .await
    .unwrap();
}

/// Rebuilds the pipeline schema as it stood before release 2 (the `unit_price_cents` column and
/// its CHECK, the three-value mode CHECK, `pipeline_per_unit_check`) and the owner's stored state
/// (`sales` is `per_unit` at 8000). Idempotent over the current schema. It writes nothing
/// else, so a deal, a price snapshot and the pipeline's `version` stay as they were.
pub async fn restore_legacy_pipeline(pool: &sqlx::PgPool) {
    sqlx::raw_sql(
        "ALTER TABLE crm.pipeline \
             ADD COLUMN IF NOT EXISTS unit_price_cents bigint CHECK (unit_price_cents >= 0); \
         ALTER TABLE crm.pipeline DROP CONSTRAINT IF EXISTS pipeline_value_mode_check; \
         ALTER TABLE crm.pipeline ADD CONSTRAINT pipeline_value_mode_check \
             CHECK (value_mode IN ('manual', 'per_unit', 'stripe')); \
         UPDATE crm.pipeline SET value_mode = 'per_unit', unit_price_cents = 8000 \
             WHERE slug = 'sales'; \
         ALTER TABLE crm.pipeline DROP CONSTRAINT IF EXISTS pipeline_per_unit_check; \
         ALTER TABLE crm.pipeline ADD CONSTRAINT pipeline_per_unit_check \
             CHECK (value_mode <> 'per_unit' OR (unit_field_key IS NOT NULL AND unit_price_cents IS NOT NULL))",
    )
    .execute(pool)
    .await
    .unwrap();
}

type WrapDirectory = Box<
    dyn FnOnce(
        Arc<dyn wrapt_directory_api::DirectoryWrites>,
    ) -> Arc<dyn wrapt_directory_api::DirectoryWrites>,
>;

/// The calls a [`RecordingWrites`] saw, in order: the trait method and whether it failed.
#[derive(Default)]
pub struct DirectoryCalls(std::sync::Mutex<Vec<(&'static str, bool)>>);

impl DirectoryCalls {
    pub fn all(&self) -> Vec<(&'static str, bool)> {
        self.0.lock().unwrap().clone()
    }

    pub fn clear(&self) {
        self.0.lock().unwrap().clear();
    }

    fn push(&self, method: &'static str, failed: bool) {
        self.0.lock().unwrap().push((method, failed));
    }
}

/// A `DirectoryWrites` that delegates every method to the real writer and records the call.
struct RecordingWrites {
    inner: Arc<dyn wrapt_directory_api::DirectoryWrites>,
    calls: Arc<DirectoryCalls>,
}

macro_rules! recorded {
    (
        with_tx { $($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty;)* }
        bare { $($bare:ident -> $bret:ty;)* }
    ) => {
        #[async_trait]
        impl wrapt_directory_api::DirectoryWrites for RecordingWrites {
            $(
                async fn $name(
                    &self,
                    tx: &mut (dyn std::any::Any + Send),
                    $($arg: $ty),*
                ) -> Result<$ret, wrapt_directory_api::DirectoryError> {
                    let out = self.inner.$name(tx, $($arg),*).await;
                    self.calls.push(stringify!($name), out.is_err());
                    out
                }
            )*
            $(
                async fn $bare(
                    &self,
                    tx: &mut (dyn std::any::Any + Send),
                ) -> Result<$bret, wrapt_directory_api::DirectoryError> {
                    let out = self.inner.$bare(tx).await;
                    self.calls.push(stringify!($bare), out.is_err());
                    out
                }
            )*
        }
    };
}

recorded! {
    with_tx {

        register_entity(entity: &wrapt_directory_api::RegisterEntity) -> wrapt_directory_api::RegisteredEntity;
        ensure_person(request: &wrapt_directory_api::EnsurePerson) -> wrapt_directory_api::Ensured;
        ensure_organization(request: &wrapt_directory_api::EnsureOrganization) -> wrapt_directory_api::EnsuredOrganization;
        source_on_since(source: &str) -> Option<wrapt_core::Timestamp>;
        source_made(ids: &[Uuid]) -> std::collections::BTreeMap<Uuid, String>;
        take_over(id: Uuid) -> ();
        claim_source_made(claim: &wrapt_directory_api::ClaimRecord) -> Option<wrapt_directory_api::ClaimedRecord>;
        upsert_person(person: &wrapt_directory_api::PersonUpsert) -> ();
        upsert_organization(organization: &wrapt_directory_api::OrganizationUpsert) -> ();
        upsert_account(account: &wrapt_directory_api::AccountUpsert) -> Uuid;
        assert_identifier(assertion: &wrapt_directory_api::AssertIdentifier) -> wrapt_directory_api::AssertOutcome;
        retract_identifier(retraction: &wrapt_directory_api::RetractIdentifier) -> ();
        assert_relation(assertion: &wrapt_directory_api::AssertRelation) -> ();
        retract_relation(retraction: &wrapt_directory_api::RetractRelation) -> ();
        record_closed_relation(relation: &wrapt_directory_api::AssertRelation, ended: wrapt_core::Timestamp) -> ();
        sync_identifiers(entity: Uuid, kind: wrapt_directory_api::IdentifierKind, values: &[wrapt_directory_api::AssertIdentifier]) -> ();
        sync_relations(from: Uuid, kind: wrapt_directory_api::RelationKind, targets: &[wrapt_directory_api::AssertRelation]) -> ();
        merge(merge: &wrapt_directory_api::MergeEntities) -> wrapt_directory_api::MergeDone;
        mirror_merge(merge: &wrapt_directory_api::MergeMirror) -> ();
        mark_erased(entity: Uuid) -> ();
        purge_entity(entity: Uuid) -> ();
        present_entities(ids: &[Uuid]) -> Vec<Uuid>;
        trash_person(person: &wrapt_directory_api::PersonUpsert) -> wrapt_directory_api::TrashOutcome;
        trash_organization(organization: &wrapt_directory_api::OrganizationUpsert) -> wrapt_directory_api::TrashOutcome;
        source_entities_after(kind: wrapt_directory_api::SourceKind, after: Option<Uuid>, limit: i64) -> Vec<wrapt_directory_api::SourceEntity>;
        upsert_domain_rule(rule: &wrapt_directory_api::DomainRule) -> ();
        delete_domain_rule(pattern: &str) -> ();
        upsert_match_override(row: &wrapt_directory_api::MatchOverride) -> ();
        delete_match_override(id: Uuid) -> ();
        copy_rules(rules: &wrapt_directory_api::RuleSet) -> ();
        place_identifiers(placements: &[wrapt_directory_api::PlaceIdentifier]) -> u64;
        forget_identifiers(kind: &str, values: &[String]) -> ();
        source_statements_after(after: Option<Uuid>, limit: i64) -> Vec<wrapt_directory_api::SourceStatement>;
        end_source_statements(ids: &[Uuid]) -> u64;
        identified_after(kind: &str, after: Option<Uuid>, limit: i64) -> Vec<wrapt_directory_api::IdentifiedEntity>;
        identifier_values_after(kind: &str, after: Option<&str>, limit: i64) -> Vec<String>;
        write_attributes(entity: Uuid, values: &std::collections::BTreeMap<String, serde_json::Value>) -> bool;
    }
    bare {
        purge_source -> ();
        mark_backfill_complete -> ();
        backfill_needed -> bool;
        rules_copy_needed -> bool;
    }
}
