//! The agent-facing service of Boards (ADR-0103, plan BD6 task 4): reads that fit a tool result
//! and writes applied, held for review or recorded by policy. It is a separate trait from
//! [`BoardsService`](crate::BoardsService) so that the people-facing contract stays as it was.

use std::collections::BTreeMap;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use wrapt_core::Ctx;

use crate::{
    AddedItem, AgentBatch, AgentEditOutcome, AgentEditStatus, AgentUpdate, ArrangeItems, BoardPage,
    BoardRecord, BoardsError, FitFrame, ItemsPage, ListBoards, PlaceItem, ReadItems,
    RevertConflict,
};

/// What a write call carries besides its payload.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentWriteOptions {
    /// The caller's idempotency key (1 to 200 characters). With a key a repeated call returns the
    /// first result and changes nothing; the same key with other arguments is refused.
    #[serde(default)]
    pub idempotency_key: Option<String>,
    /// The agent's confidence in the change, 0 to 1; a `direct_above` write policy compares it.
    #[serde(default)]
    pub confidence: Option<f64>,
}

/// One frame of a board's outline.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct OutlineFrame {
    /// The frame's item id.
    pub id: String,
    /// The frame's title (its text), when it has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The place in the presentation order, from 1.
    pub order: u32,
    /// Left in board coordinates.
    pub x: f64,
    /// Top in board coordinates.
    pub y: f64,
    /// Width in pixels at 100%.
    pub w: f64,
    /// Height in pixels at 100%.
    pub h: f64,
    /// The items inside the frame, by type.
    pub counts: BTreeMap<String, u32>,
    /// The references (`T-12`, `N-3`) of the reference cards inside the frame.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
}

/// `boards.get`: the board, its outline and its counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BoardOutline {
    /// The board (metadata, access summary through `my_role`, agent policy).
    pub board: BoardRecord,
    /// The document sequence the outline was read at.
    pub doc_seq: i64,
    /// Every item of the board, by type.
    pub counts: BTreeMap<String, u32>,
    /// The frames in presentation order.
    pub frames: Vec<OutlineFrame>,
    /// The items that sit outside every frame, by type.
    pub loose: BTreeMap<String, u32>,
}

/// `boards.create_board`: a new board, optionally with its first items.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateAgentBoard {
    /// The title; "Untitled board" when absent.
    #[serde(default)]
    pub title: Option<String>,
    /// The description.
    #[serde(default)]
    pub description: Option<String>,
    /// A built-in template id or a company template key (`B-12`); absent for a blank board.
    #[serde(default)]
    pub template: Option<String>,
    /// The project slug or id to create the board in (ADR-0112); absent is the caller's only
    /// project (the first project while isolation is off).
    #[serde(default)]
    pub project: Option<String>,
    /// First items (at most 20 and 48 KB, as an add batch).
    #[serde(default)]
    pub items: Option<AgentBatch>,
    /// Why the agent is creating the board.
    #[serde(default)]
    pub reason: Option<String>,
}

/// The result of `boards.create_board`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CreateBoardOutcome {
    /// Created, held for review or recorded only.
    pub status: AgentEditStatus,
    /// The new board's reference (`B-12`); absent while the creation waits for review.
    #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    /// The title the board has (or would have).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// The first items, with their real ids and hashes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub added: Vec<AddedItem>,
    /// The proposal key (`PC-n`) when proposed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
}

/// The result of `boards.revert_edit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AgentRevertOutcome {
    /// `applied`, or `recorded` when the write policy only records.
    pub status: AgentEditStatus,
    /// Items whose changed fields were restored.
    #[serde(default)]
    pub restored: Vec<String>,
    /// Items the batch added that were untouched and are now removed.
    #[serde(default)]
    pub removed: Vec<String>,
    /// What was left alone because people changed it since.
    #[serde(default)]
    pub conflicts: Vec<RevertConflict>,
    /// The batch had been undone before; nothing changed now.
    #[serde(default)]
    pub already_reverted: bool,
    /// The document sequence after the undo, when it changed the board.
    #[serde(default)]
    pub doc_seq: Option<i64>,
}

/// What agents and tools do with boards. Every method authorizes the caller itself (ADR-0009),
/// fails with [`BoardsError::Disabled`] while `boards.enabled` is off and follows the write
/// policy order of ADR-0103: the token's policy for `boards:write` first (`deny` is refused
/// before anything), then the board's `agent_policy`; a write is applied directly only when
/// both allow it.
#[wrapt_core::contract]
#[async_trait]
pub trait BoardsAgent: Send + Sync {
    /// The boards the caller can read.
    async fn list(&self, cx: &Ctx, query: ListBoards) -> Result<BoardPage, BoardsError>;

    /// One board with its outline.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<BoardOutline, BoardsError>;

    /// Items of the live document, at most 24,000 characters per page.
    async fn read_items(
        &self,
        cx: &Ctx,
        key: &str,
        query: ReadItems,
    ) -> Result<ItemsPage, BoardsError>;

    /// Creates a board under the caller's write policy.
    async fn create_board(
        &self,
        cx: &Ctx,
        input: CreateAgentBoard,
        options: AgentWriteOptions,
    ) -> Result<CreateBoardOutcome, BoardsError>;

    /// Adds up to 20 items as one batch.
    async fn add_items(
        &self,
        cx: &Ctx,
        key: &str,
        batch: AgentBatch,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError>;

    /// Patches up to 20 items; every patch carries the `expect` hash it read.
    async fn update_items(
        &self,
        cx: &Ctx,
        key: &str,
        update: AgentUpdate,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError>;

    /// Lays up to 20 items out in a grid, column or row (`boards.arrange_items`); every item
    /// carries the `expect` hash it was read with.
    async fn arrange_items(
        &self,
        cx: &Ctx,
        key: &str,
        call: ArrangeItems,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError>;

    /// Puts an item next to another (`boards.place_item`).
    async fn place_item(
        &self,
        cx: &Ctx,
        key: &str,
        call: PlaceItem,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError>;

    /// Fits a frame around its children (`boards.fit_frame`).
    async fn fit_frame(
        &self,
        cx: &Ctx,
        key: &str,
        call: FitFrame,
        options: AgentWriteOptions,
    ) -> Result<AgentEditOutcome, BoardsError>;

    /// Undoes one batch (the `revert_token` of its result): an agent only its own source's, a
    /// person any.
    async fn revert_edit(
        &self,
        cx: &Ctx,
        key: &str,
        token: &str,
        options: AgentWriteOptions,
    ) -> Result<AgentRevertOutcome, BoardsError>;
}
