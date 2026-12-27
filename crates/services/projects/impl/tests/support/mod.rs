//! A world for the registry's tests: a migrated database, identity with fictional users, the
//! settings service with `projects.isolation`, the event registry with the eviction consumer and
//! the registry itself. Everything is fictional.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};

use async_trait::async_trait;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_core::time::{Clock, ManualClock};
use wrapt_db::Db;
use wrapt_events::Events;
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_projects::{
    PrincipalCache, Projects, ProjectsConfig, ProjectsDeps, eviction_consumer, module_events,
    setting_specs,
};
use wrapt_projects_api::{
    CurrencyGuard, CurrencyGuards, GuardReason, ModuleAdoption, PlatformReadiness, ProjectId,
};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::{TestDb, ctx_for, manual_clock};

pub const MAYA: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0001));
pub const TOM: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0002));
pub const ZOE: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0003));
pub const IVY: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0004));

pub const SWITCHABLE: &[&str] = &["tasks", "notes", "crm", "campaigns"];
pub const MODULES: &[&str] = &["tasks", "notes", "crm", "campaigns", "shell"];

/// Counts evictions.
#[derive(Default)]
pub struct CountingCache {
    pub users: std::sync::Mutex<Vec<UserId>>,
    pub all: AtomicUsize,
}

impl PrincipalCache for CountingCache {
    fn evict_user(&self, user: UserId) {
        self.users.lock().unwrap().push(user);
    }
    fn evict_all(&self) {
        self.all.fetch_add(1, Ordering::SeqCst);
    }
}

pub struct FakeAdoption {
    pub name: &'static str,
    pub adopted: AtomicBool,
    pub unscoped: AtomicI64,
}

impl FakeAdoption {
    pub fn new(name: &'static str, adopted: bool) -> Arc<Self> {
        Arc::new(Self {
            name,
            adopted: AtomicBool::new(adopted),
            unscoped: AtomicI64::new(0),
        })
    }
}

#[async_trait]
impl ModuleAdoption for FakeAdoption {
    fn module(&self) -> &str {
        self.name
    }
    async fn project_adopted(&self) -> Result<bool, String> {
        Ok(self.adopted.load(Ordering::SeqCst))
    }
    async fn count_unscoped(&self) -> Result<i64, String> {
        Ok(self.unscoped.load(Ordering::SeqCst))
    }
}

pub struct Platform(pub std::sync::Mutex<Vec<String>>);

#[async_trait]
impl PlatformReadiness for Platform {
    async fn not_ready(&self) -> Result<Vec<String>, String> {
        Ok(self.0.lock().unwrap().clone())
    }
}

pub struct FakeGuard {
    pub name: &'static str,
    pub blocks: AtomicBool,
}

#[async_trait]
impl CurrencyGuard for FakeGuard {
    fn module(&self) -> &str {
        self.name
    }
    async fn blocks_change(&self, _project: Uuid) -> Result<Option<GuardReason>, String> {
        Ok(self.blocks.load(Ordering::SeqCst).then(|| GuardReason {
            module: self.name.to_owned(),
            detail: "3 priced deals".to_owned(),
        }))
    }
}

/// What [`World::two_projects`] created.
#[derive(Debug, Clone, Copy)]
pub struct TwoProjects {
    pub alpha: ProjectId,
    pub beta: ProjectId,
    /// Zoe: a member of Alpha only.
    pub alpha_member: UserId,
    /// Tom: a member of Beta only.
    pub beta_member: UserId,
    /// Sam: a member of both.
    pub both_member: UserId,
    /// Maya: the workspace admin; she created both, so she is their project admin too.
    pub workspace_admin: UserId,
    /// Ivy: a workspace guest, a member of Alpha.
    pub guest: UserId,
}

pub const SAM: UserId =
    UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0005));

pub struct World {
    pub test: TestDb,
    pub db: Db,
    pub lookup_db: Db,
    pub clock: Arc<ManualClock>,
    pub events: Events,
    pub identity: Identity,
    pub settings: Settings,
    pub cache: Arc<CountingCache>,
    pub guards: CurrencyGuards,
    pub projects: Projects,
}

fn seed(id: UserId, handle: &'static str, name: &'static str, role: Role) -> SeedUser<'static> {
    let email: &'static str = Box::leak(format!("{handle}@wrapt.example").into_boxed_str());
    let h: &'static str = Box::leak(format!("@{handle}").into_boxed_str());
    SeedUser {
        id,
        email,
        handle: h,
        display_name: name,
        role,
    }
}

impl World {
    pub async fn new() -> Self {
        Self::with(&["amounts"], true).await
    }

    /// `required_guards`: the modules that must register a currency guard; `seed_users`: whether
    /// the four users exist (seeded before the provider is registered, so no membership yet).
    pub async fn with(required_guards: &[&str], seed_users: bool) -> Self {
        let test = TestDb::new().await.unwrap();
        sqlx::raw_sql(
            "GRANT USAGE ON SCHEMA events TO harness_projects, harness_settings; \
             GRANT USAGE ON SCHEMA audit TO harness_projects, harness_settings; \
             GRANT INSERT ON events.outbox TO harness_projects, harness_settings; \
             GRANT INSERT ON audit.entry TO harness_projects, harness_settings",
        )
        .execute(test.admin())
        .await
        .unwrap();
        let db = test.db().clone();
        // The registry's own lookup pool, on the same database and role.
        let lookup_db = wrapt_db::Db::from_pool(
            wrapt_db::Db::pool_options(2, std::time::Duration::from_secs(2))
                .connect_lazy_with((*db.pool().connect_options()).clone()),
            db.statement_timeout(),
        );
        let clock = manual_clock();
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let cache = Arc::new(CountingCache::default());
        let events = Events::builder()
            .module(module_events())
            .consumer(eviction_consumer(cache.clone()))
            .build()
            .unwrap();
        let identity = Identity::new(
            IdentityDeps {
                db: db.clone(),
                clock: dyn_clock.clone(),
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
        if seed_users {
            identity
                .seed_users(&[
                    seed(MAYA, "maya", "Maya Lind", Role::Admin),
                    seed(TOM, "tom", "Tom Becker", Role::Member),
                    seed(ZOE, "zoe", "Zoe Hart", Role::Member),
                    seed(IVY, "ivy", "Ivy Moss", Role::Guest),
                ])
                .await
                .unwrap();
        }
        let settings = Settings::new(
            db.clone(),
            dyn_clock.clone(),
            SettingsRegistry::build(setting_specs()).unwrap(),
            SettingsConfig::default(),
        );
        let guards = CurrencyGuards::requiring(required_guards.iter().copied());
        let projects = Projects::new(
            ProjectsDeps {
                db: db.clone(),
                lookup_db: lookup_db.clone(),
                clock: dyn_clock,
                events: events.clone(),
                settings: settings.clone(),
                cache: cache.clone(),
                guards: guards.clone(),
            },
            ProjectsConfig {
                modules: MODULES.iter().map(|s| (*s).to_owned()).collect(),
                switchable: SWITCHABLE.iter().map(|s| (*s).to_owned()).collect(),
            },
        );
        projects.set_workspace_roles(Arc::new(wrapt_projects::IdentityUsers::new(
            identity.clone(),
            clock.clone(),
        )));
        Self {
            test,
            db,
            lookup_db,
            clock,
            events,
            identity,
            settings,
            cache,
            guards,
            projects,
        }
    }

    pub fn cx(&self, user: UserId, role: Role) -> Ctx {
        let p = Principal::new(user, role, PrincipalKind::Session).with_auth_time(self.clock_now());
        ctx_for(p, self.clock.clone())
    }

    fn clock_now(&self) -> wrapt_core::Timestamp {
        use wrapt_core::time::Clock as _;
        self.clock.now()
    }

    pub fn admin(&self) -> Ctx {
        self.cx(MAYA, Role::Admin)
    }
    pub fn member(&self) -> Ctx {
        self.cx(TOM, Role::Member)
    }
    pub fn agent(&self) -> Ctx {
        let p = Principal::new(MAYA, Role::Admin, PrincipalKind::Agent);
        ctx_for(p, self.clock.clone())
    }
    pub fn system(&self) -> Ctx {
        Ctx::system("test", self.clock.clone())
    }

    pub async fn project_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM projects.project")
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    pub async fn event_types(&self) -> Vec<String> {
        sqlx::query("SELECT type FROM events.outbox ORDER BY id")
            .fetch_all(self.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<String, _>("type"))
            .collect()
    }

    pub async fn audit_actions(&self) -> Vec<String> {
        sqlx::query("SELECT action FROM audit.entry WHERE action LIKE 'projects.%' ORDER BY id")
            .fetch_all(self.test.admin())
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<String, _>("action"))
            .collect()
    }

    pub async fn audit_details(&self, action: &str) -> serde_json::Value {
        sqlx::query_scalar(
            "SELECT details FROM audit.entry WHERE action = $1 ORDER BY id DESC LIMIT 1",
        )
        .bind(action)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    pub async fn member_role(&self, project: ProjectId, user: UserId) -> Option<String> {
        sqlx::query_scalar(
            "SELECT role FROM projects.member WHERE project_id = $1 AND user_id = $2",
        )
        .bind(project.as_uuid())
        .bind(user.as_uuid())
        .fetch_optional(self.test.admin())
        .await
        .unwrap()
    }

    /// Turns isolation on without the gate (a test of the state after activation).
    pub async fn force_isolation(&self) {
        use wrapt_settings::GuardedWrite;
        let token = GuardedWrite::for_key("projects.isolation").unwrap();
        self.settings
            .write_guarded(&self.admin(), token, serde_json::json!(true))
            .await
            .unwrap();
    }

    /// Two projects, "Alpha" and "Beta" (isolation forced on so the second can exist), a member
    /// of each, one of both, the workspace admin and a guest (a member of Alpha). Needs the four
    /// users of [`World::new`]; seeds Sam as the member of both. Built through the registry's own
    /// service and identity's API, so it follows the contract (the testkit cannot reach the
    /// `projects` schema, ADR-0002).
    pub async fn two_projects(&self) -> TwoProjects {
        use wrapt_projects_api::{NewProject, ProjectRole, ProjectsService};
        self.identity
            .seed_users(&[seed(SAM, "sam", "Sam Ford", Role::Member)])
            .await
            .unwrap();
        self.force_isolation().await;
        let mut ids = Vec::new();
        for (slug, name) in [("alpha", "Alpha"), ("beta", "Beta")] {
            let p = self
                .projects
                .create(
                    &self.admin(),
                    NewProject {
                        slug: slug.to_owned(),
                        name: name.to_owned(),
                        description: String::new(),
                        currency: None,
                    },
                )
                .await
                .unwrap();
            ids.push(p.id);
        }
        let (alpha, beta) = (ids[0], ids[1]);
        for (project, user) in [
            (alpha, ZOE),
            (beta, TOM),
            (alpha, SAM),
            (beta, SAM),
            (alpha, IVY),
        ] {
            self.projects
                .add_member(&self.admin(), project, user, ProjectRole::Member)
                .await
                .unwrap();
        }
        TwoProjects {
            alpha,
            beta,
            alpha_member: ZOE,
            beta_member: TOM,
            both_member: SAM,
            workspace_admin: MAYA,
            guest: IVY,
        }
    }

    /// Registers every module as adopted and the platform as done.
    pub fn all_ready(&self) {
        for m in MODULES {
            self.projects.register_adoption(FakeAdoption::new(m, true));
        }
        self.projects
            .set_platform_readiness(Arc::new(Platform(std::sync::Mutex::new(vec![]))));
    }
}
