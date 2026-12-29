//! Implementation of the `revenue` module (PRD-09, ADR-0073 to ADR-0075). This crate exports only
//! **registration items**, typed by platform crates; the root-owned adapter
//! `crates/apps/app/src/modules/revenue.rs` feeds them to the `AppBuilder` (ADR-0002 enforcement 2).
//!
//! Group A of DT7c: the schema, the settings and the authorization helper, the module's events,
//! the privacy entry and the status route. Ingestion, builds, mapping and the read API follow.
//!
//! Search is `none`: no Revenue entity has a graph prefix; customers are found through
//! `revenue.search_customers` (plan D2).
#![warn(missing_docs)]

mod access;
mod archive;
mod archive_claim;
mod backfill;
mod billing;
mod builds;
mod catalog;
mod catalog_refetch;
mod config;
mod consumer;
mod crm_merge;
pub mod csv;
pub mod dict;
mod directory;
mod drift;
mod events;
mod fence;
mod fetch;
mod http;
mod identifiers;
mod inbox;
mod ledger;
mod links;
mod manual;
mod mapping;
mod mcp;
mod methodology;
mod metrics;
pub mod pii;
mod privacy;
mod project;
mod project_backfill;
mod projections;
mod proposals;
mod publish;
mod purge_plugin;
pub mod raw;
mod read;
mod replay;
pub mod retention_logs;
mod runner;
mod seed;
mod service;
mod settings;
mod signals;
mod sources;
mod stripe_events;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
mod unmerge_restore;
mod unmerged;
mod workflow;

pub use access::{Need, authorize, can_see_customer_pii};
pub use archive::{
    ARCHIVE_FLUSH, ArchiveError, ArchiveHooks, ArchiveLine, FlushTiming, KeyError, KeyWrapper,
    LocalKeyWrapper, NoKeyWrapper, RawArchive, Sealed, WrappedKey, archive_flush_job,
    archive_flush_schedule, object_key, open_fields, probe_pii_key, read_object, row_of_line,
};
pub use backfill::backfill_job;
pub use billing::BillingSection;
pub use builds::{
    BUILD_TICK, BuildStarter, CUTOFF_LAG_SECONDS, LoggingStarter, QueuedBuild, build_tick_job,
    build_tick_schedule,
};
pub use catalog_refetch::{CATALOG_REFETCH, catalog_refetch_job, catalog_refetch_schedule};
pub use consumer::{CONNECTIONS_CONSUMER, LateRevenue, connection_consumer};
pub use crm_merge::{
    CRM_MERGED_CONSUMER, DIRECTORY_MERGED_RECONCILE, DirectoryMergedProgress,
    DirectoryMergedReconciler, MERGE_MOVE_RULE, crm_merged_consumer,
    directory_merged_reconcile_job, directory_merged_reconcile_schedule, request_directory_merged,
};
pub use dict::{DICT_PUSH, DictTable, PushArgs, dict_push_job, dict_push_schedule, enqueue_push};
pub use directory::{
    AccountCompany, CompanyDirectory, CompanyInfo, NoCrm, PayingCustomer, applies_automatically,
};
pub use drift::{DRIFT_SWEEP, SweepArgs, drift_job, drift_sweep_schedule};
pub use fence::{clear_purge_fence, clear_purge_fence_before, set_purge_fence};
pub use fetch::{FETCH, FETCH_DELAY, FetchArgs, fetch_job};
pub use identifiers::{
    DIRECTORY_IDENTIFIERS, directory_identifiers_job, directory_identifiers_schedule,
    request_directory_identifiers,
};
pub use inbox::{
    CHECKS_FAILED, INBOX_CONSUMER, LateInbox, RevenueAdmins, SYNC_FAILED, UNMAPPED_DIGEST,
    UNMAPPED_DIGEST_JOB, condition_checks, inbox_consumer, inbox_types, send_unmapped_digest,
    unmapped_digest_job, unmapped_digest_schedule,
};
pub use ledger::{
    CustomerRow, LEDGER_CHUNK, LedgerDiff, MovementRow, bump_customer_revision, movement_id,
};
pub use links::{AccountMethod, CompanyMethod};
pub use mapping::{
    EarlierPaying, MAP_CUSTOMERS, MapArgs, earlier_paying_customers, enqueue_map,
    is_earlier_paying_customer, map_customers_job, map_customers_schedule,
};
pub use mcp::{LateGate, mcp_tools};
pub use metrics::{
    AfterPublishAll, EnsureMetrics, EnsureReport, Ensured, MetricCatalog, ensure_revenue_metrics,
    ensure_revenue_metrics_in, revenue_metric_definitions, revenue_metric_definitions_in,
};
pub use privacy::{RULE_ARCHIVE, RevenuePrivacy, apply_pending_erasures, privacy_entry};
pub use project_backfill::{
    BATCH as PROJECT_BACKFILL_BATCH, PROJECT_BACKFILL_KIND, ProjectBackfillReport, adoption,
    binding_guard, project_backfill_job, project_backfill_schedule, run_project_backfill,
};
pub use projections::{PROJECTIONS_CONSUMER, projections_consumer};
pub use proposals::{KIND_MAPPING, KIND_OVERRIDE, apply_handlers};
pub use publish::{PublishFaults, PublishPoint, PublishTarget, Publisher, Reconciled};
pub use purge_plugin::{
    DELETE_ORDER as PURGE_DELETE_ORDER, KEPT_TABLES as PURGE_KEPT_TABLES, RevenuePluginPurge,
};
pub use replay::{REPLAY, ReplayArgs, replay_job};
pub use runner::{
    Artefacts, DbtCommand, DbtInvocation, DbtRunner, NoRunner, RunResultsError, RunSummary,
    RunnerError, RunnerHandle, RunnerState, isolation_settings, parse_run_results,
};
pub use seed::{DemoSeed, ensure_demo_source, seed_demo};
pub use service::{RevenueDeps, Service, service};
pub use settings::{
    ARCHIVE_RETENTION_YEARS, BUILD_INTERVAL_BUSINESS_MIN, BUILD_INTERVAL_OTHER_MIN, BUSINESS_HOURS,
    BusinessHours, DRIFT_ALERT_BP, ENABLED, L8_THRESHOLD_CENTS, METRICS_NAMESPACE, NIGHTLY_CRON,
    RECORDED_WINDOW_DAYS, REPORTING_TIMEZONE, WEBHOOK_FAILURE_ALERT_MIN, settings,
};
pub use signals::{
    CustomerView, LateFeed, MovementView, SIGNALS_CONSUMER, company_key, customer_fact,
    movement_fact, settle, signals_consumer,
};
pub use sources::{
    BACKFILL, BACKFILL_KINDS, BackfillArgs, FAILURES_TO_PAUSE, NIGHT_END_HOUR, STREAM, SYNC_KIND,
    next_night_start,
};
pub use stripe_events::RevenueStripeEvents;
pub use unmerged::{
    DIRECTORY_UNMERGED_CONSUMER, DIRECTORY_UNMERGED_RECONCILE, DirectoryUnmergedProgress,
    DirectoryUnmergedReconciler, directory_unmerged_consumer, directory_unmerged_reconcile_job,
    directory_unmerged_reconcile_schedule, request_directory_unmerged,
};
pub use workflow::{
    AfterPublish, BUILD_KIND, BuildData, BuildWorkflow, NoAfterPublish, WorkflowStarter,
    build_workflow, build_workflow_with,
};

use wrapt_db::{Schema, migrate::MigratorSpec};
use wrapt_events::{Emitter, EventSpec, ModuleEvents};
use wrapt_graph::{ModuleGraph, NamespaceSpec};
use wrapt_http::ApiRouter;
use wrapt_revenue_api::{
    BackfillCompletedV1, BuildFailedV1, BuildPublishedV1, CustomerMappedV1, CustomerMrrChangedV1,
    MODULE, MethodologyChangedV1, MovementRecordedV1, MovementRestatedV1, OverrideChangedV1,
    OverrideCreatedV1, OverrideDeletedV1, PriceChangedV1, SourceConnectedV1, SourcePausedV1,
    SourceResumedV1, SyncFailedV1, TestsFailedV1,
};

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("revenue");
/// Embedded forward-only migrations, including derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The module's REST routes (`/api/v1/revenue/...`).
#[must_use]
pub fn routes(deps: RevenueDeps) -> ApiRouter {
    http::routes(service(deps))
}

/// What Revenue registers with the graph: the namespace `stripe`, whose entities are the Stripe
/// customers its proposals concern (`stripe:<source>:<customer id>`). They have no key prefix and
/// are not searched (PRD-09 section 7); the review queue needs an entity to relate a proposal to.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: MODULE,
        prefixes: &[],
        namespaces: &[NamespaceSpec {
            namespace: "stripe",
            entity_type: "customer",
            route: "/revenue/customers/{id}",
        }],
        link_kinds: &[],
    }
}

/// Every D20 event, version 1. None is an activity entry: the only graph entities are the Stripe
/// customers proposals concern.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("revenue.source.connected").version::<SourceConnectedV1>(1),
            EventSpec::new("revenue.source.paused").version::<SourcePausedV1>(1),
            EventSpec::new("revenue.source.resumed").version::<SourceResumedV1>(1),
            EventSpec::new("revenue.backfill.completed").version::<BackfillCompletedV1>(1),
            EventSpec::new("revenue.sync.failed").version::<SyncFailedV1>(1),
            EventSpec::new("revenue.build.published").version::<BuildPublishedV1>(1),
            EventSpec::new("revenue.build.failed").version::<BuildFailedV1>(1),
            EventSpec::new("revenue.tests.failed").version::<TestsFailedV1>(1),
            EventSpec::new("revenue.movement.recorded").version::<MovementRecordedV1>(1),
            EventSpec::new("revenue.movement.restated").version::<MovementRestatedV1>(1),
            EventSpec::new("revenue.customer.mrr_changed").version::<CustomerMrrChangedV1>(1),
            EventSpec::new("revenue.customer.mapped").version::<CustomerMappedV1>(1),
            EventSpec::new("revenue.override.created").version::<OverrideCreatedV1>(1),
            EventSpec::new("revenue.override.changed").version::<OverrideChangedV1>(1),
            EventSpec::new("revenue.override.deleted").version::<OverrideDeletedV1>(1),
            EventSpec::new("revenue.methodology.changed").version::<MethodologyChangedV1>(1),
            EventSpec::new("revenue.price.changed").version::<PriceChangedV1>(1),
        ],
        describer: None,
    }
}
