//! A/B tests integration tests, linked as one binary.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

mod support;

mod apply;
mod archive;
mod binding;
mod catalog_plan;
mod decide;
mod flags;
mod graph;
mod health;
mod housekeeping;
mod lifecycle;
mod list;
mod matrix;
mod payload;
mod planning;
mod plugin;
mod privacy;
mod project_schema;
mod publish_claim;
mod registry;
mod retention_logs;
mod review;
mod rules;
mod schema;
mod service;
mod settings;
mod snapshots;
mod targeting;
