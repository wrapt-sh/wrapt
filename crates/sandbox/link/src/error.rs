use std::io;

use rustls::{AlertDescription, CertificateError};

use crate::preface::Refusal;

/// Why a link could not be made or kept. Never carries key material.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// The peer's key is not the pinned one (or the peer refused ours): `key_refused`.
    #[error("the peer's key is not the pinned key")]
    KeyRefused,
    /// A connect, handshake or preface did not finish in time: `unreachable`.
    #[error("timed out")]
    Timeout,
    /// TCP or other I/O failed: `unreachable`.
    #[error("i/o error: {0}")]
    Io(#[source] io::Error),
    /// TLS failed for a reason other than the peer's key (version, scheme, framing).
    #[error("TLS failed: {0}")]
    Tls(String),
    /// The peer did not negotiate the `wrapt-link` ALPN.
    #[error("the peer did not negotiate the wrapt-link ALPN")]
    Alpn,
    /// The preface is longer than [`PREFACE_MAX`](crate::PREFACE_MAX).
    #[error("the preface is too large")]
    PrefaceTooLarge,
    /// The preface or its answer is not the protocol.
    #[error("bad preface: {0}")]
    BadPreface(String),
    /// The accepting side refused the link (what was sent or received).
    #[error("the link was refused: {0:?}")]
    Refused(Refusal),
    /// Wrapt answered `moved`; the plain [`runner_start`](crate::runner_start) cannot act on it
    /// (use [`runner_start_or_moved`](crate::moved::runner_start_or_moved)).
    #[error("Wrapt has moved to {}", .0.to)]
    Moved(crate::preface::MovedNotice),
    /// HTTP/2 framing failed.
    #[error("link framing failed: {0}")]
    Protocol(String),
    /// The link is closed.
    #[error("the link is closed")]
    Closed,
    /// The URL is not `https` (or `http` to a loopback host).
    #[error("the URL must be https (plain http only to loopback)")]
    InsecureUrl,
    /// The HTTP upgrade was not answered with `101`.
    #[error("the upgrade was answered {0}")]
    UpgradeRefused(u16),
}

impl LinkError {
    /// Classifies an I/O error that may wrap a rustls error: a refused certificate, or an alert
    /// that says the peer refused ours, is [`LinkError::KeyRefused`].
    #[must_use]
    pub fn from_io(error: io::Error) -> Self {
        if let Some(inner) = error
            .get_ref()
            .and_then(|e| e.downcast_ref::<rustls::Error>())
        {
            return match inner {
                rustls::Error::InvalidCertificate(
                    CertificateError::ApplicationVerificationFailure
                    | CertificateError::BadEncoding
                    | CertificateError::UnknownIssuer
                    | CertificateError::NotValidForName
                    | CertificateError::BadSignature,
                )
                | rustls::Error::NoCertificatesPresented
                | rustls::Error::UnsupportedNameType => Self::KeyRefused,
                rustls::Error::AlertReceived(
                    AlertDescription::BadCertificate
                    | AlertDescription::UnsupportedCertificate
                    | AlertDescription::CertificateUnknown
                    | AlertDescription::UnknownCA
                    | AlertDescription::AccessDenied
                    | AlertDescription::CertificateRevoked
                    | AlertDescription::CertificateRequired,
                ) => Self::KeyRefused,
                other => Self::Tls(other.to_string()),
            };
        }
        match error.kind() {
            io::ErrorKind::TimedOut => Self::Timeout,
            _ => Self::Io(error),
        }
    }
}
