//! The root-owned module adapters (plan D4).
//!
//! `wrapt-app` depends on every module implementation crate, and `cargo xtask arch-check`
//! forbids an edge from a module back to `wrapt-app`, so a module cannot take an `AppBuilder`.
//! Instead a module crate exports plain **registration items** typed by platform crates only:
//!
//! * `SCHEMA` and `migrator_spec()`;
//! * `module_graph() -> ModuleGraph`, and a `RegistrySource` if its entities live in its tables;
//! * `module_events() -> ModuleEvents` and its `ConsumerSpec`s;
//! * `(JobSpec, handler)` constructors, `StaticSchedule`s and its queues;
//! * a `routes(deps) -> ApiRouter` constructor and its service constructor (with the HTTP layer).
//!
//! and this directory holds one adapter per module, `modules/<module>.rs`, with
//!
//! ```ignore
//! pub(crate) fn register(app: &mut AppBuilder, late: &Lates) {
//!     app.module("tasks", wrapt_tasks::SCHEMA)
//!         .migrations(wrapt_tasks::migrator_spec())
//!         .graph(wrapt_tasks::module_graph())
//!         .events(wrapt_tasks::module_events());
//!     // consumers, job kinds (job_kind_with for handlers that need the platform), schedules
//! }
//! ```
//!
//! [`register_all`] calls the generated registration sequence (`plugins_gen.rs`), which calls the
//! adapters in the lock's `registration_order`; an adapter takes `(app, late: &Lates)`. An
//! adapter calls `module` first, so the collision messages of the registrations after it name
//! that module. The tests register the
//! fixture crates through adapters of the same shape (`tests/support`), and the fixture crates
//! keep depending on platform crates only.

use crate::AppBuilder;

#[cfg(feature = "bundled-plugins")]
pub mod ab;
#[cfg(feature = "bundled-plugins")]
mod ab_derived;
#[cfg(feature = "bundled-plugins")]
pub mod analytics;
#[cfg(feature = "bundled-plugins")]
pub(crate) mod boards;
#[cfg(feature = "bundled-plugins")]
pub mod campaigns;
#[cfg(feature = "bundled-plugins")]
mod campaigns_directory;
#[cfg(feature = "bundled-plugins")]
mod campaigns_ports;
mod connection_reauth;
#[cfg(feature = "bundled-plugins")]
pub mod crm;
#[cfg(feature = "bundled-plugins")]
pub mod directory;
#[cfg(feature = "bundled-plugins")]
pub(crate) mod google_ads;
pub(crate) mod lates;
#[cfg(feature = "bundled-plugins")]
pub(crate) mod linkedin_ads;
pub(crate) mod loops;
#[cfg(feature = "bundled-plugins")]
pub mod meetings;
#[cfg(feature = "bundled-plugins")]
pub(crate) mod meetings_directory;
#[cfg(feature = "bundled-plugins")]
pub(crate) mod meta_ads;
#[cfg(feature = "bundled-plugins")]
pub(crate) mod notes;
#[cfg(feature = "bundled-plugins")]
pub(crate) mod outreach;
mod plugin_webhooks;
mod privacy_due;
#[cfg(feature = "bundled-plugins")]
pub mod product;
#[cfg(feature = "bundled-plugins")]
pub mod revenue;
pub(crate) mod shell;
// The seam is the core's; only plugins call it, and a build without ours has none that does.
#[cfg_attr(not(feature = "bundled-plugins"), allow(dead_code))]
pub(crate) mod shell_parts;
#[cfg(feature = "bundled-plugins")]
pub mod tasks;
pub mod threads;
#[cfg(feature = "bundled-plugins")]
pub mod web;

/// Registers every plugin of this build, in the lock's registration order: with the feature
/// `bundled-plugins` all of ours, without it the shell, Threads and Loops. The sequence is
/// generated into `plugins_gen.rs` (`cargo xtask plugin-wiring`) from `plugins.lock` and
/// `crates/apps/app/wiring.toml`; the order keeps today's constraints (Loops after Notes, so its
/// seed finds a Notes space; the shell after every module whose Inbox types, proposal handlers
/// and gate cells it binds; Analytics' dependents after Analytics).
pub(crate) fn register_all(app: &mut AppBuilder) {
    crate::plugins_gen::register_plugins(app);
}

/// The Meetings dependencies of this process, for tools and tests that call the functions Meetings
/// exports (restricting derived tasks, regenerating).
#[cfg(feature = "bundled-plugins")]
#[must_use]
pub fn meetings_deps(p: &crate::Platform) -> wrapt_meetings::MeetingsDeps {
    meetings::deps(p)
}
