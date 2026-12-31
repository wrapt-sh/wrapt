//! What a handler receives and returns.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use serde::{Deserialize, Serialize};
use wrapt_core::Ctx;

use crate::error::ToolError;

/// How a tool call ended, for the audit record and the result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    /// A read, or a write with nothing to report beyond the value.
    Ok,
    /// A write was applied.
    Applied,
    /// A write was proposed for review.
    Proposed,
    /// A write was only recorded (`record_only`).
    Recorded,
}

impl Outcome {
    /// The audit name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Applied => "applied",
            Self::Proposed => "proposed",
            Self::Recorded => "recorded",
        }
    }
}

/// One call: the caller's context and the arguments, already validated against the input schema.
#[derive(Debug, Clone)]
pub struct ToolCall {
    /// The caller (actor, principal, deadline).
    pub cx: Ctx,
    /// The arguments object.
    pub args: serde_json::Value,
}

/// A successful result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolOutput {
    /// The result, matching the output schema.
    pub value: serde_json::Value,
    /// How the call ended.
    pub outcome: Outcome,
}

impl ToolOutput {
    /// A result with the outcome [`Outcome::Ok`].
    #[must_use]
    pub const fn ok(value: serde_json::Value) -> Self {
        Self {
            value,
            outcome: Outcome::Ok,
        }
    }

    /// A result with `outcome`.
    #[must_use]
    pub const fn with_outcome(value: serde_json::Value, outcome: Outcome) -> Self {
        Self { value, outcome }
    }
}

/// A tool's handler: cheap to clone, runs one call.
pub type ToolHandler =
    Arc<dyn Fn(ToolCall) -> BoxFuture<'static, Result<ToolOutput, ToolError>> + Send + Sync>;
