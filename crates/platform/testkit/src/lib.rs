//! Test kit for database tests (ADR-0010, ADR-0003).
//!
//! [`TestDb`] hands a test its own Postgres database, dropped when the test passes and kept when
//! it fails: [`TestDb::new`] clones a template migrated with the whole workspace plan
//! ([`workspace_plan`]), [`TestDb::with_plan`] one migrated with a plan of the test's own, and
//! [`TestDb::empty`] gives an unmigrated database for `run_all` tests. With the `events` feature,
//! the `events` module has `drain`, `replay` and `assert_emitted!` for domain events; with the
//! `jobs` feature, the `jobs` module has `drain_until_idle` and the actor-hook doubles. The `explain` module runs `EXPLAIN (COSTS off)` and asserts on plan
//! text (index used, node absent).

pub mod authz;
mod ctx;
mod db;
mod error;
#[cfg(feature = "events")]
pub mod events;
pub mod explain;
pub mod faults;
#[cfg(feature = "jobs")]
pub mod jobs;
mod plan;
pub mod statements;
mod template;
mod url;

pub use ctx::{ctx_for, manual_clock, system_ctx, user_ctx};
pub use db::TestDb;
pub use error::TestKitError;
pub use plan::{core_plan, workspace_plan, workspace_root};
pub use url::{ServerUrl, TestEnv};
