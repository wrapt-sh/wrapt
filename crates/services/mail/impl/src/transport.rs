//! The delivery seam. Errors carry stable codes and validated numbers, never reply text.

use std::fmt;

use futures_core::future::BoxFuture;
use wrapt_mail_api::{EmailId, Mailbox};

/// A stored message ready for a delivery attempt. HTML was built through `Html` before storage.
#[derive(Clone)]
pub struct OutgoingEmail {
    /// Stable identity across retries, also used in the Message-ID.
    pub id: EmailId,
    /// Configured sender.
    pub from: Mailbox,
    /// Single recipient and optional display name.
    pub to: Mailbox,
    /// Validated subject.
    pub subject: String,
    /// Plain text body.
    pub text: String,
    /// Previously rendered safe markup.
    pub html: Option<String>,
}

impl fmt::Debug for OutgoingEmail {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OutgoingEmail")
            .field("id", &self.id)
            .field("subject_len", &self.subject.len())
            .field("text_len", &self.text.len())
            .field("html_len", &self.html.as_ref().map(String::len))
            .finish()
    }
}

/// Content-free metadata returned after the relay accepts a message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportReceipt {
    /// Validated opaque relay id, when supplied.
    pub provider_message_id: Option<String>,
}

/// Validated SMTP completion status, safe to store or log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SmtpStatus {
    code: u16,
    enhanced: Option<(u8, u16, u16)>,
}

impl SmtpStatus {
    /// Accept only a 2xx, 4xx or 5xx completion code and a well-formed enhanced code.
    #[must_use]
    pub fn new(code: u16, enhanced: Option<(u8, u16, u16)>) -> Option<Self> {
        if !matches!(code / 100, 2 | 4 | 5)
            || enhanced.is_some_and(|(class, subject, detail)| {
                !matches!(class, 2 | 4 | 5) || subject > 999 || detail > 999
            })
        {
            return None;
        }
        Some(Self { code, enhanced })
    }

    /// Numeric SMTP completion code.
    #[must_use]
    pub fn code(&self) -> u16 {
        self.code
    }

    /// Enhanced status, when the leading reply token was well formed.
    #[must_use]
    pub fn enhanced(&self) -> Option<(u8, u16, u16)> {
        self.enhanced
    }
}

impl fmt::Display for SmtpStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.code)?;
        if let Some((class, subject, detail)) = self.enhanced {
            write!(f, " {class}.{subject}.{detail}")?;
        }
        Ok(())
    }
}

/// Delivery failure. Codes are members of `wrapt_mail_api::codes`; no server text is retained.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    /// A later attempt may succeed.
    #[error("transient mail transport failure: {code}")]
    Transient {
        /// Closed delivery code.
        code: &'static str,
        /// Validated numeric status, when the server supplied one.
        smtp_status: Option<SmtpStatus>,
    },
    /// Retrying this message cannot repair it.
    #[error("permanent mail transport failure: {code}")]
    Permanent {
        /// Closed delivery code.
        code: &'static str,
        /// Validated numeric status, when the server supplied one.
        smtp_status: Option<SmtpStatus>,
    },
}

impl TransportError {
    /// Stable code, without provider text.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::Transient { code, .. } | Self::Permanent { code, .. } => code,
        }
    }

    /// Validated completion status, if present.
    #[must_use]
    pub fn smtp_status(&self) -> Option<&SmtpStatus> {
        match self {
            Self::Transient { smtp_status, .. } | Self::Permanent { smtp_status, .. } => {
                smtp_status.as_ref()
            }
        }
    }

    /// Whether the caller should retry with its backoff.
    #[must_use]
    pub fn is_transient(&self) -> bool {
        matches!(self, Self::Transient { .. })
    }
}

/// One delivery attempt, cancellable by dropping the returned future.
pub trait Transport: Send + Sync {
    /// Send a message without retaining addresses, bodies or SMTP reply text in the outcome.
    fn send<'a>(
        &'a self,
        email: &'a OutgoingEmail,
    ) -> BoxFuture<'a, Result<TransportReceipt, TransportError>>;
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use wrapt_mail_api::codes;

    #[test]
    fn smtp_status_validates_both_codes_and_displays_only_numbers() {
        assert_eq!(
            SmtpStatus::new(550, Some((5, 1, 1))).unwrap().to_string(),
            "550 5.1.1"
        );
        assert_eq!(SmtpStatus::new(554, None).unwrap().to_string(), "554");
        for code in [0, 99, 199, 300, 399, 600, 1000] {
            assert!(SmtpStatus::new(code, None).is_none());
        }
        for enhanced in [(0, 1, 1), (3, 1, 1), (6, 1, 1), (5, 1000, 1), (5, 1, 1000)] {
            assert!(SmtpStatus::new(550, Some(enhanced)).is_none());
        }
    }

    #[test]
    fn error_accessors_preserve_classification_code_and_status() {
        let status = SmtpStatus::new(450, Some((4, 2, 1))).unwrap();
        let e = TransportError::Transient {
            code: codes::SMTP_TRANSIENT,
            smtp_status: Some(status),
        };
        assert!(e.is_transient());
        assert_eq!(e.code(), codes::SMTP_TRANSIENT);
        assert_eq!(e.smtp_status(), Some(&status));
        let e = TransportError::Permanent {
            code: codes::INVALID_MESSAGE,
            smtp_status: None,
        };
        assert!(!e.is_transient());
        assert!(e.smtp_status().is_none());
    }

    #[test]
    fn outgoing_debug_redacts_content_and_addresses() {
        let outgoing = OutgoingEmail {
            id: EmailId::new(),
            from: Mailbox::new("wrapt@wrapt.example", None).unwrap(),
            to: Mailbox::new("maya@wrapt.example", Some("Maya Example")).unwrap(),
            subject: "private-subject".to_owned(),
            text: "private-text".to_owned(),
            html: Some("private-html".to_owned()),
        };
        let debug = format!("{outgoing:?}");
        for value in [
            "@",
            "Maya Example",
            "private-subject",
            "private-text",
            "private-html",
        ] {
            assert!(!debug.contains(value), "{debug}");
        }
        assert!(debug.contains(&outgoing.id.to_string()));
    }
}
