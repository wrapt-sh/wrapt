//! The MCP gateway (ADR-0012): an in-process rmcp service over a registry of module tools.
//!
//! Modules contribute [`wrapt_mcp_api::ToolSpec`]s; [`ToolRegistry`] validates them and
//! decides per caller what is visible ([`visible`]); [`router`] serves `POST /mcp` behind a guard
//! (credentials, principal kind, `Accept`); [`budget::fit`] keeps results within 24,000
//! characters; [`McpAuditSink`] receives one record per call, never with values.

pub mod audit;
pub mod budget;
mod call;
mod config;
mod errors;
mod guard;
pub mod instructions;
mod invoke;
mod list;
mod profile;
mod projects;
mod proxy;
mod registry;
mod router;
mod tools;

pub use audit::{AuditOutcome, CallRecord, McpAuditSink, TracingAudit};
pub use call::CALL_DEADLINE;
pub use config::{DEFAULT_ALLOWED_HOSTS, McpConfig, McpConfigBuilder};
pub use invoke::{invoker, invoker_with_projects};
pub use list::LIST_TTL_MS;
pub use profile::{missing_classes, visible};
pub use projects::{ProjectBrief, ProjectsInfo};
pub use registry::{
    CORE_PREFIXES, MAX_DESCRIPTION_CHARS, MAX_TOOLS_PER_TOOLSET, MAX_WIRE_NAME_CHARS,
    RegisteredTool, RegistryBuilder, RegistryError, ToolRegistry, WriteGate, WriteHold,
};
pub use router::router;
pub use tools::{
    FetchFailure, FetchRecorder, FetchReport, FetchRequest, Fetched, Fetcher, HttpFetcher,
    InternetDeps, NameLookup, PlatformDeps, SearchBackend, SearchError, SearchHit, SystemLookup,
    internet_tools, platform_tools, platform_tools_with,
};
