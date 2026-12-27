//! Integration tests of `wrapt-doc-format`, one binary with a module per area.

#![allow(clippy::expect_used, clippy::unwrap_used)]
mod build;
mod canonicalize;
mod docgen;
mod fixtures;
mod model;
mod ops;
mod ops_apply;
mod opsutil;
mod parse;
mod project;
mod properties;
mod refs;
mod registry;
mod revert;
mod schema;
mod serialize;
mod serialize_fixtures;
mod source_map;
mod validation;
mod yjs;
