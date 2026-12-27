//! Outreach integration tests, linked as one binary.
#![recursion_limit = "256"]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

mod support;

mod apply;
mod drafts;
mod ledger;
mod matrix;
mod plugin;
mod privacy;
mod project_backfill;
mod project_id;
mod project_scope;
mod registration;
mod schema;
mod send_claim;
mod validate;
