//! Analytics' subject and the privacy subject (DR2a). Free functions, not `From` impls: the
//! module `-api` crate may not depend on `wrapt-privacy-api` and the orphan rule keeps the impls
//! out of this crate.

use wrapt_analytics_api::SubjectIdentifiers as Local;
use wrapt_privacy_api::{SubjectIdentifiers, SubjectKind};

/// The privacy subject for an Analytics subject: an external person with the emails, the CRM
/// person references (`person_refs`) and the namespaced user and anonymous ids.
#[must_use]
pub fn to_subject(local: &Local) -> SubjectIdentifiers {
    let mut out = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    out.emails.clone_from(&local.emails);
    out.person_refs.clone_from(&local.crm_person_refs);
    out.user_ids_by_namespace.clone_from(&local.user_ids);
    out.anonymous_ids_by_namespace
        .clone_from(&local.anonymous_ids);
    out
}

/// Analytics' subject for a privacy subject: what Analytics' type holds; the rest is dropped.
#[must_use]
pub fn from_subject(subject: &SubjectIdentifiers) -> Local {
    Local {
        emails: subject.emails.clone(),
        user_ids: subject.user_ids_by_namespace.clone(),
        anonymous_ids: subject.anonymous_ids_by_namespace.clone(),
        crm_person_refs: subject.person_refs.clone(),
    }
}
