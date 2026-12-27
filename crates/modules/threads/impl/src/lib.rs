//! Threads registration items (ADR-0002, PRD-04). The composition root owns the adapter. This
//! skeleton holds the schema, the graph registration, the runtime settings and the pure status
//! machine; behaviour (lifecycle service, seat pool, ingest, internal routes, jobs) arrives with the
//! later groups of plan AG6a.

pub mod acl;
pub mod acl_sweep;
pub mod admission;
pub mod adoption;
pub mod approvals;
mod attachments;
mod builtin_skills;
pub use builtin_skills::names as builtin_skill_names;
pub mod chat;
mod console;
pub mod consumers;
mod contain;
mod credential_reqs;
pub mod egress;
mod events;
pub mod github_tokens;
pub mod grants;
pub mod harness;
mod http;
mod http_admin;
mod http_chat;
mod http_joins;
mod http_lima_runner;
mod http_local_runner;
mod http_pairings;
mod http_pool;
mod http_projects;
mod http_runners;
mod http_servers;
mod http_skills;
mod inbox;
mod jobs;
pub mod kill;
mod late;
pub mod lifecycle;
mod loop_expire;
mod loop_host;
mod loop_report;
mod mcp;
pub mod pool;
mod pr_checks;
mod pr_refresh;
mod privacy;
mod repo;
pub mod retention_logs;
pub mod runner;
pub mod sandbox;
mod search;
pub mod seats;
mod service;
mod settings;
mod skills_format;
mod source;
pub mod stream;
pub mod sweeps;
mod thread_repos;
mod trash;
mod view;

pub use admission::{LeaseProvider, SeatConnection, SeatPreview, no_pool};
pub use attachments::{LateAttachments, MAX_FILE_BYTES, MAX_PER_MESSAGE, attachment_policy};
pub use contain::{ContainArgs, KIND as CONTAIN_KIND, contain_job};
pub use harness::{HarnessSource, ProjectFilter, RegistryHarness, no_harness};
pub use inbox::{InboxLink, InboxResolver, condition_checks, inbox_describers, inbox_types};
pub use jobs::{
    FIRST_INPUT_RELEASE_KIND, GITHUB_TOKENS_KIND, LOOP_RUN_EXPIRE_KIND, acl_sweep_job,
    acl_sweep_schedule, agent_catalog_refresh_job, agent_catalog_refresh_schedule,
    approval_timeout_job, approval_timeout_schedule, cloud_servers_job, cloud_servers_schedule,
    dispatch_job, dispatch_schedule, event_partitions_job, event_partitions_schedule,
    first_input_release_job, first_input_release_schedule, github_tokens_job,
    github_tokens_schedule, grants_reconcile_job, grants_reconcile_schedule, grants_renew_job,
    grants_renew_schedule, health_job, health_schedule, idle_suspend_job, idle_suspend_schedule,
    loop_run_expire_job, loop_run_expire_schedule, release_watchdog_job, release_watchdog_schedule,
    tiering_job, tiering_schedule, ttl_job, ttl_schedule, uncool_job, uncool_schedule, waiting_job,
    waiting_schedule,
};
pub use late::LateThreads;
pub use loop_expire::{LOOP_RUN_ENDED, loop_run_expire};
pub use loop_host::loop_run_host;
pub use loop_report::{LOOP_RUN_REPORT_KIND, LoopsLink, loop_run_report_job};
pub use pr_checks::{KIND as PR_CHECKS_KIND, PrChecksArgs, pr_checks_job};
pub use pr_refresh::{KIND as PR_REFRESH_KIND, PrRefreshArgs, pr_refresh_job};
/// The model catalogs and the port that lists the agents on this computer (OS5b-1).
pub use service::catalog as agent_catalog;
pub use service::migrate_projects::{
    self, MERGE_KIND as PROJECTS_MERGE_KIND, projects_merge_job, projects_merge_schedule,
};
pub use service::{LoopRunError, LoopRunSpec, LoopRunThread, create_loop_run, render_prompt};
pub use settings::{
    CODEX_ENABLED, DEFAULT_AGENT, DEFAULT_RUNNER, DEFAULT_SIZE_SETTING, ENABLED,
    IDLE_SUSPEND_MINUTES, LOOP_RESERVED, MAX_RUNNING, OPENCODE_ENABLED, reserved_slots, settings,
};
pub use thread_repos::thread_repositories;

use std::sync::Arc;

use wrapt_core::time::Clock;
use wrapt_db::{Db, Schema, migrate::MigratorSpec};
use wrapt_events::{Emitter, EventSpec, Events, ModuleEvents};
use wrapt_graph::{Graph, ModuleGraph, PrefixSpec, RegistrySource};
use wrapt_identity::Identity;
use wrapt_settings::Settings;
use wrapt_threads_api::{
    ApprovalRequestedV1, ApprovalRequestedV2, ApprovalResolvedV1, BucketRemovedV1, BucketRemovedV2,
    BucketStatusChangedV1, LeaseAcquiredV1, LeaseReleasedV1, LeaseRotatedV1, MODULE,
    MessagePostedV1, PREFIX, PrChecksChangedV1, PrLinkedV1, PrStateChangedV1, RunnerChangedV1,
    SkillEventV1, SkillsetUpdatedV1, SubagentFinishedV1, SubagentStartedV1, ThreadContainedV1,
    ThreadCreatedV1, ThreadCreatedV2, ThreadDriverChangedV1, ThreadFailedV1, ThreadFinishedV1,
    ThreadHandedOverV1, ThreadHandoverDeclinedV1, ThreadHandoverRequestedV1, ThreadProvisionedV1,
    ThreadQueuedV1, ThreadResumedV1, ThreadStatusChangedV1, ThreadSuspendedV1, ThreadTtlWarningV1,
    ThreadUpdatedV1, ThreadWaitingForReplyV1, ThreadsService,
};

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("threads");
/// Embedded forward-only migrations, including derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The thread prefix. Threads add no link kinds of their own: `works_on` and `attached` are
/// platform kinds.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: PREFIX,
            module: MODULE,
            entity_type: "thread",
            children: &[],
            autodetect: true,
            route: "/threads/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[],
    }
}

/// The Threads domain events, version 1 (plan D18). Pool, ingest, approval, PR, lease and
/// egress events arrive with the groups that emit them. Every event carries the thread's ACL
/// snapshot; `threads.thread.updated` also announces every change of who can see a thread.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("threads.thread.created")
                .version::<ThreadCreatedV1>(1)
                .version_upcast::<ThreadCreatedV2>(2, Ok)
                .activity(),
            EventSpec::new("threads.thread.queued").version::<ThreadQueuedV1>(1),
            EventSpec::new("threads.thread.provisioned").version::<ThreadProvisionedV1>(1),
            EventSpec::new("threads.thread.status_changed").version::<ThreadStatusChangedV1>(1),
            EventSpec::new("threads.thread.suspended").version::<ThreadSuspendedV1>(1),
            EventSpec::new("threads.thread.resumed").version::<ThreadResumedV1>(1),
            EventSpec::new("threads.thread.failed")
                .version::<ThreadFailedV1>(1)
                .activity(),
            EventSpec::new("threads.thread.finished")
                .version::<ThreadFinishedV1>(1)
                .activity(),
            EventSpec::new("threads.thread.waiting_for_reply")
                .version::<ThreadWaitingForReplyV1>(1),
            EventSpec::new("threads.thread.ttl_warning").version::<ThreadTtlWarningV1>(1),
            EventSpec::new("threads.thread.updated").version::<ThreadUpdatedV1>(1),
            EventSpec::new("threads.thread.handover_requested")
                .version::<ThreadHandoverRequestedV1>(1),
            EventSpec::new("threads.thread.handover_declined")
                .version::<ThreadHandoverDeclinedV1>(1),
            EventSpec::new("threads.thread.handed_over")
                .version::<ThreadHandedOverV1>(1)
                .activity(),
            EventSpec::new("threads.thread.driver_changed").version::<ThreadDriverChangedV1>(1),
            EventSpec::new("threads.message.posted").version::<MessagePostedV1>(1),
            EventSpec::new("threads.subagent.started").version::<SubagentStartedV1>(1),
            EventSpec::new("threads.subagent.finished").version::<SubagentFinishedV1>(1),
            EventSpec::new("threads.approval.requested")
                .version::<ApprovalRequestedV1>(1)
                .version_upcast::<ApprovalRequestedV2>(2, Ok),
            EventSpec::new("threads.approval.resolved").version::<ApprovalResolvedV1>(1),
            EventSpec::new("threads.lease.acquired").version::<LeaseAcquiredV1>(1),
            EventSpec::new("threads.lease.rotated").version::<LeaseRotatedV1>(1),
            EventSpec::new("threads.lease.released").version::<LeaseReleasedV1>(1),
            EventSpec::new("threads.bucket.status_changed").version::<BucketStatusChangedV1>(1),
            EventSpec::new("threads.bucket.removed")
                .version::<BucketRemovedV1>(1)
                .version_upcast::<BucketRemovedV2>(2, Ok),
            EventSpec::new("threads.runner.changed").version::<RunnerChangedV1>(1),
            EventSpec::new("threads.thread.contained").version::<ThreadContainedV1>(1),
            EventSpec::new("threads.skillset.updated").version::<SkillsetUpdatedV1>(1),
            EventSpec::new("threads.skill.created").version::<SkillEventV1>(1),
            EventSpec::new("threads.skill.updated").version::<SkillEventV1>(1),
            EventSpec::new("threads.skill.deleted").version::<SkillEventV1>(1),
            EventSpec::new("threads.pr.linked")
                .version::<PrLinkedV1>(1)
                .activity(),
            EventSpec::new("threads.pr.state_changed").version::<PrStateChangedV1>(1),
            EventSpec::new("threads.pr.checks_changed").version::<PrChecksChangedV1>(1),
        ],
        describer: Some(Arc::new(events::ThreadDescriber)),
    }
}

/// Platform handles needed by Threads; contains no composition-root dependency.
#[derive(Clone)]
pub struct ThreadsDeps {
    /// Application pool.
    pub db: Db,
    /// Graph handle, including its outbox sink.
    pub graph: Graph,
    /// Events emitted inside Threads transactions.
    pub events: Events,
    /// User lookup and agent grants.
    pub identity: Identity,
    /// Runtime values and kill switch.
    pub settings: Settings,
    /// The clock all operations and jobs use.
    pub clock: Arc<dyn Clock>,
    /// The seat-lease seam of admission (plan D3): [`pool::pool`] in production, [`no_pool`] or a
    /// fake in tests.
    pub leases: Arc<dyn LeaseProvider>,
    /// The seat secret store (plan D7): sealed at rest under `[threads] seat_key`.
    pub seats: Arc<dyn seats::SeatSecrets>,
    /// The seat health probe (plan D6); a fake in tests, the provider call in production.
    pub probe: Arc<dyn seats::SeatProbe>,
    /// The repositories threads may work on (`[threads] repos`).
    pub repos: Vec<String>,
    /// Whether the server's configuration file enables the host-worktree runner
    /// (`[runners.host] enabled`, OS4d prohibition 1). Read from the file only; creating,
    /// enabling or announcing a `host` profile is refused while it is `false`.
    pub host_runner_enabled: bool,
    /// `[runners.host] agent_user`: the OS user the host runner runs agents as; `None` means the
    /// server's own user. Shown as `runs_as` in the admin runner view.
    pub host_agent_user: Option<String>,
    /// The company modules that are installed (plan threads-ux-v2 D4): every grant carries the
    /// scopes and toolsets of each of them.
    pub company_modules: Vec<grants::CompanyModule>,
    /// Whether a company module's plugin is enabled right now (ADR-0115, PL7): a grant carries
    /// the scopes and toolsets of the installed modules that are also enabled when it is issued
    /// (a disabled Tasks is not granted).
    pub module_probe: Arc<dyn wrapt_plugins_api::ModuleProbe>,
    /// Where committed chat events and deltas are published for live subscribers (plan D5):
    /// the realtime streams in the server, [`stream::NoSink`] elsewhere. Publishing is an
    /// optimisation; the stream's head reconciliation delivers what was not published.
    pub sink: Arc<dyn stream::StreamSink>,
    /// The jobs handle, bound once the registry is built; containment enqueues
    /// `threads.contain` through it (plan D12).
    pub jobs: wrapt_jobs::LateJobs,
    /// Each person's own credential per provider (OS7d-1):
    /// `GET /sandbox/{id}/credentials` delivers the credentials of the thread's owner, never
    /// anyone else's and never a shared one.
    pub personal_credentials: Arc<dyn wrapt_integrations_api::PersonalCredentials>,
    /// Per-thread GitHub tokens (SV3 D20): the integrations service's [`GithubRepoAccess`] in the
    /// server; an implementation answering `NotConfigured` in tests.
    ///
    /// [`GithubRepoAccess`]: wrapt_integrations_api::GithubRepoAccess
    pub github: Arc<dyn wrapt_integrations_api::GithubRepoAccess>,
    /// The secrets runner profiles name with `store:NAME` (OS4b-4): the admin path writes them
    /// and the control plane's delivery route opens them; the integrations service in the
    /// server, an in-memory fake in tests.
    pub runner_secrets: Arc<dyn wrapt_integrations_api::RunnerSecrets>,
    /// Creating and removing servers at a cloud provider (OV4d): the integrations service in the
    /// server, [`wrapt_integrations_api::NoCloudServers`] (or a fake) elsewhere. Threads reaches
    /// DigitalOcean only through this trait (ADR-0002).
    pub cloud_servers: Arc<dyn wrapt_integrations_api::CloudServers>,
    /// Tells the Tasks module about a pull request linked to a thread's task (plan D15):
    /// [`no_pr_linker`] until WK3 provides `tasks.link`.
    pub pr_linker: Arc<dyn TaskPrLinker>,
    /// GitHub reads (TC9a): the manual pull request link reads the pull request's state once, so
    /// the link starts with the state GitHub reports; the integrations service in the server, a
    /// scripted fake in tests.
    pub github_api: Arc<dyn wrapt_integrations_api::GithubApi>,
    /// The Loops service that loop-run endings are reported to (`sandbox_finished`), bound once
    /// by the composition root where it builds Loops; `threads.loop_run.report` retries until then.
    pub loops: LoopsLink,
    /// Resolves the Inbox alert of a removed bucket; bound by the composition root once the
    /// shell's Inbox exists. Until then (and in tests without one) nothing is resolved.
    pub inbox: InboxLink,
    /// The console's recordings (ADR-0019): the privacy handler purges the recordings of the
    /// threads it erases through it; the composition root passes the console service.
    pub console: Arc<dyn wrapt_console_api::ConsoleService>,
    /// The privacy service (ADR-0019): `threads.tiering` asks it which threads are under legal
    /// hold and leaves those alone.
    pub privacy: Arc<dyn wrapt_privacy_api::PrivacyService>,
    /// The projects registry's resource bindings (ADR-0112 "Repos are bindings"): the repos of a
    /// platform project are its `github_repo` bindings, and the merge job binds the legacy
    /// Threads projects' repos through it.
    pub bindings: Arc<dyn wrapt_projects_api::ResourceBindings>,
    /// The registry's lookup of a project by slug or id (ADR-0112): every request that names a
    /// project goes through `wrapt_projects_api::resolve_project` with it.
    pub directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    /// The registry's service, read as the caller: the caller's projects for the start dialog and
    /// a project's members, which say who may edit its skillset.
    pub projects: Arc<dyn wrapt_projects_api::ProjectsService>,
    /// The plugin harness content a thread is bound with (PL6, ADR-0115): enabled harness and
    /// skill-pack content when a thread's first binding pins it, the pinned version afterwards.
    /// [`no_harness`] when the plugins service is not part of the build.
    pub harness: Arc<dyn HarnessSource>,
    /// The managed local runner (OV2, ADR-0123 section 3): the facts, doctor, start, stop and
    /// state of its supervisor. [`wrapt_threads_api::RefusingLocalRunner`] until the server
    /// binds the real one.
    pub local_runner: Arc<dyn wrapt_threads_api::LocalRunnerHost>,
    /// The Lima runner (OV4i, ADR-0125 section 3): the machine's facts and the wake-ups of the
    /// process that holds it. [`wrapt_threads_api::RefusingLimaRunner`] until the server binds
    /// the real one.
    pub lima_runner: Arc<dyn wrapt_threads_api::LimaRunnerHost>,
    /// Pairing a machine as a runner (OV4b): the `[threads.pairing]` settings and the client
    /// Wrapt dials machines with. [`runner::pairing::PairingRuntime::default`] has pairing
    /// unconfigured.
    pub pairing: Arc<runner::pairing::PairingRuntime>,
    /// The platform files service (ADR-0014): the files a message names are read through it
    /// (threads-composer TC6). The composition root passes the same service Tasks and Notes use.
    pub files: Arc<dyn wrapt_files_api::FilesService>,
    /// Lists the agents' models with their own CLIs on the computer the server runs on (OS5b-1
    /// D1): the app's host source where the managed local runner's toolchain bundle resolves,
    /// [`agent_catalog::no_catalog_source`] elsewhere, a fake in tests.
    pub agent_catalog: Arc<dyn agent_catalog::AgentCatalogSource>,
}

/// Records a pull request linked to a thread on the tasks the thread works on. Called once per
/// new link, after it is stored; a failure is logged and never undoes the link.
#[async_trait::async_trait]
pub trait TaskPrLinker: Send + Sync {
    /// `thread` is the key (`TH-n`), `tasks` the keys of the tasks it `works_on`.
    ///
    /// # Errors
    /// Whatever the implementation cannot do; the caller only logs it.
    async fn link(
        &self,
        thread: &str,
        pr: &wrapt_threads_api::PrLinkView,
        tasks: &[String],
    ) -> Result<(), wrapt_threads_api::ThreadsError>;
}

struct NoPrLinker;

#[async_trait::async_trait]
impl TaskPrLinker for NoPrLinker {
    async fn link(
        &self,
        _thread: &str,
        _pr: &wrapt_threads_api::PrLinkView,
        _tasks: &[String],
    ) -> Result<(), wrapt_threads_api::ThreadsError> {
        Ok(())
    }
}

/// The default [`TaskPrLinker`]: does nothing (Tasks has no `tasks.link` yet).
#[must_use]
pub fn no_pr_linker() -> Arc<dyn TaskPrLinker> {
    Arc::new(NoPrLinker)
}

impl ThreadsDeps {
    /// The installed company modules in the fixed order of [`wrapt_threads_api::DataSource::ALL`];
    /// none for a guest, whose threads run without company data (plan D4).
    #[must_use]
    pub(crate) fn modules_for(&self, guest: bool) -> Vec<grants::CompanyModule> {
        if guest {
            return Vec::new();
        }
        grants::CompanyModule::ALL
            .iter()
            .copied()
            .filter(|m| self.company_modules.contains(m))
            .filter(|m| self.module_probe.enabled(m.as_str()))
            .collect()
    }

    /// The installed company modules that are enabled now, as a grant carries them.
    #[must_use]
    pub(crate) fn granted_modules(&self) -> Vec<grants::CompanyModule> {
        self.company_modules
            .iter()
            .copied()
            .filter(|m| self.module_probe.enabled(m.as_str()))
            .collect()
    }
}

impl std::fmt::Debug for ThreadsDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThreadsDeps").finish_non_exhaustive()
    }
}

/// The module's authoritative registry rows for the graph consistency job.
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(source::ThreadsSource::new(db))
}

pub use console::console_access;
pub use mcp::mcp_tools;
pub use privacy::{TRANSCRIPTS_RULE, TRASH_RULE, ThreadsPrivacy, privacy_entry};
pub use search::search_provider;

/// The Threads service over `deps`.
#[must_use]
pub fn service(deps: ThreadsDeps) -> Arc<dyn ThreadsService> {
    Arc::new(service::Service::new(deps))
}

/// The skills library service over `deps` (ADR-0094).
#[must_use]
pub fn skills_service(deps: ThreadsDeps) -> Arc<dyn wrapt_threads_api::SkillsService> {
    Arc::new(service::Service::new(deps))
}

/// The REST routes.
#[must_use]
pub fn routes(deps: ThreadsDeps) -> wrapt_http::ApiRouter {
    http::routes(service::Service::new(deps))
}

/// Handover steps other groups drive.
pub mod handover {
    pub use crate::service::complete_scrubbing;
}
