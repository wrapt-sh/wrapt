//! Tunnel identities issued by the core (OV4c D9).
//!
//! A paired runner's control plane never holds the tunnel CA: it asks the core for the client key
//! and certificate of one sandbox's tunnel. The core checks that the sandbox is pinned to a
//! profile the caller acts for and signs the identity `(sandbox, its thread, machine)`.

use std::fmt;

use serde::{Deserialize, Serialize};

/// `POST /sandbox/v1/tunnel-identities`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelIdentityRequest {
    /// The sandbox id (`th-12`).
    pub sandbox: String,
    /// The provider machine id the certificate is issued for.
    pub machine: String,
}

/// The answer: the CA certificate and a fresh short-lived client key and certificate.
///
/// `Cache-Control: no-store`, and the response is never kept by the idempotency layer. `Debug`
/// redacts the private key; never log a body that contains it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TunnelIdentityResponse {
    /// The tunnel CA certificate, PEM.
    pub ca_pem: String,
    /// The client certificate, PEM.
    pub cert_pem: String,
    /// The client private key, PEM. Secret.
    pub key_pem: String,
}

impl fmt::Debug for TunnelIdentityResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TunnelIdentityResponse")
            .field("ca_pem", &self.ca_pem)
            .field("cert_pem", &self.cert_pem)
            .field("key_pem", &"[redacted]")
            .finish()
    }
}
