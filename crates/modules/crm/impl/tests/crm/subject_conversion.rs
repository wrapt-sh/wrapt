//! The CRM's subject and the privacy subject convert both ways (DR2a): nothing the CRM's type
//! holds is lost.

use wrapt_crm::privacy_subject::{from_subject, to_subject};
use wrapt_crm_api::SubjectIdentifiers as Local;
use wrapt_privacy_api::{SubjectIdentifiers, SubjectKind};

fn local() -> Local {
    Local {
        emails: vec![
            "rowan@wrapt.example".into(),
            "r@kestrel-robotics.example".into(),
        ],
        person_refs: vec!["P-12".into()],
    }
}

#[test]
fn local_to_privacy_and_back_loses_nothing() {
    let wide = to_subject(&local());
    assert_eq!(wide.kind, SubjectKind::ExternalPerson);
    assert_eq!(wide.emails, local().emails);
    assert_eq!(wide.person_refs, local().person_refs);
    assert!(wide.user_ids.is_empty() && wide.names.is_empty() && wide.visitor_ids.is_empty());
    assert_eq!(from_subject(&wide), local());
}

#[test]
fn privacy_to_local_keeps_emails_and_person_refs_only() {
    let mut wide = SubjectIdentifiers::new(SubjectKind::Staff);
    wide.emails = vec!["a@wrapt.example".into()];
    wide.person_refs = vec!["P-1".into()];
    wide.names = vec!["Rowan Vale".into()];
    let got = from_subject(&wide);
    assert_eq!(got.emails, vec!["a@wrapt.example"]);
    assert_eq!(got.person_refs, vec!["P-1"]);
}
