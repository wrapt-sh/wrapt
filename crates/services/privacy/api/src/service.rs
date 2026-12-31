//! What other modules call on the privacy service, the identifier resolver, and consent records
//! (ADR-0019 §3, §4; plan D9, D14).

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;

use crate::handler::PrivacyError;
use crate::subject::{IdentifierKind, SubjectIdentifiers};

/// Completes a subject's identifiers (user ids from emails, names and handles from user ids,
/// CRM person references). Modules that know people register one with the composition root.
#[wrapt_core::contract]
#[async_trait]
pub trait SubjectResolver: Send + Sync {
    /// Adds what this resolver knows to `s`.
    #[in_process = "adds to the identifiers of the caller; it would have to return them"]
    async fn resolve(&self, cx: &Ctx, s: &mut SubjectIdentifiers) -> Result<(), PrivacyError>;
}

/// What a consent record is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConsentPurpose {
    /// Recording a meeting (ADR-0045).
    MeetingRecording,
    /// Marketing messages.
    Marketing,
    /// Enrichment of a contact from third-party sources.
    Enrichment,
    /// Sending mail from the person's own mailbox through Wrapt (ADR-0110).
    MailSend,
}

impl ConsentPurpose {
    /// The stored value (`privacy.consent.purpose`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MeetingRecording => "meeting_recording",
            Self::Marketing => "marketing",
            Self::Enrichment => "enrichment",
            Self::MailSend => "mail_send",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "meeting_recording" => Some(Self::MeetingRecording),
            "marketing" => Some(Self::Marketing),
            "enrichment" => Some(Self::Enrichment),
            "mail_send" => Some(Self::MailSend),
            _ => None,
        }
    }
}

/// The state a consent record documents.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConsentState {
    /// The subject was told (notice shown or sent).
    NoticeGiven,
    /// The subject agreed.
    Granted,
    /// The subject refused.
    Denied,
    /// The subject took consent back.
    Withdrawn,
    /// The subject objected (Art. 21).
    Objected,
}

impl ConsentState {
    /// The stored value (`privacy.consent.state`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoticeGiven => "notice_given",
            Self::Granted => "granted",
            Self::Denied => "denied",
            Self::Withdrawn => "withdrawn",
            Self::Objected => "objected",
        }
    }

    /// Reads the stored value.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "notice_given" => Some(Self::NoticeGiven),
            "granted" => Some(Self::Granted),
            "denied" => Some(Self::Denied),
            "withdrawn" => Some(Self::Withdrawn),
            "objected" => Some(Self::Objected),
            _ => None,
        }
    }
}

/// A consent record to write.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConsentDraft {
    /// Whom it is about: an email, a person reference or a visitor id.
    pub subject_ref: String,
    /// What it is about.
    pub purpose: ConsentPurpose,
    /// The state documented.
    pub state: ConsentState,
    /// Where it came from (`meeting.invite`, `crm.form`, ...).
    pub source: String,
    /// Proof: ids and timestamps, never free text.
    #[serde(default)]
    pub evidence: serde_json::Value,
    /// The staff member who recorded it, when a person did.
    #[serde(default)]
    pub recorded_by: Option<Uuid>,
    /// A caller's key that makes the write repeatable: a second write with the same key stores
    /// nothing and returns the first row's id.
    #[serde(default)]
    pub idempotency_key: Option<String>,
}

/// A stored consent record.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Consent {
    /// The record id.
    pub id: Uuid,
    /// Whom it is about.
    pub subject_ref: String,
    /// What it is about.
    pub purpose: ConsentPurpose,
    /// The state documented.
    pub state: ConsentState,
    /// Where it came from.
    pub source: String,
    /// Proof.
    pub evidence: serde_json::Value,
    /// Who recorded it.
    pub recorded_by: Option<Uuid>,
    /// When it was recorded.
    pub recorded_at: Timestamp,
}

/// The privacy service as other modules use it.
#[wrapt_core::contract]
#[async_trait]
pub trait PrivacyService: Send + Sync {
    /// True when an erasure request has recorded a tombstone for this identifier: re-ingestion
    /// (CRM, imports) must not recreate the subject. `value` is normalized by the service.
    async fn is_tombstoned(
        &self,
        cx: &Ctx,
        kind: IdentifierKind,
        value: &str,
    ) -> Result<bool, PrivacyError>;

    /// The ids among `entity_ids` that are under legal hold.
    async fn held(&self, cx: &Ctx, entity_ids: &[Uuid]) -> Result<Vec<Uuid>, PrivacyError>;

    /// Records a consent event and returns its id.
    async fn record_consent(&self, cx: &Ctx, draft: ConsentDraft) -> Result<Uuid, PrivacyError>;

    /// A subject's consent records, newest first.
    async fn consents(&self, cx: &Ctx, subject_ref: &str) -> Result<Vec<Consent>, PrivacyError>;
}
