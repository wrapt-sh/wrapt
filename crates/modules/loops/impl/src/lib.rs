//! Implementation of the `loops` module (PRD-05, ADR-0056). This crate exports only
//! **registration items**, typed by platform crates, and the service constructor; the root-owned
//! adapter `crates/apps/app/src/modules/loops.rs` feeds them to the `AppBuilder` (ADR-0002
//! enforcement 2). Everything else is `pub(crate)`.
//!
//! The module holds the loop, its versions and triggers, the declared access and policies,
//! templates, the lifecycle, the schedule sync and the registrations, and the run engine:
//! admission, the run workflow (`prepare`, a body's steps, `finish`, `abort`), retries, the
//! reconciler and the run reads. Run bodies implement [`RunBody`] and are registered with
//! [`Bodies`].

mod adoption;
mod bodies;
mod definition;
mod demo;
mod egress;
mod engine;
mod event_trigger;
mod events;
mod feedback;
mod fields;
mod http;
mod inbox;
mod integrations;
mod jobs;
mod mcp;
pub mod migrate_projects;
mod plugin_tools;
mod privacy;
mod repo;
mod scope;
mod search;
mod seed;
mod service;
mod settings;
mod source;
mod templates;

pub use adoption::{LateAdoption, module_adoption};
pub use bodies::{
    AGENT_PROMPTS, AGENT_RUN_HIGH, AGENT_RUN_LOW, AGENT_RUN_MEDIUM, AGENT_RUN_XHIGH, AgentBody,
    CampaignsPacingDigest, SANDBOX_FINISHED, SandboxBody, WeeklyDigest, agent_routes, route_for,
};
#[doc(hidden)]
pub use definition::allowed_tools as frozen_allowed_tools;
#[doc(hidden)]
pub use definition::frozen_policies;
pub use demo::{DemoApply, DemoRemoval, apply_demo, demo_status, remove_demo};
pub use egress::{EGRESS_DENIED, LoopsEgress};
pub use engine::{
    ABORT, Bodies, BodyNext, FINISH, LoopWorkflow, LoopsRunGate, MAX_PREVIEW_BYTES, PREPARE,
    RunBody, RunCx, RunData, RunError, RunWriter, TriggerContext, Written, bounded_preview,
    effect_key, grant_parts,
};
pub use event_trigger::{EVENTS, LateEventTriggers, event_trigger_consumer};
pub use feedback::{SUGGESTION_EVENTS, feedback_consumer};
pub use inbox::{inbox_describers, inbox_types};
/// Registers the integration providers `owner` offers, so loops and templates may declare them
/// (`reads.integrations`). Replaces the owner's earlier list; idempotent.
pub fn register_integrations(owner: &str, providers: &[String]) {
    integrations::register(owner, providers);
}

/// Drops the providers `owner` registered with [`register_integrations`]. Idempotent.
pub fn unregister_integrations(owner: &str) {
    integrations::unregister(owner);
}

pub use jobs::{fire_job, reconcile_job, reconcile_schedule, stop_host_job, sync_job};
pub use mcp::{LateLoops, mcp_tools};
pub use migrate_projects::{
    BACKFILL_KIND as PROJECTS_BACKFILL_KIND, projects_backfill_job, projects_backfill_schedule,
};
pub use plugin_tools::{CatalogError, CatalogTool, NoPluginTools, PluginToolCatalog};
pub use privacy::{LoopsPrivacy, TRANSCRIPTS_RULE, privacy_entry};
pub use search::search_provider;
pub use seed::{SeedInputs, seed};
pub use settings::{ENABLED, settings};
#[doc(hidden)]
pub use templates::register_test_template;
pub use templates::{
    TemplateError, check_plugin_templates, check_template, register_plugin_templates,
    unregister_plugin_templates,
};

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use wrapt_core::time::Clock;
use wrapt_db::{Db, Schema, migrate::MigratorSpec};
use wrapt_events::{Emitter, EventSpec, Events, ModuleEvents};
use wrapt_graph::{ChildSpec, Graph, ModuleGraph, PrefixSpec, RegistrySource};
use wrapt_identity::Identity;
use wrapt_jobs::LateJobs;
use wrapt_loops_api::{
    HostError, HostRun, LoopArchivedV1, LoopCreatedV1, LoopPausedV1, LoopPausedV2, LoopResumedV1,
    LoopResumedV2, LoopRunHost, LoopRunRequest, LoopUpdatedV1, LoopVersionPublishedV1,
    LoopsService, MODULE, PREFIX, RUN_CHILD, RunCancelledV1, RunCancelledV2, RunFailedV1,
    RunFailedV2, RunNeedsReviewV1, RunNeedsReviewV2, RunQueuedV1, RunQueuedV2, RunSkippedV1,
    RunSkippedV2, RunStartedV1, RunStartedV2, RunSucceededV1, RunSucceededV2,
};
use wrapt_notes_api::NotesService;
use wrapt_settings::Settings;
use wrapt_shell_api::ProposalService;
use wrapt_tasks_api::TasksService;

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("loops");
/// Embedded forward-only migrations, including derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The job kind that converges a loop's schedules.
pub const SYNC_KIND: &str = "loops.sync_schedules";
/// The job kind a cron trigger's schedule enqueues.
pub const FIRE_KIND: &str = "loops.fire";
/// The static schedule's job that reconciles runs.
pub const RECONCILE_KIND: &str = "loops.reconcile_runs";
/// The job that stops a finished run's host session.
pub const STOP_HOST_KIND: &str = "loops.stop_host";

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The loop prefix with its child kind `run` (`L-3/run-42`); runs open at
/// `/loops/{key}/runs/{number}`.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: PREFIX,
            module: MODULE,
            entity_type: "loop",
            children: &[ChildSpec {
                kind: RUN_CHILD,
                route: "/loops/{key}/runs/{number}",
            }],
            autodetect: true,
            route: "/loops/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[],
    }
}

/// Every event of PRD-05 §10 and the two the design adds, version 1. Loop events and failed
/// runs produce activity.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(events::LOOP_CREATED)
                .version::<LoopCreatedV1>(1)
                .activity(),
            EventSpec::new(events::LOOP_UPDATED)
                .version::<LoopUpdatedV1>(1)
                .activity(),
            EventSpec::new(events::LOOP_VERSION_PUBLISHED)
                .version::<LoopVersionPublishedV1>(1)
                .activity(),
            EventSpec::new(events::LOOP_PAUSED)
                .version::<LoopPausedV1>(1)
                .version_upcast::<LoopPausedV2>(2, Ok)
                .activity(),
            EventSpec::new(events::LOOP_RESUMED)
                .version::<LoopResumedV1>(1)
                .version_upcast::<LoopResumedV2>(2, Ok)
                .activity(),
            EventSpec::new(events::LOOP_ARCHIVED)
                .version::<LoopArchivedV1>(1)
                .activity(),
            EventSpec::new(events::RUN_QUEUED)
                .version::<RunQueuedV1>(1)
                .version_upcast::<RunQueuedV2>(2, Ok),
            EventSpec::new(events::RUN_STARTED)
                .version::<RunStartedV1>(1)
                .version_upcast::<RunStartedV2>(2, Ok),
            EventSpec::new(events::RUN_SKIPPED)
                .version::<RunSkippedV1>(1)
                .version_upcast::<RunSkippedV2>(2, Ok),
            EventSpec::new(events::RUN_SUCCEEDED)
                .version::<RunSucceededV1>(1)
                .version_upcast::<RunSucceededV2>(2, Ok),
            EventSpec::new(events::RUN_NEEDS_REVIEW)
                .version::<RunNeedsReviewV1>(1)
                .version_upcast::<RunNeedsReviewV2>(2, Ok),
            EventSpec::new(events::RUN_FAILED)
                .version::<RunFailedV1>(1)
                .version_upcast::<RunFailedV2>(2, Ok)
                .activity(),
            EventSpec::new(events::RUN_CANCELLED)
                .version::<RunCancelledV1>(1)
                .version_upcast::<RunCancelledV2>(2, Ok),
        ],
        describer: Some(Arc::new(events::LoopDescriber)),
    }
}

/// What this deployment can run, filled by the composition root. A class or template whose
/// requirement is missing is shown as unavailable and cannot be published (AG7 D12).
#[derive(Debug, Clone, Default)]
pub struct Capabilities {
    /// Whether the `ai` service has a provider key (the `agent` class needs it).
    pub ai_configured: bool,
    /// Whether a sandbox host is bound (the `sandbox` class needs it).
    pub sandbox_host: bool,
    /// The integrations connected (`github`).
    pub integrations: BTreeSet<String>,
    /// The ids of the templates whose `workflow` body is registered.
    pub workflow_bodies: BTreeSet<String>,
    /// The modules of our plugins that this server does not contain. A shipped template that
    /// needs one is not listed, and a loop or run that was made from it says what is missing. What
    /// was built without a plugin gets it from a package: see [`LoopsDeps::capabilities`].
    pub not_installed: BTreeSet<String>,
}

/// Platform handles needed by Loops; contains no composition-root dependency.
#[derive(Clone)]
pub struct LoopsDeps {
    /// Application pool.
    pub db: Db,
    /// Graph handle, including its outbox sink.
    pub graph: Graph,
    /// Events emitted inside Loops transactions.
    pub events: Events,
    /// User lookup (owners must be active members or admins).
    pub identity: Identity,
    /// Runtime values and the kill switch.
    pub settings: Settings,
    /// The jobs handle, bound once the registry is built: schedule syncs are enqueued in the
    /// writing transaction and the sync job manages `jobs.schedule` rows through it.
    pub jobs: LateJobs,
    /// The clock all operations and jobs use.
    pub clock: Arc<dyn Clock>,
    /// What this deployment can run.
    pub capabilities: Capabilities,
    /// Starts and stops sandbox sessions; [`UnavailableHost`] until Threads binds one (D8).
    pub host: Arc<dyn LoopRunHost>,
    /// The run bodies of this process. One handle is shared by every clone of the deps.
    pub bodies: Bodies,
    /// Tasks (C1): where a run suggests or creates tasks. Optional: `None` while Tasks is not
    /// enabled (ADR-0115, PL7-0).
    pub tasks: wrapt_plugins_api::Optional<dyn TasksService>,
    /// Notes: where a run creates a page and reads what changed (the digest). Optional, like
    /// `tasks`.
    pub notes: wrapt_plugins_api::Optional<dyn NotesService>,
    /// Which modules are on the server and enabled right now (ADR-0115). Mail is asked for by the
    /// namespace `outreach` (`wrapt_outreach_api::MODULE`), never by the plugin id `mail`: a run
    /// of a loop that drafts mail gets no `outreach` scope, toolset or tool while it is off.
    pub modules: Arc<dyn wrapt_plugins_api::ModuleProbe>,
    /// The tools of enabled service plugins a loop may declare (PL8-4); [`NoPluginTools`] in a
    /// deployment without service plugins.
    pub plugin_tools: Arc<dyn PluginToolCatalog>,
    /// The proposal gate (C8), bound after the shell's deps exist.
    pub proposals: LateProposals,
    /// The registry's lookup of a project by slug or id (ADR-0112): every request that names a
    /// project goes through `wrapt_projects_api::resolve_project` with it, and a run's
    /// admission reads the project's status through it.
    pub directory: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    /// Test seams; empty in a deployment.
    pub hooks: Hooks,
}

/// A hook that runs between two points of a job, given the loop's id.
pub type SyncHook =
    Arc<dyn Fn(uuid::Uuid) -> futures_core::future::BoxFuture<'static, ()> + Send + Sync>;

/// Seams that tests use to hold a job between two steps. A deployment leaves them empty.
#[derive(Clone, Default)]
pub struct Hooks {
    /// Runs in `loops.sync_schedules` after the loop's state was read and before the schedules
    /// are written, so a test can commit a change while the job is in flight.
    pub after_sync_read: Option<SyncHook>,
    /// Runs in `get_run` and `run_events` after the run's content ACL was checked and before
    /// its content is read, given the run's id, so a test can commit what `prepare` commits
    /// while the read is in flight.
    pub after_run_check: Option<SyncHook>,
}

/// The proposal service, bound once the shell's platform handles exist (the shell is composed
/// after Loops). One handle is shared by every clone of the deps.
#[derive(Clone, Default)]
pub struct LateProposals(Arc<OnceLock<Arc<dyn ProposalService>>>);

impl LateProposals {
    /// An unbound handle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Binds the service; the first binding wins.
    pub fn set(&self, service: Arc<dyn ProposalService>) {
        let _ = self.0.set(service);
    }

    pub(crate) fn get(&self) -> Option<&Arc<dyn ProposalService>> {
        self.0.get()
    }
}

impl std::fmt::Debug for LateProposals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateProposals")
            .field("bound", &self.0.get().is_some())
            .finish()
    }
}

impl LoopsDeps {
    /// The proposal service, or a store failure (the step is retried) when it is not bound.
    pub(crate) fn proposals(&self) -> Result<&Arc<dyn ProposalService>, RunError> {
        self.proposals
            .get()
            .ok_or_else(|| RunError::Store("the proposal service is not bound".to_owned()))
    }

    /// What this deployment can run: the declared capabilities plus every registered workflow
    /// body, so a body added after the deps were built still counts.
    #[must_use]
    pub fn capabilities(&self) -> Capabilities {
        let mut caps = self.capabilities.clone();
        // The sandbox class exists only while the bound host can start sessions (D8): the
        // unavailable host of a deployment without Threads turns it off whatever was declared.
        caps.sandbox_host = caps.sandbox_host && self.host.available();
        caps.workflow_bodies.extend(self.bodies.ids());
        caps.not_installed.retain(|m| self.is_absent(m));
        caps
    }

    /// Whether this server was built without the module and nobody has installed it.
    fn is_absent(&self, module: &str) -> bool {
        self.capabilities.not_installed.contains(module) && !self.modules.installed(module)
    }

    /// Whether a module a template may require is enabled now. Tasks and Notes are optional
    /// neighbours and are asked of their handles; every other module is a static fact of the
    /// build (`templates::LIVE_MODULES`).
    #[must_use]
    pub fn module_enabled(&self, module: &str) -> bool {
        match module {
            "tasks" => self.tasks.is_available(),
            "notes" => self.notes.is_available(),
            "outreach" => self.modules.enabled("outreach"),
            _ => !self.capabilities.not_installed.contains(module) || self.modules.enabled(module),
        }
    }

    /// Why a run ends when it needs `module`, which people know as `name`, and cannot use it.
    pub(crate) fn module_unavailable(&self, module: &str, name: &str) -> RunError {
        RunError::module_unavailable(
            module,
            name,
            if self.is_absent(module) {
                "not installed on this server"
            } else {
                "not enabled"
            },
        )
    }
}

/// The host of a deployment without one: it has no sessions to start, and stopping one succeeds
/// (there is nothing to stop).
#[derive(Debug, Clone, Copy, Default)]
pub struct UnavailableHost;

#[async_trait::async_trait]
impl LoopRunHost for UnavailableHost {
    async fn start(
        &self,
        _cx: &wrapt_core::Ctx,
        _request: LoopRunRequest,
    ) -> Result<HostRun, HostError> {
        Err(HostError::Unavailable)
    }

    async fn stop(&self, _cx: &wrapt_core::Ctx, _thread_ref: &str) -> Result<(), HostError> {
        Ok(())
    }

    fn available(&self) -> bool {
        false
    }
}

/// A host that is held back for a stated reason: like [`UnavailableHost`], but the reason is what
/// a person sees when the sandbox class is refused (AG6d: sandbox runs wait for thread-machine
/// support).
#[derive(Clone)]
pub struct HeldHost {
    reason: String,
    /// The real host, when cleanup must keep working while new starts are held.
    inner: Option<Arc<dyn LoopRunHost>>,
}

impl std::fmt::Debug for HeldHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HeldHost")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

impl HeldHost {
    /// A held host that explains itself with `reason`; it has no sessions, so its cleanup does
    /// nothing.
    #[must_use]
    pub fn new(reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            inner: None,
        }
    }

    /// A host that refuses new starts with `reason` and hands `stop`, `stop_run` and the usage
    /// calls to `inner`, so runs started earlier are still cleaned up when sandbox runs are
    /// switched off.
    #[must_use]
    pub fn wrapping(inner: Arc<dyn LoopRunHost>, reason: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            inner: Some(inner),
        }
    }
}

#[async_trait::async_trait]
impl LoopRunHost for HeldHost {
    async fn start(
        &self,
        _cx: &wrapt_core::Ctx,
        _request: LoopRunRequest,
    ) -> Result<HostRun, HostError> {
        Err(HostError::Unavailable)
    }

    async fn stop(&self, cx: &wrapt_core::Ctx, thread_ref: &str) -> Result<(), HostError> {
        match &self.inner {
            Some(inner) => inner.stop(cx, thread_ref).await,
            None => Ok(()),
        }
    }

    async fn stop_run(&self, cx: &wrapt_core::Ctx, run_ref: &str) -> Result<(), HostError> {
        match &self.inner {
            Some(inner) => inner.stop_run(cx, run_ref).await,
            None => Ok(()),
        }
    }

    async fn usage(
        &self,
        cx: &wrapt_core::Ctx,
        thread_ref: &str,
    ) -> Result<Option<serde_json::Value>, HostError> {
        match &self.inner {
            Some(inner) => inner.usage(cx, thread_ref).await,
            None => Ok(None),
        }
    }

    async fn usage_for_run(
        &self,
        cx: &wrapt_core::Ctx,
        run_ref: &str,
    ) -> Result<Option<serde_json::Value>, HostError> {
        match &self.inner {
            Some(inner) => inner.usage_for_run(cx, run_ref).await,
            None => Ok(None),
        }
    }

    fn available(&self) -> bool {
        false
    }

    fn unavailable_reason(&self) -> Option<String> {
        Some(self.reason.clone())
    }
}

impl std::fmt::Debug for LoopsDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopsDeps").finish_non_exhaustive()
    }
}

/// The authorized Loops service over the module's platform handles.
#[must_use]
pub fn service(deps: LoopsDeps) -> Arc<dyn LoopsService> {
    Arc::new(service::Service::new(deps))
}

/// The run-aware tool gate the MCP gateway calls for sandbox loop runs (AG6d D13).
#[must_use]
pub fn run_tool_gate(deps: LoopsDeps) -> Arc<dyn wrapt_mcp_api::RunToolGate> {
    Arc::new(LoopsRunGate::new(deps))
}

/// The module's REST routes under `/api/v1`, over the authorized service.
#[must_use]
pub fn routes(deps: LoopsDeps) -> wrapt_http::ApiRouter {
    http::routes(service::Service::new(deps))
}

/// The module's authoritative registry rows for the graph consistency job (ADR-0008).
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(source::LoopsSource::new(db))
}

#[cfg(test)]
mod held_host_tests {
    use super::*;

    #[test]
    fn a_held_host_is_unavailable_and_says_why() {
        let host = HeldHost::new("Waiting for fictional support");
        assert!(!host.available());
        assert_eq!(
            host.unavailable_reason().as_deref(),
            Some("Waiting for fictional support")
        );
        assert_eq!(UnavailableHost.unavailable_reason(), None);
    }
}
