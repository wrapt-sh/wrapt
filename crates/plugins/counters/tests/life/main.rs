//! The life of a plugin that is a program of its own, with the example Counters in a real server:
//! installing, working, stopping without a word, updating, going back, removing and purging.
//!
//! Needs `WRAPT_TEST_DATABASE_URL`, `git`, `ssh-keygen` and, for the updates, the Postgres tools
//! in `WRAPT_TEST_PG_BIN`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::print_stderr,
    clippy::too_many_lines
)]

mod between;
mod counters;
#[path = "../../../../services/plugins/impl/tests/support/market.rs"]
mod market;
mod packages;
mod pages;
mod plugin;
mod target;
mod world;

mod answers;
mod asked;
mod asks;
mod contacts;
mod crash;
mod data;
mod install;
mod journey;
mod live;
mod moves;
mod own;
mod purge;
mod refused;
mod registers;
mod remove;
mod screens;
mod settings;
mod sockets;
mod update;
mod watch;
