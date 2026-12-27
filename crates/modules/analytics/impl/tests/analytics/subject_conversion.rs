//! Analytics' subject and the privacy subject convert both ways (DR2a): nothing Analytics' type
//! holds is lost, namespaces included.

use wrapt_analytics::privacy_subject::{from_subject, to_subject};
use wrapt_analytics_api::SubjectIdentifiers as Local;
use wrapt_privacy_api::{SubjectIdentifiers, SubjectKind};

fn local() -> Local {
    let mut s = Local {
        emails: vec!["rowan@wrapt.example".into()],
        crm_person_refs: vec!["P-12".into()],
        ..Local::default()
    };
    s.user_ids
        .insert("acme.example".into(), vec!["u-1".into(), "u-2".into()]);
    s.anonymous_ids
        .insert("acme.example".into(), vec!["anon-1".into()]);
    s.anonymous_ids
        .insert("other.example".into(), vec!["anon-2".into()]);
    s
}

#[test]
fn local_to_privacy_and_back_loses_nothing() {
    let wide = to_subject(&local());
    assert_eq!(wide.kind, SubjectKind::ExternalPerson);
    assert_eq!(wide.emails, local().emails);
    assert_eq!(wide.person_refs, local().crm_person_refs);
    assert_eq!(wide.user_ids_by_namespace, local().user_ids);
    assert_eq!(wide.anonymous_ids_by_namespace, local().anonymous_ids);
    assert_eq!(from_subject(&wide), local());
}

#[test]
fn privacy_to_local_keeps_the_analytics_fields_only() {
    let mut wide = SubjectIdentifiers::new(SubjectKind::Visitor);
    wide.visitor_ids = vec!["v1".into()];
    wide.names = vec!["Rowan Vale".into()];
    assert_eq!(from_subject(&wide), Local::default());
}
