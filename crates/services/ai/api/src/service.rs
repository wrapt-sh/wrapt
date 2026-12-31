//! Dyn-safe service methods and the typed JSON helper (plan D1, D12–D14).

use std::pin::Pin;

use async_trait::async_trait;
use futures_core::Stream;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::Ctx;

use crate::{
    AgentInput, AgentOutcome, AiError, AiResult, BatchId, BatchItem, BatchItemResult,
    BatchOriginals, BatchStatus, CallInput, LoopLimits, RouteSpec, Toolbelt,
};

/// Streamed text for a consumer relay, followed by the complete validated result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[allow(clippy::large_enum_variant)] // D12 requires Done(AiResult<Value>), without indirection.
pub enum StreamEvent {
    /// An incremental text fragment; a later error discards partial output as a result.
    TextDelta(String),
    /// Discard all text deltas received so far; a new attempt starts;
    /// `Done` holds the final value.
    Reset,
    /// The completed value and its full metadata.
    Done(AiResult<Value>),
}

/// A sendable owned stream. Errors end it; dropping it cancels the upstream request.
pub type AiStream = Pin<Box<dyn Stream<Item = Result<StreamEvent, AiError>> + Send + 'static>>;

/// Whether a route can be used right now, answered without a provider request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteStatus {
    /// The route can be called.
    Ready,
    /// There is no provider key, or the route is not registered.
    NotConfigured,
    /// An administrator disabled the route.
    Disabled,
}

/// In-product model access through registered, code-reviewed routes.
/// Every method carries the caller's context for attribution and data-class checks.
#[wrapt_core::contract]
#[async_trait]
pub trait AiService: Send + Sync {
    /// Renders the route's prompt and returns text or validated JSON with provenance.
    ///
    /// # Errors
    /// Route, class, residency, provider, timeout, refusal, truncation or schema failures.
    async fn call(
        &self,
        cx: &Ctx,
        #[in_process = "a constant of the caller; from another program only its id would travel"]
        route: &'static RouteSpec,
        input: CallInput,
    ) -> Result<AiResult<Value>, AiError>;

    /// Opens a consumer stream. The upstream request is cancelled when the stream is dropped.
    ///
    /// # Errors
    /// Pre-flight failures are returned here; subsequent errors terminate the stream.
    #[in_process = "a stream"]
    async fn stream(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        input: CallInput,
    ) -> Result<AiStream, AiError>;

    /// Runs a manual client-tool loop, preserving raw history for append-only resume.
    ///
    /// # Errors
    /// Pre-flight failures only. After the first request, errors become
    /// [`crate::AgentStop::Interrupted`] with the transcript and accumulated metadata.
    #[in_process = "the caller hands its own tools over"]
    async fn agent_loop(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        toolbelt: &dyn Toolbelt,
        limits: LoopLimits,
        input: AgentInput,
    ) -> Result<AgentOutcome, AiError>;

    /// Whether the route can be called now. It answers from configuration and runtime
    /// overrides and never makes a provider request.
    fn route_status(&self, route_id: &str) -> RouteStatus;

    /// Submits a batchable route and persists a content-free attribution manifest.
    ///
    /// # Errors
    /// Invalid ids, duplicate custom ids, a non-batchable route, class, render or provider errors.
    /// The provider batch is cancelled if its manifest cannot be persisted.
    async fn batch_submit(
        &self,
        cx: &Ctx,
        #[in_process = "a constant of the caller; from another program only its id would travel"]
        route: &'static RouteSpec,
        items: Vec<BatchItem>,
    ) -> Result<BatchId, AiError>;

    /// Reads provider batch processing state and request counts.
    ///
    /// # Errors
    /// Configuration, provider or dependency failures.
    async fn batch_status(&self, cx: &Ctx, batch: &BatchId) -> Result<BatchStatus, AiError>;

    /// Collects results using submission-time attribution and caller-owned durable originals.
    /// Refused and transiently errored items are rerun at most once across all collectors.
    /// A repeated collection returns the original successful call id or
    /// [`AiError::AlreadyCollected`] for an already-rerun item.
    ///
    /// # Errors
    /// Collection failures; per-item errors, including [`AiError::MissingOriginal`], remain
    /// inside [`BatchItemResult`] so other results can still be returned.
    #[in_process = "the caller hands its own inputs over"]
    async fn batch_results(
        &self,
        cx: &Ctx,
        route: &'static RouteSpec,
        batch: &BatchId,
        originals: &dyn BatchOriginals,
    ) -> Result<Vec<BatchItemResult>, AiError>;

    /// Requests provider cancellation of the batch.
    ///
    /// # Errors
    /// Configuration, provider or dependency failures.
    async fn batch_cancel(&self, cx: &Ctx, batch: &BatchId) -> Result<(), AiError>;
}

/// Deserializes a successful JSON value into the consumer's type, retaining every metadata field.
///
/// # Errors
/// The service's error, or [`AiError::SchemaInvalid`] on a typed mismatch. Deserializer messages
/// are discarded because they can contain rejected values.
pub async fn call_json<T: DeserializeOwned>(
    ai: &dyn AiService,
    cx: &Ctx,
    route: &'static RouteSpec,
    input: CallInput,
) -> Result<AiResult<T>, AiError> {
    let result = ai.call(cx, route, input).await?;
    let value = serde_json::from_value(result.value).map_err(|_| AiError::SchemaInvalid {
        errors: vec!["/: type".into()],
    })?;
    Ok(AiResult {
        value,
        provenance: result.provenance,
        usage: result.usage,
        stop_reason: result.stop_reason,
        served_model: result.served_model,
    })
}
