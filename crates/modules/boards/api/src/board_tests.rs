//! The role order, the text forms and the patch semantics of the board DTOs.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_core::{ErrorCode, HasErrorCode};

use crate::{AgentPolicy, BoardPatch, BoardRole, BoardVisibility, BoardsError};

#[test]
fn roles_are_ordered_and_round_trip() {
    use BoardRole::{Commenter, Editor, Owner, Viewer};
    assert!(Viewer < Commenter && Commenter < Editor && Editor < Owner);
    for role in [Viewer, Commenter, Editor, Owner] {
        assert_eq!(BoardRole::parse(role.as_str()), Some(role));
        assert_eq!(
            serde_json::to_value(role).unwrap(),
            serde_json::json!(role.as_str())
        );
    }
    assert!(!Owner.is_org_role() && Editor.is_org_role());
    assert_eq!(
        BoardVisibility::parse("restricted"),
        Some(BoardVisibility::Restricted)
    );
    assert_eq!(AgentPolicy::parse("read_only"), Some(AgentPolicy::ReadOnly));
    assert_eq!(BoardRole::parse("admin"), None);
}

#[test]
fn a_merge_patch_tells_absent_from_null() {
    let none: BoardPatch = serde_json::from_str("{}").unwrap();
    assert_eq!(none.data_class, None);
    assert!(!none.touches_sharing());
    let cleared: BoardPatch = serde_json::from_str(r#"{"data_class": null}"#).unwrap();
    assert_eq!(cleared.data_class, Some(None));
    assert!(cleared.touches_sharing());
    let title: BoardPatch = serde_json::from_str(r#"{"title": "Retro"}"#).unwrap();
    assert!(!title.touches_sharing());
    assert!(serde_json::from_str::<BoardPatch>(r#"{"owner_id": "x"}"#).is_err());
}

#[test]
fn errors_map_to_adr_0004_codes() {
    assert_eq!(BoardsError::NotFound.error_code(), ErrorCode::NotFound);
    assert_eq!(BoardsError::Forbidden.error_code(), ErrorCode::Forbidden);
    assert_eq!(
        BoardsError::Denied("no".into()).error_code(),
        ErrorCode::Forbidden
    );
    assert_eq!(
        BoardsError::Disabled.error_code(),
        ErrorCode::ServiceUnavailable
    );
    assert_eq!(
        BoardsError::CursorMismatch.error_code(),
        ErrorCode::CursorMismatch
    );
    assert_eq!(
        BoardsError::Conflict("x".into()).error_code(),
        ErrorCode::Conflict
    );
}
