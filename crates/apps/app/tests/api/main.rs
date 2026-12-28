//! wrapt-app integration tests: api. Each module is a former test binary.

#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod api_ab;
mod api_admin_audit;
mod api_admin_events;
mod api_admin_grants;
mod api_admin_jobs;
mod api_admin_search;
mod api_agents_freeze;
mod api_analytics_parts;
mod api_boards;
mod api_bootstrap_settings;
mod api_campaigns;
mod api_crm;
mod api_desktop_followups;
mod api_files;
mod api_first_invite;
mod api_health;
mod api_internal_routes;
mod api_loops;
mod api_maintenance;
mod api_mcp;
mod api_meetings;
mod api_notes;
mod api_outreach;
mod api_platform;
mod api_push;
mod api_realtime;
mod api_refs;
mod api_search;
mod api_settings;
mod api_shell;
mod api_shell_realtime;
mod api_system;
mod api_tasks;
mod api_tickets;
mod api_version;
