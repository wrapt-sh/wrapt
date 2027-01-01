//! The freeze of a move (OV4f Group B, ADR-0125 section 5, plan D2): the HTTP gate, the MCP,
//! collaboration, job, loop, thread, event and webhook holds, the admission barrier with its
//! per-process acknowledgements, the realtime frame and the bootstrap field, and Cancel undoing
//! exactly what the freeze did. Needs `WRAPT_TEST_DATABASE_URL`.

// Without the plugins some helpers have no caller: their tests are not compiled.
#![cfg_attr(not(feature = "bundled-plugins"), allow(unused_imports))]
#![allow(clippy::unwrap_used, clippy::expect_used, dead_code)]

#[path = "../support/mod.rs"]
mod support;

mod after;
mod barrier;
mod checks;
mod export;
mod fallback;
mod fenced;
mod follow;
mod follow_no_fallback;
mod freeze;
mod fx;
mod gaps;
mod gate;
mod home_fingerprint;
mod home_left;
mod home_network;
mod host;
mod idp;
mod keys;
mod lifecycle;
mod local_disk;
mod matrix;
mod moved;
mod mv;
mod paired_driver;
mod paired_follow;
mod paired_home;
mod preset_target;
mod proof;
mod protocol;
mod provider_test;
mod reconnect;
mod relay;
mod reopen;
mod restore;
mod reverse;
mod rig;
mod routes;
mod s3;
mod secrets;
mod servers;
mod source;
mod startup;
mod storage;
mod switch;
mod tgt;
