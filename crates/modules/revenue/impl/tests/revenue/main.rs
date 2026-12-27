//! Revenue integration tests, linked as one binary.
#![recursion_limit = "256"]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

mod audit_database_indexes;
mod support;

mod access;
mod admin;
mod agents;
mod archive;
mod archive_dict_claim;
mod backfill;
mod build_workflow;
mod builds;
mod catalog;
mod catalog_refetch;
mod crm_merge;
mod dict;
mod drift;
mod fetch;
mod inbox;
mod ingest_claim;
mod ledger;
mod ledger_statements;
mod manual;
mod mapping;
mod marts;
mod matrix;
mod metrics;
mod parity;
mod privacy;
mod project_schema;
mod projects;
mod publish;
mod purge;
mod reads;
mod rest_catalog;
mod retention_logs;
mod runner;
mod schema;
mod seed;
mod settings;
mod source_per_project;
mod source_warehouse_id;
mod source_warehouse_identity;
mod sources;
mod status;
