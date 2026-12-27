//! wrapt-http integration tests: http_tests. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod auth;
mod cli_login;
mod client_ip;
mod context;
mod desktop_login;
mod idempotency;
mod json;
mod layers;
mod onboarding_gate;
mod openapi;
mod panic_hook;
mod precondition;
mod privacy;
mod problems;
mod project_param;
mod query_compile;
mod query_contains_sql;
mod query_db;
mod query_decimal;
mod query_dsl;
mod query_group_source;
mod query_registry;
mod query_scoped;
mod query_zone;
mod ratelimit;
mod realtime_stack;
mod router;
mod serve;
mod static_site;
mod static_site_ratelimit;
mod timeout;
mod widgets_api;
