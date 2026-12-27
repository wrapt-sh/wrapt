//! Wire contract and bounded events, independent of the database and HTTP stack.
#![allow(clippy::unwrap_used, clippy::expect_used)]
#![recursion_limit = "256"]

use std::collections::BTreeMap;

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use wrapt_core::{ErrorCode, HasErrorCode, Version};
use wrapt_tasks_api::*;

#[test]
fn every_error_has_the_registered_code() {
    let cases = [
        (TasksError::NotFound, ErrorCode::NotFound),
        (TasksError::Forbidden, ErrorCode::Forbidden),
        (
            TasksError::VersionConflict {
                current: Version::INITIAL,
            },
            ErrorCode::VersionConflict,
        ),
        (
            TasksError::PreconditionRequired,
            ErrorCode::PreconditionRequired,
        ),
        (TasksError::Invalid(vec![]), ErrorCode::ValidationFailed),
        (
            TasksError::Conflict("The operation conflicts with current state.".into()),
            ErrorCode::Conflict,
        ),
        (TasksError::SuggestionEdited, ErrorCode::SuggestionEdited),
        (TasksError::Disabled, ErrorCode::ServiceUnavailable),
        (TasksError::Unavailable, ErrorCode::ServiceUnavailable),
        (
            TasksError::RateLimited {
                retry_after_secs: 12,
            },
            ErrorCode::RateLimited,
        ),
    ];
    for (error, code) in cases {
        assert_eq!(error.error_code(), code, "{error:?}");
        assert!(!error.to_string().is_empty());
        let _: &dyn std::error::Error = &error;
    }
    assert_eq!(
        TasksError::Disabled.to_string(),
        "The tasks module is turned off."
    );
}

fn wires<T>(values: &[T], expected: &[&str])
where
    T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug,
{
    assert_eq!(values.len(), expected.len());
    for (value, wire) in values.iter().zip(expected) {
        assert_eq!(serde_json::to_value(value).unwrap(), json!(wire));
        assert_eq!(serde_json::from_value::<T>(json!(wire)).unwrap(), *value);
    }
    assert!(serde_json::from_value::<T>(json!("unknown")).is_err());
}

#[test]
fn enums_have_stable_wire_strings_and_database_values() {
    wires(
        TaskStatus::ALL,
        &[
            "suggested",
            "backlog",
            "todo",
            "in_progress",
            "in_review",
            "done",
            "canceled",
        ],
    );
    wires(
        StatusCategory::ALL,
        &[
            "triage",
            "backlog",
            "unstarted",
            "started",
            "completed",
            "canceled",
        ],
    );
    wires(Priority::ALL, &["none", "urgent", "high", "medium", "low"]);
    wires(
        CancelReason::ALL,
        &[
            "wont_do",
            "duplicate",
            "obsolete",
            "dismissed",
            "superseded",
            "stale",
        ],
    );
    wires(TaskVisibility::ALL, &["org", "restricted"]);
    wires(Mode::ALL, &["create", "suggest"]);
    wires(
        OriginChannel::ALL,
        &["ui", "api", "mcp", "cli", "integration", "import"],
    );
    wires(RelationKind::ALL, &["blocks", "duplicate_of", "relates_to"]);
    wires(CompletedWindow::ALL, &["1d", "7d", "14d", "30d", "all"]);
    for status in TaskStatus::ALL {
        assert_eq!(TaskStatus::parse(status.as_str()), Some(*status));
        assert_eq!(status.as_str().parse::<TaskStatus>().unwrap(), *status);
    }
    assert!(TaskStatus::parse("unknown").is_none());
    assert!("unknown".parse::<TaskStatus>().is_err());
    for (n, priority) in Priority::ALL.iter().enumerate() {
        let n = i64::try_from(n).unwrap();
        assert_eq!(priority.as_i64(), n);
        assert_eq!(Priority::from_i64(n), Some(*priority));
    }
    assert_eq!(Priority::from_i64(-1), None);
    assert_eq!(Priority::from_i64(5), None);
    assert_eq!(TaskStatus::InReview.category(), StatusCategory::Started);
}

#[test]
fn create_has_the_c1_shape_and_refuses_unknown_members() {
    let value = json!({
        "mode": "suggest", "title": "Investigate a fictional conversion", "type": "ab",
        "status": "suggested", "priority": "high", "assignee_id": null,
        "labels": ["experiment"], "due_date": "2026-11-01", "parent": "T-7",
        "description_md": "## Hypothesis\n", "custom": {"surface": "web"},
        "visibility": "restricted", "principals": [],
        "source": {"ref": "M-4", "anchor": "@01:40", "meta": {"next_action": "follow_up"}, "excerpt": "Fictional excerpt", "owner": null},
        "assignee_hint": null, "confidence": 0.8, "ai_provenance": {"v":1},
        "idempotency_key": "meetings:M-4:action:fictional"
    });
    let create: CreateTask = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(create.type_key, "ab");
    assert_eq!(create.source.as_ref().unwrap().reference, "M-4");
    assert_eq!(serde_json::to_value(create).unwrap(), value);
    // PJ8d: the removed Threads project is not a member of the create shape any more.
    assert!(
        serde_json::from_value::<CreateTask>(
            json!({"title":"Fictional", "type":"dev", "project_id":null})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<CreateTask>(
            json!({"title":"Fictional", "type":"dev", "surprise":true})
        )
        .is_err()
    );
    assert!(
        serde_json::from_value::<CreateTask>(
            json!({"title":"Fictional", "type":"dev", "source":{"ref":"M-4", "surprise":true}})
        )
        .is_err()
    );
    let minimal: CreateTask =
        serde_json::from_value(json!({"title":"Fictional", "type":"dev"})).unwrap();
    assert_eq!(
        minimal.mode, None,
        "the service chooses the default from the actor"
    );
}

#[test]
fn people_patch_preserves_absence_null_and_value() {
    let empty: TaskPatch = serde_json::from_value(json!({})).unwrap();
    assert_eq!(empty.assignee_id, None);
    assert_eq!(empty.due_date, None);
    assert_eq!(empty.parent, None);
    assert_eq!(empty.cancel_reason, None);
    assert_eq!(serde_json::to_value(empty).unwrap(), json!({}));
    let clear = json!({"assignee_id":null,"due_date":null,"parent":null,"cancel_reason":null});
    let patch: TaskPatch = serde_json::from_value(clear.clone()).unwrap();
    assert_eq!(patch.assignee_id, Some(None));
    assert_eq!(patch.due_date, Some(None));
    assert_eq!(patch.parent, Some(None));
    assert_eq!(patch.cancel_reason, Some(None));
    assert_eq!(serde_json::to_value(patch).unwrap(), clear);
    let set: TaskPatch = serde_json::from_value(
        json!({"parent":"T-3","due_date":"2026-11-01","custom":{"kind":null}}),
    )
    .unwrap();
    assert_eq!(set.parent, Some(Some("T-3".into())));
    assert!(set.due_date.flatten().is_some());
    assert_eq!(set.custom.unwrap()["kind"], Value::Null);
    for field in ["title", "type", "status", "priority", "labels", "custom"] {
        let mut value = json!({});
        value[field] = Value::Null;
        assert!(
            serde_json::from_value::<TaskPatch>(value).is_err(),
            "{field}"
        );
    }
    assert!(
        serde_json::from_value::<TaskPatch>(json!({"description_md":"producer only"})).is_err()
    );
}

#[test]
fn producer_patch_keeps_clearable_hints_and_source_members() {
    let value = json!({"title":"Updated", "description_md":"Replacement", "due_date":null,
        "assignee_hint":null, "owner_hint":null, "source":{"anchor":null,"meta":null,"excerpt":null}});
    let patch: SuggestionPatch = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(patch.assignee_hint, Some(None));
    assert_eq!(patch.source.as_ref().unwrap().excerpt, Some(None));
    assert_eq!(serde_json::to_value(patch).unwrap(), value);
    assert!(serde_json::from_value::<SuggestionPatch>(json!({"assignee_id":null})).is_err());
    assert!(serde_json::from_value::<SuggestionPatch>(json!({"source":{"ref":"M-9"}})).is_err());
}

#[test]
fn task_returns_entity_fields_and_viewer_scoped_details() {
    let uid = "019a0000-0000-7000-8000-000000000001";
    let who = json!({"user_id":uid, "via":{"type":"user","user_id":uid}});
    let value = json!({
        "id":uid,"key":"T-1","ref":"T-1","number":1,"version":1,
        "created_at":"2026-10-24T12:00:00Z","updated_at":"2026-10-24T12:00:00Z",
        "created_by":who,"updated_by":who,"archived_at":null,"deleted_at":null,"url":"/tasks/T-1",
        "type":"dev","title":"Fictional work","description_md":"## Problem\n","description_rev":i64::MAX,
        "status":"todo","status_category":"unstarted","priority":"none","assignee_id":null,
        "rank":"a0","due_date":null,"started_at":null,"completed_at":null,"canceled_at":null,"cancel_reason":null,
        "custom":{},"visibility":"org","principals":[],"data_class":null,
        "origin_channel":"ui","ai_provenance":null,"idempotency_key":null,
        "labels":[],"children":{"total":2,"done":1},"blocked":true,"subscribed":false,
        "parent":"T-2","source":{"ref":"M-1","anchor":null,"meta":null,"excerpt":null},"suggestion":null,
        "attachments":null
    });
    let task: Task = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(task.reference, "T-1");
    assert_eq!(task.children.total, 2);
    assert_eq!(serde_json::to_value(task).unwrap(), value);
}

#[test]
fn attachment_display_name_roundtrips_known_and_unknown_uploaders() {
    for name in [json!("Fictional uploader"), Value::Null] {
        let wire = json!({
            "id":"019a0000-0000-7000-8000-000000000001", "filename":"guide.txt",
            "content_type":"text/plain", "size_bytes":19, "created_at":"2026-10-24T12:00:00Z",
            "created_by":"019a0000-0000-7000-8000-000000000002", "created_by_name":name,
            "agent_ref":null, "content_url":"/api/v1/files/019a0000-0000-7000-8000-000000000001/content"
        });
        let attachment: TaskAttachment = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(attachment).unwrap(), wire);
    }
}

#[test]
fn description_changes_use_revisions_without_text() {
    let event = TaskUpdatedV1 {
        changes: BTreeMap::from([(
            "description".into(),
            FieldChange {
                from: json!(i64::MAX - 1),
                to: json!(i64::MAX),
            },
        )]),
        cause: None,
    };
    let wire = json!({"changes":{"description":{"from_rev":i64::MAX - 1,"to_rev":i64::MAX}}});
    assert_eq!(serde_json::to_value(&event).unwrap(), wire);
    assert_eq!(
        serde_json::from_value::<TaskUpdatedV1>(wire).unwrap(),
        event
    );
}

#[test]
fn description_and_catalog_accept_64_bit_values() {
    fn roundtrip<T: Serialize + DeserializeOwned>(wire: &Value) {
        let value: T = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(serde_json::to_value(value).unwrap(), *wire);
    }

    for value in [i64::from(i32::MAX) + 1, i64::MAX] {
        roundtrip::<EditDescription>(&json!({"base_rev":value,"markdown":"Fictional revision"}));
        roundtrip::<TaskSnapshotV1>(&json!({
            "number":1,"title":"Fictional task","type":"dev","status":"todo",
            "priority":"none","assignee_id":null,"labels":[],"due_date":null,"project_id":null,
            "rank":"a0","description_rev":value,"description_bytes":0,
            "custom":{},"origin_channel":"api","source_excerpt":null
        }));
        roundtrip::<TaskType>(&json!({
            "key":"dev","label":"Development","color":"blue","icon":"code",
            "template_md":"","position":value,"archived_at":null,
            "fields":[{
                "id":"019a0000-0000-7000-8000-000000000001","entity_type":"task",
                "key":"component","label":"Component","type":"text","options":{},
                "required":false,"position":value,"rule":{},"archived_at":null
            }]
        }));
    }
}

#[test]
fn updated_events_refuse_description_content_and_cross_task_fields() {
    for field in [
        "description_md",
        "parent",
        "parent_id",
        "merged_into",
        "duplicates",
        "suggestion",
    ] {
        let change = FieldChange {
            from: Value::Null,
            to: json!("T-9"),
        };
        let event = TaskUpdatedV1 {
            changes: BTreeMap::from([(field.into(), change)]),
            cause: None,
        };
        assert!(serde_json::to_value(&event).is_err(), "{field}");
        let wire = json!({"changes":{field:{"from":null,"to":"T-9"}}});
        assert!(
            serde_json::from_value::<TaskUpdatedV1>(wire).is_err(),
            "{field}"
        );
    }
    let event = TaskUpdatedV1 {
        changes: BTreeMap::from([(
            "description".into(),
            FieldChange {
                from: json!("old text"),
                to: json!("new text"),
            },
        )]),
        cause: None,
    };
    assert!(serde_json::to_value(event).is_err());
}

#[test]
fn a_maximum_update_payload_fits_the_64_kib_event_budget() {
    let mut changes = BTreeMap::new();
    let title = format!("{}\"\\", "🦀".repeat(253));
    assert_eq!(title.chars().count(), 255);
    let mut custom_text = format!("{}\"\\", "🦀".repeat(4088));
    let padding = 16_383
        - serde_json::to_vec(&json!({"component":custom_text}))
            .unwrap()
            .len();
    custom_text.push_str(&"x".repeat(padding));
    let custom = json!({"component":custom_text});
    // Postgres renders one extra space after this single object's colon: exactly 16 KiB.
    assert_eq!(serde_json::to_vec(&custom).unwrap().len(), 16_383);
    let ids: Vec<String> = (0..MAX_PRINCIPALS)
        .map(|n| format!("019a0000-0000-7000-8000-{n:012x}"))
        .collect();
    let labels = &ids[..MAX_LABELS];
    for (name, value) in [
        ("title", json!(title)),
        ("type", json!("harness")),
        ("status", json!("in_progress")),
        ("priority", json!("urgent")),
        ("assignee_id", json!(ids[0])),
        ("cancel_reason", json!("superseded")),
        ("labels", json!(labels)),
        ("due_date", json!("9999-12-31")),
        ("custom", custom),
        ("visibility", json!("restricted")),
        ("principals", json!(ids)),
        ("rank", json!("z".repeat(64))),
        ("source_excerpt", json!("🦀".repeat(500))),
        ("started_at", json!("9999-12-31T23:59:59.999999Z")),
        ("completed_at", json!("9999-12-31T23:59:59.999999Z")),
        ("canceled_at", json!("9999-12-31T23:59:59.999999Z")),
        ("description_rev", json!(i64::MAX)),
        ("description_bytes", json!(102_400)),
    ] {
        changes.insert(
            name.into(),
            FieldChange {
                from: value.clone(),
                to: value,
            },
        );
    }
    changes.insert(
        "description".into(),
        FieldChange {
            from: json!(i64::MAX - 1),
            to: json!(i64::MAX),
        },
    );
    let bytes = serde_json::to_vec(&TaskUpdatedV1 {
        changes,
        cause: None,
    })
    .unwrap()
    .len();
    assert!(bytes < 65_536, "{bytes} bytes");
}

#[test]
fn create_defaults_to_dev_and_accepts_a_regular_cancel_reason() {
    let input: CreateTask = serde_json::from_value(
        json!({"title":"Fictional canceled work","status":"canceled","cancel_reason":"obsolete"}),
    )
    .unwrap();
    assert_eq!(input.type_key, "dev");
    assert_eq!(input.cancel_reason, Some(CancelReason::Obsolete));
}

#[test]
fn completed_window_schema_uses_the_wire_values() {
    use utoipa::PartialSchema;
    let schema = serde_json::to_value(CompletedWindow::schema()).unwrap();
    assert_eq!(schema["enum"], json!(["1d", "7d", "14d", "30d", "all"]));
}

#[test]
fn inbox_routing_payloads_decode_stored_events_without_new_optional_fields() {
    let old = json!({"previous":null,"current":"019a0000-0000-7000-8000-000000000001"});
    let event: SuggestionReroutedV1 = serde_json::from_value(old).unwrap();
    assert_eq!(event.status, None);
    let restored: TaskRestoredV1 = serde_json::from_value(json!({"status":"suggested"})).unwrap();
    assert!(restored.assignee_hint.is_none() && restored.owner_hint.is_none());
    let schema = serde_json::to_value(schemars::schema_for!(SuggestionReroutedV1)).unwrap();
    assert!(
        schema["required"]
            .as_array()
            .is_none_or(|required| !required.contains(&json!("status")))
    );
}
