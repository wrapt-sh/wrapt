//! The Wrapt plugin SDK (ADR-0115): the plugin manifest, its JSON Schema and the check that
//! what a plugin registers stays inside what its manifest declares.
//!
//! This crate is Apache-2.0 and depends on third-party crates only (arch-check class `Sdk`).

pub mod check;
pub mod content;
pub mod directory;
pub mod git;
pub mod manifest;
pub mod marketplace;
pub mod official;
pub mod package;
mod proc;
pub mod process;
pub mod refusal;
pub mod signing;
mod skill_frontmatter;
#[cfg(feature = "sql")]
pub mod sql;
pub mod web;
pub mod webhook_signature;

/// The JSON Schema of `wrapt-plugin.json` (draft 2020-12), the same file as
/// `schema/wrapt-plugin.schema.json`.
pub const SCHEMA_JSON: &str = include_str!("../schema/wrapt-plugin.schema.json");

/// The JSON Schema of `wrapt-marketplace.json` (draft 2020-12), the same file as
/// `schema/wrapt-marketplace.schema.json`.
pub const MARKETPLACE_SCHEMA_JSON: &str = include_str!("../schema/wrapt-marketplace.schema.json");

/// The plugin SDK major a manifest's `compat.plugin_api` is compared with.
pub const PLUGIN_API: u64 = 1;
