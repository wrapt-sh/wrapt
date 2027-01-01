//! Proxied tools (PL8 D6): tools that live in a service plugin, not in a module of the platform.
//!
//! A [`ProxyToolSource`] hands the gateway the descriptors of the tools it may offer. The
//! descriptors are owned values (a plugin's tools change at run time, unlike a module's
//! [`crate::ToolSpec`]s, which are `'static` and checked once at start). The gateway applies the
//! very rules it applies to its own tools (visibility, data classes, argument validation, rate
//! charging, the deadline, the result budget, the audit record) and only then asks the source to
//! run the call. The source never decides who may call; it decides what the call does.

use async_trait::async_trait;
use serde_json::{Map, Value};
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Scope};
use wrapt_core::{Ctx, Timestamp};

use crate::call::Outcome;
use crate::error::ToolError;
use crate::spec::Access;
use crate::toolset::Toolset;

/// The longest the serialized input schema of a proxied tool may be, in bytes.
pub const MAX_SCHEMA_BYTES: usize = 32 * 1024;

/// One tool of a service plugin, as the source offers it. The classification (`access`,
/// `scopes`, `data_classes`, `toolset`) comes from what the admin approved, never from what the
/// plugin says about itself.
#[derive(Debug, Clone, PartialEq)]
pub struct ProxyTool {
    /// The doc name `<plugin id>.<tool>`, e.g. `acme-sync.run`. The wire name replaces `.` with
    /// `_`.
    pub name: String,
    /// The plugin that serves the tool.
    pub plugin: String,
    /// The modules that the tool may change ([`changed_modules`]), its own first.
    pub changes: Vec<String>,
    /// A short title.
    pub title: String,
    /// The description the plugin gave, cut to the gateway's limit.
    pub description: String,
    /// The JSON Schema of the input (an object schema), already size-capped by the source.
    pub input_schema: Map<String, Value>,
    /// The plugin toolset an agent's grant must include (`<plugin>.<toolset>`, registered with
    /// `wrapt_core::agent::register_plugin_toolset`), when the admin approved one that fits.
    /// `None`: no agent sees the tool; only a token (or a plugin's own token) does.
    pub toolset: Option<Toolset>,
    /// [`Access::Read`] forwards at once; [`Access::Write`] is held for review.
    pub access: Access,
    /// Scopes the caller must hold: the plugin's approved scopes (`notes:read`, ...), so a caller
    /// can never reach through a plugin what it could not reach itself.
    pub scopes: Vec<String>,
    /// Data classes the caller must hold: the plugin's approved data classes.
    pub data_classes: Vec<DataClass>,
    /// What the answers are like, when the source believes the plugin: they mark what others
    /// wrote themselves, as those of a built-in tool. `None`: every answer is one foreign text.
    pub answers: Option<ProxyAnswers>,
}

/// What a plugin that the source believes says about the answers of a tool.
#[derive(Debug, Clone, PartialEq)]
pub struct ProxyAnswers {
    /// The JSON Schema. An answer that does not fit it is a foreign text after all.
    pub schema: Map<String, Value>,
    /// Whether the tool talks to somebody outside.
    pub external_channel: bool,
    /// Whether an answer has texts that others wrote.
    pub untrusted_output: bool,
}

impl ProxyTool {
    /// The wire name (`acme-sync.run` is `acme-sync_run`).
    #[must_use]
    pub fn wire_name(&self) -> String {
        crate::wire_name(&self.name)
    }

    /// The scope whose write policy decides about a change by the tool: that of its own module. A
    /// rule for files must not decide about a plugin's records.
    #[must_use]
    pub fn write_scope(&self) -> Option<Scope> {
        self.changes.first().and_then(|own| write_scope_of(own))
    }

    /// The same of every module that the tool may change. An agent whose policy denies one of
    /// them may not use the tool, whatever its own module's policy says.
    pub fn write_scopes(&self) -> impl Iterator<Item = Scope> {
        self.changes
            .iter()
            .filter_map(|module| write_scope_of(module))
    }
}

fn write_scope_of(module: &str) -> Option<Scope> {
    format!("{module}:write").parse().ok()
}

/// The modules that a tool of the module `own` may change when its plugin asks for `scopes`: its
/// own, and each one it may write to.
#[must_use]
pub fn changed_modules(own: &str, scopes: &[String]) -> Vec<String> {
    let mut all = vec![own.to_owned()];
    for scope in scopes {
        if let Some((module, "write" | "admin")) = scope.rsplit_once(':')
            && !all.iter().any(|known| known == module)
        {
            all.push(module.to_owned());
        }
    }
    all
}

/// One call to forward, after the gateway admitted it.
#[derive(Debug, Clone)]
pub struct ProxyCall {
    /// The caller: who it is, on whose behalf, the deadline.
    pub cx: Ctx,
    /// The arguments, validated against the tool's input schema.
    pub args: Value,
    /// The project the caller works in (a bound agent's project), when there is one.
    pub project: Option<Uuid>,
    /// The time the call was admitted.
    pub at: Timestamp,
}

/// What a source made of a call.
#[derive(Debug, Clone, PartialEq)]
pub enum ProxyResult {
    /// The plugin answered. `text` is its answer, which the gateway wraps as untrusted.
    Forwarded {
        /// What the plugin returned, as text.
        text: String,
    },
    /// A program answered. It goes on as it is when [`ProxyTool::answers`] says so and it fits
    /// the schema; otherwise it is wrapped as well.
    Answered {
        /// The answer.
        value: Value,
        /// How the plugin says the call ended.
        outcome: Outcome,
    },
    /// The call was held for review (a write tool): nothing was sent to the plugin. `value` is
    /// the core's own answer (the proposal key), not plugin text.
    Proposed {
        /// The answer to show the caller.
        value: Value,
    },
}

/// Where the gateway finds proxied tools.
#[wrapt_core::contract(in_process = "the part of the server that calls the tools of plugins")]
#[async_trait]
pub trait ProxyToolSource: Send + Sync {
    /// The tools offered now: only those of plugins that are installed and enabled, in a stable
    /// order. A tool the admin did not approve is never here.
    async fn tools(&self, cx: &Ctx) -> Vec<ProxyTool>;

    /// Runs one admitted call: forwards a read, or files a proposal for a write.
    ///
    /// # Errors
    /// A [`ToolError`]: the plugin is unhealthy, did not answer in time, answered too much or
    /// answered an error, or the proposal could not be filed.
    async fn call(&self, tool: &ProxyTool, call: ProxyCall) -> Result<ProxyResult, ToolError>;
}
