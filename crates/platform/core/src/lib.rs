//! Wrapt core: ids, refs, actors, context, time, errors, pagination and the query AST.
//!
//! This crate does no IO and must not depend on `tokio`, `sqlx`, `axum` or `reqwest`.

pub mod actor;
pub mod agent;
pub mod alarm;
pub mod auth;
pub mod ctx;
pub mod error;
pub mod fields;
pub mod id;
pub mod key_probe;
pub mod legacy_env;
#[cfg(feature = "utoipa")]
mod openapi;
pub mod page;
#[cfg(feature = "sqlx")]
pub mod pg;
pub mod principal;
pub mod privacy;
pub mod program;
pub mod query;
pub mod rank;
pub mod refs;
pub mod time;
pub mod version;

pub use actor::Actor;
pub use ctx::Ctx;
pub use error::{ErrorCode, FieldError, HasErrorCode, Problem};
pub use key_probe::KeyProbe;
pub use principal::Principal;
pub use program::program_version;
pub use time::{Clock, Date, TimeParseError, Timestamp};
pub use version::{Version, VersionConflict};

/// Re-exports used by macro expansions. Not public API.
#[doc(hidden)]
pub mod __private {
    pub use serde;
    #[cfg(feature = "sqlx")]
    pub use sqlx;
    #[cfg(feature = "utoipa")]
    pub use utoipa;
    pub use uuid;
}
