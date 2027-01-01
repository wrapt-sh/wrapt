//! The root-owned adapters of the platform services (plan D4, D13), registered after the
//! platform's own registrations and before the modules'.
//!
//! A service is built like a module: its crate exports plain registration items and this
//! directory feeds them to the [`AppBuilder`] (`services/<service>.rs`). Unlike a module, a
//! service registers with [`AppBuilder::service`], so its schema joins the startup grant checks
//! but its id stays out of the bootstrap payload's `modules`.

use crate::AppBuilder;

pub(crate) mod ai;
pub(crate) mod console;
mod files;
pub(crate) mod integrations;
pub(crate) mod plugin_asks;
pub(crate) mod plugin_delegations;
pub(crate) mod plugin_programs;
#[cfg(feature = "bundled-plugins")]
pub(crate) mod plugin_providers;
pub(crate) mod plugin_registers;
pub(crate) mod plugins;
pub(crate) mod privacy;
pub(crate) mod projects;
mod relocation;

pub use ai::AiHandle;

/// Registers every platform service of this build.
pub(crate) fn register_all(app: &mut AppBuilder) {
    files::register(app);
    ai::register(app);
    console::register(app);
    integrations::register(app);
    privacy::register(app);
    projects::register(app);
    plugins::register(app);
    relocation::register(app);
}
