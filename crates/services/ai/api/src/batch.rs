//! Message Batches and caller-owned durable originals (plan D14).

use std::collections::HashMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use wrapt_core::Timestamp;

use crate::agent::valid_wire_name;
use crate::{AiError, AiResult, CallInput};

/// Whether a batch custom id matches `^[a-zA-Z0-9_-]{1,64}$`.
#[must_use]
pub fn valid_custom_id(custom_id: &str) -> bool {
    valid_wire_name(custom_id, 64)
}

/// One input in a batch; results and durable originals are matched by `custom_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchItem {
    /// Caller-selected id, checked by [`valid_custom_id`].
    pub custom_id: String,
    /// Variables, classes and submission-time attribution for this input.
    pub input: CallInput,
}

impl BatchItem {
    /// Checks the custom-id grammar; the service checks classes and renders the input.
    ///
    /// # Errors
    /// [`AiError::InvalidRequest`] when the custom id does not match the wire grammar.
    pub fn validate(&self) -> Result<(), AiError> {
        if valid_custom_id(&self.custom_id) {
            Ok(())
        } else {
            Err(AiError::InvalidRequest)
        }
    }
}

/// A provider-assigned batch id, retained by a consumer's durable job or workflow state.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BatchId(pub String);

impl fmt::Display for BatchId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Provider processing state, independent of item counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BatchProcessing {
    /// Requests are still being processed.
    InProgress,
    /// Cancellation was requested and some requests may still be running.
    Canceling,
    /// Processing has ended and results can be collected.
    Ended,
}

/// Counts of requests in each provider batch state.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchCounts {
    /// Requests not yet in a terminal state.
    pub processing: u64,
    /// Successful requests.
    pub succeeded: u64,
    /// Failed requests.
    pub errored: u64,
    /// Requests cancelled before completion (provider spelling).
    pub canceled: u64,
    /// Requests that expired before completion.
    pub expired: u64,
}

/// Processing state, request counts and provider completion time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchStatus {
    /// Current provider processing state.
    pub processing: BatchProcessing,
    /// Per-state request counts.
    pub counts: BatchCounts,
    /// When the provider finished the batch, if it has finished.
    pub ended: Option<Timestamp>,
}

/// One collected batch item; individual failures do not discard other items' results.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatchItemResult {
    /// The caller's custom id from the durable submission manifest.
    pub custom_id: String,
    /// Original success, once-only rerun result, or the item's failure.
    pub result: Result<AiResult<Value>, AiError>,
}

/// Caller-owned durable inputs used to rerun refused or transiently errored batch items.
/// The AI service stores attribution and item state, never original prompt content in Postgres.
#[wrapt_core::contract(in_process = "the caller hands its own inputs over")]
pub trait BatchOriginals: Send + Sync {
    /// Returns an owned original input, or `None` when it cannot be recovered.
    fn input(&self, custom_id: &str) -> Option<CallInput>;
}

impl BatchOriginals for [BatchItem] {
    fn input(&self, custom_id: &str) -> Option<CallInput> {
        self.iter()
            .find(|item| item.custom_id == custom_id)
            .map(|item| item.input.clone())
    }
}

// A slice itself is unsized, so pass `&slice` when a `&dyn BatchOriginals` is required.
impl<T: BatchOriginals + ?Sized> BatchOriginals for &T {
    fn input(&self, custom_id: &str) -> Option<CallInput> {
        (**self).input(custom_id)
    }
}

impl BatchOriginals for Vec<BatchItem> {
    fn input(&self, custom_id: &str) -> Option<CallInput> {
        self.as_slice().input(custom_id)
    }
}

impl BatchOriginals for HashMap<String, CallInput> {
    fn input(&self, custom_id: &str) -> Option<CallInput> {
        self.get(custom_id).cloned()
    }
}
