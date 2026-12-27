//! Provider transport contract. Retries, lanes, policy and persistence belong to the pipeline.

pub mod anthropic;
pub mod headers;
pub(crate) mod sse;
pub mod wire;

use std::{
    fmt,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};

use async_trait::async_trait;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_ai_api::{AiError, BatchCounts, BatchId, BatchProcessing};
use wrapt_core::Timestamp;

pub use headers::{RateLimit, RateLimitSnapshot, ResponseMetadata};
pub use wire::{MessageResponse, MessagesRequest};

/// Capabilities checked when registering routes, before any provider requests.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// Server-managed fallback chains.
    pub server_fallback: bool,
    /// Asynchronous Message Batches.
    pub batches: bool,
    /// EU-pinned processing and residency.
    pub eu_residency: bool,
    /// Direct web search server tool.
    pub web_search: bool,
}

/// Provider-neutral transport operations, without automatic retries.
#[async_trait]
pub trait Provider: Send + Sync {
    /// Stable provider id for registration, records and rate gates.
    fn id(&self) -> &'static str;
    /// Features this provider can satisfy at registration.
    fn capabilities(&self) -> Capabilities;
    /// Sends one request, accumulating SSE if streaming is requested or required.
    async fn send(
        &self,
        request: &MessagesRequest,
    ) -> Result<ProviderResponse<MessageResponse>, ProviderError>;
    /// Opens an owned text-delta stream, ending in one accumulated message.
    /// Dropping it drops the upstream HTTP body and cancels further reads.
    async fn stream(&self, request: &MessagesRequest) -> Result<ProviderStream, ProviderError>;
    /// Submits batch params without stream or server fallbacks.
    async fn batch_create(
        &self,
        request: &BatchRequest,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError>;
    /// Reads batch processing state and the results URL.
    async fn batch_get(
        &self,
        id: &BatchId,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError>;
    /// Streams one result per JSONL line from a provider results URL.
    async fn batch_results(&self, results_url: &str) -> Result<BatchResultsStream, ProviderError>;
    /// Requests cancellation and returns the updated batch state.
    async fn batch_cancel(
        &self,
        id: &BatchId,
    ) -> Result<ProviderResponse<BatchResponse>, ProviderError>;
}

/// A parsed response with the headers needed by the shared rate gate and call record.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderResponse<T> {
    /// Parsed JSON body or accumulated SSE message.
    pub body: T,
    /// Response headers; never request headers.
    pub metadata: ResponseMetadata,
}

/// A text fragment or the complete provider message, before pipeline policy is applied.
#[derive(Debug, Clone, PartialEq)]
pub enum ProviderStreamEvent {
    /// Generated text only; thinking and tool arguments are accumulated privately.
    TextDelta(String),
    /// Exactly one final message, including refusal or truncation stop reasons.
    Done(Box<MessageResponse>),
}

type EventStream =
    Pin<Box<dyn Stream<Item = Result<ProviderStreamEvent, ProviderError>> + Send + 'static>>;

/// An owned SSE stream with rate-limit headers available before reading any text.
pub struct ProviderStream {
    /// Response headers available immediately upon opening the stream.
    pub metadata: ResponseMetadata,
    pub(crate) events: EventStream,
}

impl fmt::Debug for ProviderStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderStream")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

impl Stream for ProviderStream {
    type Item = Result<ProviderStreamEvent, ProviderError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.events.as_mut().poll_next(cx)
    }
}

/// Transport/status classification, distinct from request-level stop reasons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorClass {
    /// HTTP 400 or invalid_request_error.
    InvalidRequest,
    /// Authentication or authorization failed.
    Auth,
    /// HTTP 404.
    NotFound,
    /// HTTP 413.
    TooLarge,
    /// HTTP 429 or rate_limit_error.
    RateLimited,
    /// HTTP 529 or overloaded_error.
    Overloaded,
    /// HTTP 5xx or api_error.
    Unavailable,
    /// Network connection or body transport failed.
    Transport,
    /// Request deadline expired.
    Timeout,
    /// Malformed JSON/SSE or an incomplete stream.
    Protocol,
    /// No nonblank API key was supplied.
    NotConfigured,
    /// Invalid endpoint, key header or client configuration.
    Configuration,
}

/// Content-free provider failure. Arbitrary provider messages and source errors are discarded.
#[derive(Clone, PartialEq, Eq)]
pub struct ProviderError {
    /// Safe classification for pipeline retry policy.
    pub class: ErrorClass,
    /// HTTP status when one exists.
    pub status: Option<u16>,
    /// Machine-readable API error.type, excluded from Display and Debug.
    pub error_type: Option<String>,
    /// Explicit provider retry delay.
    pub retry_after: Option<Duration>,
    /// Latest headers, including those on failed responses.
    pub rate_limits: Box<RateLimitSnapshot>,
    /// A provider-console spend cap, which has its own Snooze policy.
    pub spend_limit: bool,
    /// Opaque request id, excluded from Display and Debug.
    pub request_id: Option<String>,
}

impl ProviderError {
    /// Makes a content-free local error with no HTTP response metadata.
    #[must_use]
    pub fn new(class: ErrorClass) -> Self {
        Self::with_metadata(class, None, ResponseMetadata::default())
    }

    pub(crate) fn with_metadata(
        class: ErrorClass,
        status: Option<u16>,
        metadata: ResponseMetadata,
    ) -> Self {
        Self {
            class,
            status,
            error_type: None,
            retry_after: metadata.retry_after,
            rate_limits: Box::new(metadata.rate_limits),
            spend_limit: false,
            request_id: metadata.request_id,
        }
    }

    pub(crate) fn from_api(status: Option<u16>, body: &Value, metadata: ResponseMetadata) -> Self {
        // Batch errors may be a nested error response or a direct error object.
        let error = body.get("error").filter(|v| v.is_object()).unwrap_or(body);
        let error = error
            .get("error")
            .filter(|v| v.is_object())
            .unwrap_or(error);
        let kind = error.get("type").and_then(Value::as_str);
        let class = match status {
            Some(400) => ErrorClass::InvalidRequest,
            Some(401 | 403) => ErrorClass::Auth,
            Some(404) => ErrorClass::NotFound,
            Some(413) => ErrorClass::TooLarge,
            Some(429) => ErrorClass::RateLimited,
            Some(529) => ErrorClass::Overloaded,
            Some(500..=599) => ErrorClass::Unavailable,
            _ => match kind {
                Some("invalid_request_error") => ErrorClass::InvalidRequest,
                Some("authentication_error" | "permission_error") => ErrorClass::Auth,
                Some("not_found_error") => ErrorClass::NotFound,
                Some("request_too_large") => ErrorClass::TooLarge,
                Some("rate_limit_error") => ErrorClass::RateLimited,
                Some("overloaded_error") => ErrorClass::Overloaded,
                Some("api_error") => ErrorClass::Unavailable,
                _ => ErrorClass::Protocol,
            },
        };
        let spend_limit = (status == Some(429)
            && error.pointer("/details/error_code").and_then(Value::as_str)
                == Some("enforced_spend_limit_reached"))
            || (status == Some(400)
                && error
                    .get("message")
                    .and_then(Value::as_str)
                    .is_some_and(|m| m.starts_with("You have reached your specified")));
        let mut result = Self::with_metadata(class, status, metadata);
        result.error_type = kind.map(str::to_owned);
        result.spend_limit = spend_limit;
        result
    }

    pub(crate) fn transport(error: &reqwest::Error, metadata: ResponseMetadata) -> Self {
        let class = if error.is_timeout() {
            ErrorClass::Timeout
        } else {
            ErrorClass::Transport
        };
        Self::with_metadata(class, None, metadata)
    }

    /// Converts to the G1 error contract. The pipeline decides whether to retry first.
    #[must_use]
    pub fn into_ai_error(self) -> AiError {
        if self.spend_limit {
            return AiError::SpendLimit;
        }
        match self.class {
            ErrorClass::RateLimited => AiError::RateLimited {
                retry_after: self.retry_after.unwrap_or(Duration::from_secs(30)),
            },
            ErrorClass::Overloaded => AiError::Overloaded {
                retry_after: self.retry_after.unwrap_or(Duration::from_secs(30)),
            },
            ErrorClass::Auth => AiError::Auth,
            ErrorClass::InvalidRequest | ErrorClass::NotFound | ErrorClass::TooLarge => {
                AiError::InvalidRequest
            }
            ErrorClass::Timeout => AiError::Timeout,
            ErrorClass::NotConfigured => AiError::NotConfigured,
            ErrorClass::Transport | ErrorClass::Unavailable => AiError::Unavailable,
            ErrorClass::Protocol | ErrorClass::Configuration => AiError::Internal,
        }
    }
}

impl fmt::Display for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "AI provider failure ({:?})", self.class)
    }
}

impl fmt::Debug for ProviderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderError")
            .field("class", &self.class)
            .field("status", &self.status)
            .field("retry_after", &self.retry_after)
            .field("spend_limit", &self.spend_limit)
            .finish_non_exhaustive()
    }
}

impl std::error::Error for ProviderError {}

/// Batch submission envelope.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchRequest {
    /// Requests matched by validated, unique caller ids.
    pub requests: Vec<BatchRequestItem>,
}

/// One rendered request for batch submission.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchRequestItem {
    /// Caller id matching the G1 custom-id grammar.
    pub custom_id: String,
    /// Messages params; the provider omits stream and fallbacks on submission.
    pub params: MessagesRequest,
}

/// Provider batch state, including the results URL for incremental collection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchResponse {
    /// Provider-assigned id.
    pub id: BatchId,
    /// Processing state, using the G1 contract.
    pub processing_status: BatchProcessing,
    /// Counts in each state.
    pub request_counts: BatchCounts,
    /// Completion time if processing has ended.
    #[serde(default)]
    pub ended_at: Option<Timestamp>,
    /// Provider URL for JSONL results.
    #[serde(default)]
    pub results_url: Option<String>,
}

/// A single provider JSONL row, before persistence or rerun policy.
#[derive(Debug, Clone, PartialEq)]
pub struct BatchResultItem {
    /// Caller-selected id.
    pub custom_id: String,
    /// Terminal provider result.
    pub result: BatchResult,
}

/// Batch results preserve stop reasons and sanitize provider error messages.
#[derive(Debug, Clone, PartialEq)]
pub enum BatchResult {
    /// A returned message, possibly refused or truncated.
    Succeeded {
        /// The original Messages response.
        message: Box<MessageResponse>,
    },
    /// Provider failure, without its diagnostic text.
    Errored {
        /// Safe type, classification and metadata.
        error: ProviderError,
    },
    /// Canceled before completion.
    Canceled,
    /// Expired before completion.
    Expired,
}

type BatchEvents =
    Pin<Box<dyn Stream<Item = Result<BatchResultItem, ProviderError>> + Send + 'static>>;

/// An owned JSONL stream with immediate response headers. Dropping it cancels the HTTP body.
pub struct BatchResultsStream {
    /// Response metadata for the shared rate gate and request attribution.
    pub metadata: ResponseMetadata,
    pub(crate) events: BatchEvents,
}

impl fmt::Debug for BatchResultsStream {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BatchResultsStream")
            .field("metadata", &self.metadata)
            .finish_non_exhaustive()
    }
}

impl Stream for BatchResultsStream {
    type Item = Result<BatchResultItem, ProviderError>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.events.as_mut().poll_next(cx)
    }
}
