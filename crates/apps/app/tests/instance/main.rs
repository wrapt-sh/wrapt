//! wrapt-app integration tests: instance. Each module is a former test binary.

#[allow(clippy::too_many_lines)]
#[path = "../support/mod.rs"]
mod support;

mod cli;
mod config;
mod demo;
mod demo_neutral;
mod demo_pack;
mod env;
mod events_catalog;
mod fixtures_guard;
mod lookup_pool;
mod migrate;
mod openapi;
mod seed;
mod seed_packs;
mod selfhost_compose;
mod selfhost_profile;
mod selfhost_serve;
mod settings_announce;
mod settings_process;
mod settings_registry;
mod startup;
mod startup_no_clickhouse;
mod worker;
