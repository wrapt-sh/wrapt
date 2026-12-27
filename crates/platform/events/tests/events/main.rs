//! wrapt-events integration tests: events. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod activity;
mod activity_project_backfill;
mod activity_project_id;
mod admin;
mod audit;
mod audit_database_activity_purge;
mod audit_database_indexes;
mod audit_read;
mod batch_gate;
mod causation;
mod consumer;
mod consumer_gap;
mod delegated;
mod emit;
mod emit_many;
mod envelope_classes;
mod feed;
mod grants;
mod idle_step;
mod maintenance;
mod module_outbox;
mod partitions;
mod privacy;
mod publisher;
mod retention;
mod retention_logs;
mod schema;
mod singleton;
mod startup;
mod testkit;
