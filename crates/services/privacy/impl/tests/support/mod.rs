//! A world for the privacy service's tests: a migrated database, a manual clock, users, the
//! event, graph and jobs registries, a memory store, and fake handlers.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value
)]

pub mod fake;

use std::sync::Arc;
use std::time::Duration;

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{DataClass, Principal, PrincipalKind, Role};
use wrapt_core::refs::{KeyRef, Prefix, Ref, keyseq};
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_db::{Db, Schema, Tx};
use wrapt_events::Events;
use wrapt_graph::{Acl, Graph, GraphRegistry, ModuleGraph, NewEntity, PrefixSpec};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_jobs::{Generation, Jobs, JobsBuilder};
use wrapt_privacy::{
    MemoryStore, Privacy, PrivacyDeps, assemble_export_job, deadlines_job, deadlines_schedule,
    expire_job, handle_request_job, ledger_job, module_events, queue_spec, sweep_job,
    sweep_schedule,
};
use wrapt_privacy_api::{
    Category, CategoryUse, Enforcement, EraseMode, Intake, LegalBasis, Phase, PrivacyEntry,
    PrivacyError, PrivacyRegistry, Request, RequestSource, RequestType, Retention, RetentionRule,
    SubjectIdentifiers, SubjectKind, SubjectResolver,
};
use wrapt_testkit::jobs::{DrainOptions, DrainReport, drain_until_idle, jobs_of_kind};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

use fake::Fake;

pub const ADMIN: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0001));
pub const ADMIN2: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0002));
pub const MEMBER: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0003));
pub const GUEST: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0004));

pub const WG: Prefix = Prefix::new("WG");
const FX: Schema = Schema::new("fx_widgets");

/// A resolver that adds fixed identifiers.
pub struct AddEmail(pub &'static str);

#[async_trait::async_trait]
impl SubjectResolver for AddEmail {
    async fn resolve(&self, _cx: &Ctx, s: &mut SubjectIdentifiers) -> Result<(), PrivacyError> {
        s.emails.push(self.0.to_owned());
        Ok(())
    }
}

/// One fake handler and where it sits.
pub struct Module {
    pub fake: Arc<Fake>,
    pub phase: Phase,
}

pub struct WorldBuilder {
    modules: Vec<(&'static str, Phase, Arc<Fake>)>,
    rules: Vec<(&'static str, RetentionRule)>,
    resolvers: Vec<Arc<dyn SubjectResolver>>,
    own: bool,
}

impl WorldBuilder {
    /// Also registers the service's own entry (`privacy_entry`) in the registry.
    pub fn with_own_entry(mut self) -> Self {
        self.own = true;
        self
    }

    pub fn module(mut self, name: &'static str, phase: Phase) -> (Self, Arc<Fake>) {
        let fake = Fake::new(name);
        self.modules.push((name, phase, fake.clone()));
        (self, fake)
    }

    pub fn fake(mut self, name: &'static str, phase: Phase, fake: Arc<Fake>) -> Self {
        self.modules.push((name, phase, fake));
        self
    }

    pub fn rule(mut self, module: &'static str, rule: RetentionRule) -> Self {
        self.rules.push((module, rule));
        self
    }

    pub fn resolver(mut self, r: Arc<dyn SubjectResolver>) -> Self {
        self.resolvers.push(r);
        self
    }

    pub async fn build(self) -> World {
        World::new(self).await
    }
}

pub struct World {
    pub test: TestDb,
    pub db: Db,
    pub clock: Arc<ManualClock>,
    pub events: Events,
    pub graph: Graph,
    pub store: Arc<MemoryStore>,
    pub privacy: Privacy,
    pub jobs: Jobs,
    pub registry: Arc<PrivacyRegistry>,
    pub pepper: Vec<u8>,
}

pub fn builder() -> WorldBuilder {
    WorldBuilder {
        modules: Vec::new(),
        rules: Vec::new(),
        resolvers: Vec::new(),
        own: false,
    }
}

fn graph_registry() -> GraphRegistry {
    GraphRegistry::builder()
        .module(ModuleGraph {
            schema: FX,
            module: "tasks",
            prefixes: &[PrefixSpec {
                prefix: WG,
                module: "tasks",
                entity_type: "task",
                children: &[],
                autodetect: true,
                route: "/tasks/{key}",
                previous_owner: None,
            }],
            namespaces: &[],
            link_kinds: &[],
        })
        .build()
        .unwrap()
}

/// A sweeper rule `<module>.<name>` with a default of `days`.
pub fn sweeper_rule(key: &'static str, days: u32) -> RetentionRule {
    RetentionRule::new(
        key,
        Category::Contact,
        "fictional rows",
        Retention::Days(days),
        Enforcement::Sweeper,
    )
}

/// A module-job rule: not overridable.
pub fn job_rule(key: &'static str) -> RetentionRule {
    RetentionRule::new(
        key,
        Category::Contact,
        "fictional ledger",
        Retention::Days(30),
        Enforcement::ModuleJob("fixture.purge"),
    )
}

impl World {
    async fn new(b: WorldBuilder) -> Self {
        let test = TestDb::new().await.unwrap();
        let db = test.db().with_statement_timeout(Duration::from_secs(30));
        let clock = manual_clock();
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        seed_users(&test, dyn_clock.clone()).await;
        create_sequences(&test).await;
        let graph = Graph::new(graph_registry());
        graph
            .sync_registry(&db, &Ctx::system("test", dyn_clock.clone()))
            .await
            .unwrap();
        let events = Events::builder().module(module_events()).build().unwrap();
        let store = Arc::new(MemoryStore::new());
        let pepper = wrapt_privacy::config::DEV_PEPPER.to_vec();

        let privacy = Privacy::new(PrivacyDeps {
            db: db.clone(),
            clock: dyn_clock,
            events: events.clone(),
            graph: graph.clone(),
            registry: None,
            resolvers: Vec::new(),
            store: store.clone(),
            pepper: pepper.clone(),
        });
        let mut reg = PrivacyRegistry::builder();
        for (name, phase, fake) in &b.modules {
            let mut entry = PrivacyEntry::new(name).phase(*phase).handler(fake.clone());
            entry = entry.category(CategoryUse::new(
                Category::Contact,
                "fictional",
                LegalBasis::LegitimateInterest,
                &[],
            ));
            for (module, rule) in &b.rules {
                if module == name {
                    entry = entry.rule(rule.clone());
                }
            }
            reg = reg.entry(entry);
        }
        if b.own {
            reg = reg.entry(wrapt_privacy::privacy_entry(privacy.clone()));
        }
        let registry = Arc::new(reg.build().unwrap());
        privacy.bind_registry(registry.clone());
        privacy.bind_resolvers(b.resolvers);

        let (s1, h1) = ledger_job(privacy.clone());
        let (s2, h2) = handle_request_job(privacy.clone());
        let (s3, h3) = assemble_export_job(privacy.clone());
        let (s4, h4) = sweep_job(privacy.clone());
        let (s5, h5) = expire_job(privacy.clone());
        let (s6, h6) = deadlines_job(privacy.clone());
        let jobs = JobsBuilder_new(&clock)
            .queue(queue_spec())
            .job_kind(s1, h1)
            .job_kind(s2, h2)
            .job_kind(s3, h3)
            .job_kind(s4, h4)
            .job_kind(s5, h5)
            .job_kind(s6, h6)
            .schedule(sweep_schedule())
            .schedule(deadlines_schedule())
            .build()
            .unwrap();
        jobs.sync(&db, &Ctx::system("test", clock.clone()), Generation(1))
            .await
            .unwrap();
        privacy.bind_jobs(&jobs);
        Self {
            test,
            db,
            clock,
            events,
            graph,
            store,
            privacy,
            jobs,
            registry,
            pepper,
        }
    }

    pub fn now(&self) -> Timestamp {
        self.clock.now()
    }

    pub fn advance_days(&self, days: i64) {
        self.clock
            .advance(jiff::SignedDuration::from_hours(24 * days));
    }

    pub fn advance_secs(&self, secs: i64) {
        self.clock.advance(jiff::SignedDuration::from_secs(secs));
    }

    pub fn cx(&self, principal: Principal) -> Ctx {
        ctx_for(principal, self.clock.clone())
    }

    /// An admin session that signed in just now.
    pub fn admin(&self) -> Ctx {
        self.cx(Principal::new(ADMIN, Role::Admin, PrincipalKind::Session)
            .with_auth_time(self.clock.now()))
    }

    /// An admin session that signed in two hours ago: no step-up.
    pub fn admin_stale(&self) -> Ctx {
        let old = Timestamp::from_jiff(
            self.clock
                .now()
                .as_jiff()
                .checked_sub(jiff::SignedDuration::from_hours(2))
                .unwrap(),
        );
        self.cx(Principal::new(ADMIN, Role::Admin, PrincipalKind::Session).with_auth_time(old))
    }

    /// An admin with the given data classes (and a fresh sign-in).
    pub fn admin_with(&self, user: UserId, classes: &[DataClass]) -> Ctx {
        self.cx(Principal::new(user, Role::Admin, PrincipalKind::Session)
            .with_auth_time(self.clock.now())
            .with_data_classes(classes.iter().copied().collect()))
    }

    pub fn member(&self) -> Ctx {
        self.cx(Principal::new(MEMBER, Role::Member, PrincipalKind::Session)
            .with_auth_time(self.clock.now()))
    }

    pub fn guest(&self) -> Ctx {
        self.cx(Principal::new(GUEST, Role::Guest, PrincipalKind::Session))
    }

    /// An agent acting for an admin: refused everywhere.
    pub fn agent(&self) -> Ctx {
        self.cx(Principal::new(ADMIN, Role::Admin, PrincipalKind::Agent))
    }

    /// A personal access token of an admin: no step-up.
    pub fn pat(&self) -> Ctx {
        self.cx(Principal::new(ADMIN, Role::Admin, PrincipalKind::Pat))
    }

    pub fn system(&self) -> Ctx {
        self.privacy.system_cx()
    }

    /// Runs the workers until nothing is left, advancing the manual clock through snoozes.
    pub async fn drain(&self) -> DrainReport {
        drain_until_idle(
            &self.jobs,
            &self.db,
            DrainOptions::new().with_clock(self.clock.clone()),
        )
        .await
        .unwrap()
    }

    /// Runs the workers only for jobs that are due now (the clock does not move).
    pub async fn drain_now(&self) -> DrainReport {
        drain_until_idle(&self.jobs, &self.db, DrainOptions::new())
            .await
            .unwrap()
    }

    pub async fn jobs_of(&self, kind: &str) -> Vec<wrapt_jobs::JobRow> {
        jobs_of_kind(&self.jobs, &self.db, kind).await.unwrap()
    }

    pub async fn unique_keys(&self, kind: &str) -> Vec<String> {
        let mut keys: Vec<String> = self
            .jobs_of(kind)
            .await
            .into_iter()
            .filter_map(|j| j.unique_key)
            .collect();
        keys.sort();
        keys
    }

    /// An access/erasure intake with a fictional person.
    pub fn intake(&self, request_type: RequestType) -> Intake {
        let mut ids = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
        ids.emails = vec!["Rowan.Vale@wrapt.example".to_owned()];
        ids.names = vec!["Rowan Vale".to_owned()];
        ids.handles = vec!["@rowan".to_owned()];
        Intake {
            request_type,
            subject_kind: SubjectKind::ExternalPerson,
            identifiers: ids,
            erase_mode: (request_type == RequestType::Erasure).then_some(EraseMode::Delete),
            source: RequestSource::Admin,
            received_at: None,
            notes: Some("Asked by email".to_owned()),
        }
    }

    pub async fn open(&self, request_type: RequestType) -> Request {
        self.privacy
            .intake(&self.admin(), self.intake(request_type))
            .await
            .unwrap()
    }

    /// Intake and verify.
    pub async fn verified(&self, request_type: RequestType) -> Request {
        let r = self.open(request_type).await;
        self.privacy.verify(&self.admin(), r.id).await.unwrap()
    }

    pub async fn status(&self, id: Uuid) -> String {
        sqlx::query_scalar("SELECT status FROM privacy.request WHERE id = $1")
            .bind(id)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn task_status(&self, id: Uuid, module: &str) -> String {
        sqlx::query_scalar(
            "SELECT status FROM privacy.request_task WHERE request_id = $1 AND module = $2",
        )
        .bind(id)
        .bind(module)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn task_report(&self, id: Uuid, module: &str) -> serde_json::Value {
        sqlx::query_scalar(
            "SELECT report FROM privacy.request_task WHERE request_id = $1 AND module = $2",
        )
        .bind(id)
        .bind(module)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn audit_actions(&self, like: &str) -> Vec<(String, String)> {
        sqlx::query("SELECT category, action FROM audit.entry WHERE action LIKE $1 ORDER BY occurred_at, id")
            .bind(like)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
            .into_iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect()
    }

    pub async fn events_of(&self, event_type: &str) -> Vec<serde_json::Value> {
        sqlx::query_scalar("SELECT payload FROM events.outbox WHERE type = $1 ORDER BY id")
            .bind(event_type)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    /// Registers a graph entity of the fictional tasks module.
    pub async fn entity(&self) -> (Uuid, Ref) {
        let id = Uuid::now_v7();
        let cx = Ctx::system("test", self.clock.clone());
        let mut tx = Tx::begin(&self.db, FX, &cx).await.unwrap();
        let key = self
            .graph
            .register_entity(
                &mut tx,
                NewEntity {
                    id,
                    prefix: WG,
                    title: "A fictional task".to_owned(),
                    chip_state: None,
                    acl: Acl::org(),
                },
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        (
            id,
            Ref::Key(KeyRef {
                key,
                child: None,
                anchor: None,
            }),
        )
    }
}

#[allow(non_snake_case)]
fn JobsBuilder_new(clock: &Arc<ManualClock>) -> JobsBuilder {
    Jobs::builder(clock.clone())
}

async fn create_sequences(test: &TestDb) {
    use sqlx::{AssertSqlSafe, Executor};
    let mut conn = test.admin().acquire().await.unwrap();
    let statements = [
        "BEGIN".to_owned(),
        "SET LOCAL ROLE harness_migrator".to_owned(),
        keyseq::create_sequence_sql(WG),
        keyseq::grant_usage_sql(WG, "harness_fx_widgets").unwrap(),
        "COMMIT".to_owned(),
    ];
    for s in statements {
        (&mut *conn).execute(AssertSqlSafe(s)).await.unwrap();
    }
}

async fn seed_users(test: &TestDb, clock: Arc<dyn Clock>) {
    let identity = Identity::new(
        IdentityDeps {
            db: test.db().clone(),
            clock,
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
    let users = [
        (ADMIN, "admin", Role::Admin),
        (ADMIN2, "admin2", Role::Admin),
        (MEMBER, "member", Role::Member),
        (GUEST, "guest", Role::Guest),
    ];
    let emails: Vec<String> = users
        .iter()
        .map(|u| format!("{}@wrapt.example", u.1))
        .collect();
    let handles: Vec<String> = users.iter().map(|u| format!("@{}", u.1)).collect();
    let names: Vec<String> = users.iter().map(|u| format!("Fictional {}", u.1)).collect();
    let seeds: Vec<SeedUser<'_>> = users
        .iter()
        .enumerate()
        .map(|(i, u)| SeedUser {
            id: u.0,
            email: &emails[i],
            handle: &handles[i],
            display_name: &names[i],
            role: u.2,
        })
        .collect();
    identity.seed_users(&seeds).await.unwrap();
}
