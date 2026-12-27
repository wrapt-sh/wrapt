//! The platform's built-in web-search route and immutable prompt (plan D15).

use std::time::Duration;

use wrapt_ai_api::{
    CachePolicy, Effort, Fallback, Lane, Model, OnTruncated, Output, PromptRef, PromptSet,
    PromptSource, Residency, RouteSpec,
};

/// One direct web search, attributed to the caller through the AI pipeline.
pub const WEB_SEARCH_ROUTE: RouteSpec = RouteSpec {
    id: "ai.web_search",
    prompt: PromptRef {
        id: "ai.web_search",
        version: 1,
    },
    model: Model::Opus5_5,
    effort: Effort::Low,
    max_tokens: 4_000,
    output: Output::Text,
    cache: CachePolicy::None,
    fallback: Fallback::ServerDefault,
    on_truncated: OnTruncated::Fail,
    residency: Residency::Default,
    allowed_classes: &[],
    lane: Lane::Interactive,
    batchable: false,
    timeout: Duration::from_secs(60),
};

/// This service's embedded prompt sources and exact-byte lock.
pub const PROMPTS: PromptSet = PromptSet {
    lock: include_str!("../prompts.lock"),
    sources: &[PromptSource {
        path: "web_search/v1.md.j2",
        source: include_str!("../prompts/web_search/v1.md.j2"),
    }],
};

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_ai_api::{AiError, CallInput, StopReason, WebResult, WebSearch};
use wrapt_core::Ctx;

use crate::{
    Ai,
    pipeline::{deadline, echo},
    provider::wire::{Tool, ToolChoice, WebSearchTool},
};

#[async_trait]
impl WebSearch for Ai {
    async fn search(&self, cx: &Ctx, query: &str, limit: usize) -> Result<Vec<WebResult>, AiError> {
        let input = CallInput {
            variables: json!({"query":query})
                .as_object()
                .cloned()
                .ok_or(AiError::InvalidRequest)?,
            ..CallInput::default()
        };
        let mut p = self.prepare(&WEB_SEARCH_ROUTE, input)?;
        let inner = self.inner.as_ref().ok_or(AiError::NotConfigured)?;
        if !inner.provider.capabilities().web_search {
            return Err(AiError::Unavailable);
        }
        p.request.tools = vec![Tool::Server(WebSearchTool::default())];
        p.request.tool_choice = Some(ToolChoice::Auto);
        let deadline = deadline(cx, p.route.spec.timeout);
        let mut blocks = Vec::new();
        for continuation in 0..=3 {
            let turn = inner
                .turn(
                    cx,
                    &p,
                    if continuation == 0 {
                        "call"
                    } else {
                        "continuation"
                    },
                    deadline,
                    None,
                    |response| {
                        if response.stop_reason == Some(StopReason::PauseTurn) {
                            if continuation == 3 {
                                return Err(AiError::InvalidRequest);
                            }
                            // A structured server-tool failure is already final, even on a pause.
                            check_errors(&response.content)?;
                            Ok(())
                        } else {
                            inner.value(&p, response)?;
                            let mut all = blocks.clone();
                            all.extend(response.content.clone());
                            map_results(&all, limit).map(|_| ())
                        }
                    },
                )
                .await;
            turn.result?;
            let response = turn.response.ok_or(AiError::Internal)?;
            blocks.extend(response.content.clone());
            if response.stop_reason == Some(StopReason::PauseTurn) {
                p.request.messages.push(echo(&response));
            } else {
                return map_results(&blocks, limit);
            }
        }
        Err(AiError::InvalidRequest)
    }
}

fn check_errors(blocks: &[Value]) -> Result<(), AiError> {
    if blocks.iter().any(|b| {
        b["type"] == "web_search_tool_result"
            && b["content"]["type"] == "web_search_tool_result_error"
    }) {
        return Err(AiError::Unavailable);
    }
    Ok(())
}

fn map_results(blocks: &[Value], limit: usize) -> Result<Vec<WebResult>, AiError> {
    check_errors(blocks)?;
    let mut found = false;
    let mut results = Vec::new();
    for block in blocks
        .iter()
        .filter(|b| b["type"] == "web_search_tool_result")
    {
        found = true;
        let hits = block["content"].as_array().ok_or(AiError::InvalidRequest)?;
        for hit in hits {
            let url = hit["url"].as_str().ok_or(AiError::InvalidRequest)?;
            let title = hit["title"].as_str().ok_or(AiError::InvalidRequest)?;
            let snippet = blocks
                .iter()
                .filter(|b| b["type"] == "text")
                .filter_map(|b| b["citations"].as_array())
                .flatten()
                .find_map(|citation| {
                    (citation["url"] == url)
                        .then(|| citation["cited_text"].as_str())
                        .flatten()
                })
                .unwrap_or("");
            if results.len() < limit {
                results.push(WebResult {
                    title: title.into(),
                    url: url.into(),
                    snippet: snippet.into(),
                    age: hit["page_age"].as_str().map(str::to_owned),
                });
            }
        }
    }
    if !found {
        return Err(AiError::Unavailable);
    }
    Ok(results)
}
