//! The annotation contract (plan DT6 A1): validation of a manual annotation, the scope limits,
//! the kind, origin and source sets and the wire names.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use garde::Validate;
use serde_json::{Value, json};
use wrapt_analytics_api::{
    AnnotationKind, AnnotationOrigin, AnnotationScope, AnnotationSource, AutoAnnotation,
    ImpactQuery, NewAnnotation,
};

fn new(extra: &Value) -> NewAnnotation {
    let mut base = json!({
        "kind": "release",
        "at": "2026-10-01T10:00:00Z",
        "label": "Server-side CLI ingestion"
    });
    for (k, v) in extra.as_object().unwrap() {
        base[k] = v.clone();
    }
    serde_json::from_value(base).unwrap()
}

fn paths(report: &garde::Report) -> Vec<String> {
    report.iter().map(|(p, _)| p.to_string()).collect()
}

#[test]
fn a_minimal_manual_annotation_is_valid() {
    new(&json!({})).validate().unwrap();
}

#[test]
fn the_label_is_one_to_two_hundred_characters() {
    assert!(new(&json!({"label": ""})).validate().is_err());
    assert!(new(&json!({"label": "é".repeat(200)})).validate().is_ok());
    let err = new(&json!({"label": "é".repeat(201)}))
        .validate()
        .unwrap_err();
    assert_eq!(paths(&err), ["label"]);
}

#[test]
fn ends_at_must_be_after_at() {
    assert!(
        new(&json!({"ends_at": "2026-10-01T10:00:00Z"}))
            .validate()
            .is_err()
    );
    assert!(
        new(&json!({"ends_at": "2026-10-01T09:00:00Z"}))
            .validate()
            .is_err()
    );
    let err = new(&json!({"ends_at": "2026-10-01T09:00:00Z"}))
        .validate()
        .unwrap_err();
    assert_eq!(paths(&err), ["ends_at"]);
    new(&json!({"ends_at": "2026-10-01T10:00:01Z"}))
        .validate()
        .unwrap();
}

#[test]
fn the_ref_is_at_most_three_hundred_characters() {
    new(&json!({"ref": "x".repeat(300)})).validate().unwrap();
    assert!(new(&json!({"ref": "x".repeat(301)})).validate().is_err());
    assert!(new(&json!({"ref": ""})).validate().is_err());
}

#[test]
fn each_scope_list_holds_at_most_twenty_entries() {
    let twenty: Vec<String> = (0..20).map(|n| format!("p{n}")).collect();
    let twenty_one: Vec<String> = (0..21).map(|n| format!("p{n}")).collect();
    for field in ["properties", "events", "paths"] {
        new(&json!({"scope": {field: twenty}})).validate().unwrap();
        let err = new(&json!({"scope": {field: twenty_one}}))
            .validate()
            .unwrap_err();
        assert_eq!(paths(&err), [format!("scope.{field}")]);
    }
    assert!(new(&json!({"scope": {"events": [""]}})).validate().is_err());
}

#[test]
fn the_namespace_is_one_to_a_hundred_characters() {
    new(&json!({"namespace": "toucan"})).validate().unwrap();
    assert!(new(&json!({"namespace": ""})).validate().is_err());
    assert!(
        new(&json!({"namespace": "n".repeat(101)}))
            .validate()
            .is_err()
    );
}

#[test]
fn kinds_origins_and_sources_are_closed_sets() {
    for kind in [
        "release",
        "experiment",
        "flag",
        "campaign",
        "incident",
        "data",
    ] {
        let parsed: AnnotationKind = serde_json::from_value(json!(kind)).unwrap();
        assert_eq!(parsed.as_str(), kind);
        assert_eq!(AnnotationKind::parse(kind), Some(parsed));
    }
    assert!(serde_json::from_value::<AnnotationKind>(json!("deploy")).is_err());
    for origin in ["app_version", "task", "campaign", "manual"] {
        let parsed: AnnotationOrigin = serde_json::from_value(json!(origin)).unwrap();
        assert_eq!(parsed.as_str(), origin);
    }
    assert!(serde_json::from_value::<AnnotationOrigin>(json!("agent")).is_err());
    for source in ["auto", "manual"] {
        let parsed: AnnotationSource = serde_json::from_value(json!(source)).unwrap();
        assert_eq!(parsed.as_str(), source);
    }
}

#[test]
fn unknown_fields_are_refused() {
    let bad =
        json!({"kind": "release", "at": "2026-10-01T10:00:00Z", "label": "x", "source": "auto"});
    assert!(serde_json::from_value::<NewAnnotation>(bad).is_err());
    assert!(serde_json::from_value::<AnnotationScope>(json!({"hosts": []})).is_err());
}

#[test]
fn an_automatic_annotation_needs_an_automatic_origin_and_a_dedupe_key() {
    let auto = |origin: &str, key: &str| -> AutoAnnotation {
        serde_json::from_value(json!({
            "dedupe_key": key, "kind": "release", "origin": origin, "namespace": null,
            "at": "2026-10-01T10:00:00Z", "ends_at": null,
            "scope": {"properties": [], "events": [], "paths": []},
            "ref": "T-1", "label": "Done", "source_entity_id": null
        }))
        .unwrap()
    };
    auto("task", "task:1").validate().unwrap();
    assert!(auto("manual", "task:1").validate().is_err());
    assert!(auto("task", "").validate().is_err());
}

#[test]
fn the_impact_query_reads_both_shapes() {
    let by: ImpactQuery = serde_json::from_value(json!({
        "annotation_id": "0192a000-0000-7000-8000-000000000001", "metric_keys": ["MET-1"]
    }))
    .unwrap();
    assert!(matches!(by, ImpactQuery::ByAnnotation { .. }));
    let moved: ImpactQuery = serde_json::from_value(json!({
        "metric_key": "MET-1", "from": "2026-09-01T00:00:00Z", "to": "2026-10-01T00:00:00Z"
    }))
    .unwrap();
    assert!(matches!(moved, ImpactQuery::WhatMoved { .. }));
}
