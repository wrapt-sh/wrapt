//! The Messages fields we use. Raw assistant blocks are the authoritative echo history.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use wrapt_ai_api::{Effort, Model, StopReason, ToolDef, Ttl, Usage};

/// A single Messages request; omitted options are absent on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessagesRequest {
    /// Reviewed model id from the effective route.
    pub model: Model,
    /// Output token ceiling.
    pub max_tokens: u32,
    /// Static system blocks, after the deterministic tool definitions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub system: Vec<SystemBlock>,
    /// Append-only conversation with raw content blocks.
    pub messages: Vec<Message>,
    /// Portable thinking policy: adaptive with display omitted.
    pub thinking: Thinking,
    /// Explicit effort and optional structured output schema.
    pub output_config: OutputConfig,
    /// Strict client tools or the direct web-search server tool.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<Tool>,
    /// Auto when tools are offered; absent otherwise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<ToolChoice>,
    /// Server fallback is unavailable in batch params.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallbacks: Option<ServerFallback>,
    /// Configured processing geography.
    pub inference_geo: String,
    /// Streaming is omitted when false, including in batches.
    #[serde(default, skip_serializing_if = "is_false")]
    pub stream: bool,
}

fn is_false(value: &bool) -> bool {
    !value
}

impl MessagesRequest {
    /// Starts a request with explicit effort and the shared thinking policy.
    #[must_use]
    pub fn new(model: Model, effort: Effort, max_tokens: u32) -> Self {
        Self {
            model,
            max_tokens,
            system: Vec::new(),
            messages: Vec::new(),
            thinking: Thinking::default(),
            output_config: OutputConfig {
                effort,
                format: None,
            },
            tools: Vec::new(),
            tool_choice: None,
            fallbacks: None,
            inference_geo: "global".into(),
            stream: false,
        }
    }
}

/// A static system text block and optional cache breakpoint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SystemBlock {
    /// Text instructions that contain no volatile call variables.
    Text {
        /// Static instructions.
        text: String,
        /// Optional prefix-cache breakpoint.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cache_control: Option<CacheControl>,
    },
}

/// An ephemeral cache breakpoint. Omit the TTL for the five-minute default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CacheControl {
    /// Provider prefix caching.
    Ephemeral {
        /// Explicit one-hour lifetime, or the provider's five-minute default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ttl: Option<Ttl>,
    },
}

/// A conversation turn. Assistant content is copied from the response without normalization.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    /// User or assistant.
    pub role: Role,
    /// Raw content, including signed thinking and future block types.
    pub content: Vec<Value>,
}

/// Provider conversation roles (system instructions have their own field).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// User input or tool results.
    User,
    /// Model output, echoed unchanged when continuing.
    Assistant,
}

/// The shared adaptive-thinking policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Thinking {
    /// Let the provider allocate thinking effort.
    Adaptive {
        /// Suppress the displayed thinking summary.
        display: ThinkingDisplay,
    },
}

impl Default for Thinking {
    fn default() -> Self {
        Self::Adaptive {
            display: ThinkingDisplay::Omitted,
        }
    }
}

/// Thinking display mode; routes never send visible thinking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThinkingDisplay {
    /// Omit the thinking display.
    Omitted,
}

/// Effort and optional JSON-schema output.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OutputConfig {
    /// Always explicit, independent of model defaults.
    pub effort: Effort,
    /// Transformed API schema, with the original validated by the pipeline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<OutputFormat>,
}

/// Structured output uses JSON Schema rather than forced tools.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum OutputFormat {
    /// Provider-compatible schema.
    JsonSchema {
        /// The transformed schema.
        schema: Value,
    },
}

/// Tools have distinct wire shapes for client tools and direct web search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Tool {
    /// Strict client-side tool definition.
    Client {
        /// Provider-safe tool name.
        name: String,
        /// Description shown to the model.
        description: String,
        /// Input schema.
        input_schema: Value,
        /// Strict tool argument validation.
        strict: bool,
    },
    /// Direct server-side search, using the version without code execution.
    Server(WebSearchTool),
}

impl From<&ToolDef> for Tool {
    fn from(tool: &ToolDef) -> Self {
        Self::Client {
            name: tool.name.clone(),
            description: tool.description.clone(),
            input_schema: tool.input_schema.clone(),
            strict: true,
        }
    }
}

/// The basic direct-search server tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum WebSearchTool {
    /// Version pinned by plan D2.
    #[serde(rename = "web_search_20250305")]
    Search {
        /// Always `web_search`.
        name: String,
        /// Maximum searches in the turn (one for the built-in route).
        max_uses: u32,
    },
}

impl Default for WebSearchTool {
    fn default() -> Self {
        Self::Search {
            name: "web_search".into(),
            max_uses: 1,
        }
    }
}

/// Only automatic tool selection is permitted by the shared thinking policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ToolChoice {
    /// The model selects tools as needed.
    Auto,
}

/// The provider's default fallback chain (requires a beta header).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerFallback {
    /// Use the default chain.
    Default,
}

/// A completed or initially streaming Messages response.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MessageResponse {
    /// Provider request message id.
    pub id: String,
    /// Actual serving model, including a server-side fallback.
    pub model: String,
    /// Authoritative raw blocks for echoing, including unknown fields and types.
    pub content: Vec<Value>,
    /// Null on message_start; complete responses have a stop reason.
    #[serde(default)]
    pub stop_reason: Option<StopReason>,
    /// Optional provider refusal metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_details: Option<StopDetails>,
    /// Stop sequence, when the provider supplied one.
    #[serde(default)]
    pub stop_sequence: Option<String>,
    /// Counts and processing metadata, independent of any metering.
    pub usage: ProviderUsage,
}

impl MessageResponse {
    /// Read-only typed views; the raw blocks remain authoritative even for future types.
    pub fn blocks(&self) -> impl Iterator<Item = ContentBlock> + '_ {
        self.content
            .iter()
            .cloned()
            .map(|block| serde_json::from_value(block).unwrap_or(ContentBlock::Unknown))
    }

    /// Concatenates text blocks without changing the stored assistant history.
    #[must_use]
    pub fn text(&self) -> String {
        self.content
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect()
    }
}

/// Refusal details are optional and never determine whether the request was refused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StopDetails {
    /// Optional category; refusal is identified only by stop_reason.
    #[serde(default)]
    pub category: Option<String>,
}

/// Provider token usage plus fallback and geographic metadata.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderUsage {
    /// Uncached input tokens.
    pub input_tokens: u64,
    /// Generated output tokens; streamed deltas carry cumulative counts.
    pub output_tokens: u64,
    /// Tokens read from the prefix cache.
    pub cache_read_input_tokens: u64,
    /// Tokens written to the prefix cache.
    pub cache_creation_input_tokens: u64,
    /// Server-side tool counts.
    pub server_tool_use: ServerToolUsage,
    /// Fallback-attempt metadata, preserved as supplied by the provider.
    pub iterations: Option<Value>,
    /// Actual processing geography.
    pub inference_geo: Option<String>,
    /// Forward-compatible usage details (including cache-creation breakdowns).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl ProviderUsage {
    /// The public G1 token-count contract, without losing provider-specific metadata.
    #[must_use]
    pub const fn tokens(&self) -> Usage {
        Usage {
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_input_tokens,
            cache_creation_tokens: self.cache_creation_input_tokens,
            web_search_requests: self.server_tool_use.web_search_requests,
        }
    }
}

/// Server tool counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerToolUsage {
    /// Searches performed by the server tool.
    pub web_search_requests: u64,
}

/// Typed content views for reading. Unknown types remain present in raw content.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// Visible assistant text and its citations.
    Text {
        /// Generated text.
        text: String,
        /// Raw citations, retaining future citation fields.
        #[serde(default)]
        citations: Vec<Value>,
    },
    /// Signed thinking, kept in history even when display is omitted.
    Thinking {
        /// Thinking text.
        #[serde(default)]
        thinking: String,
        /// Opaque signature.
        #[serde(default)]
        signature: String,
    },
    /// Opaque redacted thinking.
    RedactedThinking {
        /// Provider-encoded data.
        data: String,
    },
    /// A client-side tool invocation.
    ToolUse {
        /// Invocation id.
        id: String,
        /// Tool name.
        name: String,
        /// Arguments.
        input: Value,
    },
    /// A server-side tool invocation.
    ServerToolUse {
        /// Invocation id.
        id: String,
        /// Server tool name.
        name: String,
        /// Arguments.
        input: Value,
    },
    /// Direct web search results or a structured server-tool error.
    WebSearchToolResult {
        /// Associated server invocation.
        tool_use_id: String,
        /// Hits or an error object.
        content: WebSearchContent,
    },
    /// A provider-side model switch.
    Fallback {
        /// Switch details, without imposing a fixed shape.
        #[serde(flatten)]
        details: Map<String, Value>,
    },
    /// A future type. Read its complete representation in MessageResponse.content.
    #[serde(other)]
    Unknown,
}

/// Successful hits and failed server searches have different content shapes.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum WebSearchContent {
    /// Results in provider order.
    Hits(Vec<WebSearchHit>),
    /// A search failure within an otherwise successful Messages response.
    Error {
        /// Provider error discriminator.
        #[serde(rename = "type")]
        kind: String,
        /// Machine-readable tool error code.
        error_code: String,
    },
}

/// One web search hit; its raw block remains available for echoing.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WebSearchHit {
    /// Result URL.
    pub url: String,
    /// Page title.
    pub title: String,
    /// Opaque content token used by the provider.
    pub encrypted_content: String,
    /// Provider page age when available.
    #[serde(default)]
    pub page_age: Option<String>,
}
