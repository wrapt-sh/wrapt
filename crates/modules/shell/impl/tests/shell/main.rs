//! wrapt-shell integration tests: shell. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod ask;
mod ask_privacy;
mod comments;
mod comments_anchor;
mod comments_api;
mod comments_lifecycle;
mod delivery;
mod describers;
mod email;
mod inbox_api;
mod inbox_consumer;
mod inbox_limits;
mod inbox_project;
mod inbox_raise;
mod inbox_read_rule;
mod inbox_registry;
mod inbox_statements;
mod inbox_undo;
mod inbox_unsnooze;
mod instance_setup;
mod matrix;
mod mcp_inbox;
mod mcp_retention;
mod mcp_review;
mod mentions;
mod notify;
mod privacy;
mod project_id;
mod push_payload;
mod push_send;
mod push_store;
mod retention;
mod retention_logs;
mod review;
mod rum;
mod saved_view_reader;
mod schema;
mod views_prefs;
mod visits;
mod zones;
