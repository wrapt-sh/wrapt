//! Shared test support: a migrated database with the platform handles the shell needs (graph,
//! events, identity, jobs), fictional users and graph entities, fixture Inbox types with
//! payload-driven describers, and helpers to emit events and drain the consumers.
//!
//! The fixture events live in modules `tasks` and `threads` registered on the shell's own schema
//! (one schema may own several module names), so a shell transaction can emit them.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod ask;
pub mod email;
pub mod explain;
pub mod http;
pub mod integrations;
pub mod review;
pub mod spec;

use self::email::FakeSender;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, DataClassSet, Principal, PrincipalKind, Role};
use wrapt_core::refs::Ref;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, Emitter, EventDraft, EventSpec, Events, ModuleEvents, Subject, Visibility,
};
use wrapt_graph::{Graph, GraphRegistry, ModuleGraph, NamespaceSpec, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_jobs::{Jobs, LateJobs, QueueSpec};
use wrapt_shell::{
    LateDeps, ShellDeps, ShellRegistry, ShellRegistryBuilder, comments_merged_consumer,
    deliver_job, digest_job, digest_sweep_job, digest_sweep_schedule, email_consumer,
    inbox_consumers, notify_consumer, notify_consumer_with, register_shell_types, unsnooze_job,
};
use wrapt_shell_api::{
    Channel, ConditionCheck, ConditionItem, EventView, InboxClass, InboxDescriber, InboxDraft,
    InboxTypeSpec, Lifecycle, PrimaryAction, Severity,
};
use wrapt_testkit::TestDb;

pub const GUEST: u128 = 9;
pub const SUSPENDED: u128 = 10;

/// A fictional user's id (stable per number); `user(1)` to `user(10)` are seeded.
pub fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

/// The session principal of `n`, with no extra classes.
pub fn principal(n: u128) -> Principal {
    let role = if n == GUEST {
        Role::Guest
    } else {
        Role::Member
    };
    Principal::new(user(n), role, PrincipalKind::Session)
}

pub fn with_classes(p: Principal, classes: &[DataClass]) -> Principal {
    p.with_data_classes(classes.iter().copied().collect::<DataClassSet>())
}

pub fn ctx_of(principal: Principal, clock: &Arc<ManualClock>) -> Ctx {
    wrapt_testkit::ctx_for(principal, Arc::clone(clock))
}

// ------------------------------------------------------------------ fixture Inbox types

pub const ASSIGNED: &str = "tasks.assigned";
pub const SUGGESTED: &str = "tasks.suggested";
pub const OVERDUE: &str = "tasks.overdue";
pub const APPROVAL: &str = "threads.approval_requested";
pub const BURSTY: &str = "tasks.bursty";
/// Types whose defaults reach `email_immediate` (SV8c); `MAILED_NOISY` folds after two items an hour.
pub const MAILED: &str = "tasks.mailed";
pub const MAILED_B: &str = "tasks.mailed_b";
pub const MAILED_NOISY: &str = "tasks.mailed_noisy";
/// Types whose defaults reach `email_digest` (SV8c G4): two action items, an alert (severity
/// bad), a mention and a grouped assignment. None of them is rate limited in the tests.
pub const DIG_ACTION: &str = "tasks.dig_action";
pub const DIG_ACTION_B: &str = "tasks.dig_action_b";
pub const DIG_ALERT: &str = "tasks.dig_alert";
pub const DIG_MENTION: &str = "tasks.dig_mention";
pub const DIG_GROUP: &str = "tasks.dig_group";

pub const EV_ASSIGNED: &str = "tasks.task.assigned";
pub const EV_SUGGESTED: &str = "tasks.task.suggested";
pub const EV_OVERDUE: &str = "tasks.task.overdue";
pub const EV_DONE: &str = "tasks.task.done";
pub const EV_BURSTY: &str = "tasks.task.bursty";
pub const EV_MAILED: &str = "tasks.task.mailed";
pub const EV_WAITING: &str = "threads.thread.waiting";
pub const EV_RESUMED: &str = "threads.thread.resumed";

pub const fn spec(id: &'static str, class: InboxClass, lifecycle: Lifecycle) -> InboxTypeSpec {
    InboxTypeSpec {
        id,
        class,
        severity: Severity::Info,
        lifecycle,
        group_key: None,
        default_channels: &[Channel::InApp],
        resolve_on: &[],
        rate_limit_per_hour: 20,
        done_allowed: true,
    }
}

/// What a fixture event carries: the draft's fields, so one describer serves every type.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct Payload {
    pub recipients: Vec<String>,
    pub title: String,
    pub body: String,
    pub dedupe_key: Option<String>,
    pub due_at: Option<String>,
    pub group_var: Option<String>,
    /// `true`: the draft is about the event's subject.
    pub about_subject: bool,
    /// A subject other than the event's, by reference text.
    pub other_subject: Option<String>,
}

impl Payload {
    pub fn to(users: &[UserId], title: &str) -> Self {
        Self {
            recipients: users.iter().map(ToString::to_string).collect(),
            title: title.to_owned(),
            body: String::new(),
            dedupe_key: None,
            due_at: None,
            group_var: None,
            about_subject: true,
            other_subject: None,
        }
    }

    pub fn dedupe(mut self, key: &str) -> Self {
        self.dedupe_key = Some(key.to_owned());
        self
    }

    pub fn due(mut self, at: &str) -> Self {
        self.due_at = Some(at.to_owned());
        self
    }

    pub fn group(mut self, var: &str) -> Self {
        self.group_var = Some(var.to_owned());
        self
    }

    pub fn body(mut self, body: &str) -> Self {
        self.body = body.to_owned();
        self
    }

    pub fn without_subject(mut self) -> Self {
        self.about_subject = false;
        self
    }
}

/// Describes an event as the draft its payload spells out, for one Inbox type.
pub struct PayloadDescriber(pub &'static str);

impl InboxDescriber for PayloadDescriber {
    fn describe(&self, ev: &EventView) -> Vec<InboxDraft> {
        let Ok(p) = serde_json::from_value::<Payload>(ev.payload.clone()) else {
            return Vec::new();
        };
        let subject_ref = match (&p.other_subject, p.about_subject) {
            (Some(other), _) => other.parse::<Ref>().ok(),
            (None, true) => Some(ev.subject_ref.clone()),
            (None, false) => None,
        };
        vec![InboxDraft {
            project_id: None,
            type_id: self.0.to_owned(),
            recipients: p
                .recipients
                .iter()
                .filter_map(|r| r.parse::<UserId>().ok())
                .collect(),
            subject_ref,
            source_ref: Some(format!("event:{}", ev.event_type)),
            title: p.title,
            body_md: p.body,
            due_at: p.due_at.and_then(|d| d.parse::<Timestamp>().ok()),
            group_vars: p
                .group_var
                .map(|g| [("g".to_owned(), g)].into())
                .unwrap_or_default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: p.dedupe_key,
            test: ev
                .facets
                .as_ref()
                .and_then(|f| f.get("draft_test"))
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false),
        }]
    }
}

/// A condition check the test controls and watches.
#[derive(Default)]
pub struct Probe {
    pub answer: AtomicBool,
    /// When set, nobody can say whether the condition holds.
    pub away: AtomicBool,
    pub seen: Mutex<Vec<(ConditionItem, UserId)>>,
    /// When set, a check announces itself on `entered` and waits for `release`.
    pub block: AtomicBool,
    pub entered: tokio::sync::Notify,
    pub release: tokio::sync::Notify,
}

#[async_trait]
impl ConditionCheck for Probe {
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        self.seen
            .lock()
            .unwrap()
            .push((item.clone(), cx.principal().user_id));
        if self.block.load(Ordering::SeqCst) {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.answer.load(Ordering::SeqCst)
    }

    async fn holds(&self, cx: &Ctx, item: &ConditionItem) -> Option<bool> {
        let holds = self.still_true(cx, item).await;
        (!self.away.load(Ordering::SeqCst)).then_some(holds)
    }
}

pub struct Fixture {
    pub builder: ShellRegistryBuilder,
    pub probe: Arc<Probe>,
}

/// A projects directory over a list: the registry itself lives in another module.
#[derive(Default)]
pub struct FakeProjects(Mutex<Vec<wrapt_projects_api::Project>>);

impl FakeProjects {
    /// Registers a project and returns its id.
    pub fn add(&self, slug: &str, name: &str) -> Uuid {
        let id = Uuid::now_v7();
        let at: Timestamp = "2026-11-01T10:00:00Z".parse().unwrap();
        self.0.lock().unwrap().push(wrapt_projects_api::Project {
            id: wrapt_projects_api::ProjectId::from_uuid(id),
            slug: slug.to_owned(),
            name: name.to_owned(),
            description: String::new(),
            currency: "USD".to_owned(),
            status: wrapt_projects_api::ProjectStatus::Active,
            archived_at: None,
            version: wrapt_core::Version::try_from(1).unwrap(),
            created_at: at,
            updated_at: at,
        });
        id
    }
}

#[async_trait]
impl wrapt_projects_api::ProjectDirectory for FakeProjects {
    async fn find(
        &self,
        key: &str,
    ) -> Result<Option<wrapt_projects_api::ResolvedProject>, wrapt_projects_api::ProjectsError>
    {
        Ok(self
            .0
            .lock()
            .unwrap()
            .iter()
            .find(|p| p.slug == key || p.id.as_uuid().to_string() == key)
            .map(|p| wrapt_projects_api::ResolvedProject {
                project: p.clone(),
                renamed_from: None,
            }))
    }
}

/// The fixture registry builder: types, describers and the condition check.
pub fn fixture_registry() -> Fixture {
    let probe = Arc::new(Probe::default());
    let builder = ShellRegistry::builder()
        .inbox_type(InboxTypeSpec {
            group_key: Some("tasks.assigned:{g}"),
            ..spec(ASSIGNED, InboxClass::Assignment, Lifecycle::Event)
        })
        .inbox_type(spec(SUGGESTED, InboxClass::ActionItem, Lifecycle::Event))
        .inbox_type(InboxTypeSpec {
            severity: Severity::Bad,
            resolve_on: &[EV_DONE],
            ..spec(OVERDUE, InboxClass::Alert, Lifecycle::Condition)
        })
        .inbox_type(InboxTypeSpec {
            severity: Severity::Warn,
            done_allowed: false,
            resolve_on: &[EV_RESUMED],
            ..spec(APPROVAL, InboxClass::ReviewRequest, Lifecycle::Condition)
        })
        .inbox_type(InboxTypeSpec {
            rate_limit_per_hour: 20,
            group_key: Some("tasks.bursty:{g}"),
            ..spec(BURSTY, InboxClass::ActionItem, Lifecycle::Event)
        })
        .inbox_type(InboxTypeSpec {
            default_channels: &[Channel::InApp, Channel::EmailImmediate],
            ..spec(MAILED, InboxClass::ActionItem, Lifecycle::Event)
        })
        .inbox_type(InboxTypeSpec {
            default_channels: &[Channel::InApp, Channel::EmailImmediate],
            ..spec(MAILED_B, InboxClass::ActionItem, Lifecycle::Event)
        })
        .inbox_type(InboxTypeSpec {
            default_channels: &[Channel::InApp, Channel::EmailImmediate],
            rate_limit_per_hour: 2,
            ..spec(MAILED_NOISY, InboxClass::ActionItem, Lifecycle::Event)
        })
        .inbox_type(InboxTypeSpec {
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            rate_limit_per_hour: 500,
            ..spec(DIG_ACTION, InboxClass::ActionItem, Lifecycle::Event)
        })
        .inbox_type(InboxTypeSpec {
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            rate_limit_per_hour: 500,
            ..spec(DIG_ACTION_B, InboxClass::ActionItem, Lifecycle::Event)
        })
        .inbox_type(InboxTypeSpec {
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            severity: Severity::Bad,
            rate_limit_per_hour: 500,
            ..spec(DIG_ALERT, InboxClass::Alert, Lifecycle::Event)
        })
        .inbox_type(InboxTypeSpec {
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            rate_limit_per_hour: 500,
            ..spec(DIG_MENTION, InboxClass::Mention, Lifecycle::Event)
        })
        .inbox_type(InboxTypeSpec {
            default_channels: &[Channel::InApp, Channel::EmailDigest],
            group_key: Some("tasks.dig_group:{g}"),
            rate_limit_per_hour: 500,
            ..spec(DIG_GROUP, InboxClass::Assignment, Lifecycle::Event)
        })
        .describer(EV_MAILED, Arc::new(PayloadDescriber(MAILED)))
        .describer(EV_ASSIGNED, Arc::new(PayloadDescriber(ASSIGNED)))
        .describer(EV_SUGGESTED, Arc::new(PayloadDescriber(SUGGESTED)))
        .describer(EV_OVERDUE, Arc::new(PayloadDescriber(OVERDUE)))
        .describer(EV_WAITING, Arc::new(PayloadDescriber(APPROVAL)))
        .describer(EV_BURSTY, Arc::new(PayloadDescriber(BURSTY)))
        .condition(OVERDUE, probe.clone())
        .condition(APPROVAL, probe.clone());
    Fixture { builder, probe }
}

fn fixture_events() -> Vec<ModuleEvents> {
    let spec = |t: &'static str| EventSpec::new(t).version::<Payload>(1);
    vec![
        ModuleEvents {
            schema: wrapt_shell::SCHEMA,
            module: "tasks",
            emitter: Emitter::Module,
            events: [
                EV_ASSIGNED,
                EV_SUGGESTED,
                EV_OVERDUE,
                EV_DONE,
                EV_BURSTY,
                EV_MAILED,
            ]
            .map(spec)
            .to_vec(),
            describer: None,
        },
        ModuleEvents {
            schema: wrapt_shell::SCHEMA,
            module: "threads",
            emitter: Emitter::Module,
            events: [EV_WAITING, EV_RESUMED].map(spec).to_vec(),
            describer: None,
        },
    ]
}

// ------------------------------------------------------------------ the fixture world

/// A graph entity the tests create.
#[derive(Debug, Clone)]
pub struct Entity {
    pub id: Uuid,
    pub reference: Ref,
}

/// A pool big enough for handlers that open a connection while the runner holds one.
pub fn big_db(test: &TestDb, n: u32) -> wrapt_db::Db {
    db_with(test, n, std::time::Duration::from_secs(30))
}

/// A pool of `n` connections that gives up on a checkout after `acquire`.
pub fn db_with(test: &TestDb, n: u32, acquire: std::time::Duration) -> wrapt_db::Db {
    let pool = wrapt_db::Db::pool_options(n, acquire)
        .after_connect(|conn, _meta| {
            Box::pin(async move {
                sqlx::raw_sql("SET SESSION AUTHORIZATION harness_app")
                    .execute(conn)
                    .await?;
                Ok(())
            })
        })
        .connect_lazy_with(test.connect_options());
    wrapt_db::Db::from_pool(pool, std::time::Duration::from_secs(10))
}

/// The CRM-shaped prefixes of [`Fx::crm_entity`]: bare keys such as `D-31` that prose detection
/// skips (`autodetect: false`), so only the structured results of a tool name them.
const fn crm_prefix(prefix: &'static str, entity_type: &'static str) -> wrapt_graph::PrefixSpec {
    wrapt_graph::PrefixSpec {
        prefix: wrapt_core::refs::Prefix::new(prefix),
        module: "shell",
        entity_type,
        children: &[],
        autodetect: false,
        route: "/crm/{key}",
        previous_owner: None,
    }
}

const CRM_C: wrapt_graph::PrefixSpec = crm_prefix("C", "company");
const CRM_D: wrapt_graph::PrefixSpec = crm_prefix("D", "deal");
const CRM_P: wrapt_graph::PrefixSpec = crm_prefix("P", "person");

/// The prefix of [`Fx::keyed_entity`].
const KEYED: wrapt_graph::PrefixSpec = wrapt_graph::PrefixSpec {
    prefix: wrapt_core::refs::Prefix::new("PQ"),
    module: "shell",
    entity_type: "thing",
    // A child kind, so a visit to `PQ-3/run-42` resolves (HL1).
    children: &[wrapt_graph::ChildSpec {
        kind: "run",
        route: "/pq/{key}/runs/{number}",
    }],
    autodetect: true,
    route: "/pq/{key}",
    previous_owner: None,
};

/// Builds a comment policy from the test pool.
pub type PolicyFactory = Box<dyn FnOnce(&wrapt_db::Db) -> Arc<dyn wrapt_shell_api::CommentPolicy>>;

pub struct Fx {
    pub test: TestDb,
    pub deps: ShellDeps,
    pub clock: Arc<ManualClock>,
    pub late: LateDeps,
    pub jobs: Jobs,
    pub mail: Arc<FakeSender>,
    pub probe: Arc<Probe>,
    pub projects: Arc<FakeProjects>,
}

pub async fn seed_users(test: &TestDb, identity: &Identity) {
    let ns: Vec<u128> = (1..=SUSPENDED).collect();
    let emails: Vec<String> = ns
        .iter()
        .map(|n| format!("user{n}@wrapt.example"))
        .collect();
    let handles: Vec<String> = ns.iter().map(|n| format!("@user{n}")).collect();
    let names: Vec<String> = ns.iter().map(|n| format!("Fictional user {n}")).collect();
    let seeds: Vec<SeedUser<'_>> = ns
        .iter()
        .enumerate()
        .map(|(i, n)| SeedUser {
            id: user(*n),
            email: &emails[i],
            handle: &handles[i],
            display_name: &names[i],
            role: if *n == GUEST {
                Role::Guest
            } else {
                Role::Member
            },
        })
        .collect();
    identity.seed_users(&seeds).await.unwrap();
    sqlx::query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(user(SUSPENDED).as_uuid())
        .execute(test.admin())
        .await
        .unwrap();
}

impl Fx {
    pub async fn new() -> Self {
        Self::with(fixture_registry()).await
    }

    /// The world of the comment tests: the shell's own Inbox types and describers, `graph.*`
    /// events written to the outbox, and the consumer `comments.merged`.
    pub async fn comments() -> Self {
        Self::build(fixture_registry(), true, None, None, None).await
    }

    /// As [`Fx::comments`], on one pool of `n` connections that gives up a checkout after 2 s,
    /// so a request that needs a second connection while it holds one fails fast.
    pub async fn comments_on_pool(n: u32) -> Self {
        Self::build(fixture_registry(), true, None, Some(n), None).await
    }

    /// As [`Fx::comments_on_pool`], with a comment policy for subjects with `prefix` that `make`
    /// builds from the pool (a policy that reads through its own connection, as the Notes and
    /// Boards policies do).
    pub async fn comments_on_pool_with_policy(n: u32, prefix: &str, make: PolicyFactory) -> Self {
        Self::build(
            fixture_registry(),
            true,
            None,
            Some(n),
            Some((wrapt_core::refs::Prefix::new(prefix), make)),
        )
        .await
    }

    /// As [`Fx::comments`], with `shell.notify` publishing through `publisher`.
    pub async fn comments_publishing(publisher: Arc<dyn wrapt_shell::Publisher>) -> Self {
        Self::build(fixture_registry(), true, Some(publisher), None, None).await
    }

    pub async fn with(fixture: Fixture) -> Self {
        Self::build(fixture, false, None, None, None).await
    }

    async fn build(
        fixture: Fixture,
        comments: bool,
        publisher: Option<Arc<dyn wrapt_shell::Publisher>>,
        pool: Option<u32>,
        policy: Option<(wrapt_core::refs::Prefix, PolicyFactory)>,
    ) -> Self {
        let Fixture { builder, probe } = fixture;
        let builder = if comments {
            register_shell_types(builder)
        } else {
            builder
        };
        let test = TestDb::new().await.unwrap();
        let clock = wrapt_testkit::manual_clock();
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let db = match pool {
            Some(n) => db_with(&test, n, std::time::Duration::from_secs(2)),
            None => big_db(&test, 8),
        };
        let identity = Identity::new(
            IdentityDeps {
                db: db.clone(),
                clock: dyn_clock.clone(),
                sink: Arc::new(TracingSink),
                membership: Vec::new(),
            },
            IdentityConfig::new("http://localhost:5173".parse().unwrap()),
            &RuntimeEnv {
                env_name: "development".to_owned(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        seed_users(&test, &identity).await;

        let builder = match policy {
            Some((prefix, make)) => builder.comment_policy(prefix, make(&db)),
            None => builder,
        };
        let registry = Arc::new(builder.build().unwrap());
        let late = LateDeps::new();
        let mut events = Events::builder();
        for module in wrapt_shell::module_events()
            .into_iter()
            .chain(fixture_events())
        {
            events = events.module(module);
        }
        if comments {
            events = events.module(wrapt_graph::events::module_events());
        }
        for consumer in inbox_consumers(late.clone(), &registry) {
            events = events.consumer(consumer);
        }
        events = events.consumer(email_consumer(late.clone()));
        events = events.consumer(wrapt_shell::push::push_consumer(late.clone()));
        events = events.consumer(match publisher {
            Some(p) => notify_consumer_with(late.clone(), p),
            None => notify_consumer(late.clone()),
        });
        if comments {
            events = events.consumer(comments_merged_consumer(late.clone()));
        }
        let events = events.build().unwrap();
        let sink: Arc<dyn wrapt_graph::GraphEventSink> = if comments {
            Arc::new(OutboxSink::new(events.clone()))
        } else {
            Arc::new(wrapt_graph::TracingSink)
        };
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(ModuleGraph {
                    schema: wrapt_shell::SCHEMA,
                    module: "shell",
                    prefixes: &[KEYED, CRM_C, CRM_D, CRM_P],
                    namespaces: &[NamespaceSpec {
                        namespace: "tx",
                        entity_type: "thing",
                        route: "/things/{id}",
                    }],
                    link_kinds: &[],
                })
                .build()
                .unwrap(),
            sink,
        );
        let mail = Arc::new(FakeSender::new());
        let projects = Arc::new(FakeProjects::default());
        let late_jobs = LateJobs::new();
        let deps = ShellDeps {
            review: Default::default(),
            db: db.clone(),
            graph,
            events,
            identity,
            clock: dyn_clock.clone(),
            registry,
            jobs: late_jobs.clone(),
            mail: mail.clone(),
            app_origin: "https://wrapt.example".to_owned(),
            integrations: Arc::new(integrations::NoIntegrations),
            zone_cache: wrapt_shell::ZoneCache::default(),
            projects: projects.clone(),
            modules: Arc::new(wrapt_plugins_api::AlwaysOn),
            setup: Arc::default(),
            step_source: Arc::new(wrapt_shell::NoSteps),
        };
        let (job, handler) = unsnooze_job(late.clone());
        let (deliver, deliver_handler) = deliver_job(late.clone());
        let (push, push_handler) = wrapt_shell::push::push_job(
            late.clone(),
            Arc::new(wrapt_shell::push::PushSender::new(
                wrapt_shell::push::PushPolicy::testing_loopback(),
            )),
        );
        let (digest, digest_handler) = digest_job(late.clone());
        let (sweep, sweep_handler) = digest_sweep_job(late.clone());
        let jobs = Jobs::builder(dyn_clock)
            .queue(QueueSpec::new("maintenance", 1))
            .queue(QueueSpec::new("mail", 4))
            .queue(wrapt_shell::push::push_queue_spec())
            .job_kind(job, handler)
            .job_kind(deliver, deliver_handler)
            .job_kind(push, push_handler)
            .job_kind(digest, digest_handler)
            .job_kind(sweep, sweep_handler)
            .schedule(wrapt_shell::unsnooze_schedule())
            .schedule(digest_sweep_schedule())
            .build()
            .unwrap();
        assert!(late_jobs.bind(&jobs));
        jobs.sync(
            &db,
            &wrapt_testkit::system_ctx(clock.clone()),
            wrapt_jobs::Generation(1),
        )
        .await
        .unwrap();
        if comments {
            deps.graph
                .sync_registry(&deps.db, &wrapt_testkit::system_ctx(clock.clone()))
                .await
                .unwrap();
        }
        assert!(late.set(deps.clone()));
        Self {
            test,
            deps,
            clock,
            late,
            jobs,
            mail,
            probe,
            projects,
        }
    }

    pub fn ctx(&self, n: u128) -> Ctx {
        ctx_of(principal(n), &self.clock)
    }

    /// An agent of user `n` working in the thread or run `reference`, holding `scopes`, whose
    /// write policy is `direct` for everything.
    pub fn agent_ctx(&self, n: u128, reference: &str, scopes: &[&str]) -> Ctx {
        use wrapt_core::principal::PolicyMode;
        self.agent_ctx_with(n, reference, scopes, Some(PolicyMode::Direct))
    }

    /// Like [`Self::agent_ctx`], with the write policy `mode` for everything (`*`); `None`
    /// leaves the agent without policies, which means `review`.
    pub fn agent_ctx_with(
        &self,
        n: u128,
        reference: &str,
        scopes: &[&str],
        mode: Option<wrapt_core::principal::PolicyMode>,
    ) -> Ctx {
        use wrapt_core::actor::{AgentInfo, AgentKind};
        use wrapt_core::id::GrantId;
        use wrapt_core::principal::{AgentScope, PolicyKey, ScopeSet, WritePolicies};
        let scopes: ScopeSet = scopes.iter().map(|s| s.parse().unwrap()).collect();
        let policies = mode.map_or_else(WritePolicies::new, |m| {
            WritePolicies::new().with(PolicyKey::Any, m)
        });
        let scope = AgentScope::new(
            GrantId::new(),
            reference.parse().unwrap(),
            "2027-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(policies);
        let actor = Actor::Agent {
            user_id: user(n),
            agent: AgentInfo {
                kind: AgentKind::Thread,
                reference: reference.parse().unwrap(),
                grant_id: scope.grant_id,
                provider: "claude_code".to_owned(),
            },
        };
        let p = Principal::new(user(n), Role::Member, PrincipalKind::Agent)
            .with_scopes(scopes)
            .with_agent(scope);
        let clock: Arc<dyn Clock> = self.clock.clone();
        Ctx::builder(actor, p, clock).build().unwrap()
    }

    /// A context for a member holding `scopes` (a personal access token).
    pub fn token_ctx(&self, n: u128, scopes: &[&str]) -> Ctx {
        use wrapt_core::principal::ScopeSet;
        let scopes: ScopeSet = scopes.iter().map(|s| s.parse().unwrap()).collect();
        let mut p = principal(n).with_scopes(scopes);
        p.kind = PrincipalKind::Pat;
        ctx_of(p, &self.clock)
    }

    /// A context for an admin (user 8).
    pub fn admin_ctx(&self) -> Ctx {
        ctx_of(
            Principal::new(user(8), Role::Admin, PrincipalKind::Session),
            &self.clock,
        )
    }

    pub fn comments_svc(&self) -> Arc<dyn wrapt_shell_api::CommentService> {
        wrapt_shell::comment_service(self.deps.clone())
    }

    /// Links whose source is the mention field of `comment`: `(from, to)` entity ids.
    pub async fn mention_links(&self, comment: Uuid) -> Vec<(Uuid, Uuid)> {
        sqlx::query_as("SELECT from_id, to_id FROM graph.link WHERE source = $1 ORDER BY to_id")
            .bind(format!("mention:comment:{comment}"))
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    /// Users mentioned by `@handle` in `comment`.
    pub async fn user_mentions(&self, comment: Uuid) -> Vec<Uuid> {
        sqlx::query_scalar(
            "SELECT user_id FROM graph.user_mention WHERE field = $1 ORDER BY user_id",
        )
        .bind(format!("comment:{comment}"))
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn activity_summaries(&self) -> Vec<(String, String, String)> {
        sqlx::query_as(
            "SELECT kind, subject_ref, summary FROM events.activity ORDER BY occurred_at, id",
        )
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn comment_rows(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM shell.comment")
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub fn system_ctx(&self) -> Ctx {
        wrapt_testkit::system_ctx(Arc::clone(&self.clock))
    }

    // -------------------------------------------------------------------- entities

    /// An org-visible entity of module `tasks`.
    /// An org-visible entity with the human key `PQ-<number>`, so a comment policy registered
    /// for the prefix `PQ` applies to its comments.
    pub async fn keyed_entity(&self, number: i64) -> Entity {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, state) \
             VALUES ($1, 'PQ', $2, 'tasks', 'thing', 'Keyed', 'org', 'active')",
        )
        .bind(id)
        .bind(number)
        .execute(self.test.admin())
        .await
        .unwrap();
        Entity {
            id,
            reference: format!("PQ-{number}").parse().unwrap(),
        }
    }

    /// An org-visible entity with the CRM-shaped key `<prefix>-<number>` (`C`, `D` or `P`).
    pub async fn crm_entity(&self, prefix: &str, number: i64) -> Entity {
        let id = Uuid::now_v7();
        let entity_type = match prefix {
            "C" => "company",
            "D" => "deal",
            _ => "person",
        };
        sqlx::query(
            "INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, visibility, state) \
             VALUES ($1, $2, $3, 'tasks', $4, 'Fictional CRM record', 'org', 'active')",
        )
        .bind(id)
        .bind(prefix)
        .bind(number)
        .bind(entity_type)
        .execute(self.test.admin())
        .await
        .unwrap();
        Entity {
            id,
            reference: format!("{prefix}-{number}").parse().unwrap(),
        }
    }

    pub async fn entity(&self, name: &str) -> Entity {
        self.entity_in(name, "tasks", Visibility::Org, &[], None)
            .await
    }

    pub async fn restricted_entity(&self, name: &str, principals: &[UserId]) -> Entity {
        self.entity_in(name, "tasks", Visibility::Restricted, principals, None)
            .await
    }

    pub async fn entity_in(
        &self,
        name: &str,
        module: &str,
        visibility: Visibility,
        principals: &[UserId],
        data_class: Option<DataClass>,
    ) -> Entity {
        let id = Uuid::now_v7();
        let vis = match visibility {
            Visibility::Org => "org",
            Visibility::Restricted => "restricted",
        };
        let acl: Vec<Uuid> = principals
            .iter()
            .map(wrapt_core::id::UserId::as_uuid)
            .collect();
        sqlx::query(
            "INSERT INTO graph.entity (id, external_key, module, entity_type, title, visibility, \
             acl_principals, data_class, state) VALUES ($1, $2, $3, 'thing', $4, $5, $6, $7, 'active')",
        )
        .bind(id)
        .bind(format!("tx:{name}"))
        .bind(module)
        .bind(name)
        .bind(vis)
        .bind(&acl)
        .bind(data_class.map(DataClass::as_str))
        .execute(self.test.admin())
        .await
        .unwrap();
        Entity {
            id,
            reference: format!("tx:{name}").parse().unwrap(),
        }
    }

    /// Narrows an entity to `principals` only.
    pub async fn restrict(&self, entity: &Entity, principals: &[UserId]) {
        let acl: Vec<Uuid> = principals
            .iter()
            .map(wrapt_core::id::UserId::as_uuid)
            .collect();
        sqlx::query(
            "UPDATE graph.entity SET visibility = 'restricted', acl_principals = $2 WHERE id = $1",
        )
        .bind(entity.id)
        .bind(&acl)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    pub async fn set_data_class(&self, entity: &Entity, class: DataClass) {
        sqlx::query("UPDATE graph.entity SET data_class = $2 WHERE id = $1")
            .bind(entity.id)
            .bind(class.as_str())
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    /// Gives an entity a class set (a thread's): `data_class` is the first, `data_classes` all.
    pub async fn set_classes(&self, entity: &Entity, classes: &[DataClass]) {
        let names: Vec<&str> = classes.iter().map(|c| c.as_str()).collect();
        sqlx::query("UPDATE graph.entity SET data_class = $2, data_classes = $3 WHERE id = $1")
            .bind(entity.id)
            .bind(names.first().copied())
            .bind(&names)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    pub async fn delete_entity(&self, entity: &Entity) {
        sqlx::query("UPDATE graph.entity SET state = 'deleted' WHERE id = $1")
            .bind(entity.id)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    /// Gives user `n` the data class (an identity grant).
    pub async fn grant(&self, n: u128, class: DataClass) {
        sqlx::query(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
             granted_by, granted_at) VALUES ($1, 'user', $2, $3, 'test', $4, now())",
        )
        .bind(Uuid::now_v7())
        .bind(user(n).as_uuid())
        .bind(class.as_str())
        .bind(user(1).as_uuid())
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// Takes the class from user `n` again.
    pub async fn revoke(&self, n: u128, class: DataClass) {
        sqlx::query(
            "UPDATE identity.\"grant\" SET revoked_at = now(), revoked_by = $3 \
             WHERE principal_id = $1 AND data_class = $2 AND revoked_at IS NULL",
        )
        .bind(user(n).as_uuid())
        .bind(class.as_str())
        .bind(user(1).as_uuid())
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    // -------------------------------------------------------------------- events

    /// Emits a fixture event about `entity` as `actor` user, ACL org.
    pub async fn emit(&self, event_type: &str, entity: &Entity, payload: &Payload) {
        self.emit_with(event_type, entity, payload, None).await;
    }

    pub async fn emit_with(
        &self,
        event_type: &str,
        entity: &Entity,
        payload: &Payload,
        facets: Option<serde_json::Map<String, serde_json::Value>>,
    ) {
        self.emit_acl(event_type, entity, payload, facets, AclSnapshot::org())
            .await;
    }

    /// Emits a fixture event in `project` (its snapshot carries it).
    pub async fn emit_in_project(
        &self,
        event_type: &str,
        entity: &Entity,
        payload: &Payload,
        project: Uuid,
    ) {
        let acl = AclSnapshot::org().in_project(Some(project));
        self.emit_acl(event_type, entity, payload, None, acl).await;
    }

    async fn emit_acl(
        &self,
        event_type: &str,
        entity: &Entity,
        payload: &Payload,
        facets: Option<serde_json::Map<String, serde_json::Value>>,
        acl: AclSnapshot,
    ) {
        let mut tx = Tx::begin(&self.deps.db, wrapt_shell::SCHEMA, &self.ctx(1))
            .await
            .unwrap();
        let mut draft = EventDraft::new(
            event_type,
            Subject {
                reference: entity.reference.clone(),
                id: entity.id,
                version: None,
            },
            payload,
            acl,
        )
        .unwrap();
        if let Some(f) = facets {
            draft = draft.facets(f);
        }
        self.deps.events.emit(&mut tx, draft).await.unwrap();
        tx.commit().await.unwrap();
    }

    pub async fn drain(&self) -> wrapt_testkit::events::DrainReport {
        wrapt_testkit::events::drain(&self.deps.events, &self.deps.db)
            .await
            .unwrap()
    }

    pub async fn replay(&self, consumer: &str) -> wrapt_testkit::events::DrainReport {
        wrapt_testkit::events::replay(&self.deps.events, &self.deps.db, consumer)
            .await
            .unwrap()
    }

    // -------------------------------------------------------------------- items

    pub async fn item_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item")
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn items_of(&self, n: u128) -> Vec<ItemRecord> {
        sqlx::query_as(
            "SELECT id, type_id, title, body_md, state, subject_ref, group_key, dedupe_key, \
             overflow, seen_at IS NOT NULL AS seen, resolved_reason, snoozed_until \
             FROM shell.inbox_item WHERE recipient_id = $1 ORDER BY created_at, id",
        )
        .bind(user(n).as_uuid())
        .fetch_all(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn occurrences(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM shell.inbox_occurrence")
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn event_types(&self) -> Vec<String> {
        sqlx::query_scalar("SELECT type FROM events.outbox ORDER BY id")
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    pub fn in_hours(&self, hours: i64) -> Timestamp {
        Timestamp::from_jiff(
            self.clock
                .now()
                .as_jiff()
                .checked_add(jiff::SignedDuration::from_hours(hours))
                .unwrap(),
        )
    }
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ItemRecord {
    pub id: Uuid,
    pub type_id: String,
    pub title: String,
    pub body_md: String,
    pub state: String,
    pub subject_ref: Option<String>,
    pub group_key: Option<String>,
    pub dedupe_key: Option<String>,
    pub overflow: bool,
    pub seen: bool,
    pub resolved_reason: Option<String>,
    pub snoozed_until: Option<Timestamp>,
}

/// A raise draft for `recipients` about `subject`.
pub fn draft(
    type_id: &str,
    recipients: &[UserId],
    subject: Option<&Entity>,
    title: &str,
) -> InboxDraft {
    InboxDraft {
        project_id: None,
        type_id: type_id.to_owned(),
        recipients: recipients.to_vec(),
        subject_ref: subject.map(|e| e.reference.clone()),
        source_ref: Some("test:raise".to_owned()),
        title: title.to_owned(),
        body_md: String::new(),
        due_at: None,
        group_vars: Default::default(),
        primary_action: PrimaryAction::Open,
        dedupe_key: None,
        test: false,
    }
}

pub fn json_actor() -> serde_json::Value {
    json!({"type": "user"})
}

pub fn system_actor() -> Actor {
    Actor::System {
        user_id: wrapt_core::principal::SYSTEM_USER_ID,
        component: "test".to_owned(),
    }
}

/// Raises an item for user `n` about `subject` as the platform; returns its id.
pub async fn raise_for(
    fx: &Fx,
    n: u128,
    type_id: &str,
    subject: Option<&Entity>,
    title: &str,
) -> String {
    let svc = wrapt_shell::inbox_service(fx.deps.clone());
    let out = svc
        .raise(&fx.system_ctx(), draft(type_id, &[user(n)], subject, title))
        .await
        .unwrap();
    assert_eq!(out.raised.len(), 1, "{out:?}");
    out.raised[0].item_id.to_string()
}
