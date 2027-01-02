//! The shell module's implementation (ADR-0090): Inbox, comments, notification delivery, saved
//! views and preferences. This crate exports registration items only; the composition root wires
//! them (ADR-0002).
//!
//! The Inbox (plan SV8a D4 to D9):
//!
//! * [`ShellRegistry`]: the types, describers and condition checks modules register;
//! * [`inbox_service`]: the [`InboxService`](wrapt_shell_api::InboxService) other modules call;
//! * [`inbox_consumers`], [`notify_consumer`], [`unsnooze_job`] and [`unsnooze_schedule`]: the
//!   consumers and the job the composition root registers, which reach the platform handles
//!   through [`LateDeps`];
//! * [`email_consumer`] and [`deliver_job`]: immediate notification email (plan SV8c);
//! * [`digest_sweep_job`] and [`digest_job`]: the daily digest email (plan SV8c);
//! * [`routes`]: the `/api/v1/inbox` endpoints;
//! * [`module_events`]: the events the shell emits;
//! * [`ShellPrivacy`] and [`privacy_entry`]: the C15 privacy handler and registry entry, whose
//!   `expire` runs the shell's retention rules for the platform sweeper (plan D14, SV7);
//! * `GET|POST /api/v1/me/visits`: the recent items each person opened (home-launchpad HL1);
//! * [`ask`] and [`ask_routes`]: Home's Ask, `/api/v1/asks` (ADR-0129, home-launchpad HL2).

use std::sync::{Arc, OnceLock};

use wrapt_core::time::Clock;
use wrapt_db::migrate::MigratorSpec;
use wrapt_db::{Db, Schema};
use wrapt_events::Events;
use wrapt_graph::Graph;
use wrapt_identity::Identity;

mod access;
pub mod ask;
mod comments;
mod delivery;
mod email;
mod environment;
mod events;
mod http;
mod inbox;
mod mcp;
mod notify;
mod onboarding;
mod prefs;
mod privacy;
mod purge;
pub mod push;
mod registry;
mod retention;
pub mod retention_logs;
pub(crate) mod review;
mod rum;
mod setup;
mod views;
mod visits;
mod zones;

pub use ask::{
    ASK_PROMPTS, ASK_ROUTE, ASK_UPDATED, AskAvailability, AskDeps, AskError, AskLimits, AskMetrics,
    AskRuntime, ask_availability, ask_decision,
};
pub use comments::{
    COMMENT_MENTION, COMMENT_REPLY, COMMENTS_MERGED, comment_counts, comment_service,
    comments_merged_consumer, delete_comments_of_gone_subjects, register_shell_types,
};
pub use delivery::{
    Delivered, DeliveryChannel, DeliveryError, InAppChannel, Notice, effective_channels,
    resolve_channels, resolve_channels_with_push,
};
pub use email::{
    DELIVER_KIND, DIGEST_CONTENT_BUDGET, DIGEST_KIND, DIGEST_SWEEP_KIND, DigestContent,
    DigestEmail, EMAIL_CONSUMER, IMMEDIATE_DELAY, ImmediateContent, ImmediateEmail, ItemLine,
    MAIL_QUEUE, deliver_job, digest_due, digest_job, digest_sweep_job, digest_sweep_schedule,
    email_consumer, fit_digest, freeze_title, module_label, quiet_until, zone_of,
};
pub use environment::{
    ConsoleState, DockerDaemonView, EnvironmentProbe, EnvironmentView, LocalRunnerView,
    RunnerSummary, SandboxListener, ToolState, ToolsView,
};
pub use events::module_events;
pub use http::{ask_routes, routes};
pub use inbox::{
    BackfillBatch, InboxProjectBackfill, PROJECT_BACKFILL_KIND, inbox_consumers, inbox_service,
    project_backfill_job, project_backfill_schedule, unsnooze_job, unsnooze_schedule,
};
pub use mcp::mcp_tools;
pub use notify::{PgPublisher, PublishFailed, Publisher, notify_consumer, notify_consumer_with};
pub use onboarding::{
    CORE_OWNER, Kind as OnboardingKind, NoSteps, OnboardingProgress, OnboardingStateView,
    OnboardingStepAdminView, OnboardingStepKind, OnboardingStepStatus, OnboardingStepView,
    OnboardingView, StepDef, StepOwner, StepPolicy, StepSource, StepSpec, StepSpecKind,
    backfill_onboarding_policy, onboarding_progress, onboarding_requirement,
    steps as onboarding_steps,
};
pub use prefs::{Preferences, QuietHours, Theme, preferences_for};
pub use privacy::{ShellPrivacy, privacy_entry};
pub use purge::purge_module;
pub use registry::{KindGate, RegistryError, ShellRegistry, ShellRegistryBuilder};
pub use retention::{Cutoffs, RetentionReport, purge as purge_expired};
pub use review::{
    PROPOSAL_PROJECT_BACKFILL_KIND, ProposalProjectBackfill, REVIEW_ACL, expire_job,
    expire_schedule, module_graph, proposal_project_backfill_job,
    proposal_project_backfill_schedule, proposal_service, reconcile_job, reconcile_schedule,
    review_acl_consumer, review_registry_source,
};
pub use setup::{
    CORE as SETUP_CORE_STEPS, CORE_PRESETS, ChecklistView, FirstThreadView, InstanceSetup,
    InstanceView, PRESETS, PluginChange, PluginOutcome, Preset, PresetApplied, PresetApplier,
    PresetReport, PresetView, SOURCED as SETUP_SOURCED_STEPS, SetupCompletedBy, SetupError,
    SetupProbe, SetupRegistry, SetupStepDef, SetupStepSource, SetupStepState, SetupStepView,
};
pub use views::saved_view_reader;
pub use zones::{ZoneCache, time_zones};

/// The schema this crate owns.
pub const SCHEMA: Schema = Schema::new("shell");

/// The embedded migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// The migrator as `wrapt-db` registers it.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// Proposal recovery limits, shared with the apply and reconciliation workers.
#[derive(Debug, Clone)]
pub struct ReviewConfig {
    /// How long an ordinary attempt runs before settlement is considered.
    pub lease: std::time::Duration,
    /// Maximum uncertain attempts of one durable operation.
    pub max_attempts: u32,
}
impl Default for ReviewConfig {
    fn default() -> Self {
        Self {
            lease: std::time::Duration::from_secs(120),
            max_attempts: 5,
        }
    }
}

/// What the shell's services, consumers and jobs need from the platform.
#[derive(Clone)]
pub struct ShellDeps {
    /// Proposal attempt lease and retry budget.
    pub review: ReviewConfig,
    /// The application pool.
    pub db: Db,
    /// The link graph.
    pub graph: Graph,
    /// The events handle (every `ModuleEvents` registered).
    pub events: Events,
    /// The identity handle.
    pub identity: Identity,
    /// The clock every time comes from.
    pub clock: Arc<dyn Clock>,
    /// The Inbox registry.
    pub registry: Arc<ShellRegistry>,
    /// The jobs handle, for consumers and jobs that enqueue work (bound once the registry is
    /// built, so a handler that runs earlier finds it unbound).
    pub jobs: wrapt_jobs::LateJobs,
    /// The email sender (SV4): notification emails are sent through it, never queued.
    pub mail: Arc<dyn wrapt_mail_api::EmailSender>,
    /// The absolute origin email links start with, for example `https://wrapt.example`
    /// (a trailing slash is tolerated).
    pub app_origin: String,
    /// The integrations service, as the caller sees it: the first-run checklist reads the
    /// caller's connections and the provider catalog through it (ADR-0109).
    pub integrations: Arc<dyn wrapt_integrations_api::IntegrationsService>,
    /// The effective-zone cache that preference updates evict from; share the one the Tasks
    /// adapter's `time_zones` resolver uses.
    pub zone_cache: ZoneCache,
    /// The projects registry's directory: an Inbox item's `project` ref is resolved through it
    /// (ADR-0112).
    pub projects: Arc<dyn wrapt_projects_api::ProjectDirectory>,
    /// Whether a module is enabled right now (the plugin gate): an onboarding step owned by a
    /// module that is not enabled is hidden (OS6e).
    pub modules: Arc<dyn wrapt_plugins_api::ModuleProbe>,
    /// The instance setup sources and the preset applier (OS6c); empty by default, which leaves
    /// only the core setup steps.
    pub setup: Arc<SetupRegistry>,
    /// The runtime onboarding steps content plugins register (PL6): merged after the static
    /// list. [`NoSteps`] when no content plugin is wired.
    pub step_source: Arc<dyn StepSource>,
}

impl std::fmt::Debug for ShellDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellDeps")
            .field("registry", &self.registry)
            .finish_non_exhaustive()
    }
}

/// [`ShellDeps`], filled after the platform handles exist (plan D16): consumers are registered
/// before [`Events`] is built, and a handler only sees the database, so each reaches the rest
/// through this cell. A handler that runs before the cell is filled returns a retryable error.
#[derive(Clone, Debug, Default)]
pub struct LateDeps(Arc<OnceLock<ShellDeps>>);

impl LateDeps {
    /// An empty cell.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Fills the cell; the first value wins. Returns whether this call filled it.
    pub fn set(&self, deps: ShellDeps) -> bool {
        deps.registry.bind_review_db(&deps.db);
        self.0.set(deps).is_ok()
    }

    /// The deps, once filled.
    #[must_use]
    pub fn get(&self) -> Option<&ShellDeps> {
        self.0.get()
    }
}
