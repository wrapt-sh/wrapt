//! The identity contract (ADR-0062, plan DT3 D23): what other crates (the privacy handler, CRM
//! sync, the dedupe tooling) may ask of the identity graph without touching its tables.

use std::collections::{BTreeMap, BTreeSet};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;

use crate::AnalyticsError;

/// The identifiers a data subject is known by. Persons never cross identity namespaces
/// (ADR-0062): user ids and anonymous ids are listed per namespace (`acme.example`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubjectIdentifiers {
    /// Email addresses; normalised (trimmed, lower case) before use. An email is matched in
    /// every namespace, because it is how the same human appears in several of them.
    #[serde(default)]
    pub emails: Vec<String>,
    /// Product user ids per identity namespace.
    #[serde(default)]
    pub user_ids: BTreeMap<String, Vec<String>>,
    /// Anonymous (cookie, install) ids per identity namespace.
    #[serde(default)]
    pub anonymous_ids: BTreeMap<String, Vec<String>>,
    /// CRM person references (`P-12`). **Resolves to nothing until CC5 links CRM persons to
    /// analytics persons** (ADR-0082): CRM is expected to pass the person's emails as well.
    #[serde(default)]
    pub crm_person_refs: Vec<String>,
}

/// A subject's complete footprint in the identity graph.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpandedSubject {
    /// Every namespace the subject appears in.
    pub namespaces: BTreeSet<String>,
    /// User ids per namespace: the given ones, those of persons found by email, and those of
    /// persons merged into the subject's person (rule 6).
    pub user_ids: BTreeMap<String, BTreeSet<String>>,
    /// Anonymous ids per namespace: the given ones and every anonymous id linked to the
    /// subject's persons.
    pub anonymous_ids: BTreeMap<String, BTreeSet<String>>,
    /// The deterministic UUIDv5 person ids (`wrapt_analytics_ingest::ids`) of every user id and
    /// anonymous id above: the keys of the subject's events, sessions and exposures.
    pub person_ids: BTreeSet<Uuid>,
    /// The normalised emails stored for the subject's persons (they are tombstoned too).
    pub emails: BTreeSet<String>,
}

/// The identity graph as other crates use it.
#[wrapt_core::contract]
#[async_trait]
pub trait IdentityService: Send + Sync {
    /// Everything the identity graph holds for one data subject. Expansion follows links both
    /// ways: from an email or a user id to the person, the anonymous ids linked to it and the
    /// persons merged into it; from an anonymous id to the person it is linked to and on. An
    /// unknown identifier is returned as given, with its deterministic person id. The caller
    /// must be a system principal or an administrator; the kill switch does not apply (an
    /// erasure must not wait for it).
    ///
    /// # Errors
    /// Forbidden, or a store failure.
    async fn expand_subject(
        &self,
        cx: &Ctx,
        subject: &SubjectIdentifiers,
    ) -> Result<ExpandedSubject, AnalyticsError>;
}

/// The canonical email and its HMAC live in `wrapt-identifiers` (DR2a); re-exported here so
/// `wrapt_analytics_api::identity::{canonical_email, email_hmac}` keeps working.
pub use wrapt_identifiers::{canonical_email, email_hmac};
