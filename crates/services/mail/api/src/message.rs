//! Validated message inputs and content-free delivery metadata.

use std::fmt;

use serde::{Deserialize, Serialize};
use wrapt_core::time::Timestamp;

use crate::{EmailError, EmailTemplate, Html};

wrapt_core::id!(
    /// Id of an email message (`mail.message`).
    pub EmailId
);

const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_HTML_BYTES: usize = 512 * 1024;
/// The field name in validation errors. A constant, so no line pairs a `key` name with a rule
/// string, which gitleaks' generic-api-key rule reads as a credential.
const IDEMPOTENCY_FIELD: &str = "idempotency_key";

/// A validated recipient address and optional display name.
#[derive(Clone, PartialEq, Eq)]
pub struct Mailbox {
    address: String,
    name: Option<String>,
}

impl Mailbox {
    /// Validates and stores a recipient, preserving the input exactly without trimming.
    /// The service additionally parses the address with its transport's address parser.
    ///
    /// # Errors
    /// [`EmailError::Invalid`] with field `address` or `name` and a rule, never the input value.
    pub fn new(address: &str, name: Option<&str>) -> Result<Self, EmailError> {
        let mailbox = Self {
            address: address.to_owned(),
            name: name.map(str::to_owned),
        };
        mailbox.validate()?;
        Ok(mailbox)
    }

    /// The recipient address, as supplied.
    #[must_use]
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The optional display name, as supplied.
    #[must_use]
    pub fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    fn validate(&self) -> Result<(), EmailError> {
        if !(3..=254).contains(&self.address.chars().count()) {
            return Err(invalid("address", "length_3_to_254_chars"));
        }
        if self
            .address
            .chars()
            .any(|c| c.is_whitespace() || c.is_control())
        {
            return Err(invalid("address", "no_whitespace_or_controls"));
        }
        let Some((local, domain)) = self.address.split_once('@') else {
            return Err(invalid("address", "single_at"));
        };
        if domain.contains('@') {
            return Err(invalid("address", "single_at"));
        }
        if !(1..=64).contains(&local.chars().count()) {
            return Err(invalid("address", "local_length_1_to_64_chars"));
        }
        if domain.is_empty() {
            return Err(invalid("address", "non_empty_domain"));
        }
        if let Some(name) = self.name() {
            if name.chars().count() > 100 {
                return Err(invalid("name", "max_100_chars"));
            }
            if name.chars().any(char::is_control) {
                return Err(invalid("name", "no_controls"));
            }
        }
        Ok(())
    }
}

impl fmt::Debug for Mailbox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Mailbox").finish_non_exhaustive()
    }
}

/// One message. Public fields are revalidated by the service before use.
#[derive(Clone, PartialEq, Eq)]
pub struct EmailMessage {
    /// The validated recipient.
    pub to: Mailbox,
    /// Subject: 1–255 characters, without control characters.
    pub subject: String,
    /// Non-empty plain text, at most 256 KiB.
    pub text: String,
    /// Optional safe HTML, at most 512 KiB.
    pub html: Option<Html>,
    /// Dotted lowercase template id, at most 100 characters.
    pub template: String,
    /// Caller key: 1–200 printable ASCII characters, excluding spaces.
    pub idempotency_key: String,
}

impl EmailMessage {
    /// Builds and validates a message.
    ///
    /// # Errors
    /// [`EmailError::Invalid`] names the invalid field and rule, never its value.
    pub fn new(
        to: Mailbox,
        subject: String,
        text: String,
        html: Option<Html>,
        template: String,
        idempotency_key: String,
    ) -> Result<Self, EmailError> {
        let message = Self {
            to,
            subject,
            text,
            html,
            template,
            idempotency_key,
        };
        message.validate()?;
        Ok(message)
    }

    /// Renders a typed template and validates every field, including the template's id.
    ///
    /// # Errors
    /// [`EmailError::Invalid`] names the invalid field and rule, never its value.
    pub fn from_template<T: EmailTemplate>(
        to: Mailbox,
        template: &T,
        idempotency_key: impl Into<String>,
    ) -> Result<Self, EmailError> {
        Self::new(
            to,
            template.subject(),
            template.text(),
            Some(template.html()),
            T::ID.to_owned(),
            idempotency_key.into(),
        )
    }

    /// Validates all fields again, including public fields changed after construction.
    ///
    /// # Errors
    /// [`EmailError::Invalid`] names the invalid field and rule, never its value.
    pub fn validate(&self) -> Result<(), EmailError> {
        self.to.validate()?;
        if !(1..=255).contains(&self.subject.chars().count()) {
            return Err(invalid("subject", "length_1_to_255_chars"));
        }
        if self.subject.chars().any(char::is_control) {
            return Err(invalid("subject", "no_controls"));
        }
        if self.text.is_empty() || self.text.len() > MAX_TEXT_BYTES {
            return Err(invalid("text", "length_1_to_256_kib"));
        }
        if self
            .html
            .as_ref()
            .is_some_and(|html| html.as_str().len() > MAX_HTML_BYTES)
        {
            return Err(invalid("html", "max_512_kib"));
        }
        if self.template.len() > 100 {
            return Err(invalid("template", "max_100_chars"));
        }
        if !valid_template_id(&self.template) {
            return Err(invalid("template", "dotted_lowercase_id"));
        }
        if !(1..=200).contains(&self.idempotency_key.len()) {
            return Err(invalid(IDEMPOTENCY_FIELD, "length_1_to_200_chars"));
        }
        if !self
            .idempotency_key
            .bytes()
            .all(|b| (0x21..=0x7e).contains(&b))
        {
            return Err(invalid(IDEMPOTENCY_FIELD, "printable_ascii_without_space"));
        }
        Ok(())
    }
}

impl fmt::Debug for EmailMessage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EmailMessage")
            .field("template", &self.template)
            .field("idempotency_key", &self.idempotency_key)
            .field("subject_len", &self.subject.len())
            .field("text_len", &self.text.len())
            .field(
                "html_len",
                &self.html.as_ref().map(|html| html.as_str().len()),
            )
            .finish()
    }
}

fn invalid(field: &'static str, rule: &'static str) -> EmailError {
    EmailError::Invalid { field, rule }
}

// Exactly ^[a-z][a-z0-9_]*\.[a-z][a-z0-9_.]*$, without a regex dependency.
fn valid_template_id(id: &str) -> bool {
    let Some((prefix, suffix)) = id.split_once('.') else {
        return false;
    };
    let identifier = |part: &str, dotted: bool| {
        let mut bytes = part.bytes();
        bytes.next().is_some_and(|b| b.is_ascii_lowercase())
            && bytes.all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || (dotted && b == b'.')
            })
    };
    identifier(prefix, false) && identifier(suffix, true)
}

/// The result of a direct delivery, including the stored outcome for a known sent key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Delivered {
    /// The message id.
    pub id: EmailId,
    /// The provider's validated opaque id, when supplied.
    pub provider_message_id: Option<String>,
    /// Whether this call created the message record.
    pub created: bool,
}

/// A queued message's current status.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailReceipt {
    /// The message id.
    pub id: EmailId,
    /// The current delivery status.
    pub status: EmailStatus,
    /// Whether this call created the message record and queued its job.
    pub created: bool,
}

/// A message's stored delivery status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EmailStatus {
    /// Waiting for its first or next attempt.
    Pending,
    /// An attempt holds the message lease.
    Sending,
    /// The relay accepted delivery.
    Sent,
    /// Delivery failed permanently.
    Failed,
}

impl EmailStatus {
    /// The database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Sending => "sending",
            Self::Sent => "sent",
            Self::Failed => "failed",
        }
    }

    /// Parses a stored status, refusing unknown strings.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "pending" => Self::Pending,
            "sending" => Self::Sending,
            "sent" => Self::Sent,
            "failed" => Self::Failed,
            _ => return None,
        })
    }

    /// Whether no more attempts will be made for this message.
    #[must_use]
    pub const fn is_final(self) -> bool {
        matches!(self, Self::Sent | Self::Failed)
    }
}

/// Whether delivery belongs to the caller's task or the mail worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Delivery {
    /// Delivered synchronously by `send` in the caller's task.
    Direct,
    /// Queued for the mail worker by `enqueue`.
    Queued,
}

impl Delivery {
    /// The database string.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Queued => "queued",
        }
    }

    /// Parses a stored delivery mode, refusing unknown strings.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "direct" => Self::Direct,
            "queued" => Self::Queued,
            _ => return None,
        })
    }
}

/// Delivery metadata; contains no recipient, subject, body or SMTP reply text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmailView {
    /// The message id.
    pub id: EmailId,
    /// The dotted template id.
    pub template: String,
    /// Who drives delivery.
    pub delivery: Delivery,
    /// The current delivery status.
    pub status: EmailStatus,
    /// Attempts claimed, including attempts that were dropped.
    pub attempts: u32,
    /// The provider's validated opaque id, when supplied.
    pub provider_message_id: Option<String>,
    /// A closed delivery code from [`crate::codes`].
    pub error_code: Option<String>,
    /// Numeric SMTP status, optionally followed by an enhanced status code.
    pub smtp_status: Option<String>,
    /// When the message record was created.
    pub created_at: Timestamp,
    /// When the relay accepted the message, if sent.
    pub sent_at: Option<Timestamp>,
    /// When the message failed permanently, if failed.
    pub failed_at: Option<Timestamp>,
}
