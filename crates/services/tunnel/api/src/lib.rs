//! The sandbox tunnel contract (ADR-0053, AG4): the gRPC protocol, authenticated tunnel identity
//! and CA, asciicast v2 writer, and shared limits. Linked by the gateway, threadd and the sandbox
//! control plane, and (OV4c D9) by the threads module, whose core signs the tunnel identities of
//! paired runners, which hold no CA.
#![warn(missing_docs)]

pub mod asciicast;
pub mod ca;
pub mod identity;
pub mod proto;
pub mod relay;
pub mod timing;

pub use ca::{IssuedCert, TunnelCa};
pub use identity::{TunnelIdentity, identity_from_cert_der};

/// A malformed tunnel identity, certificate, or failed CA operation.
#[derive(Debug, thiserror::Error)]
pub enum TunnelError {
    /// An identity field or its URI representation is invalid.
    #[error("invalid tunnel identity: {0}")]
    Identity(&'static str),
    /// A certificate is malformed or inconsistent with its identity or signing key.
    #[error("invalid tunnel certificate: {0}")]
    Certificate(String),
    /// Certificate generation or key parsing failed.
    #[error("tunnel certificate generation failed: {0}")]
    Crypto(#[from] rcgen::Error),
    /// A certificate timestamp or validity interval is out of range.
    #[error("invalid tunnel certificate validity: {0}")]
    Time(String),
    /// Reading or writing a CA file failed.
    #[error("tunnel CA file operation failed: {0}")]
    Io(#[from] std::io::Error),
}
