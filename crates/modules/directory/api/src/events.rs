//! Version-one payloads of the Directory's events (ADR-0126 section 12, plan DR5b task 5).
//!
//! `directory.person|organization|account.created|updated|merged|erased`,
//! `directory.identifier.asserted|retracted` and `directory.relation.asserted|retracted`. The
//! subject of an event is the entity (its key as the reference, `P-12`, `C-7`, or an account's
//! external key). A payload carries ids, references, kinds, the writing plugin and the method of
//! an assertion, and never an email, a name, a domain or any other value (ADR-0019): a consumer
//! that needs a value reads it through the Directory's reads under its own authorization. None of
//! them is an activity entry, so no feed changes. `directory.person.unmerged` and `directory.organization.unmerged` (merge undo, DR5c) carry the
//! merge's ids and keys.
//!
//! New fields added to a published version must be optional or `#[serde(default)]`.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Payload of `directory.person.created`, `directory.organization.created` and
/// `directory.account.created`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityCreatedV1 {
    /// The entity id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The key (`P-12`, `C-7`) or, for an account, the external key.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The number in the key; absent for an account.
    #[serde(default)]
    pub number: Option<i64>,
    /// The plugin that wrote the row.
    pub source_plugin: String,
}

/// Payload of `directory.person.updated`, `directory.organization.updated` and
/// `directory.account.updated`: the row changed (a base field, its status or its sources).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityUpdatedV1 {
    /// The entity id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The key or external key.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The plugin that wrote the change.
    pub source_plugin: String,
}

/// Payload of `directory.person.erased`, `directory.organization.erased` and
/// `directory.account.erased`: the entity's values were removed on request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityErasedV1 {
    /// The entity id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The key or external key.
    #[serde(rename = "ref")]
    pub reference: String,
    /// The plugin whose request erased it.
    pub source_plugin: String,
}

/// Payload of `directory.person.merged`, `directory.organization.merged` and
/// `directory.account.merged`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityMergedV1 {
    /// The merged-away entity.
    #[schemars(with = "String")]
    pub from_id: Uuid,
    /// Its key.
    pub from_ref: String,
    /// The survivor.
    #[schemars(with = "String")]
    pub into_id: Uuid,
    /// Its key.
    pub into_ref: String,
    /// The merge record (the id facet moves are idempotent by).
    #[schemars(with = "String")]
    pub merge_record_id: Uuid,
    /// The plugin through which the merge was requested.
    pub source_plugin: String,
}

/// Payload of `directory.person.unmerged` and `directory.organization.unmerged`: an administrator
/// undid a merge. The shape mirrors [`EntityMergedV1`]; the subject is the survivor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityUnmergedV1 {
    /// The entity that came back.
    #[schemars(with = "String")]
    pub from_id: Uuid,
    /// Its key.
    pub from_ref: String,
    /// The survivor.
    #[schemars(with = "String")]
    pub into_id: Uuid,
    /// Its key.
    pub into_ref: String,
    /// The merge record that was undone (the id facet restores are idempotent by).
    #[schemars(with = "String")]
    pub merge_record_id: Uuid,
    /// The plugin through which the undo was requested.
    pub source_plugin: String,
}

/// Payload of `directory.identifier.asserted`: a plugin asserts that a value identifies the entity
/// (a new identifier, or a new plugin's support for a known one). The value is not in the event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdentifierAssertedV1 {
    /// The identifier row.
    #[schemars(with = "String")]
    pub identifier_id: Uuid,
    /// The entity it identifies.
    #[schemars(with = "String")]
    pub entity_id: Uuid,
    /// The entity's key or external key.
    pub entity_ref: String,
    /// The kind (`email`, `domain`, ...).
    pub kind: String,
    /// The asserting plugin.
    pub source_plugin: String,
    /// How it was learned (`manual`, `domain_exact`, ...).
    pub method: String,
    /// `added` for a new identifier, `supported` for another assertion of a known one.
    pub outcome: String,
}

/// Payload of `directory.identifier.retracted`: a plugin withdrew its assertion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct IdentifierRetractedV1 {
    /// The identifier row.
    #[schemars(with = "String")]
    pub identifier_id: Uuid,
    /// The entity it identified.
    #[schemars(with = "String")]
    pub entity_id: Uuid,
    /// The entity's key or external key.
    pub entity_ref: String,
    /// The kind.
    pub kind: String,
    /// The plugin that withdrew its assertion.
    pub source_plugin: String,
    /// Whether the identifier closed with it (no other plugin supports it).
    pub closed: bool,
}

/// Payload of `directory.relation.asserted` (`works_at`, `billed_as`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelationAssertedV1 {
    /// The relation row.
    #[schemars(with = "String")]
    pub relation_id: Uuid,
    /// The kind.
    pub kind: String,
    /// The source entity.
    #[schemars(with = "String")]
    pub from_id: Uuid,
    /// The target entity.
    #[schemars(with = "String")]
    pub to_id: Uuid,
    /// The asserting plugin.
    pub source_plugin: String,
    /// How it was learned.
    pub method: String,
}

/// Payload of `directory.relation.retracted`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelationRetractedV1 {
    /// The relation row.
    #[schemars(with = "String")]
    pub relation_id: Uuid,
    /// The kind.
    pub kind: String,
    /// The source entity.
    #[schemars(with = "String")]
    pub from_id: Uuid,
    /// The target entity.
    #[schemars(with = "String")]
    pub to_id: Uuid,
    /// The plugin that withdrew its assertion.
    pub source_plugin: String,
    /// Whether the relation closed with it.
    pub closed: bool,
}
