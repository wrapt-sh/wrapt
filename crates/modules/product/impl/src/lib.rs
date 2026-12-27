//! Implementation of the `product` module (PRD-07 §7, ADR-0002, plan DT6 D9). This crate exports
//! only **registration items**, typed by platform crates; the root-owned adapter
//! `crates/apps/app/src/modules/product.rs` feeds them to the `AppBuilder`. The module owns
//! dashboards and saved insights (schema `product`); metrics and the query model stay in the
//! analytics module, which this crate reads through `wrapt-analytics-api`. It registers no
//! events.

mod activity;
mod dashboards;
mod fence;
mod graph;
mod http;
mod insights;
mod project;
mod project_backfill;
mod purge_plugin;
mod seed;
mod service;
mod settings;
mod signals;
mod validate;
mod workspaces;

use wrapt_db::{Schema, migrate::MigratorSpec};
use wrapt_http::ApiRouter;

pub use fence::clear_purge_fence_before;
pub use graph::module_graph;
pub use project_backfill::{
    BATCH as PROJECT_BACKFILL_BATCH, LateProduct, PROJECT_BACKFILL_KIND, ProjectBackfillReport,
    adoption, project_backfill_job, project_backfill_schedule, run_project_backfill,
};
pub use purge_plugin::{DELETE_ORDER, ProductPluginPurge};
pub use seed::seed;
pub use service::{ProductDeps, Service, service};
pub use settings::{
    DEFAULT_DASHBOARD, ENABLED, WORKSPACES, WorkspaceMeasure, WorkspaceMetricSetting,
    WorkspaceSettings, settings,
};
pub use signals::{
    LateSignals, ProductSignalSource, SIGNALS_CONSUMER, USAGE_KIND, UsageReport,
    product_signal_source, run_account_usage, signals_consumer, to_fact, usage_job, usage_schedule,
};

/// The schema owned by this crate.
pub const SCHEMA: Schema = Schema::new("product");
/// Embedded forward-only migrations, including derived grants.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registers the migrator with `wrapt-db`.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}

/// The module's REST routes (`/api/v1/product/...`).
#[must_use]
pub fn routes(deps: ProductDeps) -> ApiRouter {
    http::routes(service(deps))
}
