//! Request bodies have one explicit, content-bearing destination, separate from telemetry.

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;
use wrapt_ai_api::AiCallId;
use wrapt_core::principal::DataClass;

/// One Messages request and its completed response or stable error code.
/// Credentials are headers and never enter this record. Deliberately has no Debug implementation.
#[derive(Clone, Serialize)]
pub struct BodyRecord {
    /// The content-free database record for this request.
    pub ai_call_id: AiCallId,
    /// The registered route.
    pub route: String,
    /// Restricted classes governing retention and access to these bodies.
    pub data_classes: Vec<DataClass>,
    /// Serialized Messages parameters, without request headers.
    pub request: Value,
    /// Accumulated response JSON, or the stable AI error code if no response completed.
    pub response: Result<Value, String>,
}

/// Content-free storage failure; sink diagnostics must never include a body.
#[derive(Debug, Clone, Copy, thiserror::Error)]
#[error("AI body storage failed")]
pub struct BodySinkError;

/// The composition root implements this over the expiring `llm-logs` bucket.
#[async_trait]
pub trait BodySink: Send + Sync {
    /// Stores a completed request. Failures are logged and never fail the model call.
    ///
    /// # Errors
    /// A content-free failure when storage is unavailable.
    async fn store(&self, record: BodyRecord) -> Result<(), BodySinkError>;
}

/// Discards bodies when no files store is configured.
#[derive(Debug, Default)]
pub struct NoopBodySink;

#[async_trait]
impl BodySink for NoopBodySink {
    async fn store(&self, _record: BodyRecord) -> Result<(), BodySinkError> {
        Ok(())
    }
}
