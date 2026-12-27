//! Deterministic Messages and batch params from effective routes (plan D5).

use serde_json::json;
use wrapt_ai_api::{CachePolicy, Fallback, Output, Ttl};

use crate::{
    config::AnthropicConfig,
    overrides::EffectiveRoute,
    prompts::RenderedPrompt,
    provider::wire::{
        CacheControl, Message, MessagesRequest, OutputFormat, Role, ServerFallback, SystemBlock,
        Tool, ToolChoice,
    },
    schema::{SchemaError, api_schema},
};

/// Streaming is required strictly above this effective output-token ceiling.
pub const STREAM_THRESHOLD: u32 = 16_000;

/// Provider params and whether their header set requires the server fallback beta.
#[derive(Clone, PartialEq)]
pub struct BuiltRequest {
    /// Exact Messages body, also usable as the params of a batch item.
    pub params: MessagesRequest,
    /// Whether `anthropic-beta: server-side-fallback-2026-07-01` is needed.
    pub needs_fallback_beta: bool,
}

impl std::fmt::Debug for BuiltRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltRequest")
            .field("needs_fallback_beta", &self.needs_fallback_beta)
            .finish_non_exhaustive()
    }
}

/// Builds one direct call, including fallback and streaming policy.
/// `history`, when supplied, is the complete append-only conversation and replaces
/// the initial rendered user message. Raw assistant blocks are cloned unchanged.
///
/// # Errors
/// A structured-output schema cannot be projected for the provider.
pub fn build(
    route: &EffectiveRoute,
    prompt: &RenderedPrompt,
    config: Option<&AnthropicConfig>,
    tools: &[Tool],
    history: Option<&[Message]>,
) -> Result<BuiltRequest, SchemaError> {
    let spec = &route.spec;
    let mut params = MessagesRequest::new(spec.model, spec.effort, spec.max_tokens);
    if let Some(config) = config {
        params.inference_geo.clone_from(&config.inference_geo);
    }
    let cache_control = match spec.cache {
        CachePolicy::None => None,
        CachePolicy::StaticPrefix { ttl } => Some(CacheControl::Ephemeral {
            ttl: match ttl {
                Ttl::M5 => None,
                Ttl::H1 => Some(Ttl::H1),
            },
        }),
    };
    params.system.push(SystemBlock::Text {
        text: prompt.system.clone(),
        cache_control,
    });
    params.messages = history.map_or_else(
        || {
            vec![Message {
                role: Role::User,
                content: vec![json!({"type":"text", "text":prompt.user})],
            }]
        },
        <[Message]>::to_vec,
    );
    if let Output::Json(schema) = spec.output {
        params.output_config.format = Some(OutputFormat::JsonSchema {
            schema: api_schema(&schema())?,
        });
    }
    params.tools = tools.to_vec();
    for tool in &mut params.tools {
        if let Tool::Client { strict, .. } = tool {
            *strict = true;
        }
    }
    if !params.tools.is_empty() {
        params.tool_choice = Some(ToolChoice::Auto);
    }
    let needs_fallback_beta = spec.fallback == Fallback::ServerDefault;
    if needs_fallback_beta {
        params.fallbacks = Some(ServerFallback::Default);
    }
    params.stream = spec.max_tokens > STREAM_THRESHOLD;
    Ok(BuiltRequest {
        params,
        needs_fallback_beta,
    })
}

/// Builds batch params, omitting both fallback and streaming regardless of route policy.
///
/// # Errors
/// A structured-output schema cannot be projected for the provider.
pub fn build_batch(
    route: &EffectiveRoute,
    prompt: &RenderedPrompt,
    config: Option<&AnthropicConfig>,
    tools: &[Tool],
    history: Option<&[Message]>,
) -> Result<BuiltRequest, SchemaError> {
    let mut request = build(route, prompt, config, tools, history)?;
    request.params.fallbacks = None;
    request.params.stream = false;
    request.needs_fallback_beta = false;
    Ok(request)
}
