//! wrapt-app integration tests: plugins. Each module is a former test binary.

#[allow(
    clippy::expect_used,
    clippy::too_many_lines,
    clippy::unwrap_used,
    dead_code
)]
#[path = "../api/api_outreach/client.rs"]
mod client;
#[path = "../../../../services/plugins/impl/tests/support/fake_service.rs"]
mod fake_service;
#[path = "../../../../services/plugins/impl/tests/support/market.rs"]
mod market;
#[allow(clippy::too_many_lines)]
#[path = "../support/meetings_world.rs"]
mod meetings_world;
#[allow(clippy::too_many_lines)]
#[path = "../support/n1_check.rs"]
mod n1_check;
#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod ab_plugin_states;
mod analytics_plugin_clickhouse;
mod analytics_plugin_states;
mod ask_plugin_tool;
mod boards_plugin_states;
mod campaigns_plugin_states;
mod composition;
mod core_only_start;
mod crm_plugin_states;
mod directory_installed_enabled;
mod directory_plugin_states;
mod foundation_gate;
mod google_ads_plugin_states;
mod linkedin_ads_plugin_states;
mod loops_plugin_gating;
mod loops_sandbox_plugin_tools;
mod mail_plugin_callers;
mod mail_plugin_optional;
mod mail_plugin_states;
mod meetings_plugin_states;
mod meta_ads_plugin_states;
mod notes_plugin_states;
mod plugin_content_runtime;
mod plugin_directory_fields;
mod plugin_gating;
mod plugin_harness_delivery;
mod plugin_maintenance;
mod plugin_manifests;
mod plugin_rollback;
mod plugin_service_proxy;
mod plugin_service_tier;
mod product_plugin_states;
mod purge_preview;
mod registration_order;
mod retention_logs_gate;
mod revenue_plugin_clickhouse;
mod revenue_plugin_states;
mod revenue_sources;
mod tasks_crm_optional;
mod tasks_plugin_states;
mod web_plugin_states;
