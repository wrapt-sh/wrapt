//! `SubjectIdentifiers` normal form and hashable identifiers.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use uuid::Uuid;
use wrapt_privacy_api::{IdentifierKind, SubjectIdentifiers, SubjectKind};

#[test]
fn normalizes_lowercases_trims_dedupes_sorts() {
    let id = Uuid::from_u128(7);
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![id, id];
    s.emails = vec![
        " Rowan.Vale@Wrapt.Example ".into(),
        "rowan.vale@wrapt.example".into(),
        "".into(),
        "a@wrapt.example".into(),
    ];
    s.names = vec!["  Rowan Vale ".into(), "Rowan Vale".into()];
    s.handles = vec!["Rowan".into(), "@ROWAN".into(), "@".into()];
    s.person_refs = vec![" P-1 ".into()];
    let n = s.normalized();
    assert_eq!(n.user_ids, vec![id]);
    assert_eq!(
        n.emails,
        vec!["a@wrapt.example", "rowan.vale@wrapt.example"]
    );
    assert_eq!(n.names, vec!["Rowan Vale"]);
    assert_eq!(n.handles, vec!["@rowan"]);
    assert_eq!(n.person_refs, vec!["P-1"]);
    assert_eq!(n.normalized(), n, "normalization is idempotent");
}

#[test]
fn is_empty_ignores_blank_values() {
    let mut s = SubjectIdentifiers::new(SubjectKind::Visitor);
    assert!(s.is_empty());
    s.emails = vec!["  ".into()];
    assert!(s.is_empty());
    s.visitor_ids = vec!["v-1".into()];
    assert!(!s.is_empty());
}

#[test]
fn hashable_excludes_names_and_handles() {
    let id = Uuid::from_u128(9);
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.user_ids = vec![id];
    s.emails = vec!["Rowan@Wrapt.Example".into()];
    s.names = vec!["Rowan Vale".into()];
    s.handles = vec!["@rowan".into()];
    s.person_refs = vec!["P-3".into()];
    s.visitor_ids = vec!["v-1".into()];
    s.stripe_customer_ids = vec!["cus_1".into()];
    assert_eq!(
        s.hashable(),
        vec![
            (IdentifierKind::Email, "rowan@wrapt.example".to_owned()),
            (IdentifierKind::UserId, id.to_string()),
            (IdentifierKind::PersonRef, "P-3".to_owned()),
            (IdentifierKind::VisitorId, "v-1".to_owned()),
            (IdentifierKind::StripeCustomer, "cus_1".to_owned()),
        ]
    );
}

#[test]
fn serde_uses_snake_case_and_defaults() {
    let s: SubjectIdentifiers =
        serde_json::from_str(r#"{"kind":"external_person","emails":["a@b.example"]}"#).unwrap();
    assert_eq!(s.kind, SubjectKind::ExternalPerson);
    assert!(s.names.is_empty());
    assert_eq!(IdentifierKind::StripeCustomer.as_str(), "stripe_customer");
    assert_eq!(
        IdentifierKind::parse("person_ref"),
        Some(IdentifierKind::PersonRef)
    );
}
