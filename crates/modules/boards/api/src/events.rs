//! Event payloads (ADR-0101 "Implementation notes", ADR-0006). No payload carries board
//! content. Within version 1 a field added after the first published schema must be optional or
//! `#[serde(default)]`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{BoardRole, BoardVisibility};

/// Payload of `boards.board.created`: a snapshot without the document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardCreatedV1 {
    /// The number in the key.
    pub number: i64,
    /// The title.
    pub title: String,
    /// The owner.
    #[schemars(with = "String")]
    pub owner_id: Uuid,
    /// Who can see the board.
    pub visibility: BoardVisibility,
    /// The role of everyone on an `org` board.
    pub org_role: BoardRole,
    /// Where the board came from (`copy`, `template`, `miro`, `agent`), when it has a source.
    #[serde(default)]
    pub source: Option<String>,
}

/// Payload of `boards.board.renamed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardRenamedV1 {
    /// The old title.
    pub from: String,
    /// The new title.
    pub to: String,
}

/// Payload of `boards.board.moved`: a board was filed in a folder, moved between folders or taken
/// out of its folder. Folder ids only, never names.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardMovedV1 {
    /// The folder the board was in; `null` when it was in none.
    #[schemars(with = "Option<String>")]
    pub from_folder: Option<Uuid>,
    /// The folder it is in now; `null` when it is in none.
    #[schemars(with = "Option<String>")]
    pub to_folder: Option<Uuid>,
}

/// One row of the access list an event carries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MemberAccess {
    /// The user.
    #[schemars(with = "String")]
    pub principal: Uuid,
    /// Their role.
    pub role: BoardRole,
}

/// Payload of `boards.board.shared`: the whole access state after the change, written in the
/// same transaction as the ACL mirror (ADR-0101 section 1). The envelope's ACL snapshot carries
/// the visibility, principals and data class the consumers filter on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardSharedV1 {
    /// What changed: `created`, `visibility`, `org_role`, `data_class`, `member_added`,
    /// `member_changed`, `member_removed`, `archived`, `unarchived`, `deleted`, `restored`.
    pub reason: String,
    /// Who can see the board.
    pub visibility: BoardVisibility,
    /// The role of everyone on an `org` board.
    pub org_role: BoardRole,
    /// The data class, if any.
    pub data_class: Option<String>,
    /// The owner and every member row.
    pub members: Vec<MemberAccess>,
    /// The member a `member_added`, `member_changed` or `member_removed` change is about; the
    /// Inbox tells that person (`boards.shared`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub member: Option<Uuid>,
}

/// Payload of `boards.board.archived`: empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardArchivedV1 {}

/// Payload of `boards.board.restored`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardRestoredV1 {
    /// Where it came back from: `archived` or `deleted`.
    pub from: String,
}

/// Payload of `boards.board.deleted` (to the trash): empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardDeletedV1 {}

/// Payload of `boards.board.edited`: one editing burst, as one projection run saw it. Counts are
/// by item type; no item content.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardEditedV1 {
    /// The people and agents whose changes the burst holds.
    #[schemars(with = "Vec<String>")]
    pub authors: Vec<Uuid>,
    /// Items added, by type.
    pub added: std::collections::BTreeMap<String, u32>,
    /// Items changed, by type.
    pub changed: std::collections::BTreeMap<String, u32>,
    /// Items deleted, by type.
    pub deleted: std::collections::BTreeMap<String, u32>,
    /// How many items the board holds after the burst.
    pub item_count: i32,
    /// The document sequence the projection covers.
    pub doc_seq: i64,
}

/// Payload of `boards.template.saved`: a board was saved as a company template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardTemplateSavedV1 {
    /// The board the template was made from (it is unchanged).
    pub source_ref: String,
    /// The template's category.
    pub category: String,
    /// The template's scope (`company`).
    pub scope: String,
    /// How many items the template holds.
    pub item_count: i32,
}

/// Payload of `boards.board.agent_edited`: an agent's write batch (or its undo) was applied to a
/// board. Counts only, no item content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BoardAgentEditedV1 {
    /// The `boards.agent_edit` record (the revert token).
    #[schemars(with = "String")]
    pub edit_id: Uuid,
    /// The agent source (`TH-7`) the write is recorded under.
    pub source_ref: String,
    /// What the batch did: `add`, `update` or `revert`.
    pub kind: String,
    /// The person the agent acted for.
    #[schemars(with = "String")]
    pub on_behalf_of: Uuid,
    /// Items added.
    pub added: u32,
    /// Items changed or restored.
    pub changed: u32,
    /// Items removed (only an undo of the agent's own additions does).
    pub removed: u32,
    /// The proposal (`PC-n`) the batch applied, when a review or a policy applied it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
    /// The document sequence after the write.
    pub doc_seq: i64,
}
