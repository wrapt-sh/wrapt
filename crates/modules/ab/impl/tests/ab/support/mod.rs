//! Fixtures for the A/B tests integration tests: a real database, the module's graph registered
//! beside stand-ins for the modules it links to, and rows inserted through the schema.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_ab::{AbDeps, MetricInfo, MetricSource, PropertyDirectory, PropertyInfo};
use wrapt_ab_api::{AbError, AbService, EXPERIMENT, FLAG, MetricDirection};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::refs::Prefix;
use wrapt_core::time::{Clock, ManualClock};
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_db::{Schema, Tx};
use wrapt_events::{AclSnapshot, EventSpec, Events, ModuleEvents};
use wrapt_graph::{Acl, Graph, GraphRegistry, ModuleGraph, NewEntity, OutboxSink, PrefixSpec};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_tasks_api::{
    AcceptSuggestion, BatchUpdate, BatchUpdateResult, ChangedSince, CodeLink, CreateTask,
    DismissSuggestion, EditDescription, LinkPullRequest, MoveTask, NewRelation, OriginTask,
    Relation, RelationId, SetVisibility, SuggestionPatch, Task, TaskChange, TaskId, TaskPatch,
    TasksError, TasksService,
};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

/// The seeded system user every standard `created_by` column may reference.
pub const SYSTEM: &str = "00000000-0000-7000-8000-000000000001";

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

/// One task of the stand-in Tasks service.
pub struct FakeTask {
    pub id: Uuid,
    pub title: String,
    pub status: String,
    pub deleted: bool,
}

/// What the stand-in needs to register a created task in the graph.
pub struct TaskEnv {
    pub db: wrapt_db::Db,
    pub graph: Graph,
    pub clock: Arc<ManualClock>,
}

/// Tasks (C2) over a small in-memory store: `get`, `validate_origin` and `create` answer.
#[derive(Default)]
pub struct FakeTasks {
    pub tasks: Mutex<BTreeMap<String, FakeTask>>,
    pub env: std::sync::OnceLock<TaskEnv>,
    /// Every `create` call, in order (replays included).
    pub calls: Mutex<Vec<CreateTask>>,
    /// Keys of the tasks created, by idempotency key.
    pub by_idempotency: Mutex<BTreeMap<String, String>>,
    /// Serialises `create`, as the real service's unique idempotency key does.
    pub gate: tokio::sync::Mutex<()>,
    /// How many of the next `create` calls fail with `Unavailable` (a Tasks outage).
    pub fail_creates: std::sync::atomic::AtomicUsize,
}

impl FakeTasks {
    fn task_json(key: &str, t: &FakeTask) -> Task {
        let actor = json!({"user_id": SYSTEM, "via": {"type": "system", "user_id": SYSTEM, "component": "ab.tests"}});
        serde_json::from_value(json!({
            "id": t.id, "key": key, "ref": key, "number": 1, "version": 1,
            "created_at": "2026-10-26T12:00:00Z", "updated_at": "2026-10-26T12:00:00Z",
            "created_by": actor, "updated_by": actor, "archived_at": null, "deleted_at": null,
            "url": format!("/tasks/{key}"), "type": "task", "title": t.title,
            "description_md": "", "description_rev": 1,
            "status": t.status,
            "status_category": "unstarted",
            "priority": "none", "assignee_id": null, "rank": "a",
            "due_date": null, "started_at": null, "completed_at": null,
            "canceled_at": null, "cancel_reason": null, "custom": {},
            "visibility": "org", "principals": [], "data_class": null, "origin_channel": "api",
            "ai_provenance": null, "idempotency_key": null, "labels": [],
            "attachments": null, "children": {"total": 0, "done": 0}, "blocked": false,
            "subscribed": false, "parent": null, "source": null, "suggestion": null
        }))
        .unwrap()
    }
}

fn nope<T>() -> Result<T, TasksError> {
    Err(TasksError::Unavailable)
}

#[async_trait]
impl TasksService for FakeTasks {
    async fn get(&self, _: &Ctx, key: &str) -> Result<Task, TasksError> {
        let tasks = self.tasks.lock().unwrap();
        let t = tasks
            .get(key)
            .filter(|t| !t.deleted)
            .ok_or(TasksError::NotFound)?;
        Ok(Self::task_json(key, t))
    }
    async fn validate_origin(&self, _: &Ctx, key: &str) -> Result<OriginTask, TasksError> {
        let tasks = self.tasks.lock().unwrap();
        let t = tasks.get(key).ok_or(TasksError::NotFound)?;
        if t.deleted || matches!(t.status.as_str(), "suggested" | "canceled") {
            return Err(TasksError::Invalid(vec![FieldError::new(
                "/origin_task",
                "invalid_value",
                "The origin must be an accepted task that is not canceled or deleted.",
            )]));
        }
        Ok(OriginTask {
            id: TaskId::from_uuid(t.id),
            key: key.to_owned(),
            type_key: "task".into(),
            title: t.title.clone(),
            version: Version::INITIAL,
        })
    }
    async fn create(&self, cx: &Ctx, input: CreateTask) -> Result<Task, TasksError> {
        let _gate = self.gate.lock().await;
        let failing = self
            .fail_creates
            .try_update(
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
                |n| n.checked_sub(1),
            )
            .is_ok();
        if failing {
            return Err(TasksError::Unavailable);
        }
        self.calls.lock().unwrap().push(input.clone());
        if let Some(key) = input.idempotency_key.as_deref() {
            let known = self.by_idempotency.lock().unwrap().get(key).cloned();
            if let Some(task) = known {
                return self.get(cx, &task).await;
            }
        }
        let env = self.env.get().ok_or(TasksError::Unavailable)?;
        let system = Ctx::system("ab.tests.tasks", env.clock.clone());
        let mut tx = Tx::begin(&env.db, Schema::new("tasks"), &system)
            .await
            .map_err(|_| TasksError::Unavailable)?;
        let id = Uuid::now_v7();
        let key = env
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: Prefix::new("T"),
                    title: input.title.clone(),
                    chip_state: Some("todo".to_owned()),
                    acl: Acl::org(),
                },
            )
            .await
            .map_err(|_| TasksError::Unavailable)?;
        tx.commit().await.map_err(|_| TasksError::Unavailable)?;
        let key = key.to_string();
        self.tasks.lock().unwrap().insert(
            key.clone(),
            FakeTask {
                id,
                title: input.title.clone(),
                status: "todo".into(),
                deleted: false,
            },
        );
        if let Some(k) = input.idempotency_key {
            self.by_idempotency.lock().unwrap().insert(k, key.clone());
        }
        self.get(cx, &key).await
    }
    async fn update(
        &self,
        _: &Ctx,
        _: &str,
        _: TaskPatch,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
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
        _: &str,
        _: EditDescription,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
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
    async fn changed_since(&self, _: &Ctx, _: ChangedSince) -> Result<Vec<TaskChange>, TasksError> {
        nope()
    }
}

/// One `arm_sums` call: metric key, cap, ratio, cuped.
pub type Queried = (String, Option<wrapt_ab::Capping>, bool, bool);

/// One `unit_values` call: metric key, exposures, pre-window.
pub type Asked = (String, wrapt_ab::ExposureSpec, Option<String>);

/// A metric catalog with three fictional metrics; `up` is false for an unwired catalog.
pub struct FakeMetrics {
    pub up: bool,
    /// Canned arm sums per metric key; a missing key answers `MetricsUnavailable`.
    pub sums: std::sync::Mutex<std::collections::BTreeMap<String, Vec<wrapt_ab::ArmSums>>>,
    /// The watermark `unit_values` reports; `None` means "far ahead" (the year 2100).
    pub through: std::sync::Mutex<Option<Timestamp>>,
    /// Every `unit_values` call: the metric key, the exposure spec and the pre-window.
    pub asked: std::sync::Mutex<Vec<Asked>>,
    /// The baseline `baseline` reports; `None` answers `MetricsUnavailable`.
    pub baseline: std::sync::Mutex<Option<wrapt_ab::Baseline>>,
    /// Every `baseline` call: the metric key, the audience and the days.
    pub baselines_asked: std::sync::Mutex<Vec<(String, Option<String>, u32)>>,
    /// Every `arm_sums` call: the metric key, the cap, `ratio` and `cuped`.
    pub queried: std::sync::Mutex<Vec<Queried>>,
    /// How many of the next `arm_sums` calls fail with `MetricsUnavailable` (a store outage).
    pub fail_arm_sums: std::sync::Mutex<u32>,
}

impl FakeMetrics {
    pub fn new(up: bool) -> Self {
        Self {
            up,
            sums: Default::default(),
            through: Default::default(),
            asked: Default::default(),
            queried: Default::default(),
            baseline: Default::default(),
            baselines_asked: Default::default(),
            fail_arm_sums: Default::default(),
        }
    }
    pub fn set(&self, key: &str, arms: Vec<wrapt_ab::ArmSums>) {
        self.sums.lock().unwrap().insert(key.to_owned(), arms);
    }
}

#[async_trait]
impl MetricSource for FakeMetrics {
    async fn metric(&self, _: &Ctx, key: &str, version: i64) -> Result<MetricInfo, AbError> {
        if !self.up {
            return Err(AbError::MetricsUnavailable);
        }
        let (name, unit, metric_type, direction) = match key {
            "signup_rate" => (
                "Signup rate",
                "visitor",
                "proportion",
                MetricDirection::Increase,
            ),
            "revenue_per_user" => (
                "Revenue per user",
                "user",
                "mean",
                MetricDirection::Increase,
            ),
            "arpu_ratio" => (
                "Revenue per visitor",
                "visitor",
                "ratio",
                MetricDirection::Increase,
            ),
            "refund_rate" => (
                "Refund rate",
                "user",
                "proportion",
                MetricDirection::Decrease,
            ),
            _ => return Err(AbError::NotFound),
        };
        if version != 3 {
            return Err(AbError::NotFound);
        }
        Ok(MetricInfo {
            key: key.to_owned(),
            version,
            name: name.to_owned(),
            unit: unit.to_owned(),
            metric_type: metric_type.to_owned(),
            direction,
        })
    }

    async fn unit_values(
        &self,
        _: &Ctx,
        metric: &MetricInfo,
        _: wrapt_ab_api::ExperimentUnit,
        exposures: wrapt_ab::ExposureSpec,
        _: Option<wrapt_ab::UnitWindow>,
        pre_window: Option<String>,
    ) -> Result<wrapt_ab::UnitValuesSql, AbError> {
        self.asked
            .lock()
            .unwrap()
            .push((metric.key.clone(), exposures.clone(), pre_window));
        let through = self
            .through
            .lock()
            .unwrap()
            .unwrap_or_else(|| Timestamp::from_microsecond(4_102_444_800_000_000).unwrap());
        Ok(wrapt_ab::UnitValuesSql {
            sql: format!("SELECT 1 /* metric:{}@{} */", metric.key, metric.version),
            params: exposures.params,
            data_through: through,
            columns: Vec::new(),
        })
    }

    async fn baseline(
        &self,
        _: &Ctx,
        metric: &MetricInfo,
        audience: Option<&str>,
        days: u32,
    ) -> Result<wrapt_ab::Baseline, AbError> {
        self.baselines_asked.lock().unwrap().push((
            metric.key.clone(),
            audience.map(str::to_owned),
            days,
        ));
        self.baseline
            .lock()
            .unwrap()
            .clone()
            .ok_or(AbError::MetricsUnavailable)
    }

    async fn arm_sums(
        &self,
        _: &Ctx,
        values: &wrapt_ab::UnitValuesSql,
        cap: Option<wrapt_ab::Capping>,
        ratio: bool,
        cuped: bool,
    ) -> Result<Vec<wrapt_ab::ArmSums>, AbError> {
        {
            let mut left = self.fail_arm_sums.lock().unwrap();
            if *left > 0 {
                *left -= 1;
                return Err(AbError::MetricsUnavailable);
            }
        }
        let key = values
            .sql
            .split("metric:")
            .nth(1)
            .and_then(|r| r.split('@').next())
            .unwrap_or_default()
            .to_owned();
        self.queried
            .lock()
            .unwrap()
            .push((key.clone(), cap, ratio, cuped));
        self.sums
            .lock()
            .unwrap()
            .get(&key)
            .cloned()
            .ok_or(AbError::MetricsUnavailable)
    }
}

/// One property, `web-app` (id 1).
pub struct FakeProperties;

#[async_trait]
impl PropertyDirectory for FakeProperties {
    async fn get(&self, _: &Ctx, slug_or_id: &str) -> Result<Option<PropertyInfo>, AbError> {
        Ok(
            (slug_or_id == "web-app" || slug_or_id == "1").then(|| PropertyInfo {
                id: 1,
                slug: "web-app".into(),
                name: "Web app".into(),
                namespace: "web_app".into(),
                project_id: None,
            }),
        )
    }
}

/// Payloads of the events of other modules the consumers listen to (stand-ins).
#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct StandInPayload {}

fn stand_in_events(schema: &'static str, event: &'static str) -> ModuleEvents {
    ModuleEvents {
        schema: Schema::new(schema),
        module: schema,
        emitter: wrapt_events::Emitter::Module,
        events: vec![EventSpec::new(event).version::<StandInPayload>(1)],
        describer: None,
    }
}

/// A settable exposure reader: `None` is an unwired store. Records the cutoffs it was asked for.
#[derive(Default)]
pub struct FakeExposures {
    pub counts: std::sync::Mutex<Option<wrapt_ab::ExposureCounts>>,
    pub asked: std::sync::Mutex<Vec<(String, i64, Timestamp)>>,
    /// Runs once during the next `read`, after the counts were taken (a change that lands while
    /// the exposure store is being read).
    pub during_read: std::sync::Mutex<Option<futures_util::future::BoxFuture<'static, ()>>>,
}

impl FakeExposures {
    pub fn set(&self, counts: wrapt_ab::ExposureCounts) {
        *self.counts.lock().unwrap() = Some(counts);
    }
    pub fn unplug(&self) {
        *self.counts.lock().unwrap() = None;
    }
}

#[async_trait]
impl wrapt_ab::ExposureReader for FakeExposures {
    async fn read(
        &self,
        key: &str,
        phase: i64,
        _: wrapt_ab_api::ExperimentUnit,
        as_of: Timestamp,
    ) -> Result<wrapt_ab::ExposureCounts, AbError> {
        self.asked
            .lock()
            .unwrap()
            .push((key.to_owned(), phase, as_of));
        let counts = self.counts.lock().unwrap().clone();
        let hook = self.during_read.lock().unwrap().take();
        if let Some(hook) = hook {
            hook.await;
        }
        counts.ok_or(AbError::MetricsUnavailable)
    }
}

pub struct Fx {
    pub test: TestDb,
    pub tasks: Arc<FakeTasks>,
    pub graph: Graph,
    pub clock: Arc<ManualClock>,
    pub cx: Ctx,
    pub deps: AbDeps,
    pub service: Arc<dyn AbService>,
    pub flags: Arc<dyn wrapt_ab_api::FlagsService>,
    pub events: Events,
    pub jobs: wrapt_jobs::Jobs,
    pub late: wrapt_ab::LateAb,
    pub payloads: Arc<wrapt_ab::MemoryPayloadStore>,
    pub exposures: Arc<FakeExposures>,
    pub metrics: Arc<FakeMetrics>,
}

impl Fx {
    pub async fn new() -> Self {
        Self::with_metrics(true).await
    }

    /// The fixture with the metric catalog up or down.
    pub async fn with_metrics(metrics_up: bool) -> Self {
        Self::build(metrics_up, |store| store).await
    }

    /// The fixture with the payload store wrapped by `wrap` (a store that blocks or fails).
    pub async fn with_store(
        wrap: impl FnOnce(Arc<wrapt_ab::MemoryPayloadStore>) -> Arc<dyn wrapt_ab::PayloadStore>,
    ) -> Self {
        Self::build(true, wrap).await
    }

    async fn build(
        metrics_up: bool,
        wrap: impl FnOnce(Arc<wrapt_ab::MemoryPayloadStore>) -> Arc<dyn wrapt_ab::PayloadStore>,
    ) -> Self {
        let test = TestDb::new().await.unwrap();
        let clock = manual_clock();
        let late = wrapt_ab::LateAb::new();
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_ab::module_events())
            .module(stand_in_events("tasks", "tasks.task.deleted"))
            .module(stand_in_events("meetings", "meetings.meeting.summarized"))
            .module(stand_in_events("analytics", "analytics.metric.versioned"))
            .consumer(wrapt_ab::tasks_consumer(late.clone()))
            .consumer(wrapt_ab::meetings_consumer(late.clone()))
            .consumer(wrapt_ab::metrics_consumer(late.clone()))
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_ab::module_graph())
                .module(stand_in_graph("tasks", "T", "task"))
                .module(stand_in_graph("meetings", "M", "meeting"))
                .module(stand_in_graph("notes", "N", "note"))
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("ab.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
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
        let names = [
            "Maya Okafor",
            "Jonas Lind",
            "Guest Reader",
            "Priya Raman",
            "Tomas Berg",
            "Lena Ortiz",
            "Ivo Marek",
            "Sana Qureshi",
            "Noor Haddad",
        ];
        let seeds: Vec<_> = (1..=9)
            .map(|n| SeedUser {
                id: user(n),
                email: &emails[usize::try_from(n - 1).unwrap()],
                handle: &handles[usize::try_from(n - 1).unwrap()],
                display_name: names[usize::try_from(n - 1).unwrap()],
                role: match n {
                    3 => Role::Guest,
                    4 => Role::Admin,
                    _ => Role::Member,
                },
            })
            .collect();
        identity.seed_users(&seeds).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_ab::settings()
                    .into_iter()
                    .map(|s| ("ab".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let tasks = Arc::new(FakeTasks::default());
        let _ = tasks.env.set(TaskEnv {
            db: test.db().clone(),
            graph: graph.clone(),
            clock: clock.clone(),
        });
        let late_jobs = wrapt_jobs::LateJobs::new();
        let payloads = Arc::new(wrapt_ab::MemoryPayloadStore::new());
        let exposures = Arc::new(FakeExposures::default());
        let metrics = Arc::new(FakeMetrics::new(metrics_up));
        let deps = AbDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            events,
            settings,
            clock: clock.clone(),
            identity,
            tasks: wrapt_plugins_api::Optional::bound(
                "tasks",
                Arc::new(wrapt_plugins_api::AlwaysOn),
                tasks.clone(),
            ),
            metrics: metrics.clone(),
            properties: Arc::new(FakeProperties),
            jobs: late_jobs.clone(),
            payloads: wrap(payloads.clone()),
            exposures: exposures.clone(),
            projects: None,
        };
        late.set(deps.clone());
        let service = wrapt_ab::service(deps.clone());
        let flags = wrapt_ab::flags_service(deps.clone());
        let mut builder = wrapt_jobs::Jobs::builder(clock.clone());
        for (spec, handler) in [
            wrapt_ab::start_scheduled_job(deps.clone()),
            wrapt_ab::archive_due_job(deps.clone()),
            wrapt_ab::refresh_job(deps.clone()),
            wrapt_ab::flag_stale_job(deps.clone()),
            wrapt_ab::publish_payload_job(deps.clone()),
            wrapt_ab::decision_follow_ups_job(deps.clone()),
        ] {
            builder = builder.job_kind(spec, handler);
        }
        let jobs = builder.build().unwrap();
        late_jobs.bind(&jobs);
        jobs.sync(test.db(), &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        Self {
            events: deps.events.clone(),
            jobs,
            late,
            tasks,
            test,
            graph,
            clock,
            cx,
            deps,
            service,
            flags,
            payloads,
            exposures,
            metrics,
        }
    }

    /// Registers an entity under the module's role in its own transaction and returns its id
    /// and key number.
    pub async fn register(&self, prefix: Prefix, title: &str) -> (Uuid, i64) {
        // A stand-in prefix is registered by its own module's role.
        let schema = if prefix == Prefix::new("T") {
            Schema::new("tasks")
        } else if prefix == Prefix::new("M") {
            Schema::new("meetings")
        } else if prefix == Prefix::new("N") {
            Schema::new("notes")
        } else {
            wrapt_ab::SCHEMA
        };
        let mut tx = Tx::begin(self.test.db(), schema, &self.cx).await.unwrap();
        let id = Uuid::now_v7();
        let key = self
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix,
                    title: title.to_owned(),
                    chip_state: Some("draft".to_owned()),
                    acl: Acl::org(),
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (id, i64::try_from(key.number()).unwrap())
    }

    /// Context for a principal.
    pub fn cx(&self, p: Principal) -> Ctx {
        ctx_for(p, self.clock.clone())
    }

    /// A task in the graph and in the stand-in Tasks service; returns its key.
    pub async fn task(&self, status: &str) -> String {
        let (id, number) = self
            .register(Prefix::new("T"), "Test annual plan first")
            .await;
        let key = format!("T-{number}");
        self.tasks.lock_insert(&key, id, status);
        key
    }

    /// An experiment row with the given number; `assignment` is not used.
    pub async fn experiment(&self, number: i64) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO experiments.experiment (id, number, title, owner_id, surface, unit_type,
              origin_task_id, origin_task_key, created_by, updated_by, created_via, updated_via, project_id)
             VALUES ($1, $2, 'Annual plan first', $3::uuid, 'web', 'visitor', $4, 'T-1', $3::uuid, $3::uuid, '{}', '{}',
                     '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .bind(number)
        .bind(SYSTEM)
        .bind(Uuid::now_v7())
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }

    /// A flag row with the given number and key.
    pub async fn flag(&self, number: i64, key: &str) -> Result<Uuid, sqlx::Error> {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO experiments.flag (id, number, key, type, default_value,
              created_by, updated_by, created_via, updated_via, project_id)
             VALUES ($1, $2, $3, 'boolean', 'false'::jsonb, $4::uuid, $4::uuid, '{}', '{}', '01930000-0000-7000-8000-00000000de01')",
        )
        .bind(id)
        .bind(number)
        .bind(key)
        .bind(SYSTEM)
        .execute(self.test.admin())
        .await?;
        Ok(id)
    }

    /// Turns the module's kill switch on or off, as an admin would.
    pub async fn gate(&self, on: bool) {
        let value = serde_json::json!({"all": on, "groups": [], "users": [], "percentage": 0});
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('ab.enabled', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(value)
            .bind(serde_json::json!({"type": "user", "user_id": SYSTEM}))
            .bind(self.cx.now())
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    /// Names the reviewers (setting `ab.reviewers`); an empty list means every admin.
    pub async fn reviewers(&self, users: &[UserId]) {
        let value = serde_json::json!(users.iter().map(ToString::to_string).collect::<Vec<_>>());
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('ab.reviewers', $1, 1, $2, $3) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(value)
            .bind(serde_json::json!({"type": "user", "user_id": SYSTEM}))
            .bind(self.cx.now())
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    /// A variant row.
    pub async fn variant(
        &self,
        experiment: Uuid,
        idx: i64,
        key: &str,
        weight: f64,
    ) -> Result<(), sqlx::Error> {
        sqlx::query(
            "INSERT INTO experiments.variant (id, experiment_id, idx, key, name, weight, is_control)
             VALUES ($1, $2, $3, $4, 'Variant', $5::float8::numeric, $3 = 0)",
        )
        .bind(Uuid::now_v7())
        .bind(experiment)
        .bind(idx)
        .bind(key)
        .bind(weight)
        .execute(self.test.admin())
        .await
        .map(|_| ())
    }
}

impl FakeTasks {
    pub fn lock_insert(&self, key: &str, id: Uuid, status: &str) {
        self.tasks.lock().unwrap().insert(
            key.to_owned(),
            FakeTask {
                id,
                title: "Test annual plan first".into(),
                status: status.to_owned(),
                deleted: false,
            },
        );
    }
    pub fn set_status(&self, key: &str, status: &str) {
        self.tasks.lock().unwrap().get_mut(key).unwrap().status = status.to_owned();
    }
    pub fn delete(&self, key: &str) {
        self.tasks.lock().unwrap().get_mut(key).unwrap().deleted = true;
    }
}

/// `(sqlstate, constraint)` of a database error.
pub fn constraint_of(error: &sqlx::Error) -> (Option<String>, Option<String>) {
    let db = error.as_database_error().unwrap();
    (
        db.code().map(std::borrow::Cow::into_owned),
        db.constraint().map(str::to_owned),
    )
}

pub const AB: Prefix = EXPERIMENT;
pub const FF: Prefix = FLAG;

// ---- lifecycle helpers ---------------------------------------------------------------------

use wrapt_ab_api::{
    CreateExperiment, Experiment, ExperimentStatus, MetricRole, NewMetric, NewVariant, QaCheck,
    SetPropertyAa, Surface, UpdateExperiment,
};
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::GrantId;
use wrapt_core::principal::{AgentScope, PrincipalKind as Pk};
use wrapt_core::{Actor, Timestamp};

impl Fx {
    /// The manual clock's now.
    pub fn now_ts(&self) -> Timestamp {
        self.clock.now()
    }

    /// The manual clock's now, `days` days later (negative for earlier).
    pub fn in_days(&self, days: i64) -> Timestamp {
        Timestamp::from_microsecond(self.clock.now().as_microsecond() + days * 86_400_000_000)
            .unwrap()
    }

    /// A context for an agent working for user `n`.
    pub fn agent_cx(&self, n: u128) -> Ctx {
        let info = AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse().unwrap(),
            grant_id: GrantId::new(),
            provider: "codex".to_owned(),
        };
        let principal =
            Principal::new(user(n), Role::Member, Pk::Agent).with_agent(AgentScope::new(
                info.grant_id,
                info.reference.clone(),
                "2030-01-01T00:00:00Z".parse().unwrap(),
            ));
        Ctx::builder(
            Actor::Agent {
                user_id: user(n),
                agent: info,
            },
            principal,
            self.clock.clone(),
        )
        .build()
        .unwrap()
    }

    /// Writes a runtime setting as the platform and reloads the settings.
    pub async fn setting(&self, key: &str, value: serde_json::Value) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, $4) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(key)
            .bind(value)
            .bind(serde_json::json!({"type": "user", "user_id": SYSTEM}))
            .bind(self.cx.now())
            .execute(self.test.admin())
            .await
            .unwrap();
        self.deps.settings.load().await.unwrap();
    }

    /// Publishes the outbox and runs every consumer to the head of the feed.
    pub async fn drain(&self) {
        wrapt_testkit::events::drain(&self.events, self.test.db())
            .await
            .unwrap();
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

    /// Enqueues a job of `kind` as the system and returns nothing; used to fire a job by hand.
    pub async fn enqueue(&self, kind: &str, args: serde_json::Value) {
        let mut tx = Tx::begin(self.test.db(), wrapt_ab::SCHEMA, &self.cx)
            .await
            .unwrap();
        self.jobs
            .enqueue(&mut tx, wrapt_jobs::JobDraft::new(kind, &args))
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }

    /// Job rows of a kind, newest first.
    pub async fn jobs_of(&self, kind: &str) -> Vec<wrapt_jobs::JobRow> {
        wrapt_testkit::jobs::jobs_of_kind(&self.jobs, self.test.db(), kind)
            .await
            .unwrap()
    }

    /// Outbox rows of one event type, oldest first.
    pub async fn outbox(&self, kind: &str) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    /// Activity entries written for events of `event_type` about a subject key.
    pub async fn activity(&self, subject: &str, event_type: &str) -> i64 {
        self.drain().await;
        sqlx::query_scalar(
            "SELECT count(*) FROM events.activity a JOIN events.outbox o ON o.id = a.event_id \
             WHERE o.type = $1 AND a.subject_ref = $2",
        )
        .bind(event_type)
        .bind(subject)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// Inserts an event of another module (`tasks.task.deleted`, `meetings.meeting.summarized`)
    /// into the outbox, as that module would have.
    pub async fn inject(&self, event: &str, module: &str, subject_ref: &str, subject_id: Uuid) {
        self.inject_payload(
            event,
            module,
            subject_ref,
            subject_id,
            serde_json::json!({}),
        )
        .await;
    }

    /// [`Self::inject`] with a payload.
    pub async fn inject_payload(
        &self,
        event: &str,
        module: &str,
        subject_ref: &str,
        subject_id: Uuid,
        payload: serde_json::Value,
    ) {
        self.inject_payload_in(event, module, subject_ref, subject_id, payload, None)
            .await;
    }

    /// [`Self::inject_payload`] about a subject of `project_id` (the snapshot carries it).
    pub async fn inject_payload_in(
        &self,
        event: &str,
        module: &str,
        subject_ref: &str,
        subject_id: Uuid,
        payload: serde_json::Value,
        project_id: Option<Uuid>,
    ) {
        let acl = serde_json::to_value(AclSnapshot {
            project_id,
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
             VALUES ($1, $2, $3, 1, $4, $5, $6, $7, $10, $8, $9)",
        )
        .bind(Uuid::now_v7())
        .bind(self.clock.now())
        .bind(event)
        .bind(module)
        .bind(serde_json::to_value(self.cx.actor()).unwrap())
        .bind(subject_ref)
        .bind(subject_id)
        .bind(acl)
        .bind(Uuid::now_v7())
        .bind(payload)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// The raw status of an experiment row.
    pub async fn status(&self, key: &str) -> String {
        sqlx::query_scalar("SELECT status FROM experiments.experiment WHERE number = $1")
            .bind(number_of(key))
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    /// Runs SQL on one experiment row, as an admin would fix a fixture.
    pub async fn sql(&self, key: &str, set: &str) {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "UPDATE experiments.experiment SET {set} WHERE number = $1"
        )))
        .bind(number_of(key))
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// A draft that passes every checklist item, owned by user 1: two described arms, a primary
    /// metric and a guardrail, a plan and end date, a bound flag, both arms QA-checked and the
    /// property's A/A test passed. Returns its key.
    pub async fn ready(&self) -> String {
        let task = self.task("todo").await;
        let cx = self.cx(member(1));
        let e = self
            .service
            .create(
                &cx,
                CreateExperiment {
                    title: "Annual plan first".into(),
                    hypothesis: "If the annual plan is shown first then more teams upgrade because it is cheaper per month.".into(),
                    origin_task: Some(task),
                    surface: Some(Surface::Web),
                    property: Some("web-app".into()),
                    variants: Some(vec![
                        NewVariant { key: "A".into(), name: "Monthly first".into(), description: "Today's pricing page".into(), weight: 0.5 },
                        NewVariant { key: "B".into(), name: "Annual first".into(), description: "Annual plan on top".into(), weight: 0.5 },
                    ]),
                    metrics: vec![
                        NewMetric { key: Some("signup_rate".into()), version: Some(3), name: None, role: MetricRole::Primary, direction: None, ni_margin: None, capping: None },
                        NewMetric { key: Some("arpu_ratio".into()), version: Some(3), name: None, role: MetricRole::Guardrail, direction: None, ni_margin: None, capping: None },
                    ],
                    planned_units_per_arm: Some(10_000),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let end = self.in_days(14);
        self.service
            .update(
                &cx,
                &e.key,
                UpdateExperiment {
                    end_at: Some(Some(end)),
                    ..Default::default()
                },
                None,
            )
            .await
            .unwrap();
        let flag = self
            .flag(e.number + 100, &format!("flag-{}", e.number))
            .await
            .unwrap();
        self.sql(&e.key, &format!("flag_id = '{flag}'")).await;
        sqlx::query("UPDATE experiments.variant SET flag_value = CASE key WHEN 'A' THEN 'false'::jsonb ELSE 'true'::jsonb END WHERE experiment_id = (SELECT id FROM experiments.experiment WHERE number = $1)")
            .bind(e.number)
            .execute(self.test.admin())
            .await
            .unwrap();
        for k in ["A", "B"] {
            self.service
                .qa(
                    &cx,
                    &e.key,
                    QaCheck {
                        variant_key: k.into(),
                        checked: true,
                    },
                    None,
                )
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO experiments.property_aa (property_id, status, at) VALUES (1, 'passed', now()) ON CONFLICT (property_id) DO NOTHING")
            .execute(self.test.admin())
            .await
            .unwrap();
        e.key
    }

    /// An approved experiment ready to start: `ready()`, submitted by user 1 and approved by
    /// the admin (user 4).
    pub async fn approved(&self) -> String {
        let key = self.ready().await;
        self.service
            .submit(&self.cx(member(1)), &key, None)
            .await
            .unwrap();
        self.service
            .approve(&self.cx(admin(4)), &key, None)
            .await
            .unwrap();
        key
    }

    /// A running experiment: `approved()` and started by its owner.
    pub async fn running(&self) -> String {
        let key = self.approved().await;
        self.service
            .start(&self.cx(member(1)), &key, None)
            .await
            .unwrap();
        key
    }

    /// Waives or clears nothing; reads the experiment as its owner.
    pub async fn get(&self, key: &str) -> Experiment {
        self.service.get(&self.cx(member(1)), key).await.unwrap()
    }
}

pub fn number_of(key: &str) -> i64 {
    key.strip_prefix("AB-").unwrap().parse().unwrap()
}

#[allow(dead_code)]
fn _unused(_: ExperimentStatus, _: SetPropertyAa, _: Timestamp) {}
