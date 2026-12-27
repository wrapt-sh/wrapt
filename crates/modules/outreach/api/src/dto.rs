//! The wire DTOs of the Outreach REST contract (plan `2026-11-03-mail-backend.md` section 3.2).
//! People are shown by name (working rule 6). No body text is ever returned except a draft's,
//! while it is proposed.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::{Timestamp, id::UserId};

use crate::{DraftStatus, SendErrorCode, SendStatus, SourceKind};

/// What a mail was written from.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, ToSchema)]
#[serde(deny_unknown_fields)]
#[schema(as = OutreachSourceRef)]
pub struct SourceRef {
    /// The kind of source.
    pub kind: SourceKind,
    /// The source's reference; its format follows `kind`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
}

/// A person, by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = OutreachUserRef)]
pub struct UserRef {
    /// The user id.
    pub id: UserId,
    /// The display name.
    pub name: String,
}

/// The address a message goes out from: the sender's own connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = OutreachSender)]
pub struct Sender {
    /// The sender's display name.
    pub name: String,
    /// The sender's Gmail address.
    pub address: String,
}

/// `POST /outreach/messages`: a person's Send click.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OutreachSendBody {
    /// Recipients, 1 to 20 together with `cc`.
    pub to: Vec<String>,
    /// Copy recipients.
    #[serde(default)]
    pub cc: Vec<String>,
    /// The subject, 1 to 200 characters.
    pub subject: String,
    /// The body in Markdown, 1 byte to 100 KiB.
    pub body_md: String,
    /// What the mail was written from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<SourceRef>,
    /// CRM keys the person sent from, such as `P-12` and `C-4`.
    #[serde(default)]
    pub subject_refs: Vec<String>,
}

/// One send request, as the Sent list and the Send response show it. No body text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OutreachSendRequest {
    /// The id.
    pub id: Uuid,
    /// Where it is.
    pub status: SendStatus,
    /// Recipients.
    pub to: Vec<String>,
    /// Copy recipients.
    pub cc: Vec<String>,
    /// The subject.
    pub subject: String,
    /// Why it failed, when it did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<SendErrorCode>,
    /// When the provider accepted it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent_at: Option<Timestamp>,
    /// When it was claimed.
    pub created_at: Timestamp,
    /// What it was written from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<SourceRef>,
    /// CRM keys the person sent from.
    pub subject_refs: Vec<String>,
    /// The sender.
    pub sender: Sender,
}

/// `GET /outreach/messages`: a keyset page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OutreachSendList {
    /// The requests, newest first.
    pub items: Vec<OutreachSendRequest>,
    /// Continuation token, `null` on the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// An agent-written draft, read by the on-behalf-of person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OutreachDraft {
    /// The id.
    pub id: Uuid,
    /// The key, `MD-12`.
    pub key: String,
    /// Where it is.
    pub status: DraftStatus,
    /// Recipients.
    pub to: Vec<String>,
    /// Copy recipients.
    pub cc: Vec<String>,
    /// The subject.
    pub subject: String,
    /// The body; present only while the status is `proposed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_md: Option<String>,
    /// The review proposal, `PC-n`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<String>,
    /// What it was written from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<SourceRef>,
    /// The person who would send it.
    pub on_behalf_of: UserRef,
    /// When it was stored.
    pub created_at: Timestamp,
}

/// `GET /outreach/drafts`: a keyset page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OutreachDraftList {
    /// The drafts, newest first.
    pub items: Vec<OutreachDraft>,
    /// Continuation token, `null` on the last page.
    #[schema(required = true)]
    pub next_cursor: Option<String>,
}

/// What `outreach.draft` does: a draft stored and filed for review.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct OutreachDraftFiled {
    /// The draft key, `MD-12`.
    pub draft: String,
    /// The proposal key, `PC-n`.
    pub proposal: String,
    /// `proposed` once filed.
    pub status: DraftStatus,
}

/// The `outreach.draft` tool's input as the service takes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateDraft {
    /// Recipients.
    pub to: Vec<String>,
    /// Copy recipients.
    #[serde(default)]
    pub cc: Vec<String>,
    /// The subject.
    pub subject: String,
    /// The body in Markdown.
    pub body_md: String,
    /// What the mail was written from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ref: Option<SourceRef>,
    /// CRM keys the mail concerns.
    #[serde(default)]
    pub subject_refs: Vec<String>,
    /// The person who would send it; defaults to the calling thread's or loop's accountable user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<UserId>,
    /// The tool call's idempotency key.
    pub idempotency_key: String,
    /// Why the agent wrote this mail; shown to the reviewer as the proposal's rationale.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The agent's confidence, 0 to 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}
