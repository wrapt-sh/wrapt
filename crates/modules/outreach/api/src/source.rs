//! The port Outreach uses to ask whether a caller may read what a mail is written from. The
//! root-owned adapter implements it by calling each owning module's `-api` crate (CRM, Campaigns,
//! Meetings, the shell's review queue, Loops); Outreach touches no other module's tables
//! (ADR-0002, addendum section 2.2).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;

use crate::SourceRef;

/// What the owning module says about a readable source.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SourceInfo {
    /// The entity reference whose ACL governs who may read the mail's facts (such as `C-4`).
    pub visibility_ref: Option<String>,
    /// The same entity's id.
    pub visibility_entity_id: Option<Uuid>,
    /// The data classes of the source.
    pub data_classes: Vec<String>,
    /// The campaign a partner source belongs to (`MC-n`).
    pub campaign_ref: Option<String>,
}

/// Why a source check failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceError {
    /// Missing or not readable by the caller (`404`).
    #[error("not found")]
    NotFound,
    /// The kind, or the caller's role, does not allow this source (`422 source_forbidden`).
    #[error("source not allowed")]
    Forbidden,
    /// The owning module could not answer.
    #[error("source check unavailable")]
    Unavailable,
    /// The source is a CRM person or company and the CRM plugin is not enabled
    /// (`503`, `reason: crm_unavailable`).
    #[error("the CRM is not enabled")]
    CrmUnavailable,
}

/// Checks that `source` exists and `cx` may read it.
#[wrapt_core::contract]
#[async_trait]
pub trait SourceAccess: Send + Sync {
    /// The source's access facts, or why it cannot be used. The `ref` shape was checked by the
    /// caller; the adapter reads through the owning module as `cx`.
    async fn check(&self, cx: &Ctx, source: &SourceRef) -> Result<SourceInfo, SourceError>;
}
