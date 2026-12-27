//! The identifiers of a data subject (ADR-0019 §3).

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// What kind of person the subject is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
#[schema(as = PrivacySubjectKind)]
pub enum SubjectKind {
    /// A member of staff with an account.
    Staff,
    /// A customer, candidate or other external person.
    ExternalPerson,
    /// A website or product visitor.
    Visitor,
}

impl SubjectKind {
    /// The stored value (`privacy.subject.kind`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Staff => "staff",
            Self::ExternalPerson => "external_person",
            Self::Visitor => "visitor",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "staff" => Some(Self::Staff),
            "external_person" => Some(Self::ExternalPerson),
            "visitor" => Some(Self::Visitor),
            _ => None,
        }
    }
}

/// The kinds of identifier a tombstone can hold (`privacy.tombstone.kind`).
#[derive(
    Debug,
    Clone,
    Copy,
    PartialEq,
    Eq,
    PartialOrd,
    Ord,
    Hash,
    Serialize,
    Deserialize,
    utoipa::ToSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum IdentifierKind {
    /// A lowercase email address.
    Email,
    /// A Wrapt user id.
    UserId,
    /// A CRM person reference (`P-n`).
    PersonRef,
    /// A first-party visitor id.
    VisitorId,
    /// A Stripe customer id.
    StripeCustomer,
}

impl IdentifierKind {
    /// The stored and hashed name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Email => "email",
            Self::UserId => "user_id",
            Self::PersonRef => "person_ref",
            Self::VisitorId => "visitor_id",
            Self::StripeCustomer => "stripe_customer",
        }
    }

    /// Reads the stored name.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "email" => Some(Self::Email),
            "user_id" => Some(Self::UserId),
            "person_ref" => Some(Self::PersonRef),
            "visitor_id" => Some(Self::VisitorId),
            "stripe_customer" => Some(Self::StripeCustomer),
            _ => None,
        }
    }
}

/// Everything that identifies one subject across the stores (ADR-0019 §3).
///
/// Handlers match on these; [`SubjectIdentifiers::normalized`] gives the canonical form the
/// service stores and hashes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SubjectIdentifiers {
    /// Staff, external person or visitor.
    pub kind: SubjectKind,
    /// Wrapt user ids.
    #[serde(default)]
    pub user_ids: Vec<Uuid>,
    /// Email addresses (lowercase after normalization).
    #[serde(default)]
    pub emails: Vec<String>,
    /// Display names, matched literally in free text.
    #[serde(default)]
    pub names: Vec<String>,
    /// `@handles` (lowercase, `@`-prefixed after normalization).
    #[serde(default)]
    pub handles: Vec<String>,
    /// CRM person references (`P-n`).
    #[serde(default)]
    pub person_refs: Vec<String>,
    /// First-party visitor ids.
    #[serde(default)]
    pub visitor_ids: Vec<String>,
    /// Stripe customer ids.
    #[serde(default)]
    pub stripe_customer_ids: Vec<String>,
    /// Product user ids per identity namespace (Analytics only, ADR-0062). Not part of the
    /// REST schema and not hashable.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schema(ignore)]
    pub user_ids_by_namespace: BTreeMap<String, Vec<String>>,
    /// Anonymous (cookie, install) ids per identity namespace (Analytics only, ADR-0062). Not
    /// part of the REST schema and not hashable.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    #[schema(ignore)]
    pub anonymous_ids_by_namespace: BTreeMap<String, Vec<String>>,
}

/// Trims, drops empties and duplicates and sorts each namespace's ids; a namespace left with
/// no ids is dropped. Keys are kept as given.
fn clean_namespaced(map: &BTreeMap<String, Vec<String>>) -> BTreeMap<String, Vec<String>> {
    map.iter()
        .filter_map(|(ns, ids)| {
            let ids = clean(ids, str::to_owned);
            (!ids.is_empty()).then(|| (ns.clone(), ids))
        })
        .collect()
}

fn clean(values: &[String], f: impl Fn(&str) -> String) -> Vec<String> {
    let set: BTreeSet<String> = values
        .iter()
        .map(|v| f(v.trim()))
        .filter(|v| !v.is_empty() && v != "@")
        .collect();
    set.into_iter().collect()
}

impl SubjectIdentifiers {
    /// No identifiers yet.
    #[must_use]
    pub fn new(kind: SubjectKind) -> Self {
        Self {
            kind,
            user_ids: Vec::new(),
            emails: Vec::new(),
            names: Vec::new(),
            handles: Vec::new(),
            person_refs: Vec::new(),
            visitor_ids: Vec::new(),
            stripe_customer_ids: Vec::new(),
            user_ids_by_namespace: BTreeMap::new(),
            anonymous_ids_by_namespace: BTreeMap::new(),
        }
    }

    /// The canonical form: emails lowercase and trimmed, handles lowercase with a leading `@`,
    /// names and the other ids trimmed; empty values dropped, duplicates removed, every list
    /// sorted.
    #[must_use]
    pub fn normalized(&self) -> Self {
        let user_ids: BTreeSet<Uuid> = self.user_ids.iter().copied().collect();
        Self {
            kind: self.kind,
            user_ids: user_ids.into_iter().collect(),
            emails: clean(&self.emails, str::to_lowercase),
            names: clean(&self.names, str::to_owned),
            handles: clean(&self.handles, |h| {
                let h = h.to_lowercase();
                if h.starts_with('@') {
                    h
                } else {
                    format!("@{h}")
                }
            }),
            person_refs: clean(&self.person_refs, str::to_owned),
            visitor_ids: clean(&self.visitor_ids, str::to_owned),
            stripe_customer_ids: clean(&self.stripe_customer_ids, str::to_owned),
            user_ids_by_namespace: clean_namespaced(&self.user_ids_by_namespace),
            anonymous_ids_by_namespace: clean_namespaced(&self.anonymous_ids_by_namespace),
        }
    }

    /// True when no identifier of any kind is present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.user_ids.is_empty()
            && self.emails.iter().all(|v| v.trim().is_empty())
            && self.names.iter().all(|v| v.trim().is_empty())
            && self.handles.iter().all(|v| v.trim().is_empty())
            && self.person_refs.iter().all(|v| v.trim().is_empty())
            && self.visitor_ids.iter().all(|v| v.trim().is_empty())
            && self.stripe_customer_ids.iter().all(|v| v.trim().is_empty())
            && self
                .user_ids_by_namespace
                .values()
                .flatten()
                .all(|v| v.trim().is_empty())
            && self
                .anonymous_ids_by_namespace
                .values()
                .flatten()
                .all(|v| v.trim().is_empty())
    }

    /// The identifiers a tombstone can hold, in normalized form. Names, handles and namespaced
    /// ids are not hashable (they are not unique to a person, or only meaningful in a namespace).
    #[must_use]
    pub fn hashable(&self) -> Vec<(IdentifierKind, String)> {
        let n = self.normalized();
        let mut out = Vec::new();
        out.extend(n.emails.into_iter().map(|v| (IdentifierKind::Email, v)));
        out.extend(
            n.user_ids
                .into_iter()
                .map(|v| (IdentifierKind::UserId, v.to_string())),
        );
        out.extend(
            n.person_refs
                .into_iter()
                .map(|v| (IdentifierKind::PersonRef, v)),
        );
        out.extend(
            n.visitor_ids
                .into_iter()
                .map(|v| (IdentifierKind::VisitorId, v)),
        );
        out.extend(
            n.stripe_customer_ids
                .into_iter()
                .map(|v| (IdentifierKind::StripeCustomer, v)),
        );
        out
    }
}
