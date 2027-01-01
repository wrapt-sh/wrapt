//! Wrapt core: ids, refs, actors, context, time, errors, pagination and the query AST.
//!
//! This crate does no IO and must not depend on `tokio`, `sqlx`, `axum` or `reqwest`.

// The test that `contract` writes names this crate.
#[cfg(test)]
extern crate self as wrapt_core;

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
pub mod remote;
#[cfg(any(test, feature = "samples"))]
pub mod samples;
pub mod time;
pub mod version;
pub mod wire;

pub use actor::Actor;
pub use ctx::Ctx;
pub use error::{ErrorCode, FieldError, HasErrorCode, Problem};
pub use key_probe::KeyProbe;
pub use principal::Principal;
pub use program::program_version;
pub use time::{Clock, Date, TimeParseError, Timestamp};
pub use version::{Version, VersionConflict};
/// Marks a trait of an `-api` crate as a contract: another program may call it, so everything in
/// its methods can be sent as JSON.
///
/// The attribute leaves the trait as it is and writes a test. The test makes values of every
/// argument, every answer and every error of the trait and reads them back
/// (`wrapt_core::samples`). A type without `Serialize` and `Deserialize` does not compile in it.
/// The crate needs `wrapt-core` with the feature `samples` as a dev-dependency.
///
/// ```
/// # use wrapt_core::Ctx;
/// #[wrapt_core::contract]
/// pub trait Counters: Send + Sync {
///     /// `&str` is sent as a `String`, and the caller travels by itself.
///     fn add(&self, cx: &Ctx, name: &str, by: u32) -> Result<u64, String>;
///
///     /// Some things exist in one program only. Say why, on a method or on one argument.
///     #[in_process = "a stream of bytes"]
///     fn download(&self, name: &str) -> Box<dyn std::io::Read>;
/// }
///
/// /// The same for a whole trait.
/// #[wrapt_core::contract(in_process = "the composition root hands the parts of the app over")]
/// pub trait Late {
///     fn counters(&self) -> std::sync::Arc<dyn Counters>;
/// }
/// ```
///
/// A method that takes the caller's transaction (`&mut dyn Any`) holds locks in it. Another program
/// cannot do that, so the method, or a trait of such methods, has to carry the mark. This compiles:
///
/// ```
/// #[wrapt_core::contract]
/// pub trait Records {
///     #[in_process = "works in the caller's transaction"]
///     fn put(&self, tx: &mut (dyn std::any::Any + Send), name: &str);
/// }
/// ```
///
/// Without the mark it does not:
///
/// ```compile_fail
/// #[wrapt_core::contract]
/// pub trait Records {
///     fn put(&self, tx: &mut (dyn std::any::Any + Send), name: &str);
/// }
/// ```
///
/// Two more attributes stand on arguments. `#[sent_as(Type)]` names the owned type that travels in
/// the place of a borrowed one. `#[samples(value, ...)]` gives the values of a type that the test
/// cannot make up, such as a flattened enum.
///
/// `#[contract(remote = "name")]` also writes the two halves of a contract that another program
/// answers: a client, and what reads its calls ([`remote`]).
///
/// `cargo xtask arch-check` asks for the attribute on every public trait of an `-api` crate.
pub use wrapt_contract_macros::contract;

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
