//! wrapt-identity integration tests: identity. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod admin_grants;
mod batch;
mod config_guard;
mod csrf;
mod current;
mod first_invite;
mod fixtures;
mod invites;
mod list_users;
mod lookup_pool;
mod move_check;
mod move_provider_test;
mod notifier_availability;
mod plugin_accounts;
mod plugin_prefs;
mod preset_setup_token;
mod principal;
mod privacy;
mod project_id;
mod projects;
mod provider_check;
mod provider_test;
mod providers_schema;
mod providers_secret;
mod providers_service;
mod retention_logs;
mod router;
mod schema;
mod service;
mod sessions;
mod tickets;
mod users;
mod users_by_email;
mod users_by_handle;
