//! The Notes Inbox vocabulary (plan D20, module author guide section 5): `notes.mentioned`, raised
//! for the person mentioned in a page, and `notes.shared`, raised for the person a page was shared
//! with (NTS-FR-91). The describers are pure: they name the page by key, never by title or text,
//! and say nothing about where it is; the shell drops a recipient who cannot read the page.

use std::sync::Arc;

use wrapt_core::id::UserId;
use wrapt_graph::events::UserMentionedV1;
use wrapt_notes_api::{NoteSharedV1, PREFIX};
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity,
};

use crate::events::NOTE_SHARED;

/// The type id of the mention item.
pub const MENTIONED: &str = "notes.mentioned";

/// The type id of "a page was shared with you".
pub const SHARED: &str = "notes.shared";

/// The event Notes describes: the graph's user mention, for the field `body`.
const USER_MENTIONED: &str = "graph.user.mentioned";

/// The field of a page that holds its body mentions.
const BODY_FIELD: &str = "body";

/// The Notes Inbox types, registered by the shell adapter before its registry is built.
#[must_use]
pub fn inbox_types() -> Vec<InboxTypeSpec> {
    vec![
        spec(MENTIONED, &[Channel::InApp]),
        spec(SHARED, &[Channel::InApp, Channel::EmailDigest]),
    ]
}

fn spec(id: &'static str, default_channels: &'static [Channel]) -> InboxTypeSpec {
    InboxTypeSpec {
        id,
        class: InboxClass::Mention,
        severity: Severity::Info,
        lifecycle: Lifecycle::Event,
        group_key: None,
        default_channels,
        resolve_on: &[],
        rate_limit_per_hour: 20,
        done_allowed: true,
    }
}

/// The describers of the Notes events the Inbox listens to.
#[must_use]
pub fn inbox_describers() -> Vec<(&'static str, Arc<dyn InboxDescriber>)> {
    vec![
        (
            USER_MENTIONED,
            Arc::new(Mentions) as Arc<dyn InboxDescriber>,
        ),
        (NOTE_SHARED, Arc::new(Shared) as Arc<dyn InboxDescriber>),
    ]
}

/// A page was shared with a person: one item for a page and a person. A changed role and a removed
/// share raise none.
struct Shared;

impl InboxDescriber for Shared {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != NOTE_SHARED {
            return Vec::new();
        }
        let Ok(share) = serde_json::from_value::<NoteSharedV1>(event.payload.clone()) else {
            return Vec::new();
        };
        let key = &event.subject_ref;
        vec![InboxDraft {
            project_id: None,
            type_id: SHARED.to_owned(),
            recipients: vec![UserId::from_uuid(share.user_id)],
            subject_ref: Some(key.clone()),
            source_ref: None,
            title: format!("[[{key}]] was shared with you"),
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("{SHARED}:{}:{}", event.subject_id, share.user_id)),
            test: false,
        }]
    }
}

struct Mentions;

impl InboxDescriber for Mentions {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != USER_MENTIONED
            || event.subject_ref.to_string().split('-').next() != Some(PREFIX.as_str())
        {
            return Vec::new();
        }
        let Ok(mention) = serde_json::from_value::<UserMentionedV1>(event.payload.clone()) else {
            return Vec::new();
        };
        // Mentioning yourself raises nothing.
        if mention.field != BODY_FIELD || mention.user_id == event.actor.user_id().as_uuid() {
            return Vec::new();
        }
        let key = &event.subject_ref;
        // A page notifies a person at most once per hour: the UTC hour of the event is in the key.
        let stamp = event.occurred_at.to_string();
        let hour = stamp.get(..13).unwrap_or(&stamp);
        vec![InboxDraft {
            project_id: None,
            type_id: MENTIONED.to_owned(),
            recipients: vec![UserId::from_uuid(mention.user_id)],
            subject_ref: Some(key.clone()),
            source_ref: None,
            title: format!("You were mentioned in [[{key}]]"),
            body_md: String::new(),
            due_at: None,
            group_vars: Default::default(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("{MENTIONED}:{}:{hour}", event.subject_id)),
            test: false,
        }]
    }
}
