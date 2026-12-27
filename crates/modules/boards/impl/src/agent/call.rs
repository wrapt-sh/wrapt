//! The calls the document actor serves for agent access (ADR-0103) and what it answers. These
//! are plain data: the service builds a call, [`BoardDocs`](crate::BoardDocs) sends it to the
//! board's actor, and the actor runs it inside its fenced transaction.

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_boards_api::{
    AddedItem, AgentBatch, AgentEditOutcome, AgentUpdate, BoardItem, LayoutWrite, RevertOutcome,
};
use wrapt_core::actor::Actor;

use super::tool_request::ToolRequest;

/// One write batch.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "v", rename_all = "snake_case")]
pub enum AgentWrite {
    /// Add items (`add_to_board`).
    Add(AgentBatch),
    /// Patch items (`update_items`).
    Update(AgentUpdate),
    /// Lay items out (`arrange_items`, `place_item`, `fit_frame`): the caller's arguments with
    /// their hashes; the positions are computed when the call is applied.
    Layout(LayoutWrite),
}

impl AgentWrite {
    /// The reason the agent gave.
    #[must_use]
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Add(b) => b.reason.as_deref(),
            Self::Update(u) => u.reason.as_deref(),
            Self::Layout(l) => l.reason(),
        }
    }
}

/// A direct agent write: the caller of the request is the agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentCall {
    /// The batch.
    pub write: AgentWrite,
    /// The idempotency record of the MCP call: replayed before anything else and recorded with
    /// the change, in the same transaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_request: Option<ToolRequest>,
}

/// What a direct write produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentApplied {
    /// The outcome the tool returns.
    pub outcome: AgentEditOutcome,
    /// The `agent_edit` record (also the revert token); `None` when nothing changed or the
    /// result is a replay.
    #[serde(default)]
    pub edit_id: Option<Uuid>,
    /// Whether this is the recorded result of an earlier identical call.
    #[serde(default)]
    pub replayed: bool,
}

/// An undo of an applied batch (`revert_edit`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RevertCall {
    /// The `agent_edit` to undo.
    pub edit: Uuid,
    /// The idempotency record, as for [`AgentCall`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_request: Option<ToolRequest>,
}

/// What an undo produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RevertApplied {
    /// What was restored, removed and left alone.
    pub outcome: RevertOutcome,
    /// The record of the undo itself, when it changed the board.
    #[serde(default)]
    pub edit_id: Option<Uuid>,
    /// The document sequence after the undo, when it changed the board.
    #[serde(default)]
    pub doc_seq: Option<i64>,
    /// The batch had been undone before.
    #[serde(default)]
    pub already_reverted: bool,
    /// Whether this is the recorded result of an earlier identical call.
    #[serde(default)]
    pub replayed: bool,
}

/// Applies an approved proposal (`boards.edit`): the apply handler's call, run exactly once per
/// proposal through the `boards.apply_ledger` fence. The caller of the request is the approver
/// (or the proposing agent when the application is automatic).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandlerApplyCall {
    /// The proposal.
    pub proposal: Uuid,
    /// The attempt number; attempts at or below the fence are refused.
    pub attempt: i64,
    /// The agent that proposed the change.
    pub proposer: Actor,
    /// The batch.
    pub write: AgentWrite,
    /// The proposal's key (`PC-n`), kept in the record's summary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_key: Option<String>,
}

/// Reverses an applied proposal (`boards.edit` revert).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandlerRevertCall {
    /// The proposal.
    pub proposal: Uuid,
    /// The attempt number.
    pub attempt: i64,
    /// The `agent_edit` the apply recorded (`None` when the apply changed nothing).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<Uuid>,
}

/// The first items of a new board (`create_board` and the `boards.create` handler): the
/// template's items and the batch, written once, in one transaction. The record of the seeding
/// is the board's `seed` edit, so a repeated call answers with the first call's result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeedCall {
    /// The items the template brings.
    #[serde(default)]
    pub template_items: Vec<BoardItem>,
    /// The batch, resolved against the template's items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch: Option<AgentBatch>,
    /// The agent the items are written for when the platform writes them on an approved
    /// proposal; `None` when the caller of the request is the writer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposer: Option<Actor>,
    /// The proposal's key (`PC-n`), kept in the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal_key: Option<String>,
}

/// What the seeding produced.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Seeded {
    /// The batch's items with their real ids and the hashes as written.
    pub added: Vec<AddedItem>,
    /// Whether this is the recorded result of an earlier seeding.
    #[serde(default)]
    pub replayed: bool,
}
