//! Wrapt database layer (ADR-0003).
//!
//! * [`Db`] and [`DbConfig`]: the pool, built from the `[db]` configuration section.
//! * [`plugin_role`] and `[db.plugin_pools]`: per-plugin login roles and pools (ADR-0115).
//! * [`Delegation`] and `Tx::delegated`: a foundation plugin's scope inside a dependent's
//!   transaction (ADR-0126).
//! * [`Schema`]: a validated schema name; each crate declares `pub const SCHEMA`.
//! * [`DbError`]: what a database call fails with, mapped to error codes.
//! * [`retry_tx`]: runs a transaction again after a serialization failure or a deadlock.
//! * [`fragment`]: pushes an authorization `SqlFragment` onto a query.
//! * [`relocation`]: what a move of the instance needs from the database (OV4f): applied
//!   migrations, emptying the database, comparing a bundle's migrations with the binary's.
//! * [`retention`]: the shared batch delete each module's housekeeping job uses (retention plan D8).
//! * [`migrate`]: the per-crate migrators, the declared order and [`migrate::run_all`], which
//!   bootstraps roles and schemas and runs every crate's own sqlx migrator.

mod config;
mod delegation;
mod error;
pub mod fragment;
mod guard;
pub mod lease;
pub mod migrate;
pub mod occ;
mod plugin;
mod pool;
pub mod relocation;
pub mod retention;
mod retry;
mod schema;
mod tx;

pub use config::{DDL_POOL_MAX_CONNECTIONS, DbConfig, PluginPoolConfig, ProcessKind};
pub use delegation::Delegation;
pub use error::{DbError, Unavailable};
pub use guard::ConnGuard;
pub use plugin::{MAX_PLUGIN_ID_LEN, PLUGIN_ROLE_PREFIX, is_plugin_id, plugin_role};
pub use pool::{Db, RELEASE_CHECK_SQL};
pub use retry::{RetryPolicy, Transient, retry_tx, retry_tx_with};
pub use schema::{Schema, SchemaError};
pub use tx::{Tx, TxOptions, begin_bounded};
