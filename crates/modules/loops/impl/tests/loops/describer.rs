//! Fixture-event tests for the activity describer and the event catalog.

use rstest::rstest;
use serde_json::{Value, json};
use wrapt_events::{Event, Events};

fn acl() -> Value {
    json!({"visibility":"org","principals":[],"data_class":null})
}

fn event(event_type: &str, reference: &str, payload: Value) -> Event {
    let mut envelope = json!({
        "id":"019a0000-0000-7000-8000-000000000002","type":event_type,"schema_version":1,
        "occurred_at":"2026-10-25T12:00:00Z",
        "actor":{"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"loops.fixture"},
        "subject":{"ref":reference,"id":"019a0000-0000-7000-8000-000000000042","version":2},
        "payload":null,"facets":null,"causation_id":null,
        "correlation_id":"019a0000-0000-7000-8000-000000000003","client_key":null,
        "traceparent":null,"acl":acl(),"feed_seq":0
    });
    envelope["payload"] = payload;
    serde_json::from_value(envelope).unwrap()
}

fn run_payload(status: &str, mode: &str) -> Value {
    json!({
        "run_ref":"L-1/run-3","loop_key":"L-1","loop_id":"019a0000-0000-7000-8000-000000000042",
        "run_number":3,"mode":mode,"status":status,"trigger_kind":"cron","error_class":"timeout",
        "queued_at":"2026-10-25T12:00:00Z","started_at":"2026-10-25T12:00:01Z",
        "finished_at":"2026-10-25T12:10:00Z"
    })
}

#[rstest]
#[case::created("loops.loop.created", "L-1", json!({"number":1,"name":"Fictional name","owner_id":"019a0000-0000-7000-8000-000000000001","class":"workflow","template":"weekly_digest@1"}))]
#[case::renamed("loops.loop.updated", "L-1", json!({"changes":{"name":{"from":"Fictional old","to":"Fictional new"}}}))]
#[case::draft_saved("loops.loop.updated", "L-1", json!({"changes":{"draft_version":{"from":null,"to":"2"}}}))]
#[case::published("loops.loop.version_published", "L-1", json!({"version":2,"class":"sandbox","previous_version":1,"activated":false}))]
#[case::paused("loops.loop.paused", "L-1", json!({"cause":"frozen","reason":"Fictional incident","cancel_running":false}))]
#[case::resumed("loops.loop.resumed", "L-1", json!({"previous_cause":"manual"}))]
#[case::archived("loops.loop.archived", "L-1", json!({}))]
#[case::run_failed("loops.run.failed", "L-1/run-3", run_payload("failed", "normal"))]
#[test]
fn every_activity_fixture_has_one_entry_that_uses_refs_not_content(
    #[case] event_type: &str,
    #[case] reference: &str,
    #[case] payload: Value,
) {
    let module = wrapt_loops::module_events();
    let describer = module.describer.clone().unwrap();
    let events = Events::builder().module(module).build().unwrap();
    let catalog = events.catalog();
    let info = catalog.iter().find(|i| i.event_type == event_type).unwrap();
    assert!(info.activity);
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
    let entries = describer.describe(&event(event_type, reference, payload));
    assert_eq!(entries.len(), 1, "{event_type}");
    let summary = &entries[0].summary;
    assert!(summary.contains(&format!("[[{reference}]]")), "{summary}");
    assert!(
        !summary.contains("Fictional"),
        "summaries carry refs, not names: {summary}"
    );
    if event_type == "loops.run.failed" {
        assert_eq!(
            entries[0].related_ids,
            ["019a0000-0000-7000-8000-000000000042"
                .parse::<uuid::Uuid>()
                .unwrap()]
        );
        assert!(entries[0].notable);
        assert!(summary.contains("[[L-1]]"));
    }
}

#[test]
fn the_catalog_has_the_13_events_and_the_7_activity_types() {
    let events = Events::builder()
        .module(wrapt_loops::module_events())
        .build()
        .unwrap();
    let catalog = events.catalog();
    assert_eq!(catalog.len(), 13);
    let mut activity: Vec<_> = catalog
        .iter()
        .filter(|e| e.activity)
        .map(|e| &*e.event_type)
        .collect();
    activity.sort_unstable();
    assert_eq!(
        activity,
        [
            "loops.loop.archived",
            "loops.loop.created",
            "loops.loop.paused",
            "loops.loop.resumed",
            "loops.loop.updated",
            "loops.loop.version_published",
            "loops.run.failed"
        ]
    );
    for info in catalog {
        assert_eq!(info.module, "loops");
        // The run events have a second version for the `event` trigger kind and the pause
        // events one for the `moving` cause (ADR-0006).
        let versions: u16 = if info.event_type.starts_with("loops.run.")
            || info.event_type == "loops.loop.paused"
            || info.event_type == "loops.loop.resumed"
        {
            2
        } else {
            1
        };
        assert_eq!(
            info.versions.len(),
            usize::from(versions),
            "{}",
            info.event_type
        );
        assert_eq!(info.newest_version, versions, "{}", info.event_type);
    }
}

#[test]
fn test_run_failures_malformed_and_other_events_produce_no_entry() {
    let d = wrapt_loops::module_events().describer.unwrap();
    for (name, reference, payload) in [
        (
            "loops.run.failed",
            "L-1/run-3",
            run_payload("failed", "test"),
        ),
        ("loops.loop.created", "L-1", json!({"number":"x"})),
        ("loops.loop.updated", "L-1", json!({"changes":true})),
        (
            "loops.run.succeeded",
            "L-1/run-3",
            run_payload("succeeded", "normal"),
        ),
        (
            "loops.run.queued",
            "L-1/run-3",
            run_payload("queued", "normal"),
        ),
        ("loops.loop.unknown", "L-1", json!({})),
    ] {
        assert!(
            d.describe(&event(name, reference, payload)).is_empty(),
            "{name}"
        );
    }
}

#[test]
fn run_payloads_carry_no_content_fields() {
    let events = Events::builder()
        .module(wrapt_loops::module_events())
        .build()
        .unwrap();
    let catalog = events.catalog();
    for info in catalog
        .iter()
        .filter(|i| i.event_type.starts_with("loops.run."))
    {
        let schema = info.versions[0].schema.clone().to_value();
        let props = schema["properties"].as_object().unwrap();
        for forbidden in ["summary", "result", "error_message", "log", "output"] {
            assert!(
                !props.contains_key(forbidden),
                "{} has {forbidden}",
                info.event_type
            );
        }
        for required in [
            "run_ref",
            "loop_key",
            "run_number",
            "mode",
            "status",
            "trigger_kind",
        ] {
            assert!(
                props.contains_key(required),
                "{} lacks {required}",
                info.event_type
            );
        }
    }
}
