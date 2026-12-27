//! Campaigns integration tests, linked as one binary.
#![recursion_limit = "256"]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

mod audit_database_indexes;
mod support;

mod agents;
mod apply;
mod apply_access;
mod apply_agents;
mod attendees;
mod calendar;
mod consumers;
mod crud;
mod currency;
mod events;
mod experiment;
mod goals;
mod housekeeping;
mod import;
mod import_http;
mod inbox;
mod jobs;
mod leads;
mod lifecycle;
mod links;
mod list_batch;
mod matrix;
mod mcp_attendees;
mod mcp_partners;
mod mcp_read;
mod mcp_write;
mod measure_jobs;
mod measurement;
mod partner_http;
mod partner_mail;
mod partner_more;
mod partners;
mod plugin;
mod portfolio;
mod privacy;
mod project_backfill;
mod project_id;
mod projects;
mod readouts;
mod reads;
mod registration;
mod retention_logs;
mod schema;
mod spend;
mod template_editor;
mod templates;
