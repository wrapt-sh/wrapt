//! wrapt-projects integration tests: projects. Each module is a former test binary.

#[path = "../support/mod.rs"]
mod support;

mod auto_activate;
mod credentials;
mod directory_pool;
mod http;
mod identity;
mod isolation;
mod late_cache;
mod matrix;
mod migration;
mod resolve;
mod router;
mod service;
mod startup;
