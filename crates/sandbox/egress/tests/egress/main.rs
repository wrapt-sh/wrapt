//! In-process tests of the egress tier (AG3 plan G3): a fake core, fake upstreams on loopback
//! reached through the guard's test-only exemption, an injectable resolver, listeners on
//! ephemeral ports, and the sandbox bound to 127.0.0.1.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;
mod config;
mod failclosed;
mod inject;
mod proxy;
mod records;
mod tokens;
mod tunnels;
