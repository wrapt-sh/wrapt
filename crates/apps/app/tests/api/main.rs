//! wrapt-app integration tests: api. Each module is a former test binary.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(dead_code, unused_imports))]

#[cfg(feature = "bundled-plugins")]
#[path = "../support/boards_form.rs"]
mod boards_form;
#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;
#[cfg(feature = "bundled-plugins")]
#[path = "../support/tasks_form.rs"]
mod tasks_form;

#[cfg(feature = "bundled-plugins")]
mod api_ab;
mod api_admin_audit;
mod api_admin_events;
mod api_admin_grants;
mod api_admin_jobs;
mod api_admin_search;
mod api_agents_freeze;
#[cfg(feature = "bundled-plugins")]
mod api_analytics_parts;
#[cfg(feature = "bundled-plugins")]
mod api_boards;
mod api_bootstrap_settings;
#[cfg(feature = "bundled-plugins")]
mod api_campaigns;
#[cfg(feature = "bundled-plugins")]
mod api_crm;
mod api_desktop_followups;
mod api_files;
mod api_first_invite;
mod api_health;
mod api_internal_routes;
mod api_loops;
mod api_maintenance;
mod api_mcp;
#[cfg(feature = "bundled-plugins")]
mod api_meetings;
#[cfg(feature = "bundled-plugins")]
mod api_notes;
#[cfg(feature = "bundled-plugins")]
mod api_outreach;
mod api_platform;
mod api_push;
mod api_realtime;
mod api_refs;
mod api_search;
mod api_settings;
mod api_shell;
#[cfg(feature = "bundled-plugins")]
mod api_shell_realtime;
mod api_system;
#[cfg(feature = "bundled-plugins")]
mod api_tasks;
mod api_tickets;
mod api_version;
#[cfg(feature = "bundled-plugins")]
mod boards_registration;
