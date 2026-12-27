//! SV8b (ADR-0090 part 2): the proposals tests, as one test binary.
//!
//! These nineteen files were nineteen integration-test binaries. On CI every linked test binary
//! costs roughly 150-250 MB of runner disk (debug information), and the `test` job already ended
//! with about 1 GB free, so they filled the runner's disk. As modules of one binary they keep
//! their tests (now named `<file>::<test>`), and nextest still runs each test in its own process.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

mod acl;
mod acl_override;
mod apply;
mod comment_policy;
mod comments;
mod fixture;
mod floor;
mod gate;
mod http;
mod mail_c8;
mod notify;
mod policy_crash;
mod project;
mod project_backfill;
mod property;
mod read_decide;
mod reconcile;
mod record_actor;
mod registry;
mod request_fallback;
mod retry;
mod revert;
mod schema;
mod source;
mod submit;
