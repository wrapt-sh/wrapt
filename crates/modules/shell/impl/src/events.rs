//! The events the shell emits (ADR-0090 "Events"; plan D5, D14). The Inbox's are module `inbox`:
//! the subject is the external reference `inbox:<item id>` (valid without a registered graph
//! namespace: the outbox stores the text), the ACL is the recipient alone and no type has
//! activity.

use serde::Serialize;
use serde_json::{Map, Value};
use std::sync::Arc;
use wrapt_core::id::UserId;
use wrapt_core::refs::Ref;
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, Emitter, EventDraft, EventSpec, Events, EventsError, ModuleEvents, Subject,
};
use wrapt_shell_api::InboxClass;
use wrapt_shell_api::events::{
    COMMENT_CLOSED, COMMENT_CREATED, COMMENT_DELETED, COMMENT_EDITED, COMMENT_REOPENED,
    CommentEventV1, INBOX_ITEM_CREATED, INBOX_ITEM_DONE, INBOX_ITEM_REOPENED, INBOX_ITEM_RESOLVED,
    INBOX_ITEM_SNOOZED, InboxItemCreatedV1, InboxItemDoneV1, InboxItemReopenedV1,
    InboxItemResolvedV1, InboxItemSnoozedV1,
};
use wrapt_shell_api::module_names::{COMMENTS, INBOX};

use uuid::Uuid;

use crate::SCHEMA;
use crate::comments::CommentActivity;

/// The `ModuleEvents` the shell registers: module `inbox` (the Inbox's events) and module
/// `comments`, both on schema `shell`.
#[must_use]
pub fn module_events() -> Vec<ModuleEvents> {
    vec![
        inbox_module_events(),
        comments_module_events(),
        review_module_events(),
    ]
}

fn inbox_module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: INBOX,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(INBOX_ITEM_CREATED).version::<InboxItemCreatedV1>(1),
            EventSpec::new(INBOX_ITEM_DONE).version::<InboxItemDoneV1>(1),
            EventSpec::new(INBOX_ITEM_SNOOZED).version::<InboxItemSnoozedV1>(1),
            EventSpec::new(INBOX_ITEM_RESOLVED).version::<InboxItemResolvedV1>(1),
            EventSpec::new(INBOX_ITEM_REOPENED).version::<InboxItemReopenedV1>(1),
        ],
        describer: None,
    }
}

fn comments_module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: COMMENTS,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(COMMENT_CREATED)
                .version::<CommentEventV1>(1)
                .activity(),
            EventSpec::new(COMMENT_EDITED).version::<CommentEventV1>(1),
            EventSpec::new(COMMENT_DELETED).version::<CommentEventV1>(1),
            EventSpec::new(COMMENT_CLOSED).version::<CommentEventV1>(1),
            EventSpec::new(COMMENT_REOPENED).version::<CommentEventV1>(1),
        ],
        describer: Some(Arc::new(CommentActivity)),
    }
}

/// What identifies an item in its events.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ItemFacts<'a> {
    pub id: Uuid,
    pub recipient: UserId,
    pub type_id: &'a str,
    pub class: InboxClass,
}

/// The subject of an item's events: `inbox:<id>`.
fn item_subject(item_id: Uuid) -> Result<Subject, EventsError> {
    let reference: Ref =
        format!("inbox:{item_id}")
            .parse()
            .map_err(|_| EventsError::Serialize {
                event_type: "inbox".to_owned(),
                message: "the item reference is not a valid external reference".to_owned(),
            })?;
    Ok(Subject {
        reference,
        id: item_id,
        version: None,
    })
}

/// Writes the outbox row of an item event in `tx`: restricted to the recipient, facets
/// `type_id` and `class`.
pub(crate) async fn emit_item_event(
    events: &Events,
    tx: &mut Tx,
    event_type: &str,
    item: &ItemFacts<'_>,
    payload: &impl Serialize,
) -> Result<(), EventsError> {
    let mut facets = Map::new();
    facets.insert("type_id".to_owned(), Value::String(item.type_id.to_owned()));
    facets.insert(
        "class".to_owned(),
        Value::String(item.class.as_str().to_owned()),
    );
    let draft = EventDraft::new(
        event_type,
        item_subject(item.id)?,
        payload,
        AclSnapshot::restricted(vec![item.recipient.as_uuid()]),
    )?
    .facets(facets);
    events.emit(tx, draft).await?;
    Ok(())
}

fn review_module_events() -> ModuleEvents {
    use wrapt_shell_api::events::{
        PROPOSAL_APPLIED, PROPOSAL_APPROVED, PROPOSAL_AUTO_APPLIED, PROPOSAL_EXPIRED,
        PROPOSAL_FAILED, PROPOSAL_REJECTED, PROPOSAL_REVERTED, PROPOSAL_SUBMITTED,
        PROPOSAL_WITHDRAWN, ProposalEventV1,
    };
    ModuleEvents {
        schema: SCHEMA,
        module: "review",
        emitter: Emitter::Module,
        events: [
            PROPOSAL_SUBMITTED,
            PROPOSAL_APPROVED,
            PROPOSAL_APPLIED,
            PROPOSAL_FAILED,
            PROPOSAL_REJECTED,
            PROPOSAL_EXPIRED,
            PROPOSAL_WITHDRAWN,
            PROPOSAL_AUTO_APPLIED,
            PROPOSAL_REVERTED,
        ]
        .into_iter()
        .map(|kind| {
            let spec = EventSpec::new(kind).version::<ProposalEventV1>(1);
            if matches!(kind, PROPOSAL_EXPIRED | PROPOSAL_WITHDRAWN) {
                spec
            } else {
                spec.activity()
            }
        })
        .collect(),
        describer: Some(Arc::new(crate::review::ReviewActivity)),
    }
}
