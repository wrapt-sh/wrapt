//! The subject's identifiers as redaction needles and the SQL patterns that select candidate
//! rows.

use serde_json::Value;
use uuid::Uuid;
use wrapt_privacy_api::{PrivacyError, REPLACEMENT, Redactor, SubjectIdentifiers, SubjectKind};

/// What a mention of the subject's name in somebody else's speech becomes (ADR-0045 §6).
pub(super) const A_PERSON: &str = "a person";

/// The identifiers of one erasure or search, in the shapes the queries bind.
pub(super) struct Needles {
    redactor: Redactor,
    /// `ILIKE ANY` patterns for every identifier (emails, names, handles, person refs).
    pub patterns: Vec<String>,
    /// Patterns of the names only: a hit is a name match for an admin to review.
    pub name_patterns: Vec<String>,
    /// Patterns of the other identifiers: a hit is certain.
    pub id_patterns: Vec<String>,
    /// Lower-case emails.
    pub emails: Vec<String>,
    /// Lower-case names, for an exact match of a name-only participant.
    pub names_lower: Vec<String>,
    /// Wrapt user ids.
    pub users: Vec<Uuid>,
    /// CRM person references.
    pub person_refs: Vec<String>,
}

impl Needles {
    pub(super) fn new(s: &SubjectIdentifiers) -> Result<Self, PrivacyError> {
        let n = s.normalized();
        let redactor = Redactor::new(&n)?;
        let names_only = SubjectIdentifiers {
            names: n.names.clone(),
            ..SubjectIdentifiers::new(SubjectKind::ExternalPerson)
        };
        let ids_only = SubjectIdentifiers {
            emails: n.emails.clone(),
            handles: n.handles.clone(),
            person_refs: n.person_refs.clone(),
            ..SubjectIdentifiers::new(SubjectKind::ExternalPerson)
        };
        Ok(Self {
            patterns: redactor.like_patterns(),
            name_patterns: Redactor::new(&names_only)?.like_patterns(),
            id_patterns: Redactor::new(&ids_only)?.like_patterns(),
            redactor,
            emails: n.emails.clone(),
            names_lower: n.names.iter().map(|x| x.to_lowercase()).collect(),
            users: n.user_ids.clone(),
            person_refs: n.person_refs.clone(),
        })
    }

    /// `text` with the subject's identifiers redacted, or `None` when none occurs.
    pub(super) fn redact(&self, text: &str) -> Option<String> {
        self.redactor.redact(text)
    }

    /// As [`redact`](Self::redact), with "a person" in place of the marker: a name inside
    /// somebody else's speech.
    pub(super) fn mention(&self, text: &str) -> Option<String> {
        self.redactor
            .redact(text)
            .map(|t| t.replace(REPLACEMENT, A_PERSON))
    }

    /// Redacts the strings of `value`; whether anything changed.
    pub(super) fn json(&self, value: &mut Value) -> bool {
        self.redactor.redact_json(value)
    }

    /// Whether the subject has no identifier to look for.
    pub(super) fn is_empty(&self) -> bool {
        self.patterns.is_empty()
            && self.emails.is_empty()
            && self.users.is_empty()
            && self.person_refs.is_empty()
    }
}

/// `External participant #n`.
pub(crate) fn external_label(n: i32) -> String {
    format!("External participant #{n}")
}
