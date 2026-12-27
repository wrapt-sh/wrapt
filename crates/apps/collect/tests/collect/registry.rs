//! DT6b I2: the registry check at the edge (PRD-07 PA-FR-09, PA-FR-10): the `schema_status`
//! stamping matrix, violation reasons, blocked events, strict mode, the registry's `pii` rules
//! and the counters that carry all of it. Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::fixtures::*;
use wrapt_analytics_api::CollectSnapshot;
use wrapt_analytics_ingest::rows::enums;
use wrapt_collect::consent::DropReason;
use wrapt_collect::counters::PropertyStats;
use wrapt_collect::pipeline::Outcome;
use wrapt_collect::registry::PiiAction;

/// The fixture snapshot with a registry for the fixture namespace.
#[allow(clippy::needless_pass_by_value)]
fn with_registry(strict: bool, events: Value) -> CollectSnapshot {
    let mut s = snapshot();
    s.registry = serde_json::from_value(json!([{
        "namespace": NAMESPACE, "strict": strict, "version": 3, "events": events
    }]))
    .unwrap();
    s
}

fn plan_events() -> Value {
    json!([
        {"name": "plan_selected", "status": "active", "properties": [
            {"name": "plan", "value_type": "string", "required": true,
             "allowed_values": ["team", "business"]},
            {"name": "seats", "value_type": "number"},
            {"name": "starts", "value_type": "datetime"},
            {"name": "tags", "value_type": "string[]"},
            {"name": "annual", "value_type": "boolean"}
        ]},
        {"name": "draft_thing", "status": "draft", "properties": []},
        {"name": "old_thing", "status": "deprecated", "properties": []},
        {"name": "gone_thing", "status": "blocked", "properties": []},
        {"name": "signup_done", "status": "active", "properties": [
            {"name": "email", "value_type": "string", "pii_class": "pii", "pii_rule": "remove"},
            {"name": "phone", "value_type": "string", "pii_class": "pii", "pii_rule": "hash"},
            {"name": "plan", "value_type": "string", "pii_class": "pseudonymous"}
        ]}
    ])
}

fn tracked(n: u32, event: &str, properties: Value) -> Value {
    let mut m = track(n, event, consent("not_required"));
    m["properties"] = properties;
    m
}

const PEPPER: &[u8] = b"fictional-edge-pepper-0001";

fn run_one(s: &CollectSnapshot, messages: Vec<Value>) -> Outcome {
    run_keyed(Some(PEPPER), s, messages)
}

/// Runs with the given edge pepper (`None`: the edge has none).
fn run_keyed(pepper: Option<&[u8]>, s: &CollectSnapshot, messages: Vec<Value>) -> Outcome {
    let pipeline = pipeline_with_pepper(b"").with_pii_pepper(pepper.map(<[u8]>::to_vec));
    run(&pipeline, s, &Req::browser("US"), messages)
}

fn phone_of(out: &Outcome) -> Option<String> {
    let props: Value = serde_json::from_str(&out.events[0].properties).unwrap();
    props["phone"].as_str().map(str::to_owned)
}

fn phone_event() -> Vec<Value> {
    vec![tracked(
        1,
        "signup_done",
        json!({"phone": "+49 30 1234567"}),
    )]
}

#[test]
fn the_hash_depends_on_the_key() {
    let s = with_registry(false, plan_events());
    let a1 = phone_of(&run_keyed(Some(b"pepper-one"), &s, phone_event())).unwrap();
    let a2 = phone_of(&run_keyed(Some(b"pepper-one"), &s, phone_event())).unwrap();
    let b = phone_of(&run_keyed(Some(b"pepper-two"), &s, phone_event())).unwrap();
    assert_eq!(a1, a2, "same pepper, namespace, property and value");
    assert_ne!(a1, b, "another pepper gives another pseudonym");
}

#[test]
fn the_hash_is_not_the_unkeyed_sha256() {
    use sha2::{Digest, Sha256};
    let s = with_registry(false, plan_events());
    let hashed = phone_of(&run_keyed(Some(PEPPER), &s, phone_event())).unwrap();
    let mut old = Sha256::new();
    old.update(NAMESPACE.as_bytes());
    old.update([0]);
    old.update(b"phone");
    old.update([0]);
    old.update(b"+49 30 1234567");
    let old: String = old.finalize()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    assert_ne!(
        hashed,
        format!("h1:{old}"),
        "a dictionary attack must not work"
    );
    assert!(
        hashed.starts_with("h1:") && hashed.len() == 3 + 32,
        "{hashed}"
    );
}

#[test]
fn without_a_pepper_a_hash_rule_removes_the_property() {
    let s = with_registry(false, plan_events());
    for pepper in [None, Some(&b""[..])] {
        let out = run_keyed(pepper, &s, phone_event());
        assert_eq!(phone_of(&out), None, "never emitted hashed");
        assert!(!out.events[0].properties.contains("1234567"));
        let key = PiiAction {
            event: "signup_done".to_owned(),
            property: "phone".to_owned(),
            action: "removed",
        };
        assert_eq!(out.schema.pii[&key], 1);
        assert_eq!(out.schema.pii.len(), 1);
    }
}

fn dropped(out: &Outcome, reason: DropReason) -> u64 {
    out.dropped.get(&reason).copied().unwrap_or(0)
}

#[test]
fn the_stamping_matrix() {
    let s = with_registry(false, plan_events());
    let out = run_one(
        &s,
        vec![
            tracked(1, "plan_selected", json!({"plan": "team", "seats": 5})),
            tracked(2, "never_heard_of", json!({})),
            tracked(3, "draft_thing", json!({})),
            tracked(4, "old_thing", json!({})),
            tracked(5, "plan_selected", json!({"seats": 5})),
            page(6, consent("not_required")),
        ],
    );
    let status: Vec<(i8, &str)> = out
        .events
        .iter()
        .map(|e| (e.schema_status, e.schema_reason.as_str()))
        .collect();
    assert_eq!(
        status,
        vec![
            (enums::SCHEMA_PLANNED, ""),
            (enums::SCHEMA_UNPLANNED, ""),
            (enums::SCHEMA_UNPLANNED, ""),
            (enums::SCHEMA_PLANNED, ""),
            (enums::SCHEMA_VIOLATION, "missing_required:plan"),
            // `$pageview` is a system event: planned without a definition.
            (enums::SCHEMA_PLANNED, ""),
        ]
    );
    assert!(out.dropped.is_empty());
    assert_eq!(out.schema.planned, 3);
    assert_eq!(out.schema.unplanned, 2);
    assert_eq!(out.schema.violations["missing_required"], 1);
}

#[test]
fn a_namespace_without_a_registry_stamps_unplanned() {
    let out = run_one(
        &snapshot(),
        vec![tracked(1, "plan_selected", json!({"plan": "team"}))],
    );
    assert_eq!(out.events[0].schema_status, enums::SCHEMA_UNPLANNED);
    // Without a plan even a system event is unplanned, as it was before the registry.
    let out = run_one(&snapshot(), vec![page(2, consent("not_required"))]);
    assert_eq!(out.events[0].schema_status, enums::SCHEMA_UNPLANNED);
    // Another namespace's registry does not apply.
    let mut s = with_registry(true, plan_events());
    s.registry[0].namespace = "other.example".to_owned();
    let out = run_one(
        &s,
        vec![tracked(1, "plan_selected", json!({"plan": "team"}))],
    );
    assert_eq!(out.events[0].schema_status, enums::SCHEMA_UNPLANNED);
    assert!(out.dropped.is_empty(), "strict is per namespace");
}

#[test]
fn violations_name_the_rule_and_the_property() {
    let s = with_registry(false, plan_events());
    let cases = [
        (
            json!({"plan": "team", "seats": "five"}),
            "type_mismatch:seats",
        ),
        (json!({"plan": 7}), "type_mismatch:plan"),
        (json!({"plan": "free"}), "value_not_allowed:plan"),
        (json!({"plan": null}), "missing_required:plan"),
        (
            json!({"plan": "team", "starts": "tomorrow"}),
            "type_mismatch:starts",
        ),
        (
            json!({"plan": "team", "tags": ["a", 2]}),
            "type_mismatch:tags",
        ),
        (
            json!({"plan": "team", "annual": "yes"}),
            "type_mismatch:annual",
        ),
    ];
    for (props, reason) in cases {
        let out = run_one(&s, vec![tracked(1, "plan_selected", props.clone())]);
        assert_eq!(
            out.events[0].schema_status,
            enums::SCHEMA_VIOLATION,
            "{props}"
        );
        assert_eq!(out.events[0].schema_reason, reason, "{props}");
    }
    // Valid values of every type, an extra property and a missing optional one.
    let ok = tracked(
        1,
        "plan_selected",
        json!({"plan": "business", "seats": 3.5, "starts": "2026-10-27T10:00:00Z",
               "tags": ["x"], "annual": true, "extra": {"anything": 1}}),
    );
    let out = run_one(&s, vec![ok]);
    assert_eq!(out.events[0].schema_status, enums::SCHEMA_PLANNED);
    assert_eq!(out.events[0].schema_reason, "");
}

#[test]
fn allowed_values_compare_numbers_and_booleans_by_their_text() {
    let mut s = with_registry(false, plan_events());
    s.registry[0].events[0].properties[1].allowed_values = vec!["3".to_owned(), "5".to_owned()];
    let ok = run_one(
        &s,
        vec![tracked(
            1,
            "plan_selected",
            json!({"plan": "team", "seats": 5}),
        )],
    );
    assert_eq!(ok.events[0].schema_status, enums::SCHEMA_PLANNED);
    let bad = run_one(
        &s,
        vec![tracked(
            1,
            "plan_selected",
            json!({"plan": "team", "seats": 4}),
        )],
    );
    assert_eq!(bad.events[0].schema_reason, "value_not_allowed:seats");
}

#[test]
fn blocked_events_are_dropped_and_counted() {
    let s = with_registry(false, plan_events());
    let out = run_one(
        &s,
        vec![
            tracked(1, "gone_thing", json!({})),
            tracked(2, "gone_thing", json!({})),
            tracked(3, "plan_selected", json!({"plan": "team"})),
        ],
    );
    assert_eq!(out.events.len(), 1);
    assert_eq!(dropped(&out, DropReason::EventBlocked), 2);
    assert_eq!(
        out.accepted(),
        3,
        "a drop is accepted: the sender cannot act on it"
    );
    // Blocked events are not part of the schema counts.
    assert_eq!(out.schema.planned, 1);
    assert_eq!(DropReason::EventBlocked.as_str(), "event_blocked");
}

#[test]
fn a_deprecated_event_is_blocked_from_its_block_date() {
    let mut s = with_registry(false, plan_events());
    // The pipeline's clock is the request's `received_at`: 2026-10-27T10:00:00Z.
    s.registry[0].events[2].block_after = Some("2026-10-27T09:00:00Z".parse().unwrap());
    let out = run_one(&s, vec![tracked(1, "old_thing", json!({}))]);
    assert!(out.events.is_empty());
    assert_eq!(dropped(&out, DropReason::EventBlocked), 1);
    s.registry[0].events[2].block_after = Some("2026-10-28T09:00:00Z".parse().unwrap());
    let out = run_one(&s, vec![tracked(1, "old_thing", json!({}))]);
    assert_eq!(out.events.len(), 1);
    assert_eq!(out.events[0].schema_status, enums::SCHEMA_PLANNED);
}

#[test]
fn strict_mode_drops_unplanned_events_and_violations() {
    let s = with_registry(true, plan_events());
    let out = run_one(
        &s,
        vec![
            tracked(1, "plan_selected", json!({"plan": "team"})),
            tracked(2, "never_heard_of", json!({})),
            tracked(3, "draft_thing", json!({})),
            tracked(4, "plan_selected", json!({"seats": 5})),
            page(5, consent("not_required")),
        ],
    );
    assert_eq!(
        out.events.len(),
        2,
        "the planned event and the system event"
    );
    assert_eq!(dropped(&out, DropReason::SchemaUnplanned), 2);
    assert_eq!(dropped(&out, DropReason::SchemaViolation), 1);
    // The checks still count what they found.
    assert_eq!(out.schema.planned, 2);
    assert_eq!(out.schema.unplanned, 2);
    assert_eq!(out.schema.violations["missing_required"], 1);
    assert!(out.rejected.is_empty());
}

#[test]
fn pii_properties_are_removed_or_hashed_and_counted_per_event_and_property() {
    let s = with_registry(false, plan_events());
    let out = run_one(
        &s,
        vec![
            tracked(
                1,
                "signup_done",
                json!({"email": "maya@mail.shop.example", "phone": "+49 30 1234567", "plan": "team", "note": "ok"}),
            ),
            tracked(2, "signup_done", json!({"phone": "+49 30 1234567"})),
        ],
    );
    let first: Value = serde_json::from_str(&out.events[0].properties).unwrap();
    assert!(first.get("email").is_none(), "removed: {first}");
    assert_eq!(first["plan"], "team");
    assert_eq!(first["note"], "ok");
    let hashed = first["phone"].as_str().unwrap();
    assert!(
        hashed.starts_with("h1:") && hashed.len() == 3 + 32,
        "{hashed}"
    );
    assert!(!out.events[0].properties.contains("1234567"));
    assert!(!out.events[0].properties.contains("maya@"));
    // The same value hashes alike across events.
    let second: Value = serde_json::from_str(&out.events[1].properties).unwrap();
    assert_eq!(second["phone"], first["phone"]);
    let key = |property: &str, action: &'static str| PiiAction {
        event: "signup_done".to_owned(),
        property: property.to_owned(),
        action,
    };
    assert_eq!(out.schema.pii[&key("email", "removed")], 1);
    assert_eq!(out.schema.pii[&key("phone", "hashed")], 2);
    assert_eq!(
        out.schema.pii.len(),
        2,
        "pseudonymous and plain properties stay"
    );
}

#[test]
fn a_hash_differs_by_namespace_and_property() {
    let s = with_registry(false, plan_events());
    let a = run_one(
        &s,
        vec![tracked(
            1,
            "signup_done",
            json!({"phone": "+49 30 1234567"}),
        )],
    );
    let mut other = with_registry(false, plan_events());
    other.registry[0].namespace = "other.example".to_owned();
    other.properties[0].namespace = "other.example".to_owned();
    let b = run_one(
        &other,
        vec![tracked(
            1,
            "signup_done",
            json!({"phone": "+49 30 1234567"}),
        )],
    );
    assert_ne!(a.events[0].properties, b.events[0].properties);
}

#[test]
fn a_pii_property_of_an_event_that_violates_is_still_removed() {
    let s = with_registry(false, plan_events());
    // `phone` has the wrong type: a violation, and the value is hashed all the same.
    let out = run_one(
        &s,
        vec![tracked(
            1,
            "signup_done",
            json!({"email": 5, "phone": 12345}),
        )],
    );
    assert_eq!(out.events[0].schema_status, enums::SCHEMA_VIOLATION);
    assert_eq!(out.events[0].schema_reason, "type_mismatch:email");
    let props: Value = serde_json::from_str(&out.events[0].properties).unwrap();
    assert!(props.get("email").is_none());
    assert!(props["phone"].as_str().unwrap().starts_with("h1:"));
}

#[test]
fn the_counters_carry_the_schema_figures_per_reason() {
    let s = with_registry(true, plan_events());
    let stats = PropertyStats::default();
    let out = run_one(
        &s,
        vec![
            tracked(1, "plan_selected", json!({"plan": "team"})),
            tracked(2, "plan_selected", json!({"plan": "free"})),
            tracked(3, "never_heard_of", json!({})),
            tracked(4, "gone_thing", json!({})),
            tracked(5, "signup_done", json!({"email": "maya@mail.shop.example"})),
        ],
    );
    stats.record_outcome(PROPERTY_ID, &out);
    let c = &stats.totals()[&PROPERTY_ID];
    assert_eq!((c.schema_planned, c.schema_unplanned), (2, 1));
    assert_eq!(c.schema_violations["value_not_allowed"], 1);
    assert_eq!(c.dropped["schema_violation"], 1);
    assert_eq!(c.dropped["schema_unplanned"], 1);
    assert_eq!(c.dropped["event_blocked"], 1);
    assert_eq!(c.registry_pii.values().sum::<u64>(), 1);
    // A report carries only what changed since the last one.
    let report = stats.take_report();
    assert_eq!(report[&PROPERTY_ID].schema_planned, 2);
    assert!(stats.take_report().is_empty());
    stats.record_outcome(PROPERTY_ID, &out);
    let again = stats.take_report();
    assert_eq!(
        again[&PROPERTY_ID].schema_violations["value_not_allowed"],
        1
    );
}
