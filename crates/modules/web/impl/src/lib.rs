//! Implementation of the `web` module (PRD-06, ADR-0002, plan DT5). This crate exports only
//! **registration items**, typed by platform crates; the root-owned adapter
//! `crates/apps/app/src/modules/web.rs` feeds them to the `AppBuilder`. Properties, keys and
//! consent policies stay in the analytics module; this module owns goals, virtual events,
//! channel rule sets and session rebuild requests (schema `web`).

mod agent_attribution;
mod agent_goal;
mod agent_reports;
mod channels;
mod companies;
mod events;
mod events_tab;
mod fence;
mod goal_metrics;
mod goals;
mod handoff;
mod http;
mod inbox;
mod mcp;
mod project_adoption;
mod purge_plugin;
mod rebuild;
mod reports;
pub mod retention_logs;
mod rules_source;
mod service;
mod settings;
mod signals;
mod summaries;
mod tool_request;
mod tracking_health;
mod validate;
mod virtual_events;

use wrapt_db::{Schema, migrate::MigratorSpec};
use wrapt_http::ApiRouter;

pub use agent_goal::{DefineGoalError, DefineGoalOutcome};
pub use agent_reports::FunnelStepInput;
pub use companies::CompaniesQuery;
pub use events::module_events;
pub use fence::clear_purge_fence_before;
pub use goal_metrics::{
    GOAL_METRICS_CONSUMER, GOAL_METRICS_KIND, GoalMetricUnit, JobsSlot, SyncReport,
    goal_metric_slug, goal_metric_spec, goal_metrics_consumer, goal_metrics_job,
    goal_metrics_schedule, match_hash, sync_goal_metrics,
};
pub use handoff::{
    CRM_INTAKE_CONSUMER, CRM_INTAKE_KIND, HANDOFF_KIND, HandoffReport, NoVisitorPeople,
    PeopleError, SourceVisitor, VisitorPeople, VisitorSource, crm_intake_consumer, crm_intake_job,
    hand_visitor_over, identification_handoff_job, identification_handoff_schedule,
    run_identification_handoff, run_known_visitors,
};
pub use inbox::{TRACKING_ANOMALY, inbox_describers, inbox_types};
pub use mcp::{LateWebTools, mcp_tools};
pub use project_adoption::web_adoption;
pub use purge_plugin::{DELETE_ORDER, WebPluginPurge};
pub use rebuild::{REBUILD_KIND, RebuildDeps, rebuild_job, run_session_rebuild};
pub use reports::OverviewRequest;
pub use rules_source::session_rules_source;
pub use service::{Service, WebDeps, service};
pub use settings::{BUYING_SIGNAL_RULES, BuyingSignalRules, ENABLED, settings};
pub use signals::{
    BUYING_SIGNALS_KIND, COMPANY_SIGNALS_CONSUMER, COMPANY_SIGNALS_KIND, PAGE_SIZE, SignalsReport,
    VISITS_KIND, VisitsReport, WebSignalSource, buying_signals_job, buying_signals_schedule,
    company_signals_consumer, company_signals_job, company_visits_job, company_visits_schedule,
    run_buying_signals, run_company_visits, web_signal_source,
};
pub use tool_request::GoalRequest;
pub use tracking_health::{
    ALERT_FRACTION, BASELINE_WEEKS, HealthReport, MIN_BASELINE, TRACKING_HEALTH_KIND, TrackingDeps,
    run_tracking_health, tracking_health_job, tracking_health_schedule,
};

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("web");
/// Embedded forward-only migrations, including derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The module's REST routes (`/api/v1/web/...`).
#[must_use]
pub fn routes(deps: WebDeps) -> ApiRouter {
    http::routes(service(deps))
}
