//! Shared helpers: a migrated database with the module wired as the composition root wires it,
//! fictional callers and direct database setup. Everything uses fictional values.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod collab;
pub mod directory;
pub mod pages;
pub mod proj;
pub mod share;

use std::sync::Arc;

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role};
use wrapt_core::refs::Ref;
use wrapt_core::time::{Clock, ManualClock};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_notes::NotesDeps;
use wrapt_notes_api::NotesService;
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::TestDb;

/// A files eraser that records the owners it was asked to erase and can be told to fail.
#[derive(Default)]
pub struct FakeEraser {
    pub calls: std::sync::Mutex<Vec<Uuid>>,
    pub fail: std::sync::atomic::AtomicBool,
    /// SQL to run on the pool after a successful erase, to break the following step on purpose.
    pub after_sql: std::sync::Mutex<Option<(sqlx::PgPool, String)>>,
    /// How many store deletions each erase reports as unfinished.
    pub pending: std::sync::atomic::AtomicU64,
    /// Runs while an erase is in flight (after the call is recorded, before it returns), so a
    /// test can look at or act on the database from outside the purge.
    pub hook: std::sync::Mutex<Option<EraseHook>>,
}

/// The closure of [`FakeEraser::hook`]: gets the owners being erased.
pub type EraseHook =
    Arc<dyn Fn(Vec<Uuid>) -> futures_core::future::BoxFuture<'static, ()> + Send + Sync>;

impl FakeEraser {
    pub fn erased(&self) -> Vec<Uuid> {
        self.calls.lock().unwrap().clone()
    }
}

impl wrapt_notes::FilesEraser for FakeEraser {
    fn erase_owners<'a>(
        &'a self,
        owner_ids: &'a [Uuid],
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<wrapt_notes::FilesErasure, wrapt_notes::FilesEraseError>,
    > {
        Box::pin(async move {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(wrapt_notes::FilesEraseError("the store is down".to_owned()));
            }
            self.calls.lock().unwrap().extend_from_slice(owner_ids);
            let hook = self.hook.lock().unwrap().clone();
            if let Some(hook) = hook {
                hook(owner_ids.to_vec()).await;
            }
            let after = self.after_sql.lock().unwrap().clone();
            if let Some((pool, sql)) = after {
                sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
                    .execute(&pool)
                    .await
                    .unwrap();
            }
            Ok(wrapt_notes::FilesErasure {
                erased: owner_ids.len() as u64,
                pending: self.pending.load(std::sync::atomic::Ordering::SeqCst),
                ..wrapt_notes::FilesErasure::default()
            })
        })
    }
}

/// A plugin probe the tests flip: Notes is enabled until told otherwise, every other module is.
pub struct FakeProbe {
    notes: std::sync::atomic::AtomicBool,
}

impl FakeProbe {
    pub fn on() -> Arc<Self> {
        Arc::new(Self {
            notes: std::sync::atomic::AtomicBool::new(true),
        })
    }

    /// Whether Notes counts as enabled.
    pub fn set(&self, enabled: bool) {
        self.notes
            .store(enabled, std::sync::atomic::Ordering::SeqCst);
    }
}

impl wrapt_plugins_api::ModuleProbe for FakeProbe {
    fn enabled(&self, module_id: &str) -> bool {
        module_id != "notes" || self.notes.load(std::sync::atomic::Ordering::SeqCst)
    }
}

/// How many fictional users are seeded: `user(1)` to `user(SEEDED)`.
pub const SEEDED: u128 = 9;

/// The seeded user who is an organisation admin.
pub const ADMIN: u128 = 1;
/// The seeded guest.
pub const GUEST: u128 = 7;

/// A fictional user's id, stable per number.
pub fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(
        0x0192_0000_0000_7000_8000_0000_0000_0000 + n,
    ))
}

/// The role seeded for `user(n)`: 1 is an admin, 7 a guest, the rest members.
pub fn role_of(n: u128) -> Role {
    match n {
        ADMIN => Role::Admin,
        GUEST => Role::Guest,
        _ => Role::Member,
    }
}

/// A session principal with the seeded role and no membership sets.
pub fn session(n: u128) -> Principal {
    Principal::new(user(n), role_of(n), PrincipalKind::Session)
}

/// An agent acting for `user(n)`.
pub fn agent(n: u128) -> (Actor, Principal) {
    let info = AgentInfo {
        kind: AgentKind::Thread,
        reference: "TH-1".parse::<Ref>().unwrap(),
        grant_id: GrantId::new(),
        provider: "claude_code".to_owned(),
    };
    let principal =
        Principal::new(user(n), role_of(n), PrincipalKind::Agent).with_agent(AgentScope::new(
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

/// An agent acting for `user(n)` as run `source` (such as `TH-2`) with the write policy `mode`
/// for every scope and the given `scopes` (`None`: the user's full rights).
pub fn agent_as(
    n: u128,
    source: &str,
    mode: wrapt_core::principal::PolicyMode,
    scopes: Option<&[&str]>,
) -> (Actor, Principal) {
    use wrapt_core::principal::{PolicyKey, WritePolicies};
    let info = AgentInfo {
        kind: AgentKind::Thread,
        reference: source.parse::<Ref>().unwrap(),
        grant_id: GrantId::new(),
        provider: "claude_code".to_owned(),
    };
    let mut principal = Principal::new(user(n), role_of(n), PrincipalKind::Agent).with_agent(
        AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(WritePolicies::new().with(PolicyKey::Any, mode)),
    );
    if let Some(scopes) = scopes {
        principal.scopes = Some(scopes.iter().map(|s| s.parse().unwrap()).collect());
    }
    (
        Actor::Agent {
            user_id: user(n),
            agent: info,
        },
        principal,
    )
}

/// A gate that records the drafts it is asked about and answers what it was told to.
#[derive(Default)]
pub struct FakeGate {
    pub drafts: std::sync::Mutex<Vec<wrapt_shell_api::ProposalDraft>>,
    pub answer:
        std::sync::Mutex<Option<Result<wrapt_shell_api::GateOutcome, wrapt_shell_api::ShellError>>>,
}

#[async_trait::async_trait]
impl wrapt_notes::EditGate for FakeGate {
    async fn gate(
        &self,
        _cx: &Ctx,
        draft: wrapt_shell_api::ProposalDraft,
    ) -> Result<wrapt_shell_api::GateOutcome, wrapt_shell_api::ShellError> {
        self.drafts.lock().unwrap().push(draft);
        self.answer.lock().unwrap().clone().unwrap_or_else(|| {
            Ok(wrapt_shell_api::GateOutcome::Proposed(
                "PC-1".parse().unwrap(),
            ))
        })
    }
}

/// The module wired as the composition root wires it, on its own database.
pub struct Fx {
    pub test: TestDb,
    pub graph: Graph,
    pub events: Events,
    pub clock: Arc<ManualClock>,
    pub identity: Identity,
    pub settings: Settings,
    pub deps: NotesDeps,
    pub service: Arc<dyn NotesService>,
    pub eraser: Arc<FakeEraser>,
    /// The job registry the module's kinds are registered in (bound into `deps.jobs`).
    pub jobs: wrapt_jobs::Jobs,
    /// The proposal gate of agent edits that are held back.
    pub gate: Arc<FakeGate>,
    /// The fictional projects directory the service resolves names against.
    pub directory: Arc<directory::TestDirectory>,
    /// The plugin probe `deps.probe` asks (Notes enabled by default).
    pub probe: Arc<FakeProbe>,
}

impl Fx {
    pub async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        let clock = Arc::new(ManualClock::new("2026-10-24T12:00:00Z".parse().unwrap()));
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: dyn_clock.clone(),
                sink: Arc::new(TracingSink),
                membership: vec![wrapt_notes::membership_provider(test.db().clone())],
            },
            IdentityConfig::new("http://localhost:5173".parse().unwrap()),
            &RuntimeEnv {
                env_name: "development".to_owned(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        seed_users(&identity).await;
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_notes::module_events())
            .build()
            .unwrap();
        let registry = GraphRegistry::builder()
            .module(wrapt_notes::module_graph())
            .build()
            .unwrap();
        let graph = Graph::with_sink(registry, Arc::new(OutboxSink::new(events.clone())));
        graph
            .sync_registry(test.db(), &Ctx::system("notes.tests", dyn_clock.clone()))
            .await
            .unwrap();
        let settings = Settings::new(
            test.db().clone(),
            dyn_clock.clone(),
            SettingsRegistry::build(
                wrapt_notes::settings()
                    .into_iter()
                    .map(|spec| ("notes".into(), spec))
                    // The projects module owns this key; Notes only reads it (ADR-0112).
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
        let eraser = Arc::new(FakeEraser::default());
        let late = wrapt_jobs::LateJobs::new();
        let gate = Arc::new(FakeGate::default());
        let late_gate = wrapt_notes::LateGate::new();
        late_gate.set(gate.clone());
        let directory = Arc::new(directory::TestDirectory::default());
        let probe = FakeProbe::on();
        let deps = NotesDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            events: events.clone(),
            people: Arc::new(identity.clone()),
            settings: settings.clone(),
            clock: dyn_clock,
            authenticator: Arc::new(identity.clone()),
            recheck: wrapt_realtime::handshake::RecheckBus::new(),
            realtime: wrapt_realtime::RealtimeConfig::default(),
            files_eraser: eraser.clone(),
            jobs: late.clone(),
            gate: late_gate,
            directory: directory.clone(),
            probe: probe.clone(),
        };
        let mut builder = wrapt_jobs::Jobs::builder(clock.clone());
        for (spec, handler) in [
            wrapt_notes::project_job(deps.clone()),
            wrapt_notes::housekeeping_job(deps.clone()),
            wrapt_notes::compact_job(deps.clock.clone()),
            wrapt_notes::child_block_job(deps.clone()),
            wrapt_notes::project_backfill_job(&deps),
        ] {
            builder = builder.job_kind(spec, handler);
        }
        let jobs = builder.build().unwrap();
        jobs.sync(
            test.db(),
            &Ctx::system("notes.tests.jobs", deps.clock.clone()),
            wrapt_jobs::Generation(1),
        )
        .await
        .unwrap();
        late.bind(&jobs);
        let service = wrapt_notes::service(deps.clone());
        Self {
            test,
            graph,
            events,
            clock,
            identity,
            settings,
            deps,
            service,
            eraser,
            jobs,
            gate,
            directory,
            probe,
        }
    }

    /// A context for `principal`, acting as the person, on the fixture's clock.
    pub fn cx(&self, principal: Principal) -> Ctx {
        let clock: Arc<dyn Clock> = self.clock.clone();
        let actor = Actor::User {
            user_id: principal.user_id,
        };
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// A context for `user(n)` with the principal identity builds now: the seeded role plus the
    /// membership sets the Notes provider reports.
    pub async fn cx_of(&self, n: u128) -> Ctx {
        let principal = self
            .identity
            .principal_for(user(n), PrincipalKind::Session)
            .await
            .unwrap()
            .expect("a seeded user");
        self.cx(principal)
    }

    /// A context for the agent of [`agent`].
    pub fn agent_cx(&self, n: u128) -> Ctx {
        let (actor, principal) = agent(n);
        let clock: Arc<dyn Clock> = self.clock.clone();
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// A context for the agent of [`agent`] whose grant is limited to the Notes pages `ids`
    /// (ADR-0009 `resource_limit`).
    pub fn agent_cx_limited(&self, n: u128, ids: &[(Uuid, &str)]) -> Ctx {
        use wrapt_core::agent::{LimitedEntity, ResourceLimit};
        let (actor, mut principal) = agent(n);
        let limit = ResourceLimit::new(ids.iter().map(|(id, key)| LimitedEntity {
            module: "notes".to_owned(),
            id: *id,
            reference: key.parse::<Ref>().unwrap(),
        }));
        let scope = principal.agent.take().unwrap().with_resource_limit(limit);
        principal.agent = Some(scope);
        let clock: Arc<dyn Clock> = self.clock.clone();
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// A context for the agent of [`agent_as`].
    pub fn agent_cx_as(
        &self,
        n: u128,
        source: &str,
        mode: wrapt_core::principal::PolicyMode,
        scopes: Option<&[&str]>,
    ) -> Ctx {
        let (actor, principal) = agent_as(n, source, mode, scopes);
        let clock: Arc<dyn Clock> = self.clock.clone();
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// As [`Fx::agent_cx_as`], from the principal identity builds for `user(n)` now (with the
    /// membership sets of restricted spaces) instead of a bare one.
    pub async fn agent_cx_resolved(
        &self,
        n: u128,
        source: &str,
        mode: wrapt_core::principal::PolicyMode,
    ) -> Ctx {
        let (actor, bare) = agent_as(n, source, mode, None);
        let mut principal = self.cx_of(n).await.principal().clone();
        principal.kind = PrincipalKind::Agent;
        principal.agent = bare.agent;
        let clock: Arc<dyn Clock> = self.clock.clone();
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// Turns the `notes.enabled` gate on or off for everyone and reloads the settings.
    pub async fn gate(&self, on: bool) {
        let value = serde_json::json!({"all": on, "groups": [], "users": [], "percentage": 0});
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
             VALUES ('notes.enabled', $1, 1, $2, $3)
             ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
                version = settings.value.version + 1",
        )
        .bind(value)
        .bind(serde_json::json!({"type": "user", "user_id": user(ADMIN)}))
        .bind(self.clock.now())
        .execute(self.test.admin())
        .await
        .unwrap();
        self.settings.load().await.unwrap();
    }

    /// Inserts a page row directly (the page groups have no service yet): the space is no
    /// longer empty.
    pub async fn raw_note(&self, space: Uuid, number: i64) -> Uuid {
        let id = Uuid::now_v7();
        let via = serde_json::to_value(Actor::User {
            user_id: user(ADMIN),
        })
        .unwrap();
        sqlx::query(
            "INSERT INTO notes.note (id, number, space_id, rank, title, owner_id, created_at,
                created_by, created_via, updated_at, updated_by, updated_via)
             VALUES ($1, $2, $3, 'a0', 'Fictional page', $4, now(), $4, $5, now(), $4, $5)",
        )
        .bind(id)
        .bind(number)
        .bind(space)
        .bind(user(ADMIN).as_uuid())
        .bind(via)
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }

    /// A page row in a fresh workspace space, for the collaboration tests (Group D replaces this
    /// helper with the page service).
    pub async fn page(&self) -> Uuid {
        static NEXT: std::sync::atomic::AtomicI64 = std::sync::atomic::AtomicI64::new(1000);
        let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let cx = self.cx_of(ADMIN).await;
        let space = self
            .service
            .create_space(
                &cx,
                wrapt_notes_api::CreateSpace {
                    name: format!("Collab space {number}"),
                    icon: None,
                    kind: wrapt_notes_api::SpaceKind::Workspace,
                    default_role: None,
                    default_agent_policy: None,
                    project: None,
                },
            )
            .await
            .unwrap();
        self.raw_note(space.id.as_uuid(), number).await
    }

    /// The `events.outbox` rows of `event_type`, oldest first.
    pub async fn events_of(&self, event_type: &str) -> Vec<serde_json::Value> {
        let rows: Vec<(serde_json::Value,)> = sqlx::query_as(
            "SELECT to_jsonb(o) FROM events.outbox o WHERE o.type = $1 ORDER BY o.occurred_at, o.id",
        )
        .bind(event_type)
        .fetch_all(self.test.admin())
        .await
        .unwrap();
        rows.into_iter().map(|(v,)| v).collect()
    }
}

async fn seed_users(identity: &Identity) {
    let ns: Vec<u128> = (1..=SEEDED).collect();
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
            role: role_of(*n),
        })
        .collect();
    identity.seed_users(&seeds).await.unwrap();
}
