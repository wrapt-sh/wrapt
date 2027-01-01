//! [`ToolInvoker`]: the gateway's call pipeline without HTTP (ADR-0012, AG7 D9).
//!
//! Server-side agents (a loop run's agent, a future in-process consumer) call tools through this
//! trait. The implementation in `wrapt-mcp` runs the same pipeline as `POST /mcp`: visibility
//! for the principal, argument validation, data classes, the `deny` write policy, the deadline,
//! the result budget and the audit record, for the tools of service plugins too. Only the per-token HTTP rate charging is left out; the
//! caller's own limits take its place.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;

use crate::call::ToolOutput;
use crate::error::ToolError;
use crate::spec::Access;
use crate::toolset::Toolset;

/// One tool as `tools/list` shows it to a principal.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolInfo {
    /// The doc name, `tasks.search`.
    pub name: String,
    /// The name on the wire and the one [`ToolInvoker::call`] takes, `tasks_search`.
    pub wire_name: String,
    /// A short title.
    pub title: String,
    /// The description.
    pub description: String,
    /// The JSON Schema of the input.
    pub input_schema: Value,
    /// Read, write or outbound.
    pub access: Access,
    /// The toolset the tool belongs to.
    pub toolset: Toolset,
    /// The data classes the caller needs for the tool.
    pub data_classes: Vec<DataClass>,
    /// Whether the result carries externally authored text.
    pub untrusted_output: bool,
    /// Whether the tool reaches outside the company's own data (`internet.search`,
    /// `internet.fetch`; ADR-0012 §6): a read tool can still be an outside channel. Home's Ask
    /// leaves such tools out (ADR-0129).
    pub external_channel: bool,
    /// Whether the tool is one of a plugin that the source does not believe (PL8): its arguments go
    /// to somebody else's service or program. Home's Ask leaves such tools out (ADR-0129). `false`
    /// for a tool of our own plugin that runs on this server ([`crate::ProxyTool::answers`]).
    pub proxied: bool,
}

/// Lists and calls gateway tools for an authenticated principal, in process.
#[wrapt_core::contract]
#[async_trait]
pub trait ToolInvoker: Send + Sync {
    /// What `tools/list` would show `cx`'s principal: the static tools in registry order, then
    /// the proxied tools of service plugins the principal sees now (PL8). Async because the
    /// plugin sources are.
    async fn tools(&self, cx: &Ctx) -> Vec<ToolInfo>;

    /// Runs one tool by wire name, with the same checks as an HTTP call. A tool that does not
    /// exist and a tool the principal may not see answer the same `not_found`.
    ///
    /// # Errors
    /// `not_found` (unknown or hidden), `validation_failed` (the hint lists the failing paths),
    /// `forbidden` (data class, write policy), `service_unavailable` (the deadline), `internal`
    /// (a panic, a result that cannot fit the budget), or the tool's own error.
    async fn call(&self, cx: &Ctx, wire_name: &str, args: Value) -> Result<ToolOutput, ToolError>;
}
