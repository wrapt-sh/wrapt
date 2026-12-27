//! `wrapt-campaigns`: the Campaigns module (PRD-12, ADR-0104).
//!
//! This crate exports only **registration items**, typed by platform crates, and the service
//! constructor; the root-owned adapter `crates/apps/app/src/modules/campaigns.rs` feeds them to
//! the builder. Repository and service code stay private to the crate.
//!
//! Groups B1 and B2: schema, graph prefix, events, settings, the registry source, the lifecycle
//! state machine with its guards, campaign CRUD, the team and the lifecycle actions, goals,
//! tracked links and the UTM builder, spend, readouts, templates, the task index reads and the
//! jobs that propagate access to tasks and cancel them. REST, search, privacy, the agent gate and
//! C18 follow.
#![warn(missing_docs)]

mod activity;
mod adoption;
mod agent;
mod apply;
mod attendee_csv;
mod backfill;
mod comment_policy;
mod currency_guard;
mod events;
mod fence;
mod funnel;
mod http;
mod import;
mod inbox;
mod jobs;
mod late;
mod lead_repo;
mod leads;
mod lifecycle;
mod lift;
mod mcp;
mod measure;
mod measure_jobs;
mod merge_consumer;
mod merge_log;
mod merge_reconcile;
mod pacing;
mod partner_jobs;
mod partner_merge;
mod partner_repo;
pub mod ports;
mod privacy;
mod purge_plugin;
mod reads;
mod repo;
pub mod retention_logs;
mod search;
mod seed;
mod service;
mod settings;
mod slug;
mod source;
mod tasks_consumer;
#[doc(hidden)]
pub mod testkit;
mod touch_consumer;
mod unmerge_restore;
mod unmerged;
mod utm;
mod verdict;
mod windows;

pub use adoption::CampaignsAdoption;
pub use apply::{COMMITMENT_KIND, TRANSITION_KIND, apply_handlers};
pub use backfill::{
    BATCH as PROJECT_BACKFILL_BATCH, CampaignsProjectBackfill, PROJECT_BACKFILL_KIND,
    Progress as ProjectBackfillProgress, project_backfill_job, project_backfill_schedule,
};
pub use comment_policy::comment_policy;
pub use currency_guard::CampaignsCurrencyGuard;
pub use events::module_events;
pub use fence::clear_purge_fence_before;
pub use import::consumer::{AD_IMPORT_CONSUMER, ad_import_consumer};
pub use import::directory::{CampaignsAdImport, ad_import_directory};
pub use import::tick::{SPEND_IMPORT_TICK, spend_import_tick_job, spend_import_tick_schedule};
pub use inbox::{
    ACCESS_EXPIRING, AD_ACCOUNT_ATTENTION, AD_TOKEN_EXPIRING, ASSIGNED, DATE_PASSED,
    GUARDRAIL_BREACHED, PACING_BEHIND, READOUT_DUE, UNMAPPED_ANSWER, condition_checks,
    inbox_describers, inbox_types,
};
pub use jobs::{
    ANNOTATE_LAUNCH, CANCEL_TASKS, DATE_REMINDERS, PROPAGATE_ACL, annotate_launch_job,
    cancel_tasks_job, date_reminders_job, date_reminders_schedule, propagate_acl_job,
};
pub use late::{Late, LateCampaigns};
pub use mcp::mcp_tools;
pub use measure_jobs::{
    PACING, READOUTS_DUE, pacing_job, pacing_schedule, readouts_due_job, readouts_due_schedule,
};
pub use merge_consumer::{MERGED_CONSUMER, merged_consumer};
pub use merge_log::MERGE_MOVE_RULE;
pub use merge_reconcile::{
    DIRECTORY_MERGED_RECONCILE, DirectoryMergedProgress, DirectoryMergedReconciler,
    directory_merged_reconcile_job, directory_merged_reconcile_schedule, request_directory_merged,
};
pub use partner_jobs::{ACCESS_REMINDERS, access_reminders_job, access_reminders_schedule};
pub use partner_merge::{PARTNER_MERGE, partner_merge_consumer};
pub use privacy::{CampaignsPrivacy, PRIVACY_MODULE, privacy_entry};
#[doc(hidden)]
pub use purge_plugin::PURGE_DELETE_ORDER;
pub use purge_plugin::{CampaignsPluginPurge, TasksState};
pub use reads::campaigns_reads;
pub use search::search_provider;
pub use seed::seed;
pub use service::partners::{
    ApplyFailure, ApplyOutcome, ApplyRecordAccess, RecordedAccess, apply_record_access,
};
pub use settings::{
    CURRENCY, ENABLED, GUARDRAIL_TOLERANCE_PCT, IMPORT_NAMING_RULE, LINK_HOSTS, LOOKBACK_DAYS,
    LinkHosts, PACING_AHEAD_PCT, PACING_BEHIND_PCT, PRODUCT_FEEDBACK_SPACE, settings,
};
pub use tasks_consumer::{TASKS_CONSUMER, tasks_consumer};
pub use touch_consumer::{TOUCH_CONSUMER, touch_consumer};
pub use unmerged::{
    DIRECTORY_UNMERGED_CONSUMER, DIRECTORY_UNMERGED_RECONCILE, DirectoryUnmergedProgress,
    DirectoryUnmergedReconciler, directory_unmerged_consumer, directory_unmerged_reconcile_job,
    directory_unmerged_reconcile_schedule, request_directory_unmerged,
};

use std::sync::Arc;

use wrapt_campaigns_api::{MODULE, PREFIX};
use wrapt_core::time::Clock;
use wrapt_db::{Db, Schema, migrate::MigratorSpec};
use wrapt_events::Events;
use wrapt_graph::{Graph, LinkKindSpec, ModuleGraph, PrefixSpec, RegistrySource};
use wrapt_identity::Identity;
use wrapt_settings::Settings;
use wrapt_tasks_api::TasksService;

use ports::{
    Annotations, FunnelSource, GoalEvaluator, ImpactRead, KeyDirectory, LinkTraffic, MetricCatalog,
    MetricShape, PartnerPeople, PersonErasure, TouchReader,
};

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("campaigns");
/// Embedded forward-only migrations, including derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The campaign prefix and the Campaigns-owned link kinds: `sourced_from` (an entity that came
/// from a campaign, to the campaign) and `partner_of` (a person that is a campaign's partner,
/// to the campaign). `autodetect` is off: `MC-1` is a key people type, and the shared tokens
/// stay explicit.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[PrefixSpec {
            prefix: PREFIX,
            module: MODULE,
            entity_type: "campaign",
            children: &[],
            autodetect: false,
            route: "/campaigns/{key}",
            previous_owner: None,
        }],
        namespaces: &[],
        link_kinds: &[
            LinkKindSpec {
                kind: "sourced_from",
                label: "sourced from",
                inverse_label: "sourced",
                symmetric: false,
                allowed_from: None,
                allowed_to: Some(&["MC"]),
            },
            LinkKindSpec {
                kind: "partner_of",
                label: "partner of",
                inverse_label: "has partner",
                symmetric: false,
                allowed_from: Some(&["P"]),
                allowed_to: Some(&["MC"]),
            },
        ],
    }
}

/// Platform handles and ports the Campaigns service needs; contains no composition-root
/// dependency.
#[derive(Clone)]
pub struct CampaignsDeps {
    /// Application pool.
    pub db: Db,
    /// Graph handle, including its outbox sink.
    pub graph: Graph,
    /// Events emitted inside Campaigns transactions.
    pub events: Events,
    /// User lookup.
    pub identity: Identity,
    /// The Tasks service (C1), for starter tasks and the index. Optional (ADR-0115, PL7): `None`
    /// while Tasks is not enabled; Campaigns then skips or refuses its Tasks work, with a log,
    /// and the durable work waits.
    pub tasks: wrapt_plugins_api::Optional<dyn TasksService>,
    /// Runtime values and the kill switch.
    pub settings: Settings,
    /// The jobs registry, bound after composition; ACL propagation and task cancelling are
    /// enqueued through it in the writing transaction.
    pub jobs: wrapt_jobs::LateJobs,
    /// The clock all operations use.
    pub clock: Arc<dyn Clock>,
    /// Person and company keys exist (CRM).
    pub keys: Arc<dyn KeyDirectory>,
    /// The metric catalog (Product Analytics).
    pub metrics: Arc<dyn MetricCatalog>,
    /// The change annotation at launch.
    pub annotations: Arc<dyn Annotations>,
    /// Goal evaluation (CM3a).
    pub evaluator: Arc<dyn GoalEvaluator>,
    /// Which persons a campaign touched (Analytics membership read).
    pub touches: Arc<dyn TouchReader>,
    /// Sessions and CRM deals for the funnel.
    pub funnel: Arc<dyn FunnelSource>,
    /// Whether a person was erased.
    pub erasure: Arc<dyn PersonErasure>,
    /// Whether a metric can be attributed to a campaign.
    pub shape: Arc<dyn MetricShape>,
    /// The pre/post estimate of the launch annotation.
    pub impact: Arc<dyn ImpactRead>,
    /// Where tracked-link codes come from.
    pub codes: Arc<dyn ports::CodeSource>,
    /// The shell's Inbox service, bound by the shell adapter; date reminders raise through it.
    pub inbox: Late<dyn wrapt_shell_api::InboxService>,
    /// The shell's proposal service, bound by the shell adapter; an agent's commitment is held
    /// for review through it. An unbound gate answers `503` to such a write.
    pub gate: Late<dyn wrapt_shell_api::ProposalService>,
    /// People and companies behind partners (CRM).
    pub people: Arc<dyn PartnerPeople>,
    /// Visits per tracked-link code (a no-op until CM3a wires Web Analytics).
    pub traffic: Arc<dyn LinkTraffic>,
    /// Where product feedback pages go (Notes).
    pub notes: Arc<dyn ports::FeedbackNotes>,
    /// CRM people by exact email address, for the attendee import.
    pub person_by_email: Arc<dyn ports::PersonByEmail>,
    /// The A/B module, read as the caller, for the experiment link and its lift. Optional
    /// (ADR-0115, PL7): `None` while the A/B Tests plugin is not enabled; a test link is then
    /// refused `ab_unavailable` and the link and lift read as absent.
    pub experiments: wrapt_plugins_api::Optional<dyn ports::Experiments>,
    /// The projects registry's lookup (ADR-0112), for the `project` parameter. `None` only in a
    /// build that has no registry: a request that names a project is then `unavailable`.
    pub projects: Option<Arc<dyn wrapt_projects_api::ProjectDirectory>>,
    /// The registry's currency change, for the deprecated `POST /campaigns/currency:change`
    /// (ADR-0112, PJ6 B3). `None` in a build that has no registry: the route is `unavailable`.
    pub currency_change: Option<Arc<dyn ports::ProjectCurrencyChange>>,
    /// The ad connectors of the integrations catalog (CM6d), read through the integrations
    /// `-api` port only. Unbound it answers an empty list.
    pub ad_connectors: wrapt_integrations_api::ads::AdConnectorHandle,
    /// The Directory's reads: whether a merge is already undone (the merge path skips one that
    /// is). `None` skips the check (tests and tools that apply no merge).
    pub directory_reads: Option<Arc<dyn wrapt_directory_api::DirectoryReads>>,
}

impl std::fmt::Debug for CampaignsDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CampaignsDeps").finish_non_exhaustive()
    }
}

/// The module's authoritative registry rows for the graph consistency job.
#[must_use]
pub fn registry_source(db: Db) -> Arc<dyn RegistrySource> {
    Arc::new(source::CampaignsSource::new(db))
}

/// The authorized Campaigns service over the module's platform handles.
#[must_use]
pub fn service(deps: CampaignsDeps) -> Arc<dyn wrapt_campaigns_api::CampaignsService> {
    Arc::new(service::Service::new(deps))
}

/// The authorized Partners service over the module's platform handles.
#[must_use]
pub fn partners_service(deps: CampaignsDeps) -> Arc<dyn wrapt_campaigns_api::PartnersService> {
    Arc::new(service::Service::new(deps))
}

/// The Outreach port that writes a partner's `mail_sent` history entry (ML1b): once per receipt,
/// naming the sender and never the subject. Runs as the system actor and also while the module is off.
#[must_use]
pub fn partner_mail_log(deps: CampaignsDeps) -> Arc<dyn wrapt_campaigns_api::PartnerMailLog> {
    Arc::new(service::Service::new(deps))
}

/// The campaigns the caller can read: a page, or groups when the query groups by a field.
///
/// # Errors
/// The platform's query problems, `Disabled`, `Forbidden` and `Unavailable`.
pub async fn list(
    deps: CampaignsDeps,
    cx: &wrapt_core::Ctx,
    request: wrapt_core::query::QueryRequest,
) -> Result<wrapt_http::query::QueryResult<wrapt_campaigns_api::Campaign>, wrapt_http::ApiError> {
    service::Service::new(deps).list_in(cx, request).await
}

/// The Campaigns routes, mounted at `/api/v1`.
#[must_use]
pub fn routes(deps: CampaignsDeps) -> wrapt_http::ApiRouter {
    http::routes(service::Service::new(deps))
}
