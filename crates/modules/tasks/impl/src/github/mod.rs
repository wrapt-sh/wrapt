//! GitHub links for tasks (ADR-0035, WK3 plan): key detection, status rules, the
//! `tasks.github` setting, storage and the `tasks.github` consumer.

pub(crate) mod attention;
pub(crate) mod consumer;
pub mod keys;
pub(crate) mod link;
pub mod payload;
pub(crate) mod privacy;
pub mod rules;
pub mod settings;
pub(crate) mod store;
pub mod threads;
pub mod url;
