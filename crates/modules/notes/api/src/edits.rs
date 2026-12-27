//! Agent edits and revert (plan D12, D13, D15).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;

use wrapt_core::id::UserId;
use wrapt_core::time::Timestamp;

/// One targeted Markdown operation (ADR-0034).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum EditOp {
    /// Replaces the one occurrence of `old` with `new`.
    StrReplace {
        /// The text to find; exactly one occurrence.
        old: String,
        /// Its replacement.
        new: String,
    },
    /// Inserts Markdown after a block, or at the end of a heading's section.
    Insert {
        /// The block id to insert after.
        #[serde(default)]
        after_block: Option<String>,
        /// The heading whose section receives the text at its end.
        #[serde(default)]
        section: Option<String>,
        /// The Markdown to insert.
        markdown: String,
    },
    /// Replaces a heading's section.
    ReplaceSection {
        /// The heading text or block id.
        heading: String,
        /// The new Markdown of the section.
        markdown: String,
    },
    /// Appends Markdown at the end of the page.
    Append {
        /// The Markdown to append.
        markdown: String,
    },
    /// Replaces the whole page by a three-way merge from `base_version`.
    ReplaceAll {
        /// The new Markdown.
        markdown: String,
    },
}

/// Whether an agent's edit applies at once or waits for review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditMode {
    /// Apply when the policies allow (the default).
    #[default]
    Auto,
    /// Always propose for review.
    Propose,
}

/// The body of `POST /api/v1/notes/{key}:edit`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EditRequest {
    /// The operations, at most 20, applied atomically in order.
    pub ops: Vec<EditOp>,
    /// `auto` or `propose`.
    #[serde(default)]
    pub mode: EditMode,
    /// The `doc_version` the caller read.
    #[serde(default)]
    pub base_version: Option<i64>,
    /// Why the edit is made.
    #[serde(default)]
    pub reason: Option<String>,
    /// The agent's confidence, 0 to 1.
    #[serde(default)]
    pub confidence: Option<f64>,
    /// A repeat with the same key (per page and agent source) returns the first outcome. The REST
    /// route defaults it to the `Idempotency-Key` header.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// What an edit changed.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EditSummary {
    /// Blocks changed in place.
    pub changed: u32,
    /// Blocks inserted.
    pub inserted: u32,
    /// Blocks deleted.
    pub deleted: u32,
}

/// Whether an edit was applied or proposed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum EditStatus {
    /// The edit is in the document.
    Applied,
    /// The edit waits for review.
    Proposed,
}

/// The answer of `:edit`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EditOutcome {
    /// Applied or proposed.
    pub status: EditStatus,
    /// The document version after an applied edit.
    pub doc_version: Option<i64>,
    /// What changed.
    pub summary: Option<EditSummary>,
    /// The Markdown of the changed sections after the edit.
    pub changed_markdown: Option<String>,
    /// The record that reverts the edit.
    pub agent_edit_id: Option<Uuid>,
    /// The proposal key (`PC-n`) of a proposed edit.
    pub proposal: Option<String>,
}

/// One recorded agent edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AgentEditRecord {
    /// The record's id.
    pub id: Uuid,
    /// The agent source reference, such as `TH-1`.
    pub source_ref: String,
    /// The user the agent acted for.
    pub on_behalf_of: Option<UserId>,
    /// When the edit was made.
    pub created_at: Timestamp,
    /// What changed.
    pub summary: EditSummary,
    /// Whether the caller can revert it now: not reverted, not from a proposal, and the caller
    /// may write the page.
    pub revertable: bool,
    /// When it was reverted.
    pub reverted_at: Option<Timestamp>,
    /// The proposal (`PC-n`) the edit came through, reverted through the review API instead.
    pub proposal: Option<String>,
}

/// The answer of `GET /api/v1/notes/{key}/edits`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AgentEditList {
    /// The page's agent edits, newest first, at most `limit`.
    pub items: Vec<AgentEditRecord>,
}

/// A block a revert left alone because it changed after the edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RevertConflict {
    /// The block id.
    pub block_id: String,
    /// The block's current Markdown.
    pub markdown: String,
}

/// The answer of `:revert`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RevertOutcome {
    /// Blocks restored.
    pub reverted: u32,
    /// Blocks left alone.
    pub conflicts: Vec<RevertConflict>,
}
