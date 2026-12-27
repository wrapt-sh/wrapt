//! Results, provenance, token usage and lossless provider stop reasons.

use serde::{Deserialize, Serialize};
use wrapt_core::Timestamp;

wrapt_core::id!(
    /// The id of one recorded Messages request (`ai.call`), shared by retries of the same body.
    pub AiCallId
);

/// Token and server-tool counts; no prices, cost or metering records are involved.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Uncached input tokens.
    pub input_tokens: u64,
    /// Generated output tokens.
    pub output_tokens: u64,
    /// Tokens read from the provider's prefix cache.
    pub cache_read_tokens: u64,
    /// Tokens written to the provider's prefix cache.
    pub cache_creation_tokens: u64,
    /// Requests made by the server-side web search tool.
    pub web_search_requests: u64,
}

/// Attribution stored by consumers alongside an AI-generated artefact (plan D10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    /// The call record that produced the artefact.
    pub ai_call_id: AiCallId,
    /// The requested model id.
    pub model: String,
    /// The immutable prompt's id.
    pub prompt_id: String,
    /// The immutable prompt's version.
    pub prompt_version: u32,
    /// References to source entities, captured when the call was submitted.
    pub input_refs: Vec<String>,
    /// When the call record was created.
    pub created_at: Timestamp,
}

/// A completed result with all metadata preserved by typed helpers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AiResult<T> {
    /// Text (a JSON string), a JSON value, or a deserialized consumer type.
    pub value: T,
    /// Content-free attribution and source references.
    pub provenance: Provenance,
    /// Token and server-tool counts for the result.
    pub usage: Usage,
    /// The provider's stop reason.
    pub stop_reason: StopReason,
    /// The model id actually serving the response, including any fallback.
    pub served_model: String,
}

/// Why a provider turn ended. Unknown values retain their exact wire string.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum StopReason {
    /// The model completed its turn.
    EndTurn,
    /// A configured stop sequence was reached.
    StopSequence,
    /// The output-token limit was reached.
    MaxTokens,
    /// The assistant requested client-side tools.
    ToolUse,
    /// A server-tool turn needs continuation with unchanged assistant history.
    PauseTurn,
    /// The provider refused the request, even when HTTP status was successful.
    Refusal,
    /// Input plus output reached the context window; a larger output limit cannot help.
    ModelContextWindowExceeded,
    /// A future provider stop reason, preserved for recording and round trips.
    Other(String),
}

impl StopReason {
    /// The original provider wire value.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::EndTurn => "end_turn",
            Self::StopSequence => "stop_sequence",
            Self::MaxTokens => "max_tokens",
            Self::ToolUse => "tool_use",
            Self::PauseTurn => "pause_turn",
            Self::Refusal => "refusal",
            Self::ModelContextWindowExceeded => "model_context_window_exceeded",
            Self::Other(value) => value,
        }
    }
}

impl From<&str> for StopReason {
    fn from(value: &str) -> Self {
        match value {
            "end_turn" => Self::EndTurn,
            "stop_sequence" => Self::StopSequence,
            "max_tokens" => Self::MaxTokens,
            "tool_use" => Self::ToolUse,
            "pause_turn" => Self::PauseTurn,
            "refusal" => Self::Refusal,
            "model_context_window_exceeded" => Self::ModelContextWindowExceeded,
            other => Self::Other(other.to_owned()),
        }
    }
}

impl Serialize for StopReason {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for StopReason {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = String::deserialize(deserializer)?;
        Ok(Self::from(value.as_str()))
    }
}
