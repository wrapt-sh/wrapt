//! Event batches from the sandbox side.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::EventOrigin;
use crate::events::v1::EventKind;

/// A normalized event as the sandbox side sends it: schema v1 without `v`, `thread` and `seq`,
/// which the core adds. `event_id` makes ingest at-least-once safe.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NewEvent {
    /// Unique per event, chosen by the sender and stable across retries.
    pub event_id: Uuid,
    /// When it happened.
    pub at: Timestamp,
    /// The turn it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    /// The tool-use id of the subagent that produced the event (ADR-0052, TC7); absent for the
    /// main agent's events. The core keeps it only when it is 1 to 200 characters.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Chat, console or system.
    pub origin: EventOrigin,
    /// The kind; unknown kinds are stored and replayed verbatim.
    pub kind: EventKind,
    /// The payload (see [`crate::events::v1`]).
    pub data: Value,
}

/// `POST /sandbox/{id}/events`: a batch of events in the order they happened.
///
/// The core, in one transaction, drops `event_id`s it has seen, assigns `seq = last_seq + 1 ...`
/// to the rest, stores them and then fans them out. A retried batch is answered with the same
/// seqs and stores nothing new. Deltas (`message.agent.delta`, `tool.output.delta`) get no seq
/// and are not stored; they are published to `channel:thread:TH-n/delta`.
///
/// **Fenced differently from other calls**: a batch with a stale `generation` is **stored**
/// (it is history, for example a transcript flushed while suspending) but changes no derived
/// state: not the thread status, the driver, approvals or usage; the answer says `stale = true`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventBatch {
    /// The sandbox generation the sender runs under.
    pub generation: u64,
    /// The events, oldest first.
    pub events: Vec<NewEvent>,
    /// The sender's lease epoch (see [`crate::internal::StateReport::epoch`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub epoch: Option<u64>,
}

/// The seq of one event of a batch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssignedSeq {
    /// The event.
    pub event_id: Uuid,
    /// Its seq; `None` for deltas, which are not stored.
    pub seq: Option<u64>,
}

/// The answer to an [`EventBatch`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EventBatchAck {
    /// One entry per event of the request, in order.
    pub assigned: Vec<AssignedSeq>,
    /// True when the generation was stale and the batch changed no derived state.
    pub stale: bool,
}
