//! The error-code mapping and the JSON shapes of the Notes contract.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::{
    AddMember, AgentPolicy, CreateSpace, EditOp, EditRequest, MemberPatch, NotePatch, NotesError,
    OpProblem, SPACE_NAMESPACE, Space, SpaceCreatedV1, SpaceId, SpaceKind, SpacePatch, SpaceRole,
    space_ref,
};
use serde_json::json;
use wrapt_core::{ErrorCode, FieldError, HasErrorCode, Version};

fn version(n: i64) -> Version {
    serde_json::from_value(json!(n)).unwrap()
}

#[test]
fn errors_map_to_their_code() {
    let cases = [
        (NotesError::NotFound, ErrorCode::NotFound),
        (NotesError::Forbidden, ErrorCode::Forbidden),
        (NotesError::NotForAgents, ErrorCode::Forbidden),
        (NotesError::Denied("the rule".into()), ErrorCode::Forbidden),
        (
            NotesError::VersionConflict {
                current: version(3),
            },
            ErrorCode::VersionConflict,
        ),
        (
            NotesError::PreconditionRequired,
            ErrorCode::PreconditionRequired,
        ),
        (
            NotesError::Invalid(vec![FieldError::new("/name", "too_long", "x")]),
            ErrorCode::ValidationFailed,
        ),
        (
            NotesError::Conflict("a space keeps one admin".into()),
            ErrorCode::Conflict,
        ),
        (NotesError::Disabled, ErrorCode::ServiceUnavailable),
        (NotesError::Unavailable, ErrorCode::ServiceUnavailable),
        (NotesError::RateLimited, ErrorCode::RateLimited),
        (NotesError::Ops(vec![]), ErrorCode::ValidationFailed),
    ];
    for (error, code) in cases {
        assert_eq!(error.error_code(), code, "{error}");
    }
}

#[test]
fn messages_name_rules_not_content() {
    assert_eq!(
        NotesError::Disabled.to_string(),
        "The notes module is turned off."
    );
    assert_eq!(
        NotesError::NotForAgents.to_string(),
        "not available to agents yet"
    );
    assert_eq!(
        NotesError::Conflict("a space keeps at least one admin".into()).to_string(),
        "a space keeps at least one admin"
    );
}

#[test]
fn space_kinds_roles_and_policies_use_snake_case_strings() {
    assert_eq!(
        serde_json::to_value(SpaceKind::Workspace).unwrap(),
        json!("workspace")
    );
    assert_eq!(
        serde_json::to_value(SpaceRole::Admin).unwrap(),
        json!("admin")
    );
    assert_eq!(
        serde_json::to_value(AgentPolicy::ReadOnly).unwrap(),
        json!("read_only")
    );
    for kind in [
        SpaceKind::Workspace,
        SpaceKind::Restricted,
        SpaceKind::Private,
    ] {
        assert_eq!(SpaceKind::parse(kind.as_str()), Some(kind));
    }
    for role in [
        SpaceRole::Viewer,
        SpaceRole::Commenter,
        SpaceRole::Editor,
        SpaceRole::Admin,
    ] {
        assert_eq!(SpaceRole::parse(role.as_str()), Some(role));
    }
    assert!(SpaceRole::Viewer < SpaceRole::Commenter);
    assert!(SpaceRole::Editor < SpaceRole::Admin);
    assert_eq!(SpaceRole::parse("owner"), None);
}

#[test]
fn a_space_serializes_with_ref_and_my_role() {
    let id = SpaceId::new();
    let space: Space = serde_json::from_value(json!({
        "id": id, "ref": space_ref(id), "version": 1, "name": "Product", "icon": null,
        "kind": "workspace", "owner_id": null, "rank": "a0", "default_role": "editor",
        "default_agent_policy": "direct", "my_role": "admin",
        "created_at": "2026-10-24T10:00:00Z", "updated_at": "2026-10-24T10:00:00Z",
        "archived_at": null
    }))
    .unwrap();
    let value = serde_json::to_value(&space).unwrap();
    assert_eq!(
        value["ref"],
        json!(format!("{SPACE_NAMESPACE}:{}", id.as_uuid()))
    );
    assert_eq!(value["my_role"], json!("admin"));
    assert!(value.get("reference").is_none());
}

#[test]
fn request_bodies_refuse_unknown_fields_and_default_what_is_optional() {
    let create: CreateSpace =
        serde_json::from_value(json!({"name": "Roadmap", "kind": "restricted"})).unwrap();
    assert_eq!(create.default_role, None);
    assert!(
        serde_json::from_value::<CreateSpace>(
            json!({"name": "x", "kind": "workspace", "extra": 1})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<AddMember>(json!({"user_id": "x", "role": "viewer"})).is_err()
    );
    assert!(serde_json::from_value::<MemberPatch>(json!({"role": "owner"})).is_err());
}

#[test]
fn merge_patches_tell_null_from_absent() {
    let absent: SpacePatch = serde_json::from_value(json!({"name": "New"})).unwrap();
    assert_eq!(absent.icon, None);
    let cleared: SpacePatch = serde_json::from_value(json!({"icon": null})).unwrap();
    assert_eq!(cleared.icon, Some(None));
    let set: NotePatch = serde_json::from_value(json!({"agent_policy": "review"})).unwrap();
    assert_eq!(set.agent_policy, Some(Some(AgentPolicy::Review)));
    let inherit: NotePatch = serde_json::from_value(json!({"agent_policy": null})).unwrap();
    assert_eq!(inherit.agent_policy, Some(None));
}

#[test]
fn edit_operations_are_tagged_by_op() {
    let request: EditRequest = serde_json::from_value(json!({
        "ops": [
            {"op": "str_replace", "old": "a", "new": "b"},
            {"op": "append", "markdown": "text"}
        ],
        "base_version": 4
    }))
    .unwrap();
    assert!(matches!(request.ops[0], EditOp::StrReplace { .. }));
    assert_eq!(request.base_version, Some(4));
    assert!(serde_json::from_value::<EditRequest>(json!({"ops": [{"op": "shred"}]})).is_err());
}

#[test]
fn op_problems_omit_empty_members() {
    let problem = OpProblem {
        index: 2,
        code: "not_found".into(),
        line: None,
        closest: Some("close".into()),
        occurrences: vec![],
        outline: vec![],
    };
    assert_eq!(
        serde_json::to_value(problem).unwrap(),
        json!({"index": 2, "code": "not_found", "closest": "close"})
    );
}

#[test]
fn event_payloads_have_the_planned_fields() {
    let created = SpaceCreatedV1 {
        name: "Product".into(),
        kind: SpaceKind::Restricted,
        default_role: SpaceRole::Editor,
        default_agent_policy: AgentPolicy::Direct,
    };
    assert_eq!(
        serde_json::to_value(created).unwrap(),
        json!({"name": "Product", "kind": "restricted", "default_role": "editor", "default_agent_policy": "direct"})
    );
}

#[test]
fn an_attachment_payload_without_the_target_id_still_reads() {
    // Stored events from before the id was added carry only the reference.
    let old: crate::NoteAttachmentV1 = serde_json::from_value(json!({"target": "T-205"})).unwrap();
    assert_eq!(old.target, "T-205");
    assert_eq!(old.target_id, None);
}

#[test]
fn list_items_name_the_reference_ref() {
    let summary = crate::NoteSummary {
        id: crate::NoteId::new(),
        key: "N-1".to_owned(),
        reference: "N-1".to_owned(),
        version: version(1),
        title: "Fictional page".to_owned(),
        icon: None,
        space_id: SpaceId::new(),
        project: None,
        parent: None,
        owner_id: wrapt_core::id::UserId::new(),
        created_by_agent: false,
        created_at: "2026-10-24T12:00:00Z".parse().unwrap(),
        updated_at: "2026-10-24T12:00:00Z".parse().unwrap(),
    };
    let json = serde_json::to_value(&summary).unwrap();
    assert_eq!(json["ref"], "N-1");
    assert!(json.get("reference").is_none());
}
