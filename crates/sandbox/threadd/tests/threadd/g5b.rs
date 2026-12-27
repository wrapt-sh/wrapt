//! G5b native TUI, tickets and local window protocol, with no real agent or network.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

#[path = "../g5b/tui.rs"]
mod tui;

#[path = "../g5b/local.rs"]
mod local;
