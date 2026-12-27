//! `wrapt-collect`, the analytics ingestion edge (ADR-0060). DT3a builds it up in steps; this
//! skeleton holds the configuration and the health routes.
//!
//! The edge is an outside binary (ADR-0002): it never links `wrapt-db` or a module
//! implementation. Everything it shares with the monolith lives in `wrapt-analytics-api` and
//! `wrapt-analytics-ingest`.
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
pub mod server;
pub mod sinks;
pub mod snapshot;
#[cfg(any(test, feature = "testing"))]
pub mod testing;
pub mod wire;

pub use config::{CollectConfig, EdgeConfig};
pub use http::{Readiness, router};
pub use ingest::{EdgeState, HttpSettings, ScriptFiles, edge_router};
