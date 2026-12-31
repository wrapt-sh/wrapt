//! Shared helpers: a migrated database with the module wired as the composition root wires it,
//! fictional callers and direct database setup. Everything uses fictional values.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use uuid::Uuid;
use wrapt_boards::{BoardsDeps, MemDocs};
use wrapt_boards_api::{BoardRecord, BoardsService, CreateBoard};
use wrapt_core::Ctx;
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{AgentScope, Principal, PrincipalKind, Role};
use wrapt_core::refs::Ref;
use wrapt_core::time::{Clock, ManualClock};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, OutboxSink};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::TestDb;

pub mod projects;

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

/// An agent acting for `user(n)` whose grant applies writes directly (policy `direct` for every
/// scope).
pub fn agent(n: u128) -> (Actor, Principal) {
    use wrapt_core::principal::{PolicyKey, PolicyMode, WritePolicies};
    let (actor, mut principal) = agent_default(n);
    let scope = principal
        .agent
        .take()
        .unwrap()
        .with_policies(WritePolicies::new().with(PolicyKey::Any, PolicyMode::Direct));
    principal.agent = Some(scope);
    (actor, principal)
}

/// An agent acting for `user(n)` with no write policy: ADR-0012's default is review.
pub fn agent_default(n: u128) -> (Actor, Principal) {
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

/// An agent acting for `user(n)` as `source` (`TH-7`), with the write policy `mode` for every
/// scope and, when given, only the token scopes `scopes`.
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
impl wrapt_boards::EditGate for FakeGate {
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
    pub docs: Arc<MemDocs>,
    pub deps: BoardsDeps,
    pub service: Arc<dyn BoardsService>,
    /// The job registry the module's kinds are registered in.
    pub jobs: wrapt_jobs::Jobs,
    /// The registry in memory (project lookups and the owners' projects views).
    pub projects: Arc<projects::FakeProjects>,
}

impl Fx {
    pub async fn new() -> Self {
        let test = TestDb::new().await.unwrap();
        let clock = Arc::new(ManualClock::new("2026-11-02T12:00:00Z".parse().unwrap()));
        let dyn_clock: Arc<dyn Clock> = clock.clone();
        let identity = Identity::new(
            IdentityDeps {
                db: test.db().clone(),
                clock: dyn_clock.clone(),
                sink: Arc::new(TracingSink),
                membership: vec![],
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
        let projects = projects::FakeProjects::new();
        identity.set_projects_provider(projects.clone());
        let events = Events::builder()
            .module(wrapt_graph::events::module_events())
            .module(wrapt_boards::module_events())
            .build()
            .unwrap();
        let registry = GraphRegistry::builder()
            .module(wrapt_boards::module_graph())
            .build()
            .unwrap();
        let graph = Graph::with_sink(registry, Arc::new(OutboxSink::new(events.clone())));
        graph
            .sync_registry(test.db(), &Ctx::system("boards.tests", dyn_clock.clone()))
            .await
            .unwrap();
        let settings = Settings::new(
            test.db().clone(),
            dyn_clock.clone(),
            SettingsRegistry::build(
                wrapt_boards::settings()
                    .into_iter()
                    .map(|spec| ("boards".into(), spec))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let docs = Arc::new(MemDocs::new());
        let deps = BoardsDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            events: events.clone(),
            people: Arc::new(identity.clone()),
            settings: settings.clone(),
            clock: dyn_clock,
            docs: docs.clone(),
            files_eraser: Arc::new(wrapt_boards::NoFiles),
            gate: wrapt_boards::LateGate::new(),
            comments: wrapt_boards::LateComments::new(),
            directory: projects.clone(),
        };
        let mut builder = wrapt_jobs::Jobs::builder(clock.clone());
        for (spec, handler) in [
            wrapt_boards::housekeeping_job(deps.clone()),
            wrapt_boards::autoversion_job(deps.clone()),
            wrapt_boards::project_job(deps.clone()),
        ] {
            builder = builder.job_kind(spec, handler);
        }
        let jobs = builder.build().unwrap();
        jobs.sync(
            test.db(),
            &Ctx::system("boards.tests.jobs", deps.clock.clone()),
            wrapt_jobs::Generation(1),
        )
        .await
        .unwrap();
        let service = wrapt_boards::service(deps.clone());
        Self {
            test,
            graph,
            events,
            clock,
            identity,
            settings,
            docs,
            deps,
            service,
            jobs,
            projects,
        }
    }

    /// A platform project in the fake registry and in `projects.project` (the foreign keys of
    /// `boards.board.project_id` and `boards.folder.project_id` are real); returns its id. Its
    /// slug is `name` lower-cased.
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

    /// A context for `principal`, acting as the person, on the fixture's clock.
    pub fn cx(&self, principal: Principal) -> Ctx {
        let clock: Arc<dyn Clock> = self.clock.clone();
        let actor = Actor::User {
            user_id: principal.user_id,
        };
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// A context for `user(n)` with the principal identity builds now.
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

    /// A context for the agent `source` of `user(n)` with the write policy `mode`.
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

    /// A context for the agent of [`agent`] whose grant is limited to the boards `ids`
    /// (ADR-0009 `resource_limit`).
    pub fn agent_cx_limited(&self, n: u128, ids: &[(Uuid, &str)]) -> Ctx {
        use wrapt_core::agent::{LimitedEntity, ResourceLimit};
        let (actor, mut principal) = agent(n);
        let limit = ResourceLimit::new(ids.iter().map(|(id, key)| LimitedEntity {
            module: "boards".to_owned(),
            id: *id,
            reference: key.parse::<Ref>().unwrap(),
        }));
        let scope = principal.agent.take().unwrap().with_resource_limit(limit);
        principal.agent = Some(scope);
        let clock: Arc<dyn Clock> = self.clock.clone();
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// A context for an agent with the default write policy (review).
    pub fn agent_cx_review(&self, n: u128) -> Ctx {
        let (actor, principal) = agent_default(n);
        let clock: Arc<dyn Clock> = self.clock.clone();
        Ctx::builder(actor, principal, clock).build().unwrap()
    }

    /// A context for a token of `user(n)` limited to `scopes`.
    pub fn pat_cx(&self, n: u128, scopes: &[&str]) -> Ctx {
        let principal = Principal::new(user(n), role_of(n), PrincipalKind::Pat)
            .with_scopes(scopes.iter().map(|s| s.parse().unwrap()).collect());
        self.cx(principal)
    }

    /// Creates a board as `user(n)`.
    pub async fn board(&self, n: u128, title: &str) -> BoardRecord {
        let cx = self.cx_of(n).await;
        self.service
            .create(
                &cx,
                CreateBoard {
                    title: Some(title.to_owned()),
                    ..CreateBoard::default()
                },
            )
            .await
            .unwrap()
    }

    /// Turns the `boards.enabled` gate on or off for everyone and reloads the settings.
    pub async fn gate(&self, on: bool) {
        let value = serde_json::json!({"all": on, "groups": [], "users": [], "percentage": 0});
        sqlx::query(
            "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
             VALUES ('boards.enabled', $1, 1, $2, $3)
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

    /// The graph entity of a board: (state, visibility, acl_principals sorted, data_class).
    pub async fn entity(&self, board: Uuid) -> (String, String, Vec<Uuid>, Option<String>) {
        sqlx::query_as(
            "SELECT state, visibility, acl_principals, data_class FROM graph.entity WHERE id = $1",
        )
        .bind(board)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// The board row's ACL: (visibility, acl_principals, data_class).
    pub async fn row_acl(&self, board: Uuid) -> (String, Vec<Uuid>, Option<String>) {
        sqlx::query_as(
            "SELECT visibility, acl_principals, data_class FROM boards.board WHERE id = $1",
        )
        .bind(board)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// Asserts that the graph entity mirrors the board row's ACL (ADR-0101 section 1).
    pub async fn assert_mirrored(&self, board: Uuid) {
        let (_, visibility, mut principals, class) = self.entity(board).await;
        principals.sort_unstable();
        let (row_visibility, mut row_principals, row_class) = self.row_acl(board).await;
        row_principals.sort_unstable();
        assert_eq!(visibility, row_visibility);
        assert_eq!(principals, row_principals);
        assert_eq!(class, row_class);
    }

    /// Runs every pending job on the fixture's clock and returns the report.
    pub async fn drain(&self) -> wrapt_testkit::jobs::DrainReport {
        use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};
        drain_until_idle(
            &self.jobs,
            self.test.db(),
            DrainOptions::new().with_clock(self.clock.clone()),
        )
        .await
        .unwrap()
    }

    /// Enqueues `kind` and runs it.
    pub async fn run_job(&self, kind: &str) -> wrapt_testkit::jobs::DrainReport {
        use wrapt_jobs::JobDraft;
        let cx = Ctx::system("boards.tests.jobs", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_boards::SCHEMA, &cx)
            .await
            .unwrap();
        self.jobs
            .enqueue(&mut tx, JobDraft::new(kind, &serde_json::json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        self.drain().await
    }

    /// Runs the job of `kind` through `handler` (a variant of the job the fixture registers) and
    /// returns the report.
    pub async fn run_handler(
        &self,
        spec: wrapt_jobs::JobSpec,
        handler: Arc<dyn wrapt_jobs::JobHandler>,
    ) -> wrapt_testkit::jobs::DrainReport {
        use wrapt_jobs::JobDraft;
        let kind = spec.kind;
        let jobs = wrapt_jobs::Jobs::builder(self.clock.clone())
            .job_kind(spec, handler)
            .build()
            .unwrap();
        let cx = Ctx::system("boards.tests.jobs", self.clock.clone());
        jobs.sync(self.test.db(), &cx, wrapt_jobs::Generation(2))
            .await
            .unwrap();
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_boards::SCHEMA, &cx)
            .await
            .unwrap();
        jobs.enqueue(&mut tx, JobDraft::new(kind, &serde_json::json!({})))
            .await
            .unwrap();
        tx.commit().await.unwrap();
        wrapt_testkit::jobs::drain_until_idle(
            &jobs,
            self.test.db(),
            wrapt_testkit::jobs::DrainOptions::new().with_clock(self.clock.clone()),
        )
        .await
        .unwrap()
    }

    /// Runs `boards.project` for `board` and returns the report.
    pub async fn project(&self, board: Uuid) -> wrapt_testkit::jobs::DrainReport {
        use wrapt_jobs::JobDraft;
        let cx = Ctx::system("boards.tests.jobs", self.clock.clone());
        let mut tx = wrapt_db::Tx::begin(self.test.db(), wrapt_boards::SCHEMA, &cx)
            .await
            .unwrap();
        self.jobs
            .enqueue(
                &mut tx,
                JobDraft::new(
                    wrapt_boards::PROJECT_KIND,
                    &serde_json::json!({"board_id": board}),
                ),
            )
            .await
            .unwrap();
        tx.commit().await.unwrap();
        self.drain().await
    }

    /// The same fixture with `docs` as the document store: the service and the job kinds are
    /// rebuilt over it.
    pub async fn with_docs(mut self, docs: Arc<dyn wrapt_boards::BoardDocs>) -> Self {
        self.deps.docs = docs;
        let mut builder = wrapt_jobs::Jobs::builder(self.clock.clone());
        for (spec, handler) in [
            wrapt_boards::housekeeping_job(self.deps.clone()),
            wrapt_boards::autoversion_job(self.deps.clone()),
            wrapt_boards::project_job(self.deps.clone()),
            wrapt_boards::compact_job(self.deps.clock.clone()),
        ] {
            builder = builder.job_kind(spec, handler);
        }
        self.jobs = builder.build().unwrap();
        self.jobs
            .sync(
                self.test.db(),
                &Ctx::system("boards.tests.jobs", self.deps.clock.clone()),
                wrapt_jobs::Generation(1),
            )
            .await
            .unwrap();
        self.service = wrapt_boards::service(self.deps.clone());
        self
    }

    /// Advances the fixture clock by `n` days.
    pub fn days(&self, n: i64) {
        self.clock.advance(jiff::SignedDuration::from_hours(24 * n));
    }
}

/// A privacy context for the Boards handler, as the privacy service builds it.
pub fn pcx(fx: &Fx, holds: wrapt_privacy_api::LegalHolds) -> wrapt_privacy_api::PrivacyCtx {
    wrapt_privacy_api::PrivacyCtx::system("boards", fx.clock.clone(), holds, None)
}

/// Sweeper cutoffs: each `(rule, days)` expires what is older than that many days.
pub fn cutoffs(
    fx: &Fx,
    holds: wrapt_privacy_api::LegalHolds,
    rules: &[(&str, i64)],
) -> wrapt_privacy_api::Cutoffs {
    let now = fx.clock.now();
    wrapt_privacy_api::Cutoffs {
        now,
        before: rules
            .iter()
            .map(|(rule, days)| {
                (
                    (*rule).to_owned(),
                    wrapt_core::time::Timestamp::from_jiff(
                        now.as_jiff() - jiff::SignedDuration::from_hours(24 * days),
                    ),
                )
            })
            .collect(),
        holds,
    }
}

/// The retention sweep with the registry's defaults: trash 30 days, automatic versions and
/// agent edits 90 days.
pub async fn expire(
    fx: &Fx,
    holds: wrapt_privacy_api::LegalHolds,
) -> wrapt_privacy_api::ExpireReport {
    use wrapt_privacy_api::PrivacyHandler as _;
    wrapt_boards::BoardsPrivacy::new(fx.deps.clone())
        .expire(
            &pcx(fx, holds.clone()),
            &cutoffs(
                fx,
                holds,
                &[
                    ("boards.trash", 30),
                    ("boards.auto_version", 90),
                    ("boards.agent_edit", 90),
                ],
            ),
        )
        .await
        .unwrap()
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

/// The project registry reading through the pool, as the real one does.
pub struct PoolDirectory {
    pub db: wrapt_db::Db,
    pub inner: Arc<dyn wrapt_projects_api::ProjectDirectory>,
}

#[async_trait::async_trait]
impl wrapt_projects_api::ProjectDirectory for PoolDirectory {
    async fn find(
        &self,
        key: &str,
    ) -> Result<Option<wrapt_projects_api::ResolvedProject>, wrapt_projects_api::ProjectsError>
    {
        self.inner.find(key).await
    }

    async fn find_many(
        &self,
        ids: &[Uuid],
    ) -> Result<Vec<wrapt_projects_api::ResolvedProject>, wrapt_projects_api::ProjectsError> {
        let mut conn = self
            .db
            .pool()
            .acquire()
            .await
            .map_err(|_| wrapt_projects_api::ProjectsError::Unavailable)?;
        sqlx::query("SELECT 1")
            .execute(&mut *conn)
            .await
            .map_err(|_| wrapt_projects_api::ProjectsError::Unavailable)?;
        drop(conn);
        self.inner.find_many(ids).await
    }
}

/// The document store reading through the pool, as the collaboration leader does.
pub struct PoolDocs {
    pub db: wrapt_db::Db,
    pub inner: Arc<MemDocs>,
}

impl PoolDocs {
    async fn touch(&self) -> Result<(), wrapt_boards::DocsError> {
        let mut conn = self
            .db
            .pool()
            .acquire()
            .await
            .map_err(|_| wrapt_boards::DocsError::Unavailable)?;
        sqlx::query("SELECT 1")
            .execute(&mut *conn)
            .await
            .map_err(|_| wrapt_boards::DocsError::Unavailable)?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl wrapt_boards::BoardDocs for PoolDocs {
    async fn load_items(
        &self,
        board: Uuid,
    ) -> Result<Vec<wrapt_boards_api::BoardItem>, wrapt_boards::DocsError> {
        self.touch().await?;
        self.inner.load_items(board).await
    }

    async fn decode_state(
        &self,
        state: &[u8],
    ) -> Result<Vec<wrapt_boards_api::BoardItem>, wrapt_boards::DocsError> {
        self.inner.decode_state(state).await
    }

    async fn apply_ops(
        &self,
        board: Uuid,
        ops: Vec<wrapt_boards::ItemOp>,
        actor: &Actor,
    ) -> Result<i64, wrapt_boards::DocsError> {
        self.inner.apply_ops(board, ops, actor).await
    }

    async fn apply_ops_as_caller(
        &self,
        board: Uuid,
        ops: Vec<wrapt_boards::ItemOp>,
        cx: &Ctx,
    ) -> Result<i64, wrapt_boards::DocsError> {
        self.inner.apply_ops_as_caller(board, ops, cx).await
    }

    async fn agent_apply(
        &self,
        board: Uuid,
        call: wrapt_boards::AgentCall,
        cx: &Ctx,
    ) -> Result<wrapt_boards::AgentApplied, wrapt_boards::DocsError> {
        self.inner.agent_apply(board, call, cx).await
    }

    async fn full_state(
        &self,
        board: Uuid,
    ) -> Result<wrapt_boards::DocState, wrapt_boards::DocsError> {
        self.touch().await?;
        self.inner.full_state(board).await
    }
}

/// The files service reading through the pool, as the real one does.
pub struct PoolFiles {
    pub db: wrapt_db::Db,
}

impl wrapt_boards::FilesEraser for PoolFiles {
    fn erase_owners<'a>(
        &'a self,
        _: &'a [Uuid],
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<wrapt_boards::FilesErasure, wrapt_boards::FilesEraseError>,
    > {
        Box::pin(async { Ok(wrapt_boards::FilesErasure::default()) })
    }

    fn retire<'a>(
        &'a self,
        _: Uuid,
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<wrapt_boards::FilesErasure, wrapt_boards::FilesEraseError>,
    > {
        Box::pin(async { Ok(wrapt_boards::FilesErasure::default()) })
    }

    fn is_board_thumbnail<'a>(
        &'a self,
        _: Uuid,
        _: &'a str,
    ) -> futures_core::future::BoxFuture<'a, Result<bool, wrapt_boards::FilesEraseError>> {
        Box::pin(async move {
            let mut conn = self
                .db
                .pool()
                .acquire()
                .await
                .map_err(|e| wrapt_boards::FilesEraseError(e.to_string()))?;
            sqlx::query("SELECT 1")
                .execute(&mut *conn)
                .await
                .map_err(|e| wrapt_boards::FilesEraseError(e.to_string()))?;
            Ok(true)
        })
    }
}

impl Fx {
    /// The module's deps over a pool of ONE connection (2 s checkout), with the project registry,
    /// the identity lookup, the document store and the files service reading through that same pool: a request that holds a connection
    /// and asks for a second one cannot be served.
    pub fn pool_of_one(&self) -> BoardsDeps {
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
        let small = wrapt_db::Db::from_pool(small, std::time::Duration::from_secs(10));
        let identity = Identity::new(
            IdentityDeps {
                db: small.clone(),
                clock: self.deps.clock.clone(),
                sink: Arc::new(TracingSink),
                membership: vec![],
            },
            IdentityConfig::new("http://localhost:5173".parse().unwrap()),
            &RuntimeEnv {
                env_name: "development".to_owned(),
                listen_addrs: vec!["127.0.0.1:0".parse().unwrap()],
                in_container: false,
            },
        )
        .unwrap();
        let mut deps = self.deps.clone();
        deps.db = small.clone();
        deps.people = Arc::new(identity);
        deps.docs = Arc::new(PoolDocs {
            db: small.clone(),
            inner: self.docs.clone(),
        });
        deps.files_eraser = Arc::new(PoolFiles { db: small.clone() });
        deps.directory = Arc::new(PoolDirectory {
            db: small,
            inner: self.projects.clone(),
        });
        deps
    }
}

/// A one-shot pause: while armed, a call that reaches [`Gate::pass`] reports that it entered and
/// waits until the gate is opened (or disarmed).
pub struct Gate {
    armed: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
    open: tokio::sync::watch::Sender<bool>,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            armed: std::sync::atomic::AtomicBool::new(false),
            entered: tokio::sync::Notify::new(),
            open: tokio::sync::watch::channel(false).0,
        }
    }
}

impl Gate {
    pub fn arm(&self) {
        self.open.send_replace(false);
        self.armed.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Lets the paused call and every later one through.
    pub fn open(&self) {
        self.armed.store(false, std::sync::atomic::Ordering::SeqCst);
        self.open.send_replace(true);
    }

    pub fn disarm(&self) {
        self.open();
    }

    pub async fn wait_entered(&self) {
        tokio::time::timeout(std::time::Duration::from_secs(20), self.entered.notified())
            .await
            .expect("a call reaches the gate");
    }

    async fn pass(&self) {
        if !self.armed.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        let mut rx = self.open.subscribe();
        self.entered.notify_one();
        let _ = rx.wait_for(|open| *open).await;
    }
}

/// A files service whose `erase_owners` and `retire` can be paused, scripted to fail after doing
/// their work, or made to fail.
#[derive(Default)]
pub struct GatedFiles {
    pub erase_gate: Gate,
    pub retire_gate: Gate,
    /// `true` = ok, `false` = erase the owners, then fail; consumed one per call, ok when empty.
    erase_script: std::sync::Mutex<std::collections::VecDeque<bool>>,
    erased: std::sync::Mutex<Vec<Uuid>>,
    retired: std::sync::Mutex<Vec<Uuid>>,
    pub retire_fails: std::sync::atomic::AtomicBool,
}

impl GatedFiles {
    pub fn script_erase(&self, outcomes: &[bool]) {
        self.erase_script.lock().unwrap().extend(outcomes.iter());
    }

    pub fn erased(&self) -> Vec<Uuid> {
        self.erased.lock().unwrap().clone()
    }

    pub fn retired(&self) -> Vec<Uuid> {
        self.retired.lock().unwrap().clone()
    }
}

impl wrapt_boards::FilesEraser for GatedFiles {
    fn erase_owners<'a>(
        &'a self,
        owners: &'a [Uuid],
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<wrapt_boards::FilesErasure, wrapt_boards::FilesEraseError>,
    > {
        Box::pin(async move {
            self.erase_gate.pass().await;
            self.erased.lock().unwrap().extend_from_slice(owners);
            let ok = self
                .erase_script
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or(true);
            if ok {
                Ok(wrapt_boards::FilesErasure::default())
            } else {
                Err(wrapt_boards::FilesEraseError(
                    "the files were erased but the answer was lost".to_owned(),
                ))
            }
        })
    }

    fn retire<'a>(
        &'a self,
        file: Uuid,
    ) -> futures_core::future::BoxFuture<
        'a,
        Result<wrapt_boards::FilesErasure, wrapt_boards::FilesEraseError>,
    > {
        Box::pin(async move {
            self.retire_gate.pass().await;
            if self.retire_fails.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(wrapt_boards::FilesEraseError(
                    "the files service is down".to_owned(),
                ));
            }
            self.retired.lock().unwrap().push(file);
            Ok(wrapt_boards::FilesErasure::default())
        })
    }

    fn is_board_thumbnail<'a>(
        &'a self,
        _: Uuid,
        _: &'a str,
    ) -> futures_core::future::BoxFuture<'a, Result<bool, wrapt_boards::FilesEraseError>> {
        Box::pin(async { Ok(true) })
    }
}
