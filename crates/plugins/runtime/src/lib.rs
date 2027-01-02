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
//!
//! Register all work, as a job, a schedule or an event consumer, and start none by yourself. A
//! program also runs where it must change and send nothing: while the instance is copied to
//! another server, and on the new server before people use it. The runtime holds back there what
//! is registered, but knows nothing of a thread or a timer that the plugin starts itself. What
//! people edit together in an open page is registered too: [`PluginBuilder::websocket_with`].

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
mod websocket;
mod work;

pub use builder::{ContractHandler, EnableStep, Host, PluginBuilder, Provided, PurgeHandler};
pub use core::{ActorError, Core};
pub use keys::with_key;
pub use start::{run, run_at};
pub use websocket::{NotSaved, Run, SignIn, WebSockets};
pub use wrapt_plugin_link::LinkError;
pub use wrapt_plugin_link::wire::Purged;
