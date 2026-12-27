//! Normalisation rules and match overrides (ADR-0082, ADR-0126 section 3, plan DR4 task 7).
//!
//! In DR4 the CRM is the only writer: it mirrors every edit of `crm.domain_rule` and
//! `crm.match_override` in the same transaction, its back-fill copies both tables, and the drift
//! checker compares them. The CRM's rules belong to the whole instance: a domain rule is stored
//! workspace-wide (`project_id` `None`) and a match override under the instance project the
//! composition root names (the Default project, ADR-0112), which the resolver reads for every
//! project.

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::time::Timestamp;

use crate::DomainRuleKind;

/// A domain rule: a host or registrable domain and what it means.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DomainRule {
    /// The host or registrable domain, normalised.
    pub pattern: String,
    /// The project the rule belongs to; `None` is workspace-wide.
    pub project_id: Option<Uuid>,
    /// What the domain means.
    pub kind: DomainRuleKind,
    /// Where the rule came from (`seed`, `suggestion`, `manual`).
    pub source: String,
    /// When it was made.
    pub created_at: Timestamp,
    /// Who made it, when a person did.
    pub created_by: Option<Uuid>,
}

/// A hand-made decision that an address, a domain or a meeting belongs to an organization, or to
/// none (`target_ref` `None`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MatchOverride {
    /// The row id (the CRM's, so a delete by id finds the copy).
    pub id: Uuid,
    /// The project the override is stored under.
    pub project_id: Uuid,
    /// `email`, `domain` or `meeting`.
    pub subject_kind: String,
    /// The normalised address or domain, or the meeting key.
    pub subject_key: String,
    /// The organization key (`C-n`) it points to; `None` means no organization.
    pub target_ref: Option<String>,
    /// Who made it.
    pub created_by: Uuid,
    /// When it was made.
    pub created_at: Timestamp,
}

/// Every rule and override of a source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleSet {
    /// The domain rules.
    pub domain_rules: Vec<DomainRule>,
    /// The match overrides.
    pub overrides: Vec<MatchOverride>,
}
