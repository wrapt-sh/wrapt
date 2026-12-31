//! The mail contract (ADR-0015 as built, SV4): `EmailSender`, its DTOs and errors, and the typed
//! template layer with HTML escaping.
#![warn(missing_docs)]

use std::time::Duration;

use wrapt_core::Ctx;

pub mod codes;
mod error;
mod message;
pub mod template;

pub use error::{EmailError, TemplateError};
pub use message::{
    Delivered, Delivery, EmailId, EmailMessage, EmailReceipt, EmailStatus, EmailView, Mailbox,
};
pub use template::{EmailTemplate, Html, IntoHtml, single_line};

/// The service name.
pub const SERVICE: &str = "mail";

/// Outbound email, delivered directly or queued for a worker.
///
/// Idempotency keys are unique across both delivery modes. Reusing a key with different
/// content or the other mode returns [`EmailError::IdempotencyKeyReused`]. The guarantee lasts
/// while the message record exists: final records are deleted after the retention period
/// (90 days by default), after which the same key can create a new message.
///
/// Delivery is at least once: if the relay accepts a message and the process dies or an attempt
/// is dropped before its outcome is recorded, a retry after the lease expires can send it again.
/// Each attempt of that message carries the same Message-ID to help recognise duplicates;
/// SMTP cannot close this acceptance-to-recording window.
#[wrapt_core::contract]
#[async_trait::async_trait]
pub trait EmailSender: Send + Sync {
    /// Delivers now in the caller's task, with at most one SMTP attempt per call.
    ///
    /// A new key stores a direct message and attempts delivery. An already-sent message returns
    /// its stored delivery with `created: false` without another attempt; a pending message is
    /// attempted again, a live sending lease returns [`EmailError::InFlight`], and a permanently
    /// failed message returns [`EmailError::Rejected`] with its stored code.
    ///
    /// Callers with changing conditions (for example, a notification still being unseen) call
    /// this from their own job and check those conditions before **every** call. Retry
    /// [`EmailError::Transient`] with that job's backoff and snooze on [`EmailError::InFlight`]
    /// for its `retry_after`. Transient failures leave the message pending; if the caller stops
    /// retrying, the sweep marks it abandoned after 24 hours without changes.
    ///
    /// Takes at most [`Self::attempt_budget`] on the network, plus database time.
    ///
    /// # Errors
    /// Validation, authorization, idempotency conflicts, dependency failures, an in-flight
    /// attempt, or a transient or permanent delivery failure.
    async fn send(
        &self,
        cx: &Ctx,
        #[in_process = "its HTML is safe because of how it was made, and JSON does not say how"]
        message: EmailMessage,
    ) -> Result<Delivered, EmailError>;

    /// Stores the message and queues delivery in the same transaction, on the `mail` queue.
    ///
    /// Use this for email whose delivery depends on nothing that can change after this call.
    /// The worker retries with backoff. A new message returns `Pending`; a known key returns
    /// the existing receipt with `created: false` in any status. A failed message is never
    /// resent under the same key; a new delivery requires a new key.
    ///
    /// # Errors
    /// Validation, authorization, idempotency conflicts, disabled mail or unavailable dependencies.
    async fn enqueue(
        &self,
        cx: &Ctx,
        #[in_process = "its HTML is safe because of how it was made, and JSON does not say how"]
        message: EmailMessage,
    ) -> Result<EmailReceipt, EmailError>;

    /// Returns delivery metadata, without recipient, subject, bodies or SMTP reply text.
    ///
    /// # Errors
    /// [`EmailError::Forbidden`] for an agent actor, [`EmailError::NotFound`] for an absent
    /// record, or an unavailable dependency.
    async fn get(&self, cx: &Ctx, id: EmailId) -> Result<EmailView, EmailError>;

    /// The longest a delivery attempt may take on the network, including connection and TLS.
    /// Callers set their own job timeouts above this budget to leave time for database work.
    fn attempt_budget(&self) -> Duration;
}
