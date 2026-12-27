//! wrapt-cli integration tests: cli. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod ab;
mod admin;
mod api_origin;
mod bin;
mod boards;
mod campaigns;
mod commands;
mod crm;
mod exit_codes;
mod inbox;
mod legacy;
mod login;
mod loops;
mod mail;
mod meetings;
mod notes;
mod output;
mod plugins_market;
mod product;
mod project_scope;
mod projects;
mod revenue;
mod runner_commands;
mod runner_conformance;
mod runner_host_doctor;
mod runner_remote;
mod runner_secrets;
mod runner_setup;
mod runner_test_doctor;
mod sandbox_header;
mod seed;
mod server;
mod ssh;
mod ssh_args;
mod tasks;
mod threads;
mod threads_commands;
mod web;
