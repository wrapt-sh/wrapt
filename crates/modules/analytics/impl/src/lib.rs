//! Implementation of the `analytics` module (PRD-06, PRD-07, ADR-0060, ADR-0061). This crate
//! exports only **registration items**, typed by platform crates; the root-owned adapter
//! `crates/apps/app/src/modules/analytics.rs` feeds them to the `AppBuilder` (ADR-0002
//! enforcement 2). DT3a owns the properties, keys, consent policies, salts and the archive
//! reconciler's ledger; the ClickHouse objects live in `wrapt-analytics-clickhouse`.

mod accounts;
mod apply_ledger;
mod archive;
mod attribution;
mod campaign_touch;
mod catalog;
mod catalog_reads;
mod compaction;
pub mod company;
mod company_activity;
pub mod compile;
mod crm_sync;
mod dedupe;
mod directory;
mod erased_ledger;
mod erasure;
mod events;
pub mod exec;
mod expire;
mod fence;
mod fields;
mod health;
mod health_inbox;
mod http;
mod http_catalog;
mod http_query;
mod http_registry;
mod identifiers;
mod identity;
mod jobs;
mod keys;
mod mcp;
mod optimize;
mod people;
mod pii_scan;
mod precompute;
mod privacy;
pub mod privacy_subject;
mod project;
mod project_backfill;
mod property_project;
mod proposals;
mod purge_plugin;
mod query_service;
mod reconciler;
mod regions;
mod registry;
pub mod retention_logs;
pub mod revenue;
mod search;
mod service;
mod sessions;
mod settings;
#[doc(hidden)]
pub mod settle_hold;
mod snapshot;
mod source;
mod tool_request;
mod validate;
mod watermark;

use wrapt_analytics_api::{
    METRIC, MetricCertifiedV1, MetricCreatedV1, MetricDeprecatedV1, MetricVersionedV1,
};
use wrapt_db::{Schema, migrate::MigratorSpec};
use wrapt_events::{Emitter, EventSpec, ModuleEvents};
use wrapt_graph::{ModuleGraph, NamespaceSpec, PrefixSpec, RegistrySource};
use wrapt_http::ApiRouter;

pub use accounts::{account_directory, usage_publisher};
pub use archive::{ArchiveBucket, ArchiveReadError, ArchiveReader};
pub use attribution::jobs::{
    APP_VERSION_KIND, AttributionDeps, CAMPAIGNS_KIND, IMPACT_REFRESH_KIND, LateAttribution,
    TASKS_CONSUMER as ANNOTATIONS_TASKS_CONSUMER, app_version_job, app_version_schedule,
    campaigns_job, campaigns_schedule, impact_refresh_job, impact_refresh_schedule,
    tasks_consumer as annotations_tasks_consumer,
};
pub use attribution::refresh::RefreshReport;
pub use attribution::sources::AppVersionReport;
pub use campaign_touch::campaign_touch_reader;
pub use catalog::seed::{INITIAL_YAML, SeedReport, initial_definitions, seed_initial_catalog};
pub use compaction::{
    COMPACTION_KIND, CompactionReport, compaction_job, compaction_schedule, rewrite_statements,
    run_compaction,
};
pub use company::{
    CompanyInputs, CompanySql, company_sql, free_mail_domains, set_free_mail_domains,
};
pub use company_activity::company_activity;
pub use crm_sync::directory::{
    DIRECTORY_SYNC_CURSOR, DIRECTORY_SYNC_FULL_SCHEDULE, DIRECTORY_SYNC_KIND, DirectoryDimensions,
    DirectoryServes, DirectorySyncArgs, DirectorySyncDeps, directory_dimensions_purge,
    directory_sync_job, directory_sync_schedule, purge_directory_dimensions_with,
    run_directory_sync, run_directory_sync_with,
};
pub use crm_sync::{
    CLAIM_WAIT as CRM_SYNC_CLAIM_WAIT, CRM_SYNC_CURSOR, CRM_SYNC_FULL_SCHEDULE, CRM_SYNC_KIND,
    CrmDimensions, CrmGate, CrmSyncArgs, CrmSyncDeps, CrmSyncJobs, CrmSyncProbe, CrmSyncReport,
    crm_dimensions_purge, crm_sync_consumer, crm_sync_job, crm_sync_schedule,
    purge_crm_dimensions_with, run_crm_sync, run_crm_sync_with,
};
pub use dedupe::{
    DEDUPE_KIND, DedupeReport, DedupeRow, WARN_RATE, dedupe_job, dedupe_schedule, run_dedupe,
};
pub use erased_ledger::erased_ledger_in;
pub use erasure::{
    DeleteReport, ERASURE_DELETE_KIND, ERASURE_PURGE_KIND, PENDING_DAYS, PURGE_AFTER_DAYS,
    PurgeReport, erasure_delete_job, erasure_delete_schedule, erasure_purge_job,
    erasure_purge_schedule, run_erasure_delete, run_erasure_purge,
};
pub use expire::{ExpireGate, ExpireProbe};
pub use fence::{
    accepting as collect_accepting, clear_purge_fence_before, record_collector_seen,
    record_collector_started,
};
pub use health::{
    ALERT_FRACTION, COOLDOWN, HealthReport, MIN_BASELINE, TRACKING_HEALTH_KIND,
    run_tracking_health, tracking_health_job, tracking_health_schedule,
};
pub use health_inbox::{TRACKING_DEGRADED, inbox_describers, inbox_types};
pub use identifiers::{
    DIRECTORY_IDENTIFIERS_KIND, DirectoryIdentifiersDeps, directory_identifiers_job,
    directory_identifiers_schedule, request_directory_identifiers,
};
pub use identity::events::module_events as account_module_events;
pub use identity::job::{GraphWriteForTest, write_graph_for_test};
pub use identity::push::{PushGate, PushProbe, PushReport, push_pending, push_pending_with};
pub use identity::rules::{Change, LinkSource};
pub use identity::touch::{refresh_for_sessions, refresh_persons};
pub use identity::{
    Candidate, IDENTITY_KIND, IdentityDeps, IdentityReport, TombstoneKind, anonymous_candidates,
    email_user_id, id_hash, identity_job, identity_schedule, insert_tombstone, lock_key,
    lock_namespaces, normalise_email, normalise_identifier, run_identity, tombstoned_among,
    user_candidates,
};
pub use jobs::{
    PEAK_RATES_KIND, SALTS_KIND, SaltsDone, compute_peak_rates, ensure_salts, peak_rates_job,
    peak_rates_schedule, salts_job, salts_schedule,
};
pub use mcp::{LateProductTools, mcp_tools};
pub use optimize::{
    OPTIMIZE_KIND, optimize_job, optimize_schedule, run_optimize, statements as optimize_statements,
};
pub use people::person_directory;
pub use pii_scan::{PII_SCAN_KIND, PropertyHits, pii_scan_job, pii_scan_schedule, run_pii_scan};
pub use precompute::{
    BACKFILL_KIND as METRIC_DAILY_BACKFILL_KIND, GEN_SUFFIX as METRIC_DAILY_GEN_SUFFIX,
    MAX_VALUES as METRIC_DAILY_MAX_VALUES, NIGHTLY_KIND as METRIC_DAILY_NIGHTLY_KIND,
    PrecomputeReport, SETTLE_MINUTES as METRIC_DAILY_SETTLE_MINUTES,
    TODAY_KIND as METRIC_DAILY_TODAY_KIND, metric_daily_backfill_job, metric_daily_nightly_job,
    metric_daily_nightly_schedule, metric_daily_today_job, metric_daily_today_schedule,
    run_metric_daily_backfill, run_metric_daily_nightly, run_metric_daily_today,
};
pub use privacy::{AnalyticsPrivacy, privacy_entry};
pub use project_backfill::{
    BATCH as PROJECT_BACKFILL_BATCH, LateAnalytics, PROJECT_BACKFILL_KIND, ProjectBackfillReport,
    adoption, project_backfill_job, project_backfill_schedule, property_adoption,
    run_project_backfill,
};
pub use property_project::{
    PROPERTY_PROJECT_KIND, PropertyProjectReport, property_project_job, property_project_schedule,
    run_property_project_push,
};
pub use proposals::{EVENT_DEFINITION_KIND, apply_handlers};
pub use purge_plugin::{AnalyticsPluginPurge, DELETE_ORDER, ExpiryGate, KEPT_TABLES};
pub use reconciler::{
    RECONCILE_KIND, ReconcileGate, ReconcileProbe, ReconcileReport, reconcile, reconcile_job,
    reconcile_schedule, reconcile_with,
};
pub use search::search_provider;
pub use service::{AnalyticsDeps, Service, service, service_with_executor};
pub use sessions::channels::{
    RULES_VERSION as CHANNEL_RULES_VERSION, Signals as ChannelSignals, classify as classify_channel,
};
pub use sessions::channels::{
    sql_expression as channel_sql_expression, sql_expression_for as channel_sql_expression_for,
};
pub use sessions::{
    LOCK_NAMESPACE, LOCK_RETRY, LOCK_WAIT, LeaseTiming, NIGHTLY_KIND, SESSIONS_KIND,
    SessionsReport, run_sessions, run_sessions_nightly, run_sessions_nightly_with,
    run_sessions_with, session_rebuilder, sessions_job, sessions_job_with, sessions_nightly_job,
    sessions_nightly_job_with, sessions_nightly_schedule, sessions_schedule, with_property_lock,
    with_property_lock_for, with_property_lock_hooked, with_property_lock_with,
};
pub use settings::{
    AGENT_QUERY_POOL, ATTRIBUTION_READOUTS, ENABLED, METRIC_CERTIFIERS, MetricCertifiers,
    UI_QUERY_POOL, settings,
};
pub use snapshot::etag as snapshot_etag;

/// The module name in the graph registry and the event types.
const MODULE: &str = wrapt_analytics_api::MODULE;

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("analytics");
/// Embedded forward-only migrations, including derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The module's REST routes (`/api/v1/analytics/...`).
#[must_use]
pub fn routes(deps: AnalyticsDeps) -> ApiRouter {
    http::routes(service(deps))
}

/// The module's REST routes over a service the caller already holds, so the MCP tools and the
/// routes share one executor (pools and response cache).
#[must_use]
pub fn routes_with_service(service: Service) -> ApiRouter {
    http::routes(service)
}

/// The graph module of the `MET` entities. Scoped tokens (PATs, agents) see a graph entity only
/// when one of their readable scope modules equals `graph.entity.module`, and `analytics` is not
/// a scope module. `product` is the scope that grants catalog reads (for product and web
/// metrics), so a `product:read` token can resolve, link and list the activity of a metric. The
/// schema and role that own the rows stay `analytics`. Residual: a `web:read`-only token reads
/// web metrics through the catalog but not through the graph, because one graph module per
/// prefix cannot follow the metric's namespace.
pub const GRAPH_MODULE: &str = "product";

/// The entity types Analytics keeps in the graph module [`GRAPH_MODULE`] (`metric`, `annotation`,
/// `event_definition`): the plugin purge deletes exactly these and a legal hold on one of them
/// blocks it. The module also holds Product's dashboards, which are not Analytics' to purge.
pub const OWNED_ENTITY_TYPES: &[&str] = &["metric", "annotation", "event_definition"];

/// The graph namespace of event definitions: `event_definition:<id>`.
pub const EVENT_DEFINITION_NAMESPACE: &str = "event_definition";

/// The metric prefix `MET` (plan DT4 D4). Keys are not autodetected in prose: ADR-0008's
/// bare-token set stays `T`, `M`, `N`, `AB`, `TH`, `L`.
#[must_use]
pub fn module_graph() -> ModuleGraph {
    ModuleGraph {
        schema: SCHEMA,
        module: GRAPH_MODULE,
        prefixes: &[PrefixSpec {
            prefix: METRIC,
            module: GRAPH_MODULE,
            entity_type: "metric",
            children: &[],
            autodetect: false,
            route: "/product/metrics/{key}",
            previous_owner: None,
        }],
        // Annotations have no human key: each is the external entity `annotation:<id>`
        // (plan DT6 D2), so a task page's links and chips resolve it.
        namespaces: &[
            NamespaceSpec {
                namespace: wrapt_analytics_api::ANNOTATION_NAMESPACE,
                entity_type: "annotation",
                route: "/product/changes?annotation={id}",
            },
            NamespaceSpec {
                namespace: EVENT_DEFINITION_NAMESPACE,
                entity_type: "event_definition",
                route: "/product/events?definition={id}",
            },
        ],
        link_kinds: &[],
    }
}

/// The five catalog events, version 1 (plan DT4 D17). All of them are permanent history.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new("analytics.metric.created")
                .version::<MetricCreatedV1>(1)
                .activity(),
            EventSpec::new("analytics.metric.versioned")
                .version::<MetricVersionedV1>(1)
                .activity(),
            EventSpec::new("analytics.metric.updated").version::<MetricVersionedV1>(1),
            EventSpec::new("analytics.metric.certified")
                .version::<MetricCertifiedV1>(1)
                .activity(),
            EventSpec::new("analytics.metric.deprecated")
                .version::<MetricDeprecatedV1>(1)
                .activity(),
        ],
        describer: Some(std::sync::Arc::new(events::MetricDescriber)),
    }
}

/// The graph consistency job's view of the metrics (ADR-0008).
#[must_use]
pub fn registry_source(db: wrapt_db::Db) -> std::sync::Arc<dyn RegistrySource> {
    std::sync::Arc::new(source::AnalyticsSource::new(db))
}
