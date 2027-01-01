//! What a plugin that runs as a program of its own needs besides its own code.
//!
//! A plugin registers what it offers, with the same calls a module of the server has, and hands
//! itself to [`run`]:
//!
//! ```no_run
//! fn main() -> std::process::ExitCode {
//!     wrapt_plugin_runtime::run(|plugin| {
//!         // plugin.routes_with(...); plugin.job_kind_with(...); plugin.privacy_with(...);
//!         let _ = plugin;
//!     })
//! }
//! ```
//!
//! [`run`] reads the start values, connects to the database, answers Wrapt on the plugin's
//! socket and works on the plugin's jobs and events. It returns when Wrapt stops the program or
//! is gone itself.

mod asks;
mod builder;
mod contracts;
mod core;
mod data;
mod gate;
mod inbox;
mod keys;
mod replies;
mod serve;
mod shell;
mod start;
mod work;

pub use builder::{ContractHandler, EnableStep, Host, PluginBuilder, Provided, PurgeHandler};
pub use core::{ActorError, Core};
pub use keys::with_key;
pub use start::{run, run_at};
pub use wrapt_plugin_link::LinkError;
pub use wrapt_plugin_link::wire::Purged;
