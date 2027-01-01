//! The move service (OV4f, ADR-0125 section 5). "Move" is a Rust keyword, so the code says
//! "relocation"; the UI, the API paths, the protocol and the docs say "move".
//!
//! Group A, the foundations later groups build on:
//!
//! * [`crypto`]: the handshake, request and answer MACs, the data key and part AEAD, check
//!   values and sealing at rest, from `ring` only;
//! * [`bundle`]: the plaintext framing of `wrapt-move-bundle.v1`, a streaming writer and reader
//!   over encrypted parts, and the manifest types;
//! * [`state`]: the two state machines of plan D1 as pure functions and the mode derivation;
//! * [`pgtools`]: `pg_dump` and `pg_restore` as child processes with environment-only credentials;
//! * [`config`]: `[relocation]` settings and the seal key.
//!
//! Group B, the freeze:
//!
//! * [`mode`]: the [`ModeWatcher`](mode::ModeWatcher) every serving or working process runs, the
//!   [`Inflight`](mode::Inflight) counter and the per-process acknowledgements of the barrier;
//! * [`freeze`]: the freeze and its undo behind the [`FreezeHooks`](freeze::FreezeHooks) the app
//!   implements.
//!
//! The schema `relocation` and its migrator ([`migrator_spec`]) hold the attempt, receive and
//! key tables; nothing in it is ever stored in clear and it is never part of a dump.

pub mod bundle;
pub mod checks;
pub mod client;
pub mod config;
pub mod crypto;
pub mod export;
pub mod freeze;
pub mod mode;
pub mod moved;
pub mod pgtools;
pub mod protocol;
pub mod reconnect;
pub mod release;
pub mod reverse;
pub mod serve;
pub mod servers;
pub mod source;
pub mod state;
pub mod target;
pub mod wire;

use wrapt_db::{Schema, migrate::MigratorSpec};

pub use config::{RelocationConfig, SealKeyError, ServersConfig};

/// Why a freeze or an unfreeze did not complete.
#[derive(Debug, thiserror::Error)]
pub enum RelocationError {
    /// The database is unavailable or refused.
    #[error(transparent)]
    Db(#[from] wrapt_db::DbError),
    /// A query failed.
    #[error("a relocation query failed: {0}")]
    Query(#[from] sqlx::Error),
    /// The attempt is not in a state that allows this.
    #[error(transparent)]
    Refused(#[from] state::Refusal),
    /// No such attempt, or the instance cannot freeze now.
    #[error("{0}")]
    Invalid(String),
    /// A hook the app implements failed.
    #[error("a freeze hook failed: {0}")]
    Hook(String),
    /// The instance was not quiet when the timeout passed; the text names what was still active.
    #[error("the instance is not quiet: {0}")]
    NotQuiet(String),
}

/// The schema owned by the relocation service.
pub const SCHEMA: Schema = Schema::new("relocation");

/// Embedded forward-only relocation migrations.
pub static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("./migrations");

/// Registration for the platform migration plan.
#[must_use]
pub fn migrator_spec() -> MigratorSpec {
    MigratorSpec::new(SCHEMA, env!("CARGO_PKG_NAME"), &MIGRATOR)
}
