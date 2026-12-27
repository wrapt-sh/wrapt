//! Error codes, event payloads and the small value types of the contract.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use schemars::{JsonSchema, schema_for};
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_shell_api::events::{
    COMMENT_CLOSED, COMMENT_CREATED, COMMENT_DELETED, COMMENT_EDITED, COMMENT_REOPENED,
    CommentEventV1, INBOX_ITEM_CREATED, INBOX_ITEM_DONE, INBOX_ITEM_REOPENED, INBOX_ITEM_RESOLVED,
    INBOX_ITEM_SNOOZED, InboxItemCreatedV1, InboxItemDoneV1, InboxItemReopenedV1,
    InboxItemResolvedV1, InboxItemSnoozedV1,
};
use wrapt_shell_api::{
    Channel, CommentId, InboxClass, InboxItemId, Severity, ShellError, module_names,
};

fn user(n: u128) -> UserId {
    UserId::from_uuid(Uuid::from_u128(n))
}

#[test]
fn errors_map_to_codes() {
    let cases: [(ShellError, ErrorCode); 8] = [
        (ShellError::Invalid("x".into()), ErrorCode::ValidationFailed),
        (
            ShellError::UnknownType("a.b".into()),
            ErrorCode::ValidationFailed,
        ),
        (ShellError::NotFound, ErrorCode::NotFound),
        (ShellError::Forbidden, ErrorCode::Forbidden),
        (ShellError::Conflict("x".into()), ErrorCode::Conflict),
        (ShellError::VersionConflict, ErrorCode::VersionConflict),
        (
            ShellError::Unavailable("db".into()),
            ErrorCode::ServiceUnavailable,
        ),
        (ShellError::Internal("x".into()), ErrorCode::Internal),
    ];
    for (e, code) in cases {
        assert_eq!(e.error_code(), code, "{e}");
        assert!(!e.to_string().is_empty());
    }
}

#[test]
fn module_names_are_adrs_short_names() {
    assert_eq!(module_names::INBOX, "inbox");
    assert_eq!(module_names::COMMENTS, "comments");
}

#[test]
fn event_type_names_start_with_their_module() {
    for t in [
        INBOX_ITEM_CREATED,
        INBOX_ITEM_DONE,
        INBOX_ITEM_SNOOZED,
        INBOX_ITEM_RESOLVED,
        INBOX_ITEM_REOPENED,
    ] {
        assert!(t.starts_with("inbox.item."), "{t}");
    }
    for t in [
        COMMENT_CREATED,
        COMMENT_EDITED,
        COMMENT_DELETED,
        COMMENT_CLOSED,
        COMMENT_REOPENED,
    ] {
        assert!(t.starts_with("comments.comment."), "{t}");
    }
    assert_eq!(INBOX_ITEM_REOPENED, "inbox.item.reopened");
    assert_eq!(COMMENT_DELETED, "comments.comment.deleted");
    assert_eq!(COMMENT_CLOSED, "comments.comment.closed");
    assert_eq!(COMMENT_REOPENED, "comments.comment.reopened");
}

fn properties<T: JsonSchema>() -> Vec<String> {
    let v = serde_json::to_value(schema_for!(T)).unwrap();
    let mut names: Vec<String> = v["properties"]
        .as_object()
        .expect("an object schema")
        .keys()
        .cloned()
        .collect();
    names.sort();
    names
}

#[test]
fn inbox_payloads_name_the_item_and_never_carry_a_body() {
    let id = InboxItemId::from_uuid(Uuid::from_u128(1));
    let created = InboxItemCreatedV1 {
        id,
        recipient_id: user(2),
        type_id: "comments.mention".into(),
        class: InboxClass::Mention,
        severity: Severity::Info,
        group_key: None,
    };
    let v = serde_json::to_value(&created).unwrap();
    assert_eq!(v["class"], "mention");
    assert_eq!(v["severity"], "info");
    assert_eq!(v["id"], id.to_string());
    assert_eq!(
        serde_json::from_value::<InboxItemCreatedV1>(v).unwrap(),
        created
    );
    for names in [
        properties::<InboxItemCreatedV1>(),
        properties::<InboxItemDoneV1>(),
        properties::<InboxItemSnoozedV1>(),
        properties::<InboxItemResolvedV1>(),
        properties::<InboxItemReopenedV1>(),
    ] {
        for field in ["id", "recipient_id", "type_id", "class"] {
            assert!(names.iter().any(|n| n == field), "{field} in {names:?}");
        }
        assert!(
            !names
                .iter()
                .any(|n| n.contains("body") || n.contains("title")),
            "{names:?}"
        );
    }
    assert!(properties::<InboxItemSnoozedV1>().contains(&"until".to_owned()));
    assert!(properties::<InboxItemResolvedV1>().contains(&"reason".to_owned()));
}

#[test]
fn comment_payload_round_trips_and_has_no_body() {
    let payload = CommentEventV1 {
        id: CommentId::from_uuid(Uuid::from_u128(9)),
        parent_id: None,
        author_user_id: user(1),
        mentioned_user_ids: vec![user(2)],
        reply_recipient_ids: vec![],
        subject_recipient_ids: vec![user(3)],
    };
    let v: Value = serde_json::to_value(&payload).unwrap();
    assert_eq!(v["mentioned_user_ids"], json!([user(2).to_string()]));
    assert_eq!(v["subject_recipient_ids"], json!([user(3).to_string()]));
    // an event written before the field existed still reads
    let mut old = v.clone();
    old.as_object_mut().unwrap().remove("subject_recipient_ids");
    assert!(
        serde_json::from_value::<CommentEventV1>(old)
            .unwrap()
            .subject_recipient_ids
            .is_empty()
    );
    assert_eq!(
        serde_json::from_value::<CommentEventV1>(v).unwrap(),
        payload
    );
    let names = properties::<CommentEventV1>();
    assert_eq!(
        names,
        [
            "author_user_id",
            "id",
            "mentioned_user_ids",
            "parent_id",
            "reply_recipient_ids",
            "subject_recipient_ids"
        ]
    );
}

#[test]
fn default_channel_lists_are_const_friendly() {
    const CHANNELS: &[Channel] = &[Channel::InApp, Channel::EmailImmediate];
    assert_eq!(CHANNELS.len(), 2);
}
