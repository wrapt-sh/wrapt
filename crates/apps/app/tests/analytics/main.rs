//! wrapt-app integration tests: analytics. Each module is a former test binary.

// These tests are about plugins: the build without them has none.
#![cfg(feature = "bundled-plugins")]
#[allow(clippy::too_many_lines)]
#[path = "../../../collect/tests/support/fixtures.rs"]
mod fixtures;
#[allow(
    clippy::needless_pass_by_value,
    clippy::similar_names,
    clippy::too_many_arguments,
    clippy::too_many_lines
)]
#[path = "../support/mod.rs"]
mod support;

mod analytics_attribution;
mod analytics_campaign_touch;
mod analytics_catalog;
mod analytics_collector;
mod analytics_crm_sync;
mod analytics_directory_sync;
mod analytics_dt3b_integration;
mod analytics_dt5c;
mod analytics_dt5c_reads;
mod analytics_funnel;
mod analytics_health;
mod analytics_identity;
mod analytics_identity_push_claim;
mod analytics_jobs;
mod analytics_maintenance;
mod analytics_metrics;
mod analytics_pipeline;
mod analytics_privacy;
mod analytics_properties;
mod analytics_proposals;
mod analytics_reconciler;
mod analytics_registry;
mod analytics_search;
mod analytics_seed;
mod analytics_sessions;
mod analytics_sessions_rules;
mod analytics_sessions_writer;
mod analytics_snapshot;
mod analytics_watermark;
mod clickhouse_ab;
mod clickhouse_analytics;
mod clickhouse_revenue;
mod clickhouse_wiring;
mod product_api;
mod product_workspaces;
