//! The CRM's subject and the privacy subject (DR2a). Free functions, not `From` impls: the
//! module `-api` crate may not depend on `wrapt-privacy-api` and the orphan rule keeps the impls
//! out of this crate.

use wrapt_privacy_api::{SubjectIdentifiers, SubjectKind};

/// The privacy subject for a CRM subject: an external person with the CRM's emails and person
/// keys.
#[must_use]
pub fn to_subject(local: &wrapt_crm_api::SubjectIdentifiers) -> SubjectIdentifiers {
    let mut out = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    out.emails.clone_from(&local.emails);
    out.person_refs.clone_from(&local.person_refs);
    out
}

/// The CRM's subject for a privacy subject: its emails and person keys; the rest is not held by
/// the CRM's type.
#[must_use]
pub fn from_subject(subject: &SubjectIdentifiers) -> wrapt_crm_api::SubjectIdentifiers {
    wrapt_crm_api::SubjectIdentifiers {
        emails: subject.emails.clone(),
        person_refs: subject.person_refs.clone(),
    }
}
