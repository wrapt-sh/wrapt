//! In-product model access through named, reviewed routes (ADR-0013, SV5).
//!
//! Consumers declare a const [`RouteSpec`], embed a [`PromptSet`], and call a dyn-safe
//! [`AiService`]. Results retain [`Provenance`] and token [`Usage`]; [`AiError::retry`] tells
//! a job or workflow whether to snooze, back off or stop. [`WebSearch`] and [`Toolbelt`]
//! supply the search and agent-loop contracts without exposing provider or HTTP types.
//!
//! This contract crate has no runtime, HTTP or database dependencies (ADR-0002).
//! The `testing` feature provides `testing::ScriptedAi` for consumer tests.

#![warn(missing_docs)]

pub mod agent;
pub mod batch;
pub mod error;
pub mod input;
pub mod model;
pub mod prompts;
pub mod result;
pub mod route;
pub mod search;
pub mod service;
#[cfg(feature = "testing")]
pub mod testing;

pub use agent::{
    AgentInput, AgentOutcome, AgentStop, FollowUp, Halt, LoopLimits, ToolDef, ToolOutcome,
    Toolbelt, valid_tool_name,
};
pub use batch::{
    BatchCounts, BatchId, BatchItem, BatchItemResult, BatchOriginals, BatchProcessing, BatchStatus,
    valid_custom_id,
};
pub use error::{AiError, Retry};
pub use input::CallInput;
pub use model::{Effort, Model};
pub use prompts::{PromptSet, PromptSource, verify_lock};
pub use result::{AiCallId, AiResult, Provenance, StopReason, Usage};
pub use route::{
    CachePolicy, Fallback, Lane, OnTruncated, Output, PromptRef, Residency, RouteSpec, Ttl,
};
pub use search::{WebResult, WebSearch};
pub use service::{AiService, AiStream, RouteStatus, StreamEvent, call_json};

/// The platform service name.
pub const SERVICE: &str = "ai";

#[cfg(test)]
mod tests;
