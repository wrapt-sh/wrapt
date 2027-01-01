//! Fictional callers and real module wiring for Threads integration tests.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod cloud;
pub mod harness;
pub mod http;
pub mod log;
pub mod pooling;
pub mod spec;

use async_trait::async_trait;
use serde_json::{Value, json};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use uuid::Uuid;
use wrapt_core::actor::{AgentInfo, AgentKind};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::{
    AgentScope, DataClass, DataClassSet, Principal, PrincipalKind, Role, WritePolicies,
};
use wrapt_core::refs::Prefix;
use wrapt_core::time::{ManualClock, Timestamp};
use wrapt_core::{Actor, Ctx};
use wrapt_db::{Schema, Tx};
use wrapt_events::Events;
use wrapt_graph::{Graph, GraphRegistry, ModuleGraph, OutboxSink, PrefixSpec};
use wrapt_identity::{Identity, IdentityConfig, IdentityDeps, RuntimeEnv, SeedUser, TracingSink};
use wrapt_settings::{Settings, SettingsConfig, SettingsRegistry};
use wrapt_testkit::{TestDb, manual_clock};
use wrapt_threads::admission::{LeaseGrant, LeaseOutcome, LeaseRequest};
use wrapt_threads::seats::{AccountInfo, AesSeatSecrets, ProbeOutcome, SeatProbe, SeatSecrets};
use wrapt_threads::{LeaseProvider, SCHEMA, ThreadsDeps};
use wrapt_threads_api::{
    BucketProvider, CreateThread, CredentialType, DataSource, Thread, ThreadId, ThreadsError,
    ThreadsService, internal::SeatSecret,
};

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
/// A member who holds the given restricted classes.
pub fn with_classes(p: Principal, classes: &[DataClass]) -> Principal {
    p.with_data_classes(classes.iter().copied().collect::<DataClassSet>())
}
pub fn agent(n: u128) -> (Actor, Principal) {
    let info = AgentInfo {
        kind: AgentKind::Thread,
        reference: "TH-1".parse().unwrap(),
        grant_id: GrantId::new(),
        provider: "claude".to_owned(),
    };
    let principal = Principal::new(user(n), Role::Member, PrincipalKind::Agent).with_agent(
        AgentScope::new(
            info.grant_id,
            info.reference.clone(),
            "2030-01-01T00:00:00Z".parse().unwrap(),
        )
        .with_policies(WritePolicies::new()),
    );
    (
        Actor::Agent {
            user_id: user(n),
            agent: info,
        },
        principal,
    )
}

/// A seat provider the tests steer: it leases or reports no eligible seat, and records calls.
pub struct FakeLeases {
    pub seat: AtomicBool,
    pub eligible: AtomicBool,
    pub acquired: Mutex<Vec<i64>>,
    pub released: Mutex<Vec<(ThreadId, String)>>,
    pub estimate: Mutex<Option<Timestamp>>,
    /// Runs once inside the next `acquire`: a change that lands between the admission checks
    /// and the sandbox insert.
    pub on_acquire: Mutex<Option<std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>>>>,
}
impl FakeLeases {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            seat: AtomicBool::new(true),
            eligible: AtomicBool::new(true),
            acquired: Mutex::new(Vec::new()),
            released: Mutex::new(Vec::new()),
            estimate: Mutex::new(None),
            on_acquire: Mutex::new(None),
        })
    }
    pub fn set_seat(&self, available: bool) {
        self.seat.store(available, Ordering::SeqCst);
    }
    pub fn set_eligible(&self, eligible: bool) {
        self.eligible.store(eligible, Ordering::SeqCst);
    }
}
#[async_trait]
impl LeaseProvider for FakeLeases {
    async fn acquire(
        &self,
        _tx: &mut Tx,
        request: &LeaseRequest,
    ) -> Result<LeaseOutcome, ThreadsError> {
        let hook = self.on_acquire.lock().unwrap().take();
        if let Some(hook) = hook {
            hook.await;
        }
        if self.seat.load(Ordering::SeqCst) {
            self.acquired.lock().unwrap().push(request.thread_number);
            Ok(LeaseOutcome::Leased(LeaseGrant::default()))
        } else {
            Ok(LeaseOutcome::NoEligibleSeat)
        }
    }
    async fn release(
        &self,
        _tx: &mut Tx,
        thread: ThreadId,
        reason: &str,
    ) -> Result<(), ThreadsError> {
        self.released
            .lock()
            .unwrap()
            .push((thread, reason.to_owned()));
        Ok(())
    }
    async fn eligible(
        &self,
        _tx: &mut Tx,
        _user: UserId,
        _provider: BucketProvider,
    ) -> Result<bool, ThreadsError> {
        Ok(self.eligible.load(Ordering::SeqCst))
    }
    async fn queue_estimate(
        &self,
        _tx: &mut Tx,
        _provider: BucketProvider,
    ) -> Result<Option<Timestamp>, ThreadsError> {
        Ok(*self.estimate.lock().unwrap())
    }
}

/// A seat probe the tests steer. It never touches the network.
pub struct FakeProbe {
    pub outcome: Mutex<ProbeOutcome>,
    pub calls: Mutex<Vec<(BucketProvider, CredentialType)>>,
    /// What `profile` answers; empty by default.
    pub account: Mutex<AccountInfo>,
    /// When set, `profile` never answers (a stalled provider).
    pub hang: std::sync::atomic::AtomicBool,
}
impl FakeProbe {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            outcome: Mutex::new(ProbeOutcome::Healthy),
            calls: Mutex::new(Vec::new()),
            account: Mutex::new(AccountInfo::default()),
            hang: std::sync::atomic::AtomicBool::new(false),
        })
    }
    pub fn answer(&self, outcome: ProbeOutcome) {
        *self.outcome.lock().unwrap() = outcome;
    }
    pub fn account(&self, email: Option<&str>, plan: Option<&str>) {
        *self.account.lock().unwrap() = AccountInfo {
            email: email.map(str::to_owned),
            plan: plan.map(str::to_owned),
        };
    }
}
#[async_trait]
impl SeatProbe for FakeProbe {
    async fn check(
        &self,
        provider: BucketProvider,
        credential: CredentialType,
        _secret: &SeatSecret,
    ) -> ProbeOutcome {
        self.calls.lock().unwrap().push((provider, credential));
        self.outcome.lock().unwrap().clone()
    }
    async fn profile(
        &self,
        _provider: BucketProvider,
        _credential: CredentialType,
        _secret: &SeatSecret,
    ) -> AccountInfo {
        if self.hang.load(std::sync::atomic::Ordering::SeqCst) {
            tokio::time::sleep(std::time::Duration::from_secs(600)).await;
        }
        self.account.lock().unwrap().clone()
    }
}

/// Records what ingest publishes, so tests see the live fan-out without a socket.
#[derive(Default)]
pub struct RecordingSink {
    pub output: Mutex<Vec<(String, u64, Value)>>,
    pub deltas: Mutex<Vec<(String, Value)>>,
    /// While set, committed events are not published (a crash between commit and publish).
    pub mute: AtomicBool,
}
impl RecordingSink {
    pub fn outputs(&self) -> Vec<(String, u64, Value)> {
        self.output.lock().unwrap().clone()
    }
    pub fn seqs(&self) -> Vec<u64> {
        self.outputs().iter().map(|o| o.1).collect()
    }
}
impl wrapt_threads::stream::StreamSink for RecordingSink {
    fn output<'a>(
        &'a self,
        _db: &'a wrapt_db::Db,
        key: &'a str,
        seq: u64,
        event: &'a Value,
    ) -> futures_util::future::BoxFuture<'a, ()> {
        Box::pin(async move {
            if !self.mute.load(Ordering::SeqCst) {
                self.output
                    .lock()
                    .unwrap()
                    .push((key.to_owned(), seq, event.clone()));
            }
        })
    }
    fn delta(&self, key: &str, data: Value) {
        self.deltas.lock().unwrap().push((key.to_owned(), data));
    }
}

/// A scripted `GithubApi` (TC9a): `pull_request` answers what was scripted for `(repo, number)`
/// (`None` when nothing was), fails while `fail` is set and counts its calls.
#[derive(Default)]
pub struct FakeGithubApi {
    pub prs: Mutex<
        std::collections::BTreeMap<
            (String, u64),
            wrapt_integrations_api::events::GithubPullRequestSyncedV1,
        >,
    >,
    pub fail: AtomicBool,
    pub calls: std::sync::atomic::AtomicUsize,
    /// What GitHub reports after the next read: a read that returns the scripted pull request
    /// then sees it replaced, as a pull request that changes just after it was read.
    pub then: Mutex<Option<wrapt_integrations_api::events::GithubPullRequestSyncedV1>>,
    /// What `check_suites` answers per `(repo, head_sha)` (TC9b); `None` when nothing was
    /// scripted, as for a repository no connection covers.
    pub suites: Mutex<
        std::collections::BTreeMap<
            (String, String),
            Vec<wrapt_integrations_api::events::GithubCheckSuiteSyncedV1>,
        >,
    >,
    /// While set, `check_suites` fails.
    pub suites_fail: AtomicBool,
    /// How many times `check_suites` was called.
    pub suite_reads: std::sync::atomic::AtomicUsize,
}
impl FakeGithubApi {
    pub fn script(&self, pr: wrapt_integrations_api::events::GithubPullRequestSyncedV1) {
        self.prs
            .lock()
            .unwrap()
            .insert((pr.repository.full_name.clone(), pr.number), pr);
    }
    pub fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    /// Scripts every check suite of `(repo, head_sha)`.
    pub fn script_suites(
        &self,
        repo: &str,
        head_sha: &str,
        suites: Vec<wrapt_integrations_api::events::GithubCheckSuiteSyncedV1>,
    ) {
        self.suites
            .lock()
            .unwrap()
            .insert((repo.to_owned(), head_sha.to_owned()), suites);
    }
    pub fn suite_reads(&self) -> usize {
        self.suite_reads.load(Ordering::SeqCst)
    }
}
#[async_trait]
impl wrapt_integrations_api::GithubApi for FakeGithubApi {
    async fn pull_request(
        &self,
        _cx: &Ctx,
        repository: &str,
        number: u64,
    ) -> Result<
        Option<wrapt_integrations_api::events::GithubPullRequestSyncedV1>,
        wrapt_integrations_api::IntegrationsError,
    > {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fail.load(Ordering::SeqCst) {
            return Err(wrapt_integrations_api::IntegrationsError::ProviderUnavailable);
        }
        let mut prs = self.prs.lock().unwrap();
        let read = prs.get(&(repository.to_owned(), number)).cloned();
        if let Some(next) = self.then.lock().unwrap().take() {
            prs.insert((next.repository.full_name.clone(), next.number), next);
        }
        Ok(read)
    }
    async fn check_suites(
        &self,
        _cx: &Ctx,
        repository: &str,
        head_sha: &str,
    ) -> Result<
        Option<Vec<wrapt_integrations_api::events::GithubCheckSuiteSyncedV1>>,
        wrapt_integrations_api::IntegrationsError,
    > {
        self.suite_reads.fetch_add(1, Ordering::SeqCst);
        if self.suites_fail.load(Ordering::SeqCst) {
            return Err(wrapt_integrations_api::IntegrationsError::ProviderUnavailable);
        }
        Ok(self
            .suites
            .lock()
            .unwrap()
            .get(&(repository.to_owned(), head_sha.to_owned()))
            .cloned())
    }
    async fn users_by_login(
        &self,
        _cx: &Ctx,
        _logins: &[String],
    ) -> Result<std::collections::BTreeMap<String, Uuid>, wrapt_integrations_api::IntegrationsError>
    {
        Ok(Default::default())
    }
    async fn logins_of(
        &self,
        _cx: &Ctx,
        _users: &[Uuid],
    ) -> Result<Vec<String>, wrapt_integrations_api::IntegrationsError> {
        Ok(Vec::new())
    }
}

/// A task linker that records what Threads asks of it (the real one is WK3).
#[derive(Default)]
pub struct FakeLinker {
    pub calls: Mutex<Vec<(String, wrapt_threads_api::PrLinkView, Vec<String>)>>,
    /// While set, every call fails (the thread's link must still be stored).
    pub fail: AtomicBool,
}
impl FakeLinker {
    pub fn calls(&self) -> Vec<(String, wrapt_threads_api::PrLinkView, Vec<String>)> {
        self.calls.lock().unwrap().clone()
    }
}
#[async_trait]
impl wrapt_threads::TaskPrLinker for FakeLinker {
    async fn link(
        &self,
        thread: &str,
        pr: &wrapt_threads_api::PrLinkView,
        tasks: &[String],
    ) -> Result<(), ThreadsError> {
        self.calls
            .lock()
            .unwrap()
            .push((thread.to_owned(), pr.clone(), tasks.to_vec()));
        if self.fail.load(Ordering::SeqCst) {
            Err(ThreadsError::Unavailable)
        } else {
            Ok(())
        }
    }
}

/// An Inbox resolver that records what Threads asks of it (the real one is the shell's).
#[derive(Default)]
pub struct FakeInbox {
    pub calls: Mutex<Vec<(String, String)>>,
}
impl FakeInbox {
    pub fn calls(&self) -> Vec<(String, String)> {
        self.calls.lock().unwrap().clone()
    }
}
#[async_trait]
impl wrapt_threads::InboxResolver for FakeInbox {
    async fn resolve(
        &self,
        _cx: &Ctx,
        type_id: &str,
        dedupe_key: &str,
    ) -> Result<(), ThreadsError> {
        self.calls
            .lock()
            .unwrap()
            .push((type_id.to_owned(), dedupe_key.to_owned()));
        Ok(())
    }
}

/// A console service that records which threads Threads asked it to purge (the real one is the
/// console's).
#[derive(Default)]
pub struct FakeConsole {
    pub calls: Mutex<Vec<Vec<Uuid>>>,
    /// Set to make the next purge fail once (the call is still recorded).
    pub fail_next: std::sync::atomic::AtomicBool,
}
impl FakeConsole {
    pub fn calls(&self) -> Vec<Vec<Uuid>> {
        self.calls.lock().unwrap().clone()
    }
}
#[async_trait]
impl wrapt_console_api::ConsoleService for FakeConsole {
    async fn purge_thread_recordings(
        &self,
        cx: &Ctx,
        thread_ids: &[Uuid],
    ) -> Result<u64, wrapt_console_api::ConsoleError> {
        if !cx.principal().is_system() {
            return Err(wrapt_console_api::ConsoleError::Forbidden);
        }
        self.calls.lock().unwrap().push(thread_ids.to_vec());
        if self.fail_next.swap(false, Ordering::SeqCst) {
            return Err(wrapt_console_api::ConsoleError::Unavailable(
                "fictional outage".to_owned(),
            ));
        }
        Ok(u64::try_from(thread_ids.len()).unwrap())
    }
}

/// A privacy service whose held entities the test chooses (the real one is the platform's).
#[derive(Default)]
pub struct FakePrivacy {
    pub held: Mutex<Vec<Uuid>>,
}
impl FakePrivacy {
    pub fn hold(&self, id: Uuid) {
        self.held.lock().unwrap().push(id);
    }
}
#[async_trait]
impl wrapt_privacy_api::PrivacyService for FakePrivacy {
    async fn is_tombstoned(
        &self,
        _cx: &Ctx,
        _kind: wrapt_privacy_api::IdentifierKind,
        _value: &str,
    ) -> Result<bool, wrapt_privacy_api::PrivacyError> {
        Ok(false)
    }
    async fn held(
        &self,
        _cx: &Ctx,
        entity_ids: &[Uuid],
    ) -> Result<Vec<Uuid>, wrapt_privacy_api::PrivacyError> {
        let held = self.held.lock().unwrap();
        Ok(entity_ids
            .iter()
            .copied()
            .filter(|id| held.contains(id))
            .collect())
    }
    async fn record_consent(
        &self,
        _cx: &Ctx,
        _draft: wrapt_privacy_api::ConsentDraft,
    ) -> Result<Uuid, wrapt_privacy_api::PrivacyError> {
        Ok(Uuid::now_v7())
    }
    async fn consents(
        &self,
        _cx: &Ctx,
        _subject_ref: &str,
    ) -> Result<Vec<wrapt_privacy_api::Consent>, wrapt_privacy_api::PrivacyError> {
        Ok(Vec::new())
    }
}

/// The seat key the tests use (fictional).
pub const SEAT_KEY: [u8; 32] = [9u8; 32];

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
            autodetect: true,
            route: Box::leak(format!("/{schema}/{{key}}").into_boxed_str()),
            previous_owner: None,
        }])),
        namespaces: &[],
        link_kinds: &[],
    }
}

/// The registry's resource bindings, in memory: `bind_idempotent` keeps what is bound, and the
/// tests can make it fail after a number of new bindings (an interrupted merge).
#[derive(Default)]
pub struct FakeBindings {
    pub rows: Mutex<Vec<wrapt_projects_api::ResourceBinding>>,
    /// Fails (retryably) the call after this many new bindings; `None` never fails.
    pub fail_after: Mutex<Option<usize>>,
    /// Every `bind_idempotent` call, in order: `(project, repo)`.
    pub calls: Mutex<Vec<(Uuid, String)>>,
}
impl FakeBindings {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    /// `(repo, base_branch)` of the bound repos, oldest first.
    pub fn repos(&self) -> Vec<(String, String)> {
        self.rows
            .lock()
            .unwrap()
            .iter()
            .map(|b| {
                (
                    b.external_id.clone(),
                    b.config["base_branch"].as_str().unwrap_or("").to_owned(),
                )
            })
            .collect()
    }
    /// A person binds a repo through the UI, before the merge.
    pub fn bind(&self, project: Uuid, repo: &str, base: &str) {
        self.rows
            .lock()
            .unwrap()
            .push(Self::row(project, repo, base));
    }
    /// A person removes a binding.
    pub fn unbind(&self, repo: &str) {
        self.rows.lock().unwrap().retain(|b| b.external_id != repo);
    }
    fn row(project: Uuid, repo: &str, base: &str) -> wrapt_projects_api::ResourceBinding {
        wrapt_projects_api::ResourceBinding {
            id: wrapt_projects_api::ResourceId::from_uuid(Uuid::now_v7()),
            project_id: wrapt_projects_api::ProjectId::from_uuid(project),
            connection_id: None,
            kind: "github_repo".to_owned(),
            external_id: repo.to_owned(),
            label: None,
            config: json!({"base_branch": base}),
            created_by: None,
            created_at: "2026-11-13T09:00:00Z".parse().unwrap(),
            version: wrapt_core::Version::INITIAL,
        }
    }
}
#[async_trait]
impl wrapt_projects_api::ResourceBindings for FakeBindings {
    async fn list(
        &self,
        _cx: &Ctx,
        project: wrapt_projects_api::ProjectId,
        kind: Option<&str>,
    ) -> Result<Vec<wrapt_projects_api::ResourceBinding>, wrapt_projects_api::ProjectsError> {
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|b| b.project_id == project && kind.is_none_or(|k| b.kind == k))
            .cloned()
            .collect())
    }
    async fn bind_idempotent(
        &self,
        _cx: &Ctx,
        project: wrapt_projects_api::ProjectId,
        kind: &str,
        external_id: &str,
        config: Value,
    ) -> Result<wrapt_projects_api::BindOutcome, wrapt_projects_api::ProjectsError> {
        self.calls
            .lock()
            .unwrap()
            .push((project.as_uuid(), external_id.to_owned()));
        let mut rows = self.rows.lock().unwrap();
        if let Some(b) = rows
            .iter()
            .find(|b| b.project_id == project && b.kind == kind && b.external_id == external_id)
        {
            return Ok(wrapt_projects_api::BindOutcome::AlreadyBound(b.clone()));
        }
        let limit = *self.fail_after.lock().unwrap();
        if limit.is_some_and(|n| rows.len() >= n) {
            return Err(wrapt_projects_api::ProjectsError::Unavailable);
        }
        let base = config["base_branch"].as_str().unwrap_or("main");
        let row = Self::row(project.as_uuid(), external_id, base);
        rows.push(row.clone());
        Ok(wrapt_projects_api::BindOutcome::Bound(row))
    }
}

/// The registry in memory, for the project rules Threads leans on: `find` by slug or id,
/// `list` and `members` as the caller, and nothing else (every other method is unavailable).
pub struct FakeProjects {
    pub rows: Mutex<Vec<wrapt_projects_api::Project>>,
    /// `(project, user, role)`.
    pub members: Mutex<Vec<(Uuid, UserId, wrapt_projects_api::ProjectRole)>>,
}

pub const ALPHA: Uuid = Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_a001);
pub const BETA: Uuid = Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_b002);

impl FakeProjects {
    pub fn new() -> Arc<Self> {
        let me = Arc::new(Self {
            rows: Mutex::new(Vec::new()),
            members: Mutex::new(Vec::new()),
        });
        me.add(wrapt_projects_api::DEFAULT_PROJECT_ID, "default", "Default");
        me
    }
    pub fn add(&self, id: Uuid, slug: &str, name: &str) {
        let at: Timestamp = "2026-11-13T09:00:00Z".parse().unwrap();
        self.rows.lock().unwrap().push(wrapt_projects_api::Project {
            id: wrapt_projects_api::ProjectId::from_uuid(id),
            slug: slug.to_owned(),
            name: name.to_owned(),
            description: format!("{name} project"),
            currency: "USD".to_owned(),
            status: wrapt_projects_api::ProjectStatus::Active,
            archived_at: None,
            version: wrapt_core::Version::INITIAL,
            created_at: at,
            updated_at: at,
        });
    }
    pub fn archive(&self, id: Uuid) {
        for p in self.rows.lock().unwrap().iter_mut() {
            if p.id.as_uuid() == id {
                p.status = wrapt_projects_api::ProjectStatus::Archived;
                p.archived_at = Some("2026-11-13T10:00:00Z".parse().unwrap());
            }
        }
    }
    pub fn member(&self, project: Uuid, user: UserId, role: wrapt_projects_api::ProjectRole) {
        self.members.lock().unwrap().push((project, user, role));
    }
    /// A member of the listed projects, with isolation on.
    pub fn scoped(p: Principal, projects: &[Uuid]) -> Principal {
        p.with_projects(wrapt_core::principal::ProjectSet::list(
            projects.iter().copied(),
        ))
    }
}

#[async_trait]
impl wrapt_projects_api::ProjectDirectory for FakeProjects {
    async fn find(
        &self,
        key: &str,
    ) -> Result<Option<wrapt_projects_api::ResolvedProject>, wrapt_projects_api::ProjectsError>
    {
        let id = key.parse::<Uuid>().ok();
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .find(|p| Some(p.id.as_uuid()) == id || p.slug == key)
            .cloned()
            .map(|project| wrapt_projects_api::ResolvedProject {
                project,
                renamed_from: None,
            }))
    }
}

#[async_trait]
impl wrapt_projects_api::ProjectsService for FakeProjects {
    async fn list(
        &self,
        cx: &Ctx,
        all: bool,
    ) -> Result<Vec<wrapt_projects_api::ProjectView>, wrapt_projects_api::ProjectsError> {
        let me = cx.principal().user_id;
        Ok(self
            .rows
            .lock()
            .unwrap()
            .iter()
            .filter(|p| all || p.status == wrapt_projects_api::ProjectStatus::Active)
            .filter(|p| cx.principal().projects.contains(p.id.as_uuid()))
            .map(|p| wrapt_projects_api::ProjectView {
                project: p.clone(),
                role: self
                    .members
                    .lock()
                    .unwrap()
                    .iter()
                    .find(|(pr, u, _)| *pr == p.id.as_uuid() && *u == me)
                    .map(|(_, _, r)| *r),
                modules_off: cx
                    .principal()
                    .modules_off
                    .iter()
                    .filter(|o| o.project == p.id.as_uuid())
                    .map(|o| o.module.clone())
                    .collect(),
            })
            .collect())
    }
    async fn resolve(
        &self,
        _cx: &Ctx,
        _key: &str,
    ) -> Result<wrapt_projects_api::ResolvedProject, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn create(
        &self,
        _cx: &Ctx,
        _req: wrapt_projects_api::NewProject,
    ) -> Result<wrapt_projects_api::Project, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn update(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _expected: Option<wrapt_core::Version>,
        _patch: wrapt_projects_api::ProjectPatch,
    ) -> Result<wrapt_projects_api::Project, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn archive(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
    ) -> Result<wrapt_projects_api::Project, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn restore(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
    ) -> Result<wrapt_projects_api::Project, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn members(
        &self,
        _cx: &Ctx,
        project: wrapt_projects_api::ProjectId,
    ) -> Result<Vec<wrapt_projects_api::Member>, wrapt_projects_api::ProjectsError> {
        Ok(self
            .members
            .lock()
            .unwrap()
            .iter()
            .filter(|(p, _, _)| *p == project.as_uuid())
            .map(|(p, user, role)| wrapt_projects_api::Member {
                project_id: wrapt_projects_api::ProjectId::from_uuid(*p),
                user_id: *user,
                role: *role,
                added_by: None,
                added_at: "2026-11-13T09:00:00Z".parse().unwrap(),
            })
            .collect())
    }
    async fn add_member(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _user: UserId,
        _role: wrapt_projects_api::ProjectRole,
    ) -> Result<wrapt_projects_api::Member, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn set_member_role(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _user: UserId,
        _role: wrapt_projects_api::ProjectRole,
    ) -> Result<wrapt_projects_api::Member, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn remove_member(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _user: UserId,
    ) -> Result<(), wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn modules(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
    ) -> Result<Vec<wrapt_projects_api::ModuleState>, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn set_module(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _module: &str,
        _enabled: bool,
    ) -> Result<wrapt_projects_api::ModuleState, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn finish_module_setup(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _module: &str,
        _outcome: wrapt_projects_api::ModuleSetup,
    ) -> Result<wrapt_projects_api::ModuleState, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn resources(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
    ) -> Result<Vec<wrapt_projects_api::ResourceBinding>, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn bind_resource(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _req: wrapt_projects_api::NewResource,
    ) -> Result<wrapt_projects_api::ResourceBinding, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn update_resource(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _id: wrapt_projects_api::ResourceId,
        _expected: Option<wrapt_core::Version>,
        _patch: wrapt_projects_api::ResourcePatch,
    ) -> Result<wrapt_projects_api::ResourceBinding, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn unbind_resource(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _id: wrapt_projects_api::ResourceId,
    ) -> Result<(), wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn change_currency(
        &self,
        _cx: &Ctx,
        _project: wrapt_projects_api::ProjectId,
        _req: wrapt_projects_api::ChangeCurrency,
    ) -> Result<wrapt_projects_api::Project, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
    async fn activate_isolation(
        &self,
        _cx: &Ctx,
    ) -> Result<wrapt_projects_api::ActivationReport, wrapt_projects_api::ProjectsError> {
        Err(wrapt_projects_api::ProjectsError::Unavailable)
    }
}

/// Which company modules are enabled; all of them until `disable` is called.
#[derive(Default)]
pub struct FakeModules(std::sync::Mutex<std::collections::BTreeSet<String>>);

impl FakeModules {
    pub fn disable(&self, module: &str) {
        self.0.lock().unwrap().insert(module.to_owned());
    }
    pub fn enable(&self, module: &str) {
        self.0.lock().unwrap().remove(module);
    }
}

impl wrapt_plugins_api::ModuleProbe for FakeModules {
    fn enabled(&self, module_id: &str) -> bool {
        !self.0.lock().unwrap().contains(module_id)
    }
}

/// A fake `LimaRunnerHost` (OV4i): configurable facts; it records `kick` and `stop`.
pub struct FakeLimaHost {
    pub facts: Mutex<wrapt_threads_api::LimaHostFacts>,
    pub calls: Mutex<Vec<String>>,
}

impl FakeLimaHost {
    /// A machine with no reason against Lima and a source tree for the image.
    pub fn good() -> Arc<Self> {
        Arc::new(Self {
            facts: Mutex::new(wrapt_threads_api::LimaHostFacts {
                reasons: Vec::new(),
                image_source: wrapt_threads_api::LimaImageSource::Source,
            }),
            calls: Mutex::default(),
        })
    }
    pub fn refuse(&self, code: &str) {
        self.facts
            .lock()
            .unwrap()
            .reasons
            .push(wrapt_threads_api::LimaRefusal {
                code: code.to_owned(),
                message: format!("The machine refuses: {code}."),
            });
    }
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl wrapt_threads_api::LimaRunnerHost for FakeLimaHost {
    async fn facts(&self) -> wrapt_threads_api::LimaHostFacts {
        self.facts.lock().unwrap().clone()
    }
    fn kick(&self) {
        self.calls.lock().unwrap().push("kick".into());
    }
    async fn stop(&self) {
        self.calls.lock().unwrap().push("stop".into());
    }
}

/// A fake `LocalRunnerHost` (OV2): configurable facts, doctor refusals and state; it records its
/// calls and what the managed profile looked like when `stop` ran.
pub struct FakeLocalHost {
    pub facts: Mutex<wrapt_threads_api::LocalRunnerFacts>,
    pub doctor: Mutex<Vec<wrapt_threads_api::LocalRunnerRefusal>>,
    pub state: Mutex<wrapt_threads_api::LocalRunnerStatus>,
    pub start_error: Mutex<Option<String>>,
    pub calls: Mutex<Vec<String>>,
    /// The profile's `enabled` column as `stop` saw it.
    pub enabled_at_stop: Mutex<Option<bool>>,
    pub watch: Mutex<Option<sqlx::PgPool>>,
    /// How long `stop` takes (a drain that outlasts the HTTP timeout).
    pub stop_delay: Mutex<Option<std::time::Duration>>,
}

impl FakeLocalHost {
    /// A machine that passes every rule: loopback public origin, not root, not in a container,
    /// every tool and a verified toolchain, a run root away from the protected directories.
    pub fn good() -> Arc<Self> {
        use wrapt_threads_api::{LocalRunnerFacts, ToolchainFacts};
        Arc::new(Self {
            facts: Mutex::new(LocalRunnerFacts {
                available: true,
                is_root: false,
                in_container: Some(false),
                tools_found: vec!["git".into(), "tmux".into(), "node".into()],
                tools_missing: Vec::new(),
                toolchain: ToolchainFacts::Verified {
                    dir: "/opt/wrapt/toolchain".into(),
                },
                public_origin_loopback: true,
                run_root: Some("/home/ann/wrapt/var/runner".into()),
                protected_dirs: vec![
                    "/home/ann/wrapt/config".into(),
                    "/home/ann/wrapt/data".into(),
                    "/home/ann/wrapt/files".into(),
                ],
            }),
            doctor: Mutex::default(),
            state: Mutex::default(),
            start_error: Mutex::default(),
            calls: Mutex::default(),
            enabled_at_stop: Mutex::default(),
            watch: Mutex::default(),
            stop_delay: Mutex::default(),
        })
    }
    pub fn facts(&self, f: impl FnOnce(&mut wrapt_threads_api::LocalRunnerFacts)) {
        f(&mut self.facts.lock().unwrap());
    }
    pub fn refuse(&self, code: &str) {
        self.doctor
            .lock()
            .unwrap()
            .push(wrapt_threads_api::LocalRunnerRefusal {
                code: code.to_owned(),
                message: format!("The doctor refuses: {code}."),
            });
    }
    pub fn set_state(&self, state: wrapt_threads_api::LocalRunnerState, error: Option<&str>) {
        *self.state.lock().unwrap() = wrapt_threads_api::LocalRunnerStatus {
            state,
            last_error: error.map(str::to_owned),
        };
    }
    pub fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl wrapt_threads_api::LocalRunnerHost for FakeLocalHost {
    async fn facts(&self) -> wrapt_threads_api::LocalRunnerFacts {
        self.facts.lock().unwrap().clone()
    }
    async fn doctor(
        &self,
    ) -> Result<Vec<wrapt_threads_api::LocalRunnerRefusal>, wrapt_threads_api::LocalRunnerError>
    {
        self.calls.lock().unwrap().push("doctor".into());
        Ok(self.doctor.lock().unwrap().clone())
    }
    async fn start(&self) -> Result<(), wrapt_threads_api::LocalRunnerError> {
        self.calls.lock().unwrap().push("start".into());
        if let Some(code) = self.start_error.lock().unwrap().clone() {
            return Err(wrapt_threads_api::LocalRunnerError {
                code,
                message: "The fake supervisor could not start.".into(),
            });
        }
        self.set_state(wrapt_threads_api::LocalRunnerState::Running, None);
        Ok(())
    }
    async fn stop(&self) -> Result<(), wrapt_threads_api::LocalRunnerError> {
        self.calls.lock().unwrap().push("stop".into());
        let delay = *self.stop_delay.lock().unwrap();
        if let Some(delay) = delay {
            tokio::time::sleep(delay).await;
        }
        let pool = self.watch.lock().unwrap().clone();
        if let Some(pool) = pool {
            let enabled: Option<bool> = sqlx::query_scalar(
                "SELECT enabled FROM threads.runner_profile WHERE name = 'managed-local'",
            )
            .fetch_optional(&pool)
            .await
            .unwrap();
            *self.enabled_at_stop.lock().unwrap() = enabled;
        }
        self.set_state(wrapt_threads_api::LocalRunnerState::Off, None);
        Ok(())
    }
    fn state(&self) -> wrapt_threads_api::LocalRunnerStatus {
        self.state.lock().unwrap().clone()
    }
}

pub struct Fx {
    pub test: TestDb,
    pub graph: Graph,
    pub events: Events,
    pub clock: Arc<ManualClock>,
    pub deps: ThreadsDeps,
    pub modules: Arc<FakeModules>,
    pub leases: Arc<FakeLeases>,
    pub probe: Arc<FakeProbe>,
    pub sink: Arc<RecordingSink>,
    pub linker: Arc<FakeLinker>,
    pub github_api: Arc<FakeGithubApi>,
    pub inbox: Arc<FakeInbox>,
    pub console: Arc<FakeConsole>,
    pub privacy: Arc<FakePrivacy>,
    pub bindings: Arc<FakeBindings>,
    pub projects: Arc<FakeProjects>,
    pub harness: Arc<harness::FakeHarness>,
    pub host: Arc<FakeLocalHost>,
    pub lima: Arc<FakeLimaHost>,
    pub secrets: Arc<FakeRunnerSecrets>,
    pub cloud: Arc<cloud::FakeCloud>,
    pub files: Arc<FakeFiles>,
    pub service: Arc<dyn ThreadsService>,
    pub jobs: wrapt_jobs::Jobs,
}

impl Fx {
    pub async fn new() -> Self {
        Self::with_github(Arc::new(NoGithub)).await
    }

    /// As [`new`](Self::new) with this GitHub access (OV4h: a scripted installation list).
    pub async fn with_github(github: Arc<dyn wrapt_integrations_api::GithubRepoAccess>) -> Self {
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
            .module(wrapt_threads::module_events())
            .build()
            .unwrap();
        let graph = Graph::with_sink(
            GraphRegistry::builder()
                .module(wrapt_threads::module_graph())
                .module(stand_in_graph("tasks", "T", "task"))
                .module(stand_in_graph("meetings", "M", "meeting"))
                .module(stand_in_graph("notes", "N", "note"))
                .module(stand_in_graph("loops", "L", "loop"))
                .build()
                .unwrap(),
            Arc::new(OutboxSink::new(events.clone())),
        );
        let cx = Ctx::system("threads.tests", clock.clone());
        graph.sync_registry(test.db(), &cx).await.unwrap();
        let settings = Settings::new(
            test.db().clone(),
            clock.clone(),
            SettingsRegistry::build(
                wrapt_threads::settings()
                    .into_iter()
                    .map(|s| ("threads".into(), s))
                    .collect(),
            )
            .unwrap(),
            SettingsConfig::default(),
        );
        let leases = FakeLeases::new();
        let probe = FakeProbe::new();
        let sink = Arc::new(RecordingSink::default());
        let linker = Arc::new(FakeLinker::default());
        let github_api = Arc::new(FakeGithubApi::default());
        let inbox = Arc::new(FakeInbox::default());
        let console = Arc::new(FakeConsole::default());
        let privacy = Arc::new(FakePrivacy::default());
        let bindings = FakeBindings::new();
        let projects = FakeProjects::new();
        let inbox_link = wrapt_threads::InboxLink::new();
        inbox_link.bind(inbox.clone());
        let seats: Arc<dyn SeatSecrets> = Arc::new(AesSeatSecrets::new(Some(SEAT_KEY)));
        let modules = Arc::new(FakeModules::default());
        let harness = Arc::new(harness::FakeHarness::default());
        let secrets = Arc::new(FakeRunnerSecrets::default());
        let cloud = cloud::FakeCloud::new();
        let host = FakeLocalHost::good();
        let lima = FakeLimaHost::good();
        let files = FakeFiles::new();
        *host.watch.lock().unwrap() = Some(test.admin().clone());
        let deps = ThreadsDeps {
            db: test.db().clone(),
            graph: graph.clone(),
            events: events.clone(),
            identity,
            settings,
            clock: clock.clone(),
            leases: leases.clone(),
            seats,
            probe: probe.clone(),
            repos: vec![
                "acme/app".to_owned(),
                "acme/docs".to_owned(),
                "acme/infra".to_owned(),
            ],
            host_runner_enabled: false,
            host_agent_user: None,
            module_probe: modules.clone(),
            company_modules: vec![
                DataSource::Tasks,
                DataSource::Notes,
                DataSource::Boards,
                DataSource::Campaigns,
                DataSource::Outreach,
                DataSource::Revenue,
                DataSource::Crm,
            ],
            sink: sink.clone(),
            jobs: wrapt_jobs::LateJobs::new(),
            personal_credentials: FakePersonalKeys::new(),
            github,
            runner_secrets: secrets.clone(),
            cloud_servers: cloud.clone(),
            pr_linker: linker.clone(),
            github_api: github_api.clone(),
            loops: wrapt_threads::LoopsLink::new(),
            inbox: inbox_link,
            console: console.clone(),
            privacy: privacy.clone(),
            bindings: bindings.clone(),
            directory: projects.clone(),
            projects: projects.clone(),
            harness: harness.clone(),
            local_runner: host.clone(),
            lima_runner: lima.clone(),
            files: files.clone(),
            agent_catalog: wrapt_threads::agent_catalog::no_catalog_source(),
            pairing: Arc::new(wrapt_threads::runner::pairing::PairingRuntime::new(
                wrapt_threads::runner::pairing::PairingSettings {
                    core_url: Some("https://core.wrapt.example".to_owned()),
                    thread_core_url: Some("https://core.wrapt.example".to_owned()),
                    thread_console_addr: Some("core.wrapt.example:8091".to_owned()),
                    runner_binary_url: Some(
                        "https://downloads.wrapt.example/wrapt-sandbox".to_owned(),
                    ),
                    runner_binary_sha256: Some("a".repeat(64)),
                    thread_image: Some(format!(
                        "registry.example/wrapt/thread@sha256:{}",
                        "b".repeat(64)
                    )),
                    public_origin: "https://wrapt.example".to_owned(),
                    runner_image: None,
                    aws_template_url: None,
                    aws_instance_types: Vec::new(),
                    ..Default::default()
                },
            )),
        };
        let mut jobs = wrapt_jobs::Jobs::builder(clock.clone());
        let (spec, handler) = wrapt_threads::contain_job(deps.clone());
        jobs = jobs.job_kind(spec, handler);
        let (spec, handler) = wrapt_threads::dispatch_job(deps.clone());
        jobs = jobs.job_kind(spec, handler);
        let (spec, handler) = wrapt_threads::loop_run_report_job(deps.clone());
        jobs = jobs.job_kind(spec, handler);
        let (spec, handler) = wrapt_threads::cloud_servers_job(deps.clone());
        jobs = jobs.job_kind(spec, handler);
        let (spec, handler) = wrapt_threads::pr_refresh_job(deps.clone());
        jobs = jobs.job_kind(spec, handler);
        let (spec, handler) = wrapt_threads::pr_checks_job(deps.clone());
        jobs = jobs.job_kind(spec, handler);
        let (spec, handler) = wrapt_threads::agent_catalog_refresh_job(deps.clone());
        jobs = jobs.job_kind(spec, handler);
        let jobs = jobs.build().unwrap();
        jobs.sync(test.db(), &cx, wrapt_jobs::Generation(1))
            .await
            .unwrap();
        deps.jobs.bind(&jobs);
        let service = wrapt_threads::service(deps.clone());
        let fx = Self {
            test,
            graph,
            events,
            clock,
            deps,
            modules,
            leases,
            probe,
            sink,
            linker,
            github_api,
            inbox,
            console,
            privacy,
            bindings,
            projects,
            harness,
            host,
            lima,
            secrets,
            cloud,
            files,
            service,
            jobs,
        };
        // The implicit `default` profile a control plane announces on its first poll (OS4b); an
        // isolated kind, so the nine fictional members need no acknowledgement.
        fx.announce("default", "k8s", "k8s:fx/default", "unprivileged")
            .await;
        fx
    }

    /// What a control plane's announce does: the profile `name` of `kind`, backed by `identity`.
    /// The profile gets a live lease with a far-future expiry (as if its control plane polled),
    /// so threads started on it are not queued as offline (OV4a); [`announce_with`] does not.
    ///
    /// [`announce_with`]: Self::announce_with
    pub async fn announce(
        &self,
        name: &str,
        kind: &str,
        identity: &str,
        docker_in_thread: &str,
    ) -> wrapt_threads_api::internal::RunnerProfileView {
        let view = self
            .announce_with(
                name,
                kind,
                identity,
                json!({"docker_in_thread": docker_in_thread}),
            )
            .await;
        self.live(name).await;
        view
    }

    /// An announce with the given capabilities document and no lease.
    pub async fn announce_with(
        &self,
        name: &str,
        kind: &str,
        identity: &str,
        capabilities: Value,
    ) -> wrapt_threads_api::internal::RunnerProfileView {
        wrapt_threads::runner::announce(
            &self.deps,
            name,
            &wrapt_threads_api::internal::RunnerAnnounce {
                kind: kind.to_owned(),
                capabilities,
                backend_identity: identity.to_owned(),
            },
        )
        .await
        .unwrap()
    }

    /// Writes the lease row of `profile`, replacing any. The lease belongs to the account the
    /// account-less internal calls use (`legacy`, owner `legacy:legacy`), which is also bound to
    /// the profile, so those calls keep working. A test that polls as another account clears
    /// both with [`no_lease`](Self::no_lease).
    pub async fn lease_times(&self, profile: &str, renewed_at: Timestamp, expires_at: Timestamp) {
        self.lease_times_as(profile, "legacy", None, renewed_at, expires_at)
            .await;
    }

    /// As [`lease_times`](Self::lease_times) for the control-plane account `account`: the lease
    /// belongs to the incarnation `owner` (fenced) or, without one, to `legacy:<account>`, and
    /// the account is bound to the profile, so a poll of that account renews it.
    pub async fn lease_times_as(
        &self,
        profile: &str,
        account: &str,
        owner: Option<&str>,
        renewed_at: Timestamp,
        expires_at: Timestamp,
    ) {
        let owner_id = owner.map_or_else(|| format!("legacy:{account}"), str::to_owned);
        sqlx::query(
            "INSERT INTO threads.runner_lease (profile, owner_id, epoch, fenced, expires_at, renewed_at)
             VALUES ($1, $4, 1, $5, $2, $3)
             ON CONFLICT (profile) DO UPDATE SET expires_at = EXCLUDED.expires_at,
                renewed_at = EXCLUDED.renewed_at, owner_id = EXCLUDED.owner_id",
        )
        .bind(profile)
        .bind(expires_at)
        .bind(renewed_at)
        .bind(&owner_id)
        .bind(owner.is_some())
        .execute(self.test.admin())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO threads.runner_binding (profile, account, bound_at)
             VALUES ($1, $3, $2) ON CONFLICT DO NOTHING",
        )
        .bind(profile)
        .bind(renewed_at)
        .bind(account)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// A live lease that does not run out during a test.
    pub async fn live(&self, profile: &str) {
        self.lease_times(profile, self.now(), plus(self.now(), 10 * 365 * 86_400))
            .await;
    }

    /// A live lease held by the control-plane account `account`.
    pub async fn live_as(&self, profile: &str, account: &str, owner: Option<&str>) {
        self.lease_times_as(
            profile,
            account,
            owner,
            self.now(),
            plus(self.now(), 10 * 365 * 86_400),
        )
        .await;
    }

    /// The lease expired `ago` seconds ago (renewed 90 seconds before that).
    pub async fn expired(&self, profile: &str, ago: i64) {
        self.lease_times(profile, plus(self.now(), -ago - 90), plus(self.now(), -ago))
            .await;
    }

    /// Removes the lease row and the bindings: no control plane ever polled the profile.
    pub async fn no_lease(&self, profile: &str) {
        sqlx::query("DELETE FROM threads.runner_binding WHERE profile = $1")
            .bind(profile)
            .execute(self.test.admin())
            .await
            .unwrap();
        sqlx::query("DELETE FROM threads.runner_lease WHERE profile = $1")
            .bind(profile)
            .execute(self.test.admin())
            .await
            .unwrap();
    }

    /// Ends the test: closes the pools and drops the database without blocking the runtime. A
    /// test whose last write enqueued a job ends with it: the job's wake is sent from a task on
    /// this runtime, and a connection that task is still opening when a blocking drop starts holds
    /// up every `DROP DATABASE` on the server until the authentication timeout.
    pub async fn close(self) {
        self.test.close().await.unwrap();
    }

    /// Runs the queued jobs (containment) to idle.
    pub async fn drain_jobs(&self) {
        wrapt_testkit::jobs::drain_until_idle(
            &self.jobs,
            self.test.db(),
            wrapt_testkit::jobs::DrainOptions::new().with_clock(self.clock.clone()),
        )
        .await
        .unwrap();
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
    pub fn system_cx(&self) -> Ctx {
        Ctx::system("threads.tests", self.clock.clone())
    }

    /// Writes a runtime setting and reloads the cache.
    pub async fn set(&self, key: &str, value: Value) {
        sqlx::query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ($1, $2, 1, $3, $4) ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, version = settings.value.version + 1")
            .bind(key).bind(value).bind(json!({"type":"user","user_id":user(1)})).bind(self.cx(member(1)).now()).execute(self.test.admin()).await.unwrap();
        self.deps.settings.load().await.unwrap();
    }
    pub async fn gate(&self, on: bool) {
        self.set(
            "threads.enabled",
            json!({"all":on,"groups":[],"users":[],"percentage":0}),
        )
        .await;
    }

    /// Inserts a stand-in entity of another module (`T-205`, `M-40`, ...) with the given ACL and
    /// returns its id.
    pub async fn entity(
        &self,
        prefix: &str,
        number: i64,
        title: &str,
        visibility: &str,
        principals: &[UserId],
        data_class: Option<&str>,
    ) -> Uuid {
        let id = Uuid::now_v7();
        let (module, entity_type) = match prefix {
            "T" => ("tasks", "task"),
            "M" => ("meetings", "meeting"),
            "L" => ("loops", "loop"),
            _ => ("notes", "note"),
        };
        let principals: Vec<Uuid> = principals.iter().map(UserId::as_uuid).collect();
        sqlx::query("INSERT INTO graph.entity (id, prefix, number, module, entity_type, title, chip_state, visibility, acl_principals, data_class) VALUES ($1,$2,$3,$4,$5,$6,'todo',$7,$8,$9)")
            .bind(id).bind(prefix).bind(number).bind(module).bind(entity_type).bind(title).bind(visibility).bind(&principals).bind(data_class)
            .execute(self.test.admin()).await.unwrap();
        id
    }
    pub async fn link(&self, from: Uuid, to: Uuid, kind: &str) {
        sqlx::query("INSERT INTO graph.link (id, from_id, to_id, kind, source, created_by, created_via) VALUES ($1,$2,$3,$4,'user',$5,'{}'::jsonb)")
            .bind(Uuid::now_v7()).bind(from).bind(to).bind(kind).bind(user(1).as_uuid())
            .execute(self.test.admin()).await.unwrap();
    }

    pub async fn events(&self, kind: &str) -> Vec<sqlx::postgres::PgRow> {
        sqlx::query("SELECT * FROM events.outbox WHERE type = $1 ORDER BY occurred_at, id")
            .bind(kind)
            .fetch_all(self.test.admin())
            .await
            .unwrap()
    }

    /// A platform project (the registry's) with the given `(repo, base_branch)` bindings, in
    /// order; returns its id. Threads start in it by id or by its slug (`name` lower-cased with
    /// dashes).
    pub async fn pproject(&self, name: &str, repos: &[(&str, &str)]) -> Uuid {
        let id = Uuid::now_v7();
        let slug = name
            .to_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect::<String>();
        self.register_project(id, &slug, name).await;
        for (repo, base) in repos {
            self.bindings.bind(id, repo, base);
        }
        id
    }

    /// Puts a project in the fake registry and in `projects.project` (the foreign key of
    /// `threads.thread.platform_project_id` is real).
    pub async fn register_project(&self, id: Uuid, slug: &str, name: &str) {
        self.projects.add(id, slug, name);
        sqlx::query(
            "INSERT INTO projects.project (id, slug, name) VALUES ($1, $2, $3)
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(id)
        .bind(slug)
        .bind(name)
        .execute(self.test.admin())
        .await
        .unwrap();
    }

    /// Starts a thread as Ann with a plain goal.
    pub async fn start(&self, goal: &str) -> Thread {
        self.service
            .create(&self.cx(member(1)), start_input(goal))
            .await
            .unwrap()
    }
    /// The id of fictional user `n` as a string, for request bodies.
    pub fn deps_user(&self, n: u128) -> String {
        user(n).to_string()
    }
    /// Makes fictional user `n` an administrator in identity (the Inbox addresses admins by role).
    pub async fn make_admin(&self, n: u128) {
        sqlx::query("UPDATE identity.\"user\" SET role = 'admin' WHERE id = $1")
            .bind(user(n).as_uuid())
            .execute(self.test.admin())
            .await
            .unwrap();
    }
    /// Gives fictional user `n` a restricted class in identity (what `principal_for` reads).
    pub async fn hold(&self, n: u128, class: DataClass) {
        sqlx::query(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at)
             VALUES ($1, 'user', $2, $3, 'fictional test grant', $2, now())",
        )
        .bind(Uuid::now_v7())
        .bind(user(n).as_uuid())
        .bind(class.as_str())
        .execute(self.test.admin())
        .await
        .unwrap();
    }
    /// Takes the user's own grant of `class` away again (no event: a test of the sweep).
    pub async fn lose(&self, n: u128, class: DataClass) {
        sqlx::query(
            "UPDATE identity.\"grant\" SET revoked_at = now(), revoked_by = $1
             WHERE principal_kind = 'user' AND principal_id = $1 AND data_class = $2 AND revoked_at IS NULL",
        )
        .bind(user(n).as_uuid())
        .bind(class.as_str())
        .execute(self.test.admin())
        .await
        .unwrap();
    }
    /// A local group of fictional user `n`, granted `class`; returns the group id.
    pub async fn group_with(&self, n: u128, class: DataClass) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, $2, 'Fictional group', 'local')")
            .bind(id)
            .bind(format!("fictional-{id}"))
            .execute(self.test.admin())
            .await
            .unwrap();
        sqlx::query("INSERT INTO identity.group_member (group_id, user_id) VALUES ($1, $2)")
            .bind(id)
            .bind(user(n).as_uuid())
            .execute(self.test.admin())
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, granted_by, granted_at)
             VALUES ($1, 'group', $2, $3, 'fictional test grant', $4, now())",
        )
        .bind(Uuid::now_v7())
        .bind(id)
        .bind(class.as_str())
        .bind(user(4).as_uuid())
        .execute(self.test.admin())
        .await
        .unwrap();
        id
    }
    pub fn now(&self) -> Timestamp {
        wrapt_core::time::Clock::now(self.clock.as_ref())
    }
    pub fn advance(&self, secs: i64) {
        self.clock.advance(jiff::SignedDuration::from_secs(secs));
    }
    pub fn advance_ms(&self, ms: i64) {
        self.clock.advance(jiff::SignedDuration::from_millis(ms));
    }
    pub async fn thread_count(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM threads.thread")
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }
    pub async fn tx(&self) -> Tx {
        Tx::begin(self.test.db(), SCHEMA, &self.cx(member(1)))
            .await
            .unwrap()
    }
    /// A raw single-value query against the threads schema as the superuser.
    pub async fn scalar<T>(&self, sql: &str, bind: &str) -> T
    where
        T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
    {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(bind.to_owned())
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }
    /// Runs a statement as the superuser, binding the thread key's id when it uses `$1`.
    pub async fn exec(&self, sql: &str, thread_key: &str) {
        let id: Uuid = sqlx::query_scalar("SELECT id FROM threads.thread WHERE number = $1")
            .bind(number_of(thread_key))
            .fetch_one(self.test.admin())
            .await
            .unwrap();
        sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(id)
            .execute(self.test.admin())
            .await
            .unwrap();
    }
    /// Pretends the control plane reported the sandbox as suspended (frees its slot).
    pub async fn report_sandbox(&self, thread_key: &str, state: &str) {
        self.exec(
            &format!("UPDATE threads.sandbox SET state = '{state}' WHERE thread_id = $1"),
            thread_key,
        )
        .await;
    }
}

/// `ts` plus `secs` seconds.
pub fn plus(ts: Timestamp, secs: i64) -> Timestamp {
    Timestamp::from_jiff(ts.as_jiff() + jiff::SignedDuration::from_secs(secs))
}

pub fn number_of(key: &str) -> i64 {
    key.trim_start_matches("TH-").parse().unwrap()
}

pub fn start_input(goal: &str) -> CreateThread {
    serde_json::from_value(json!({ "goal": goal })).unwrap()
}
pub fn input(value: Value) -> CreateThread {
    serde_json::from_value(value).unwrap()
}

/// An in-memory `RunnerSecrets` with a spy on opens (no authorization: Threads checks that).
#[derive(Default)]
pub struct FakeRunnerSecrets {
    values: Mutex<std::collections::BTreeMap<(String, String), String>>,
    opens: Mutex<Vec<(String, String, PrincipalKind)>>,
}

impl FakeRunnerSecrets {
    pub fn put(&self, profile: &str, name: &str, value: &str) {
        self.values
            .lock()
            .unwrap()
            .insert((profile.to_owned(), name.to_owned()), value.to_owned());
    }
    pub fn get(&self, profile: &str, name: &str) -> Option<String> {
        self.values
            .lock()
            .unwrap()
            .get(&(profile.to_owned(), name.to_owned()))
            .cloned()
    }
    /// Every open as (profile, name, caller kind).
    pub fn opens(&self) -> Vec<(String, String, PrincipalKind)> {
        self.opens.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl wrapt_integrations_api::RunnerSecrets for FakeRunnerSecrets {
    async fn set(
        &self,
        _cx: &Ctx,
        profile: &str,
        name: &str,
        value: secrecy::SecretString,
    ) -> Result<(), wrapt_integrations_api::IntegrationsError> {
        use secrecy::ExposeSecret;
        self.put(profile, name, value.expose_secret());
        Ok(())
    }
    async fn delete(
        &self,
        _cx: &Ctx,
        profile: &str,
        name: &str,
    ) -> Result<bool, wrapt_integrations_api::IntegrationsError> {
        Ok(self
            .values
            .lock()
            .unwrap()
            .remove(&(profile.to_owned(), name.to_owned()))
            .is_some())
    }
    async fn names(
        &self,
        _cx: &Ctx,
        profile: &str,
    ) -> Result<Vec<String>, wrapt_integrations_api::IntegrationsError> {
        Ok(self
            .values
            .lock()
            .unwrap()
            .keys()
            .filter(|(p, _)| p == profile)
            .map(|(_, n)| n.clone())
            .collect())
    }
    async fn open(
        &self,
        cx: &Ctx,
        profile: &str,
        name: &str,
    ) -> Result<
        Option<wrapt_integrations_api::RunnerSecretValue>,
        wrapt_integrations_api::IntegrationsError,
    > {
        self.opens
            .lock()
            .unwrap()
            .push((profile.to_owned(), name.to_owned(), cx.principal().kind));
        Ok(self.get(profile, name).map(|v| {
            wrapt_integrations_api::RunnerSecretValue::new(secrecy::SecretString::from(v))
        }))
    }
}

/// The default GitHub access of a fixture: no App configured.
pub struct NoGithub;

#[async_trait::async_trait]
impl wrapt_integrations_api::GithubRepoAccess for NoGithub {
    async fn thread_token(
        &self,
        _cx: &wrapt_core::Ctx,
        _req: &wrapt_integrations_api::RepoTokenRequest,
    ) -> Result<wrapt_integrations_api::RepoTokenOutcome, wrapt_integrations_api::IntegrationsError>
    {
        Ok(wrapt_integrations_api::RepoTokenOutcome::NotConfigured)
    }
}

/// A GitHub access that lists a scripted installation (OV4h): the repositories can change between
/// calls, and the queries it saw are kept. Minting is not scripted: `NotConfigured`.
pub struct FakeInstallation {
    /// `(full_name, private, default_branch, connection)`, in any order.
    pub repos: Mutex<Vec<(String, bool, String, wrapt_integrations_api::ConnectionId)>>,
    /// The queries `installation_repositories` saw.
    pub queries: Mutex<Vec<wrapt_integrations_api::RepoListQuery>>,
    /// How many times `covers` was called.
    pub covers_calls: std::sync::atomic::AtomicUsize,
}

impl FakeInstallation {
    pub fn new(repos: &[(&str, bool, &str)]) -> Arc<Self> {
        let connection = wrapt_integrations_api::ConnectionId::new();
        Arc::new(Self {
            repos: Mutex::new(
                repos
                    .iter()
                    .map(|(n, p, b)| ((*n).to_owned(), *p, (*b).to_owned(), connection))
                    .collect(),
            ),
            queries: Mutex::default(),
            covers_calls: std::sync::atomic::AtomicUsize::new(0),
        })
    }
    /// The installation stops covering `repo`.
    pub fn drop_repo(&self, repo: &str) {
        self.repos
            .lock()
            .unwrap()
            .retain(|(n, ..)| !n.eq_ignore_ascii_case(repo));
    }
    /// The connection that lists the repositories.
    pub fn connection(&self) -> wrapt_integrations_api::ConnectionId {
        self.repos.lock().unwrap()[0].3
    }
}

#[async_trait::async_trait]
impl wrapt_integrations_api::GithubRepoAccess for FakeInstallation {
    async fn thread_token(
        &self,
        _cx: &wrapt_core::Ctx,
        _req: &wrapt_integrations_api::RepoTokenRequest,
    ) -> Result<wrapt_integrations_api::RepoTokenOutcome, wrapt_integrations_api::IntegrationsError>
    {
        Ok(wrapt_integrations_api::RepoTokenOutcome::NotConfigured)
    }

    async fn installation_repositories(
        &self,
        _cx: &wrapt_core::Ctx,
        query: &wrapt_integrations_api::RepoListQuery,
    ) -> Result<wrapt_integrations_api::RepoListOutcome, wrapt_integrations_api::IntegrationsError>
    {
        self.queries.lock().unwrap().push(query.clone());
        let mut all = self.repos.lock().unwrap().clone();
        all.sort_by_key(|(n, ..)| n.to_lowercase());
        let needle = query.q.as_ref().map(|q| q.to_lowercase());
        let limit = usize::from(query.limit.clamp(1, 200));
        let mut items: Vec<_> = all
            .into_iter()
            .filter(|(n, ..)| {
                let lower = n.to_lowercase();
                query.after.as_ref().is_none_or(|a| lower > *a)
                    && needle.as_ref().is_none_or(|q| lower.contains(q.as_str()))
            })
            .map(|(full_name, private, default_branch, connection_id)| {
                wrapt_integrations_api::RepoSummary {
                    full_name,
                    private,
                    default_branch,
                    connection_id,
                }
            })
            .take(limit + 1)
            .collect();
        let next = (items.len() > limit).then(|| {
            items.truncate(limit);
            items[limit - 1].full_name.to_lowercase()
        });
        Ok(wrapt_integrations_api::RepoListOutcome::Listed {
            items,
            next,
            refreshed: query.refresh,
        })
    }

    async fn covers(
        &self,
        _cx: &wrapt_core::Ctx,
        repos: &[String],
    ) -> Result<std::collections::BTreeSet<String>, wrapt_integrations_api::IntegrationsError> {
        self.covers_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let known: Vec<String> = self
            .repos
            .lock()
            .unwrap()
            .iter()
            .map(|(n, ..)| n.to_lowercase())
            .collect();
        Ok(repos
            .iter()
            .filter(|r| known.contains(&r.to_lowercase()))
            .cloned()
            .collect())
    }
}

/// A fake of the personal credentials: a credential per (provider, user), changeable between
/// calls, with an optional hook that runs inside `credential_of` (to land a concurrent change in
/// the middle of a delivery). `set` and `remove` are the provider `acme`; `set_for` and
/// `remove_for` name another provider.
#[derive(Default)]
pub struct FakePersonalKeys {
    keys: Mutex<std::collections::HashMap<(String, Uuid), (String, String)>>,
    fail: AtomicBool,
    asked: Mutex<Vec<Uuid>>,
    asked_providers: Mutex<Vec<String>>,
    hook: Mutex<Option<Hook>>,
}

type Hook =
    Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> + Send + Sync>;

impl FakePersonalKeys {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }
    pub fn set(&self, user: UserId, token: &str, base_url: &str) {
        self.set_for("acme", user, token, base_url);
    }
    pub fn set_for(&self, provider: &str, user: UserId, token: &str, base_url: &str) {
        self.keys.lock().unwrap().insert(
            (provider.to_owned(), user.as_uuid()),
            (token.to_owned(), base_url.to_owned()),
        );
    }
    pub fn remove(&self, user: UserId) {
        self.remove_for("acme", user);
    }
    pub fn remove_for(&self, provider: &str, user: UserId) {
        self.keys
            .lock()
            .unwrap()
            .remove(&(provider.to_owned(), user.as_uuid()));
    }
    pub fn fail(&self, on: bool) {
        self.fail.store(on, Ordering::SeqCst);
    }
    /// The users `credential_of` was asked about, in order.
    pub fn asked(&self) -> Vec<Uuid> {
        self.asked.lock().unwrap().clone()
    }
    /// The providers `credential_of` was asked about, in order.
    pub fn asked_providers(&self) -> Vec<String> {
        self.asked_providers.lock().unwrap().clone()
    }
    /// Runs once, after the key is chosen and before `credential_of` returns.
    pub fn after_choice(&self, hook: Hook) {
        *self.hook.lock().unwrap() = Some(hook);
    }
}

#[async_trait]
impl wrapt_integrations_api::PersonalCredentials for FakePersonalKeys {
    async fn credential_of(
        &self,
        _cx: &Ctx,
        provider: &str,
        user: Uuid,
    ) -> Result<
        Option<wrapt_integrations_api::PersonalCredential>,
        wrapt_integrations_api::IntegrationsError,
    > {
        self.asked.lock().unwrap().push(user);
        self.asked_providers
            .lock()
            .unwrap()
            .push(provider.to_owned());
        if self.fail.load(Ordering::SeqCst) {
            return Err(wrapt_integrations_api::IntegrationsError::Internal);
        }
        let key = self
            .keys
            .lock()
            .unwrap()
            .get(&(provider.to_owned(), user))
            .cloned()
            .map(|(t, b)| wrapt_integrations_api::PersonalCredential {
                token: secrecy::SecretString::from(t),
                base_url: b,
            });
        let hook = self.hook.lock().unwrap().take();
        if let Some(hook) = hook {
            hook().await;
        }
        Ok(key)
    }
}

/// An in-memory files service (ADR-0014): tests seed it with file metadata and bytes; `get`
/// answers what was seeded, whatever its status, so the checks of Threads see pending files too.
#[derive(Default)]
pub struct FakeFiles {
    files: Mutex<std::collections::BTreeMap<Uuid, (wrapt_files_api::FileMeta, Vec<u8>)>>,
}

impl FakeFiles {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Seeds a ready attachment of `owner` (`TH-1`) named `name` with `bytes`.
    pub fn ready(&self, owner: &str, name: &str, bytes: &[u8]) -> Uuid {
        self.seed(
            owner,
            name,
            bytes,
            wrapt_files_api::FileStatus::Ready,
            wrapt_files_api::Purpose::Attachment,
        )
    }

    /// Seeds a file with any status and purpose.
    pub fn seed(
        &self,
        owner: &str,
        name: &str,
        bytes: &[u8],
        status: wrapt_files_api::FileStatus,
        purpose: wrapt_files_api::Purpose,
    ) -> Uuid {
        let id = Uuid::now_v7();
        let meta = wrapt_files_api::FileMeta {
            id,
            owner_ref: owner.to_owned(),
            purpose,
            filename: name.to_owned(),
            content_type: "text/plain".to_owned(),
            size_bytes: bytes.len() as u64,
            sha256: None,
            status,
            legal_hold: false,
            created_at: Timestamp::from_microsecond(0).unwrap(),
            created_by: user(1).as_uuid(),
            agent_ref: None,
            content_url: format!("/api/v1/files/{id}/content"),
        };
        self.files
            .lock()
            .unwrap()
            .insert(id, (meta, bytes.to_vec()));
        id
    }

    /// The bytes of a seeded file.
    pub fn bytes(&self, id: Uuid) -> Option<Vec<u8>> {
        self.files.lock().unwrap().get(&id).map(|f| f.1.clone())
    }
}

#[async_trait]
impl wrapt_files_api::FilesService for FakeFiles {
    async fn register_upload(
        &self,
        _cx: &Ctx,
        _req: wrapt_files_api::RegisterUpload,
    ) -> Result<wrapt_files_api::UploadTicket, wrapt_files_api::FilesError> {
        Err(wrapt_files_api::FilesError::Unavailable)
    }
    async fn upload(
        &self,
        _cx: &Ctx,
        _upload_id: Uuid,
    ) -> Result<wrapt_files_api::UploadState, wrapt_files_api::FilesError> {
        Err(wrapt_files_api::FilesError::Unavailable)
    }
    async fn refresh_upload(
        &self,
        _cx: &Ctx,
        _upload_id: Uuid,
        _parts: Option<Vec<u32>>,
    ) -> Result<wrapt_files_api::UploadUrls, wrapt_files_api::FilesError> {
        Err(wrapt_files_api::FilesError::Unavailable)
    }
    async fn complete_upload(
        &self,
        _cx: &Ctx,
        _upload_id: Uuid,
        _parts: Vec<wrapt_files_api::CompletedPart>,
    ) -> Result<wrapt_files_api::FileMeta, wrapt_files_api::FilesError> {
        Err(wrapt_files_api::FilesError::Unavailable)
    }
    async fn get(
        &self,
        _cx: &Ctx,
        file_id: Uuid,
    ) -> Result<wrapt_files_api::FileMeta, wrapt_files_api::FilesError> {
        self.files
            .lock()
            .unwrap()
            .get(&file_id)
            .map(|f| f.0.clone())
            .ok_or(wrapt_files_api::FilesError::NotFound)
    }
    async fn list_for_owner(
        &self,
        _cx: &Ctx,
        owner_ref: &wrapt_core::refs::Ref,
    ) -> Result<Vec<wrapt_files_api::FileMeta>, wrapt_files_api::FilesError> {
        let owner = owner_ref.to_string();
        Ok(self
            .files
            .lock()
            .unwrap()
            .values()
            .filter(|f| f.0.owner_ref == owner)
            .map(|f| f.0.clone())
            .collect())
    }
    async fn download_url(
        &self,
        _cx: &Ctx,
        _file_id: Uuid,
    ) -> Result<wrapt_files_api::DownloadUrl, wrapt_files_api::FilesError> {
        Err(wrapt_files_api::FilesError::Unavailable)
    }
    async fn delete(&self, _cx: &Ctx, _file_id: Uuid) -> Result<(), wrapt_files_api::FilesError> {
        Err(wrapt_files_api::FilesError::Unavailable)
    }
    async fn set_legal_hold(
        &self,
        _cx: &Ctx,
        _file_id: Uuid,
        _hold: bool,
    ) -> Result<wrapt_files_api::FileMeta, wrapt_files_api::FilesError> {
        Err(wrapt_files_api::FilesError::Unavailable)
    }
}
