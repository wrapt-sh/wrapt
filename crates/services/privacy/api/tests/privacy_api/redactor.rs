//! `Redactor` (plan D3): literal, case-insensitive, word-bounded redaction.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use wrapt_privacy_api::{PrivacyError, Redactor, SubjectIdentifiers, SubjectKind};

fn subject() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.emails = vec!["rowan.vale@wrapt.example".into()];
    s.names = vec!["Rowan Vale".into()];
    s.handles = vec!["@rowan".into()];
    s.person_refs = vec!["P-12".into()];
    s
}

#[test]
fn matches_case_insensitively() {
    let r = Redactor::new(&subject()).unwrap();
    assert_eq!(
        r.redact("Ping ROWAN VALE or Rowan.Vale@Wrapt.Example")
            .as_deref(),
        Some("Ping [erased] or [erased]")
    );
    assert!(r.matches("cc @Rowan"));
}

#[test]
fn matches_unicode_names() {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.names = vec!["Zoë Ørsted".into()];
    let r = Redactor::new(&s).unwrap();
    assert_eq!(
        r.redact("met zoë ørsted today").as_deref(),
        Some("met [erased] today")
    );
    assert_eq!(
        r.redact("met ZOË ØRSTED.").as_deref(),
        Some("met [erased].")
    );
    assert_eq!(r.redact("met Zoe Orsted"), None);
}

#[test]
fn respects_word_boundaries() {
    let r = Redactor::new(&subject()).unwrap();
    assert_eq!(r.redact("Rowan Valentine wrote this"), None);
    assert_eq!(r.redact("see P-123"), None);
    assert_eq!(
        r.redact("see P-12, P-12.").as_deref(),
        Some("see [erased], [erased].")
    );
    assert_eq!(r.redact("x@rowanx"), None);
    assert_eq!(
        r.redact("@rowan's task").as_deref(),
        Some("[erased]'s task")
    );
    // Adjacent matches and a later valid match after an invalid one.
    assert_eq!(
        r.redact("Rowan Valentine, Rowan Vale").as_deref(),
        Some("Rowan Valentine, [erased]")
    );
    assert_eq!(
        r.redact("rowan.vale@wrapt.example,rowan.vale@wrapt.example")
            .as_deref(),
        Some("[erased],[erased]")
    );
}

#[test]
fn merges_overlapping_matches() {
    let r = Redactor::new(&subject()).unwrap();
    // The name and the handle overlap nowhere; the email contains neither as a bounded word
    // except `rowan` after a dot, which is not an identifier.
    assert_eq!(
        r.redact("Rowan Vale <rowan.vale@wrapt.example>").as_deref(),
        Some("[erased] <[erased]>")
    );
}

#[test]
fn unchanged_text_is_none() {
    let r = Redactor::new(&subject()).unwrap();
    assert_eq!(r.redact("nothing to see"), None);
    assert!(!r.matches(""));
}

#[test]
fn json_walk_keeps_structure() {
    let r = Redactor::new(&subject()).unwrap();
    let mut v = json!({
        "Rowan Vale": 1,
        "title": "Call Rowan Vale",
        "list": ["a", "@rowan", 3, null, true],
        "nested": { "email": "rowan.vale@wrapt.example", "other": "keep" },
    });
    assert!(r.redact_json(&mut v));
    assert_eq!(
        v,
        json!({
            "Rowan Vale": 1,
            "title": "Call [erased]",
            "list": ["a", "[erased]", 3, null, true],
            "nested": { "email": "[erased]", "other": "keep" },
        })
    );
    let mut same = json!({"a": ["b", {"c": "d"}], "n": 1});
    let before = same.clone();
    assert!(!r.redact_json(&mut same));
    assert_eq!(same, before);
}

#[test]
fn like_patterns_escape_wildcards() {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec!["a_b%c@x.example".into()];
    s.names = vec!["Back\\slash".into()];
    let r = Redactor::new(&s).unwrap();
    let mut p = r.like_patterns();
    p.sort();
    assert_eq!(
        p,
        vec![
            "%Back\\\\slash%".to_owned(),
            "%a\\_b\\%c@x.example%".to_owned()
        ]
    );
}

#[test]
fn refuses_noise() {
    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.names = vec!["Al".into()];
    assert!(matches!(Redactor::new(&s), Err(PrivacyError::Invalid(_))));

    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.handles = vec!["rowan".into()];
    assert!(matches!(Redactor::new(&s), Err(PrivacyError::Invalid(_))));

    let mut s = SubjectIdentifiers::new(SubjectKind::Staff);
    s.handles = vec!["@".into()];
    assert!(matches!(Redactor::new(&s), Err(PrivacyError::Invalid(_))));
}

#[test]
fn empty_redactor_matches_nothing() {
    let r = Redactor::new(&SubjectIdentifiers::new(SubjectKind::Visitor)).unwrap();
    assert!(r.is_empty());
    assert_eq!(r.redact("anything"), None);
    assert!(r.like_patterns().is_empty());
}
