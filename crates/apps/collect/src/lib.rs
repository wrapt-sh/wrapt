//! `wrapt-collect`, the analytics ingestion edge (ADR-0060): the binary, and the library that the
//! server of an installation runs inside itself ([`runtime`], ADR-0133).
//!
//! The edge never links `wrapt-db` or a module implementation (ADR-0002): the binary is an outside
//! process, and the server hands the library what it needs. Everything it shares with the monolith
//! lives in `wrapt-analytics-api` and `wrapt-analytics-ingest`.
#![warn(missing_docs)]

pub mod batch;
pub mod clock;
pub mod config;
pub mod consent;
pub mod cookies;
pub mod counters;
pub mod enrich;
pub mod env;
pub mod forward;
pub mod http;
pub mod identity;
pub mod ingest;
pub mod limits;
pub mod manifest;
pub mod normalise;
pub mod pipeline;
pub mod policy;
pub mod privacy;
pub mod registry;
pub mod runtime;
pub mod server;
pub mod sinks;
pub mod snapshot;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod way;
pub mod wire;

pub use config::{CollectConfig, EdgeConfig};
pub use http::{Readiness, router};
pub use ingest::{
    EdgeState, HttpSettings, ScriptFiles, closed_router, edge_router, installation_router,
};
pub use way::Way;
