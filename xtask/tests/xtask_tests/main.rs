//! xtask integration tests: xtask_tests. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod arch_check;
mod cask;
mod cli;
mod clickhouse;
mod commands;
mod core_build;
mod deny_expiry;
mod dist;
mod events;
mod handlers_no_sql;
mod licence_map;
mod marketplace_check;
mod migrations;
mod module_conformance;
mod openapi;
mod plugin_check;
mod plugin_migrations;
mod plugin_wiring;
mod refs_grammar;
mod ws_schema;
