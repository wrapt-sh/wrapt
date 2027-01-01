//! The tool contract of the MCP gateway (ADR-0012, ADR-0002): what a module hands the registry.
//!
//! A module's implementation crate depends on this crate only, builds its [`ToolSpec`]s and
//! returns them from `mcp_tools()`; the gateway (`wrapt-mcp`) validates and serves them. The
//! crate has no IO dependencies: handlers are plain boxed futures over a [`wrapt_core::Ctx`].
//!
//! * [`Toolset`] names the groups a grant can open; its ids are `wrapt_core::principal::TOOLSET_IDS`.
//! * [`ToolSpec`] describes one tool; [`ToolHandler`] runs it with a [`ToolCall`] and answers a
//!   [`ToolOutput`] or a [`ToolError`].

#![warn(missing_docs)]

mod allow;
mod call;
mod error;
mod invoke;
mod proxy;
mod run_gate;
mod spec;
mod toolset;
pub mod untrusted;

pub use allow::tool_admitted;
pub use call::{Outcome, ToolCall, ToolHandler, ToolOutput};
pub use error::{PLUGIN_UNAVAILABLE, ToolError};
pub use invoke::{ToolInfo, ToolInvoker};
pub use proxy::{
    MAX_SCHEMA_BYTES, ProxyAnswers, ProxyCall, ProxyResult, ProxyTool, ProxyToolSource,
    changed_modules,
};
pub use run_gate::{GateDecision, RunToolGate};
pub use spec::{Access, ToolSpec, wire_name};
pub use toolset::Toolset;
