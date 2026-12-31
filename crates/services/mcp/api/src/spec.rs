//! [`ToolSpec`]: one tool as a module declares it (ADR-0012 item 2).

use std::fmt;

use serde::{Deserialize, Serialize};
use wrapt_core::principal::DataClass;

use crate::call::ToolHandler;
use crate::toolset::Toolset;

/// What a tool does to the world.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
    /// Reads only.
    Read,
    /// Changes Wrapt data, under the caller's write policy.
    Write,
    /// Sends something outside; always review-gated (ADR-0057 control 6).
    Outbound,
}

/// The wire name of a tool: the doc name with `.` replaced by `_` (OR-2).
#[must_use]
pub fn wire_name(name: &str) -> String {
    name.replace('.', "_")
}

/// One tool. The registry (`wrapt-mcp`) validates it at build time.
#[derive(Clone)]
pub struct ToolSpec {
    /// The doc name `module.verb_noun`, e.g. `tasks.search`.
    pub name: &'static str,
    /// A short human-readable title.
    pub title: &'static str,
    /// The description, search keywords first, at most 1,000 characters.
    pub description: &'static str,
    /// The toolset the tool belongs to.
    pub toolset: Toolset,
    /// Read, write or outbound.
    pub access: Access,
    /// Scopes the caller needs, e.g. `tasks:read`, `crm:write`, `dc:crm.pii`.
    pub scopes: &'static [&'static str],
    /// Data classes the tool may return.
    pub data_classes: &'static [DataClass],
    /// Whether the tool talks to an outside channel (`internet.*` and every outbound tool).
    pub external_channel: bool,
    /// Whether the result carries externally authored text.
    pub untrusted_output: bool,
    /// The JSON Schema of the input (an object schema).
    pub input: fn() -> schemars::Schema,
    /// The JSON Schema of the output (an object schema).
    pub output: fn() -> schemars::Schema,
    /// Whether clients should load the tool without searching for it first.
    pub always_load: bool,
    /// Whether a call is charged against the `expensive` rate-limit class (the bucket that
    /// `GET /api/v1/search` uses), before the handler runs (ADR-0004, ADR-0012).
    pub expensive: bool,
    /// Whether the tool acts only on the loop run its caller's grant is bound to (the implicit
    /// `loops.report_run`). A loop-run agent grant with the tool's toolset sees and calls it
    /// without the tool's module scopes and without a write policy, because the tool authorizes by
    /// the credential's run subject and the module refuses any other run. Every other caller
    /// (a personal access token, a thread's grant) still needs the scopes.
    pub run_scoped: bool,
    /// The handler.
    pub handler: ToolHandler,
}

impl ToolSpec {
    /// The wire name (`tasks.search` is `tasks_search`).
    #[must_use]
    pub fn wire_name(&self) -> String {
        wire_name(self.name)
    }
}

impl fmt::Debug for ToolSpec {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ToolSpec")
            .field("name", &self.name)
            .field("toolset", &self.toolset)
            .field("access", &self.access)
            .field("scopes", &self.scopes)
            .finish_non_exhaustive()
    }
}
