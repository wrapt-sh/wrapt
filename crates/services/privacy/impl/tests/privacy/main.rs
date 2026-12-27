//! wrapt-privacy integration tests: privacy. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod authz;
mod completion;
mod config;
mod deadlines;
mod export_acl;
mod export_assembly;
mod holds;
mod intake;
mod ledger;
mod own_handler;
mod restore;
mod retention;
mod retention_logs;
mod schema;
mod seal;
mod service_api;
mod tasks;
mod tombstone;
mod verify;
