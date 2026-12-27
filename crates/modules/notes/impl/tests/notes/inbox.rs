//! The Notes Inbox describer (plan D20, WK2a F4) on fixture events.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::id::UserId;
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_shell_api::{Channel, EventView, InboxClass, InboxDescriber, Lifecycle, PrimaryAction};

use crate::support::user;

fn describer() -> std::sync::Arc<dyn InboxDescriber> {
    describer_of("graph.user.mentioned")
}

fn describer_of(event: &str) -> std::sync::Arc<dyn InboxDescriber> {
    let all = wrapt_notes::inbox_describers();
    assert_eq!(all.len(), 2);
    all.into_iter().find(|(on, _)| *on == event).unwrap().1
}

fn actor() -> Actor {
    Actor::System {
        user_id: SYSTEM_USER_ID,
        component: "notes.projection".to_owned(),
    }
}

fn mention(
    subject: &str,
    id: Uuid,
    user_id: Uuid,
    field: &str,
    at: &str,
    actor: Actor,
) -> EventView {
    EventView {
        event_type: "graph.user.mentioned".to_owned(),
        schema_version: 1,
        occurred_at: at.parse().unwrap(),
        actor,
        subject_ref: subject.parse().unwrap(),
        subject_id: id,
        subject_version: None,
        payload: json!({"user_id": user_id, "field": field}),
        facets: None,
    }
}

#[test]
fn the_type_is_a_mention_event_in_the_app_only() {
    let types = wrapt_notes::inbox_types();
    assert_eq!(types.len(), 2);
    let spec = types.iter().find(|t| t.id == "notes.mentioned").unwrap();
    assert_eq!(spec.class, InboxClass::Mention);
    assert_eq!(spec.lifecycle, Lifecycle::Event);
    assert_eq!(spec.default_channels, &[Channel::InApp]);
    assert!(spec.resolve_on.is_empty());
}

#[test]
fn a_body_mention_of_a_page_raises_one_item_without_a_body() {
    let id = Uuid::now_v7();
    let tom = user(3).as_uuid();
    let event = mention("N-5", id, tom, "body", "2026-10-24T12:34:56Z", actor());
    let drafts = describer().describe(&event);
    assert_eq!(drafts.len(), 1);
    let draft = &drafts[0];
    assert_eq!(draft.type_id, "notes.mentioned");
    assert_eq!(draft.recipients, vec![UserId::from_uuid(tom)]);
    assert_eq!(draft.subject_ref.as_ref().unwrap().to_string(), "N-5");
    assert_eq!(draft.title, "You were mentioned in [[N-5]]");
    assert_eq!(draft.body_md, "");
    assert_eq!(draft.primary_action, PrimaryAction::Open);
    assert_eq!(
        draft.dedupe_key.as_deref(),
        Some(format!("notes.mentioned:{id}:2026-10-24T12").as_str())
    );
    assert!(!draft.test);
}

#[test]
fn a_page_notifies_a_person_once_per_utc_hour() {
    let id = Uuid::now_v7();
    let tom = user(3).as_uuid();
    let key = |at: &str| {
        describer()
            .describe(&mention("N-5", id, tom, "body", at, actor()))
            .remove(0)
            .dedupe_key
            .unwrap()
    };
    assert_eq!(key("2026-10-24T12:00:00Z"), key("2026-10-24T12:59:59Z"));
    assert_ne!(key("2026-10-24T12:59:59Z"), key("2026-10-24T13:00:00Z"));
    assert_ne!(key("2026-10-24T12:00:00Z"), key("2026-10-25T12:00:00Z"));
    // Another page, another item.
    let other = describer()
        .describe(&mention(
            "N-6",
            Uuid::now_v7(),
            tom,
            "body",
            "2026-10-24T12:00:00Z",
            actor(),
        ))
        .remove(0)
        .dedupe_key
        .unwrap();
    assert_ne!(other, key("2026-10-24T12:00:00Z"));
}

#[test]
fn other_fields_other_entities_self_mentions_and_other_events_raise_nothing() {
    let id = Uuid::now_v7();
    let tom = user(3).as_uuid();
    let at = "2026-10-24T12:00:00Z";
    let d = describer();
    // Another field (a comment's, a task's description).
    assert!(
        d.describe(&mention("N-5", id, tom, "description", at, actor()))
            .is_empty()
    );
    // A task is Tasks' to describe.
    assert!(
        d.describe(&mention("T-5", id, tom, "body", at, actor()))
            .is_empty()
    );
    // A space, a meeting.
    assert!(
        d.describe(&mention(
            &format!("notes_space:{id}"),
            id,
            tom,
            "body",
            at,
            actor()
        ))
        .is_empty()
    );
    // Mentioning yourself.
    let me = Actor::User { user_id: user(3) };
    assert!(
        d.describe(&mention("N-5", id, tom, "body", at, me))
            .is_empty()
    );
    // Another event type, or a payload that does not decode.
    let mut wrong = mention("N-5", id, tom, "body", at, actor());
    wrong.event_type = "notes.note.edited".to_owned();
    assert!(d.describe(&wrong).is_empty());
    let mut broken = mention("N-5", id, tom, "body", at, actor());
    broken.payload = Value::String("nope".into());
    assert!(d.describe(&broken).is_empty());
}

#[test]
fn a_shared_page_raises_one_item_for_the_person_it_was_shared_with() {
    let types = wrapt_notes::inbox_types();
    let spec = types.iter().find(|t| t.id == "notes.shared").unwrap();
    assert_eq!(spec.class, InboxClass::Mention);
    assert_eq!(spec.lifecycle, Lifecycle::Event);
    assert_eq!(
        spec.default_channels,
        &[Channel::InApp, Channel::EmailDigest]
    );

    let id = Uuid::now_v7();
    let tom = user(3).as_uuid();
    let shared = |event_type: &str, payload: Value| EventView {
        event_type: event_type.to_owned(),
        schema_version: 1,
        occurred_at: "2026-12-20T12:00:00Z".parse().unwrap(),
        actor: Actor::User { user_id: user(2) },
        subject_ref: "N-5".parse().unwrap(),
        subject_id: id,
        subject_version: None,
        payload,
        facets: None,
    };
    let d = describer_of("notes.note.shared");
    let drafts = d.describe(&shared(
        "notes.note.shared",
        json!({"user_id": tom, "role": "viewer"}),
    ));
    assert_eq!(drafts.len(), 1);
    assert_eq!(drafts[0].type_id, "notes.shared");
    assert_eq!(drafts[0].recipients, vec![UserId::from_uuid(tom)]);
    // The key only: the title is resolved for the reader, and where the page is is not said.
    assert_eq!(drafts[0].title, "[[N-5]] was shared with you");
    assert_eq!(drafts[0].body_md, "");
    assert_eq!(
        drafts[0].dedupe_key.as_deref(),
        Some(format!("notes.shared:{id}:{tom}").as_str())
    );
    // Losing a page, and another role on it, raise nothing.
    assert!(
        d.describe(&shared(
            "notes.note.unshared",
            json!({"user_id": tom, "role": "viewer"})
        ))
        .is_empty()
    );
}
