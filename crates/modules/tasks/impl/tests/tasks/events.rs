//! Fixture-event tests for every activity registration and its exported schema.

use rstest::rstest;
use serde_json::{Value, json};
use wrapt_events::{Event, Events};

fn snapshot() -> Value {
    json!({"number":42,"title":"Fictional title","type":"dev","status":"todo","priority":"none",
        "rank":"a0","description_rev":0,"description_bytes":0,"custom":{},"origin_channel":"api"})
}

fn acl() -> Value {
    json!({"visibility":"restricted","principals":[],"data_class":null})
}

fn relation() -> Value {
    json!({"id":"019a0000-0000-7000-8000-000000000010","kind":"blocks",
        "target_id":"019a0000-0000-7000-8000-000000000043","target":"T-43","acl":acl()})
}

fn event(event_type: &str, payload: Value) -> Event {
    let mut envelope = json!({
        "id":"019a0000-0000-7000-8000-000000000002","type":event_type,"schema_version":1,
        "occurred_at":"2026-10-24T12:00:00Z",
        "actor":{"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"tasks.fixture"},
        "subject":{"ref":"T-42","id":"019a0000-0000-7000-8000-000000000042","version":2},
        "payload":null,"facets":null,"causation_id":null,
        "correlation_id":"019a0000-0000-7000-8000-000000000003","client_key":null,
        "traceparent":null,"acl":acl(),"feed_seq":0
    });
    envelope["payload"] = payload;
    serde_json::from_value(envelope).unwrap()
}

#[rstest]
#[case::created("tasks.task.created", snapshot())]
#[case::suggested("tasks.task.suggested", {let mut v=snapshot();v["status"]=json!("suggested");v["suggested_by"]=json!({"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"tasks.fixture"});v})]
#[case::updated("tasks.task.updated",json!({"changes":{"title":{"from":"Fictional old","to":"Fictional new"},"description":{"from_rev":1,"to_rev":2}}}))]
#[case::accepted("tasks.task.suggestion_accepted",json!({"status":"todo"}))]
#[case::dismissed("tasks.task.suggestion_dismissed",json!({"reason":"superseded"}))]
#[case::visibility("tasks.task.visibility_changed",json!({"acl":acl()}))]
#[case::archived("tasks.task.archived",json!({}))]
#[case::unarchived("tasks.task.unarchived",json!({}))]
#[case::deleted("tasks.task.deleted",json!({}))]
#[case::restored("tasks.task.restored",json!({"status":"suggested"}))]
#[case::relation_added("tasks.relation.added", relation())]
#[case::relation_removed("tasks.relation.removed", relation())]
#[case::parent("tasks.task.parent_changed",json!({"previous":null,"current":"T-43","previous_id":null,"current_id":"019a0000-0000-7000-8000-000000000043","acl":acl()}))]
#[test]
fn every_activity_fixture_has_one_entry_with_lossless_data(
    #[case] event_type: &str,
    #[case] payload: Value,
) {
    let module = wrapt_tasks::module_events();
    let describer = module.describer.clone().unwrap();
    let events = Events::builder().module(module).build().unwrap();
    let catalog = events.catalog();
    let info = catalog.iter().find(|i| i.event_type == event_type).unwrap();
    assert!(info.activity);
    assert_eq!(info.newest_version, 1);
    let schema = info.versions[0].schema.clone().to_value();
    let validator = jsonschema::validator_for(&schema).unwrap();
    assert!(
        validator.is_valid(&payload),
        "{event_type}: {:?}",
        validator
            .iter_errors(&payload)
            .map(|e| e.to_string())
            .collect::<Vec<_>>()
    );
    let event = event(event_type, payload);
    let entries = describer.describe(&event);
    assert_eq!(entries.len(), 1);
    assert!(entries[0].summary.contains("[[T-42]]"));
    assert!(
        !entries[0].summary.contains("Fictional"),
        "summaries use refs, not titles"
    );
    assert_eq!(entries[0].data, event.payload);
    if event_type.starts_with("tasks.relation.") || event_type.ends_with("parent_changed") {
        assert_eq!(
            entries[0].related_ids,
            ["019a0000-0000-7000-8000-000000000043"
                .parse::<uuid::Uuid>()
                .unwrap()]
        );
        assert_eq!(entries[0].data["acl"], acl());
    }
}

#[test]
fn the_catalog_has_all_26_events_and_only_the_16_activity_types() {
    let events = Events::builder()
        .module(wrapt_tasks::module_events())
        .build()
        .unwrap();
    let catalog = events.catalog();
    assert_eq!(catalog.len(), 26);
    assert_eq!(catalog.iter().filter(|e| e.activity).count(), 16);
    for info in catalog {
        assert_eq!(info.module, "tasks");
        assert_eq!(info.versions.len(), 1);
        assert_eq!(info.newest_version, 1);
    }
}

#[test]
fn malformed_and_non_activity_events_produce_no_entry() {
    let d = wrapt_tasks::module_events().describer.unwrap();
    for (name, payload) in [
        ("tasks.task.created", json!({"title":7})),
        ("tasks.task.updated", json!({"changes":true})),
        (
            "tasks.task.status_changed",
            json!({"from":"todo","to":"done"}),
        ),
        (
            "tasks.task.suggestion_rerouted",
            json!({"previous":null,"current":null}),
        ),
        ("tasks.task.unknown", json!({})),
    ] {
        assert!(d.describe(&event(name, payload)).is_empty(), "{name}");
    }
}
