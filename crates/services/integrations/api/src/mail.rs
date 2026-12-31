//! Sending mail through a person's own Gmail (ML1a, ADR-0110 §3): the request a module hands the
//! [`GoogleMail`](crate::domain::GoogleMail) trait, the closed list of ways a send can fail and
//! the stored receipt of one that was accepted.
//!
//! The types carry no secret. Addresses, subject and body live only in the request and the
//! provider's own mailbox; the receipt table keeps none of them.

use std::fmt;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::principal::DataClassSet;
use wrapt_core::time::Timestamp;

use crate::dto::ConnectionId;

/// The action kind of an email, in receipts and events.
pub const KIND_EMAIL: &str = "email";
/// Most recipients (to plus cc) of one message.
pub const MAX_RECIPIENTS: usize = 20;
/// Longest subject, in characters.
pub const MAX_SUBJECT_CHARS: usize = 200;
/// Largest Markdown body, in bytes.
pub const MAX_BODY_BYTES: usize = 100 * 1024;

/// Where a message comes from and who may read about it: carried to the action event so its
/// visibility is the source's (review answer B1), never wider.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct MailContext {
    /// The C8 proposal that authorized the send (`PC-12`), if any.
    pub proposal_ref: Option<String>,
    /// The meeting, loop run, CRM entity or partner the message was drafted from, as the caller
    /// states it (`{kind, ref}`).
    pub source_ref: Option<Value>,
    /// CRM keys the person sent from (`P-12`, `C-4`).
    pub subject_refs: Vec<String>,
    /// Users who may read the source besides the sender. The event is restricted to the sender
    /// and these; an empty list means the sender only.
    pub readers: Vec<Uuid>,
    /// The data classes of the source; the event carries them.
    pub data_classes: DataClassSet,
}

/// A message to send. Plain Markdown becomes the `text/plain` part and, rendered with raw HTML
/// switched off, the `text/html` part.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct OutboundEmail {
    /// Recipients, 1 to [`MAX_RECIPIENTS`] with `cc`.
    pub to: Vec<String>,
    /// Copied recipients.
    pub cc: Vec<String>,
    /// The subject, no line breaks.
    pub subject: String,
    /// The body as Markdown.
    pub body_md: String,
    /// Source and visibility facts for the event.
    pub context: MailContext,
}

/// Why a request is refused before anything is sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailInvalid {
    /// A recipient is not a syntactically valid address, or there is none.
    InvalidRecipient,
    /// More than [`MAX_RECIPIENTS`] with `cc`.
    TooManyRecipients,
    /// A CR or LF (or NUL) in a header value.
    HeaderInjection,
    /// A subject over [`MAX_SUBJECT_CHARS`] or empty.
    SubjectLength,
    /// A body over [`MAX_BODY_BYTES`] or empty.
    BodySize,
}

impl MailInvalid {
    /// The stable field-level code.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::InvalidRecipient => "invalid_recipient",
            Self::TooManyRecipients => "too_many_recipients",
            Self::HeaderInjection => "header_injection",
            Self::SubjectLength => "subject_too_long",
            Self::BodySize => "body_too_large",
        }
    }
}

/// How a send failed. None of the variants carries a token or the message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MailSendError {
    /// The caller is not a person's own session (an agent, a token or a service), or sends for
    /// someone else.
    Forbidden,
    /// The person has no Google connection, or it lacks `gmail.send`. After a `403
    /// insufficientPermissions` the scope has been removed from the connection.
    NotEnabled,
    /// The Google grant is gone (`invalid_grant`, revoked): the connection needs a reconnect.
    /// Never reported as [`NotEnabled`](Self::NotEnabled).
    NeedsReauth,
    /// The request is refused before sending.
    Invalid(MailInvalid),
    /// The same idempotency key came with a different message.
    IdempotencyKeyReused,
    /// Gmail refused the message (`4xx`): nothing was sent.
    Rejected,
    /// A rate limit (ours or Google's): nothing was sent; try again after the delay.
    RateLimited {
        /// How long to wait.
        retry_after: Duration,
    },
    /// Google answered `5xx`, or the breaker is open: probably nothing was sent.
    Transient,
    /// The request may have reached Gmail and the answer was lost (a timeout or a broken
    /// connection after the request started). Never retried automatically.
    OutcomeUnknown,
    /// An unexpected failure; the cause is logged.
    Internal,
}

impl MailSendError {
    /// The stable code.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::Forbidden => "forbidden",
            Self::NotEnabled => "mail_not_enabled",
            Self::NeedsReauth => "needs_reauth",
            Self::Invalid(why) => why.code(),
            Self::IdempotencyKeyReused => "idempotency_key_reused",
            Self::Rejected => "provider_rejected",
            Self::RateLimited { .. } => "rate_limited",
            Self::Transient => "transient",
            Self::OutcomeUnknown => "unknown_outcome",
            Self::Internal => "internal",
        }
    }
}

impl fmt::Display for MailSendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.code())
    }
}

impl std::error::Error for MailSendError {}

/// The stored record of an accepted action (`integrations.action_receipt`). It holds no address,
/// subject or body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionReceiptRecord {
    /// The receipt id.
    pub id: Uuid,
    /// The connection the action ran on.
    pub connection_id: ConnectionId,
    /// The action kind (`email`).
    pub kind: String,
    /// The provider (`google`).
    pub provider: String,
    /// The stored key: `<connection id>:<caller's key>` (see [`receipt_key`]).
    pub idempotency_key: String,
    /// The provider's id of what was created (Gmail message id).
    pub external_id: Option<String>,
    /// The provider's thread id.
    pub thread_id: Option<String>,
    /// `executed`.
    pub status: String,
    /// When it was recorded.
    pub created_at: Timestamp,
}

/// The key a receipt is stored under: the connection id, a colon and the caller's key. Keys of
/// different connections never collide, and a caller cannot read another connection's receipt by
/// guessing a key.
#[must_use]
pub fn receipt_key(connection: ConnectionId, key: &str) -> String {
    format!("{}:{key}", connection.as_uuid())
}
