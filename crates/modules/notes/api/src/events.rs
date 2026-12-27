//! Event payloads (plan D17, ADR-0006). No payload carries page text. Within version 1 a field
//! added after the first published schema must be optional or `#[serde(default)]`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{AgentPolicy, ShareRole, SpaceKind, SpaceRole};

/// One changed field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FieldChange {
    /// The old value (`null` when there was none).
    pub from: Option<String>,
    /// The new value (`null` when cleared).
    pub to: Option<String>,
}

/// Payload of `notes.space.created`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceCreatedV1 {
    /// The name.
    pub name: String,
    /// The kind.
    pub kind: SpaceKind,
    /// The default role.
    pub default_role: SpaceRole,
    /// The default agent policy.
    pub default_agent_policy: AgentPolicy,
}

/// Payload of `notes.space.updated`: the changed fields only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceUpdatedV1 {
    /// `name`, `icon`, `default_role`, `default_agent_policy` with old and new values.
    pub changes: BTreeMap<String, FieldChange>,
}

/// Payload of `notes.space.archived`: empty.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceArchivedV1 {}

/// Payload of `notes.space.member_added`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceMemberAddedV1 {
    /// The member.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// Their role.
    pub role: SpaceRole,
}

/// Payload of `notes.space.member_removed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceMemberRemovedV1 {
    /// The former member.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The role they held.
    pub role: SpaceRole,
}

/// Payload of `notes.space.member_role_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SpaceMemberRoleChangedV1 {
    /// The member.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The old role.
    pub from: SpaceRole,
    /// The new role.
    pub to: SpaceRole,
}

/// Payload of `notes.note.created`: a snapshot without the body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteCreatedV1 {
    /// The number in the key.
    pub number: i64,
    /// The title.
    pub title: String,
    /// The space.
    #[schemars(with = "String")]
    pub space_id: Uuid,
    /// The parent's key.
    pub parent: Option<String>,
    /// Whether an agent created the page.
    pub created_by_agent: bool,
}

/// Payload of `notes.note.updated`: the changed metadata only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteUpdatedV1 {
    /// `title`, `icon`, `agent_policy` with old and new values; `space_id` for a descendant that
    /// moved to another space with its ancestor.
    pub changes: BTreeMap<String, FieldChange>,
}

/// Payload of `notes.note.renamed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteRenamedV1 {
    /// The old title.
    pub from: String,
    /// The new title.
    pub to: String,
}

/// One author of an edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EditAuthor {
    /// The accountable user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The agent's reference (`TH-1`) when an agent wrote.
    pub agent: Option<String>,
}

/// Payload of `notes.note.edited`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteEditedV1 {
    /// Who wrote in the projected range.
    pub authors: Vec<EditAuthor>,
    /// How many blocks changed.
    pub blocks_changed: i64,
    /// The document version projected.
    pub doc_version: i64,
    /// The agent edit that produced the change, when one did.
    #[schemars(with = "Option<String>")]
    pub agent_edit_id: Option<Uuid>,
}

/// Payload of `notes.note.moved`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteMovedV1 {
    /// The old space.
    #[schemars(with = "String")]
    pub from_space: Uuid,
    /// The new space.
    #[schemars(with = "String")]
    pub to_space: Uuid,
    /// The old parent's key. Only for a page the whole project reads before and after the move:
    /// elsewhere a reader of the page may not know the pages above it (NTS-FR-91).
    pub from_parent: Option<String>,
    /// The new parent's key; `null` as `from_parent` is.
    pub to_parent: Option<String>,
    /// How many pages moved with it.
    pub pages_moved: i64,
}

/// Payload of `notes.note.shared` and `notes.note.unshared` (NTS-FR-91). The subject carries no
/// version: sharing is not an edit, and every open client reads the page again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteSharedV1 {
    /// The person who got the page, or lost it.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The role the share gives, or gave.
    pub role: ShareRole,
}

/// Payload of `notes.note.share_role_changed` (NTS-FR-91). The subject carries no version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteShareRoleChangedV1 {
    /// The person.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The old role.
    pub from: ShareRole,
    /// The new role.
    pub to: ShareRole,
}

/// Payload of `notes.note.trashed`, `notes.note.restored` and `notes.note.purged`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteTrashBatchV1 {
    /// The trash batch.
    #[schemars(with = "String")]
    pub batch: Uuid,
    /// How many pages the batch holds.
    pub pages: i64,
}

/// Payload of `notes.note.attached` and `notes.note.detached`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct NoteAttachmentV1 {
    /// The reference the page was attached to or detached from.
    pub target: String,
    /// The target's id, so its timeline shows the entry.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub target_id: Option<Uuid>,
}

/// Payload of `notes.version.created`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct VersionCreatedV1 {
    /// The version's id.
    #[schemars(with = "String")]
    pub version_id: Uuid,
    /// The kind (`agent_before`).
    pub kind: String,
    /// The document sequence it holds.
    pub doc_seq: i64,
}

/// Payload of `notes.edit.reverted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EditRevertedV1 {
    /// The reverted record.
    #[schemars(with = "String")]
    pub agent_edit_id: Uuid,
    /// Blocks restored.
    pub reverted: i64,
    /// Blocks left alone.
    pub conflicts: i64,
}
