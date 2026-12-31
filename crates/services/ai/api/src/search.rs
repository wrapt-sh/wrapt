//! Web search attributed to the calling principal (plan D15).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use wrapt_core::Ctx;

use crate::AiError;

/// A server-side web search hit in provider order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebResult {
    /// The page title.
    pub title: String,
    /// The page URL.
    pub url: String,
    /// The first cited text for this URL, or empty when the response supplied no citation.
    pub snippet: String,
    /// Provider `page_age`, when supplied.
    pub age: Option<String>,
}

/// The backend for `internet.search`, served through the platform's `ai.web_search` route.
#[wrapt_core::contract]
#[async_trait]
pub trait WebSearch: Send + Sync {
    /// Searches the query as given and returns at most `limit` hits in provider order.
    /// The request is attributed to `cx`; the MCP adapter enforces its egress policy.
    ///
    /// # Errors
    /// Call failures, a web-search error object, or a response without a tool result.
    async fn search(&self, cx: &Ctx, query: &str, limit: usize) -> Result<Vec<WebResult>, AiError>;
}
