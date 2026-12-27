//! The closed set of delivery codes. SMTP reply text never becomes a code.

/// Connection, DNS or I/O failure.
pub const CONNECTION: &str = "connection";
/// TLS failure.
pub const TLS: &str = "tls";
/// Attempt budget or command timeout.
pub const TIMEOUT: &str = "timeout";
/// Authentication failure; retried while the operator repairs configuration.
pub const AUTH: &str = "auth";
/// A transient SMTP reply.
pub const SMTP_TRANSIENT: &str = "smtp_transient";
/// A permanent SMTP rejection.
pub const SMTP_REJECTED: &str = "smtp_rejected";
/// The transport could not build the message.
pub const INVALID_MESSAGE: &str = "invalid_message";
/// The message used its attempt budget, including dropped attempts.
pub const ATTEMPTS_EXHAUSTED: &str = "attempts_exhausted";
/// A queued message encountered disabled mail.
pub const MAIL_DISABLED: &str = "mail_disabled";
/// An unfinished message stopped changing for 24 hours.
pub const ABANDONED: &str = "abandoned";
/// Privacy erasure prevented delivery.
pub const ERASED: &str = "erased";

/// Every delivery code, in contract order.
pub const ALL: &[&str] = &[
    CONNECTION,
    TLS,
    TIMEOUT,
    AUTH,
    SMTP_TRANSIENT,
    SMTP_REJECTED,
    INVALID_MESSAGE,
    ATTEMPTS_EXHAUSTED,
    MAIL_DISABLED,
    ABANDONED,
    ERASED,
];

/// Whether a value is one of the closed delivery codes.
#[must_use]
pub fn is_known(code: &str) -> bool {
    ALL.contains(&code)
}
