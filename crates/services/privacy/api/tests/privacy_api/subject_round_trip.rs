//! The namespaced Analytics identifiers on `SubjectIdentifiers` (DR2a): they round-trip, are
//! optional on the wire, add no keys when empty and are never hashable.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use wrapt_privacy_api::{SubjectIdentifiers, SubjectKind};

fn with_namespaces() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec!["rowan@wrapt.example".into()];
    s.user_ids_by_namespace
        .insert("acme.example".into(), vec!["u-1".into(), "u-2".into()]);
    s.anonymous_ids_by_namespace
        .insert("Acme.Example".into(), vec!["anon-1".into()]);
    s
}

#[test]
fn namespaced_ids_serialise_and_deserialise_equal() {
    let s = with_namespaces();
    let back: SubjectIdentifiers =
        serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
    assert_eq!(back, s);
}

#[test]
fn json_without_the_fields_deserialises_with_them_empty() {
    let s: SubjectIdentifiers =
        serde_json::from_value(json!({"kind": "visitor", "visitor_ids": ["v1"]})).unwrap();
    assert!(s.user_ids_by_namespace.is_empty());
    assert!(s.anonymous_ids_by_namespace.is_empty());
}

#[test]
fn a_value_without_them_has_no_new_keys() {
    let v = serde_json::to_value(SubjectIdentifiers::new(SubjectKind::Staff)).unwrap();
    let keys = v.as_object().unwrap();
    assert!(!keys.contains_key("user_ids_by_namespace"));
    assert!(!keys.contains_key("anonymous_ids_by_namespace"));
}

#[test]
fn normal_form_keeps_keys_and_cleans_values_and_is_not_hashable() {
    let mut s = with_namespaces();
    s.user_ids_by_namespace.insert(
        "acme.example".into(),
        vec![" u-2 ".into(), "u-1".into(), "u-1".into(), "".into()],
    );
    s.anonymous_ids_by_namespace
        .insert("empty.example".into(), vec!["  ".into()]);
    let n = s.normalized();
    assert_eq!(n.user_ids_by_namespace["acme.example"], vec!["u-1", "u-2"]);
    assert!(n.anonymous_ids_by_namespace.contains_key("Acme.Example"));
    assert!(!n.anonymous_ids_by_namespace.contains_key("empty.example"));
    assert_eq!(s.hashable().len(), 1, "only the email is hashable");

    let mut only_ns = SubjectIdentifiers::new(SubjectKind::Visitor);
    assert!(only_ns.is_empty());
    only_ns
        .anonymous_ids_by_namespace
        .insert("acme.example".into(), vec!["a".into()]);
    assert!(!only_ns.is_empty());
}
