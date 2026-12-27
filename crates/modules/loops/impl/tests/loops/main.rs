//! Loops integration tests, linked as one binary.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stdout)]

mod agent;
mod audit_database_indexes;
mod demo;
mod describer;
mod digest;
mod egress;
mod events;
mod feedback;
mod http;
mod inbox;
mod integrations;
mod lifecycle;
mod matrix;
mod mcp;
mod optional_modules;
mod plugin_tools;
mod privacy;
mod projects;
mod read_race;
mod reads;
mod reviews;
mod run_gate;
mod run_gate_plugins;
mod runs;
mod sandbox;
mod schema;
mod search;
mod service;
mod stats;
mod support;
mod sync;
mod writer;
