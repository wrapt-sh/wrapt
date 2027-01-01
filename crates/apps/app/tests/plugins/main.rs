//! wrapt-app integration tests: plugins. Each module is a former test binary.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(dead_code, unused_imports))]

#[cfg(feature = "bundled-plugins")]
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
#[cfg(feature = "bundled-plugins")]
#[allow(clippy::too_many_lines)]
#[path = "../support/meetings_world.rs"]
mod meetings_world;
#[cfg(feature = "bundled-plugins")]
#[allow(clippy::too_many_lines)]
#[path = "../support/n1_check.rs"]
mod n1_check;
#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

#[cfg(feature = "bundled-plugins")]
mod ab_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod analytics_plugin_clickhouse;
#[cfg(feature = "bundled-plugins")]
mod analytics_plugin_states;
mod ask_plugin_tool;
#[cfg(feature = "bundled-plugins")]
mod boards_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod campaigns_plugin_states;
mod composition;
#[cfg(not(feature = "bundled-plugins"))]
mod core_build;
mod core_only_start;
mod core_version;
#[cfg(feature = "bundled-plugins")]
mod crm_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod directory_installed_enabled;
#[cfg(feature = "bundled-plugins")]
mod directory_plugin_states;
mod foundation_gate;
#[cfg(feature = "bundled-plugins")]
mod google_ads_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod linkedin_ads_plugin_states;
mod loops_plugin_gating;
mod loops_sandbox_plugin_tools;
#[cfg(feature = "bundled-plugins")]
mod mail_plugin_callers;
#[cfg(feature = "bundled-plugins")]
mod mail_plugin_optional;
#[cfg(feature = "bundled-plugins")]
mod mail_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod meetings_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod meta_ads_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod notes_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod plugin_asks;
mod plugin_content_runtime;
#[cfg(feature = "bundled-plugins")]
mod plugin_directory_fields;
mod plugin_gating;
mod plugin_harness_delivery;
#[cfg(feature = "bundled-plugins")]
mod plugin_maintenance;
mod plugin_manifests;
#[cfg(feature = "bundled-plugins")]
mod plugin_rollback;
mod plugin_service_proxy;
mod plugin_service_tier;
#[cfg(feature = "bundled-plugins")]
mod product_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod purge_preview;
mod registration_order;
mod retention_logs_gate;
#[cfg(feature = "bundled-plugins")]
mod revenue_plugin_clickhouse;
#[cfg(feature = "bundled-plugins")]
mod revenue_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod revenue_sources;
#[cfg(feature = "bundled-plugins")]
mod tasks_crm_optional;
#[cfg(feature = "bundled-plugins")]
mod tasks_plugin_states;
#[cfg(feature = "bundled-plugins")]
mod web_plugin_states;
