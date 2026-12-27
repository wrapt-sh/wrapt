//! The event hook for KR5 (plan D8).
//!
//! Write functions call a [`GraphEventSink`] inside the caller's transaction, so KR5 can implement
//! the sink as an outbox insert in the same commit. Payload shapes belong to ADR-0006; these
//! variants carry ids, kind, source and field only, never titles or Markdown.

use std::sync::Arc;

use futures_core::future::BoxFuture;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_db::Tx;
use wrapt_events::{ActivityDescriber, ActivityDraft, Emitter, Event, EventSpec, ModuleEvents};

use crate::GraphError;

/// A change to the graph that other modules may want to hear about.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GraphEvent {
    /// A link was created.
    LinkCreated {
        /// The link.
        link_id: Uuid,
        /// Its source entity.
        from: Uuid,
        /// Its target entity.
        to: Uuid,
        /// The link kind.
        kind: String,
        /// `user`, `agent`, `system`, `mention:<field>` or `fk:<field>`.
        source: String,
    },
    /// A link was deleted (unlinked, dropped by a merge, or removed by a purge or an erasure).
    LinkDeleted {
        /// The link.
        link_id: Uuid,
        /// Its source entity.
        from: Uuid,
        /// Its target entity.
        to: Uuid,
        /// The link kind.
        kind: String,
        /// The link's source.
        source: String,
    },
    /// An entity's visibility, principals or data class changed.
    EntityAclChanged {
        /// The entity.
        entity_id: Uuid,
    },
    /// An entity was merged into another; consumers derive the repointed links from this.
    EntityMerged {
        /// The merged (losing) entity.
        loser: Uuid,
        /// The surviving entity.
        winner: Uuid,
    },
    /// A merge was undone: the loser is a live entity again.
    EntityUnmerged {
        /// The restored (former losing) entity.
        loser: Uuid,
        /// The surviving entity.
        winner: Uuid,
    },
    /// An entity was hard-deleted (`deleted` to `purged`); the activity feed drops its entries.
    EntityPurged {
        /// The purged entity.
        entity_id: Uuid,
    },
    /// A user was newly mentioned in a field of an entity.
    UserMentioned {
        /// The entity.
        entity_id: Uuid,
        /// The mentioned user.
        user_id: Uuid,
        /// The field.
        field: String,
    },
}

/// Receives graph events inside the writing transaction.
pub trait GraphEventSink: Send + Sync {
    /// Records `event` in `tx`. An error aborts the write.
    fn record<'a>(
        &'a self,
        tx: &'a mut Tx,
        event: GraphEvent,
    ) -> BoxFuture<'a, Result<(), GraphError>>;

    /// Records `events`, in order, in `tx`. The default records them one by one; a sink that can
    /// write them together does.
    fn record_many<'a>(
        &'a self,
        tx: &'a mut Tx,
        events: Vec<GraphEvent>,
    ) -> BoxFuture<'a, Result<(), GraphError>> {
        Box::pin(async move {
            for event in events {
                self.record(tx, event).await?;
            }
            Ok(())
        })
    }
}

/// The default sink: logs the event at debug level and records nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct TracingSink;

impl GraphEventSink for TracingSink {
    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        event: GraphEvent,
    ) -> BoxFuture<'a, Result<(), GraphError>> {
        Box::pin(async move {
            tracing::debug!(?event, "graph event");
            Ok(())
        })
    }
}

// ---------------------------------------------------------------- event specs (plan D13)

/// An entity named in an event payload: its id and its canonical reference (`PREFIX-n`,
/// `PREFIX-n/kind-m` or `ns:key`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityRefV1 {
    /// The entity's id.
    #[schemars(with = "String")]
    pub id: Uuid,
    /// The entity's reference.
    #[serde(rename = "ref")]
    #[schemars(rename = "ref")]
    pub reference: String,
}

/// Payload of `graph.link.created` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LinkCreatedV1 {
    /// The link.
    #[schemars(with = "String")]
    pub link_id: Uuid,
    /// The source entity.
    pub from: EntityRefV1,
    /// The target entity.
    pub to: EntityRefV1,
    /// The link kind.
    pub kind: String,
    /// `user`, `agent`, `system`, `mention:<field>` or `fk:<field>`.
    pub source: String,
}

/// Payload of `graph.link.deleted` (version 1): the same shape as [`LinkCreatedV1`].
pub type LinkDeletedV1 = LinkCreatedV1;

/// Payload of `graph.entity.acl_changed` (version 1): empty, the new ACL is the envelope's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityAclChangedV1 {}

/// Payload of `graph.entity.purged` (version 1): empty, the subject is the purged entity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityPurgedV1 {}

/// Payload of `graph.entity.merged` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityMergedV1 {
    /// The merged (losing) entity.
    pub loser: EntityRefV1,
    /// The surviving entity.
    pub winner: EntityRefV1,
}

/// Payload of `graph.entity.unmerged` (version 1): the same shape as [`EntityMergedV1`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EntityUnmergedV1 {
    /// The restored (former losing) entity.
    pub loser: EntityRefV1,
    /// The surviving entity.
    pub winner: EntityRefV1,
}

/// Payload of `graph.user.mentioned` (version 1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct UserMentionedV1 {
    /// The mentioned user.
    #[schemars(with = "String")]
    pub user_id: Uuid,
    /// The field that mentions them.
    pub field: String,
}

/// `graph.link.created`.
pub const LINK_CREATED: &str = "graph.link.created";
/// `graph.link.deleted`.
pub const LINK_DELETED: &str = "graph.link.deleted";
/// `graph.entity.acl_changed`.
pub const ENTITY_ACL_CHANGED: &str = "graph.entity.acl_changed";
/// `graph.entity.merged`.
pub const ENTITY_MERGED: &str = "graph.entity.merged";
/// `graph.entity.unmerged`.
pub const ENTITY_UNMERGED: &str = "graph.entity.unmerged";
/// `graph.entity.purged`.
pub const ENTITY_PURGED: &str = "graph.entity.purged";
/// `graph.user.mentioned`.
pub const USER_MENTIONED: &str = "graph.user.mentioned";

/// The `graph.*` event types for `Events::builder().module(..)`: platform-emitted, schema
/// `graph`, with the activity describer for links and merges.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: crate::SCHEMA,
        module: "graph",
        emitter: Emitter::Platform,
        events: vec![
            EventSpec::new(LINK_CREATED)
                .version::<LinkCreatedV1>(1)
                .activity(),
            EventSpec::new(LINK_DELETED)
                .version::<LinkDeletedV1>(1)
                .activity(),
            EventSpec::new(ENTITY_ACL_CHANGED).version::<EntityAclChangedV1>(1),
            EventSpec::new(ENTITY_MERGED)
                .version::<EntityMergedV1>(1)
                .activity(),
            EventSpec::new(ENTITY_UNMERGED).version::<EntityUnmergedV1>(1),
            EventSpec::new(ENTITY_PURGED).version::<EntityPurgedV1>(1),
            EventSpec::new(USER_MENTIONED).version::<UserMentionedV1>(1),
        ],
        describer: Some(Arc::new(GraphDescriber)),
    }
}

/// Activity for link and merge events. Links derived from a module's own fields (`mention:`,
/// `fk:`) get no entry: the module's events already describe those. Summaries hold `[[REF]]`
/// tokens only, never titles.
struct GraphDescriber;

impl ActivityDescriber for GraphDescriber {
    fn describe(&self, event: &Event) -> Vec<ActivityDraft> {
        match event.event_type.as_str() {
            LINK_CREATED | LINK_DELETED => {
                let Ok(p) = serde_json::from_value::<LinkCreatedV1>(event.payload.clone()) else {
                    return Vec::new();
                };
                if p.source.starts_with("mention:") || p.source.starts_with("fk:") {
                    return Vec::new();
                }
                let (kind, verb) = if event.event_type == LINK_CREATED {
                    ("linked", "Linked")
                } else {
                    ("unlinked", "Unlinked")
                };
                let summary = format!(
                    "{verb} [[{}]] and [[{}]] ({})",
                    p.from.reference, p.to.reference, p.kind
                );
                let data = serde_json::json!({
                    "kind": p.kind,
                    "source": p.source,
                    "other": {"id": p.to.id, "ref": p.to.reference},
                });
                vec![ActivityDraft::new(kind, summary, data).related([p.to.id])]
            }
            ENTITY_MERGED => {
                let Ok(p) = serde_json::from_value::<EntityMergedV1>(event.payload.clone()) else {
                    return Vec::new();
                };
                let summary = format!(
                    "Merged [[{}]] into [[{}]]",
                    p.loser.reference, p.winner.reference
                );
                let data = serde_json::json!({
                    "winner": {"id": p.winner.id, "ref": p.winner.reference},
                });
                vec![ActivityDraft::new("merged", summary, data).related([p.winner.id])]
            }
            _ => Vec::new(),
        }
    }
}
