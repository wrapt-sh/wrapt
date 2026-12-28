//! wrapt-collect integration tests: collect. Each module is a former test binary.

#[allow(
    clippy::expect_used,
    clippy::print_stderr,
    clippy::unwrap_used,
    unused_must_use
)]
#[path = "../support/rows.rs"]
mod rows;
#[allow(
    clippy::expect_used,
    clippy::print_stderr,
    clippy::unwrap_used,
    unused_must_use
)]
#[path = "../support/mod.rs"]
mod support;

mod config_env;
mod conformance_vectors;
mod consent_matrix;
mod enrich;
mod identity;
mod ingest_batcher;
mod ingest_http;
mod ingest_real_sinks;
mod installation;
mod policy_jws;
mod registry;
mod skeleton;
mod snapshot_client;
mod snapshot_quiesce;
mod stop;
mod url_privacy;
mod wire_normalise;
