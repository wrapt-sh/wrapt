//! Tunnel identities bind the stable sandbox and thread to one provider machine incarnation.

use serde::{Deserialize, Serialize};
use x509_parser::{extensions::GeneralName, prelude::*};

use crate::TunnelError;

/// The URI SAN namespace used by tunnel client certificates.
pub const URI_PREFIX: &str = "urn:harness:tunnel:";

/// Identity authenticated by mTLS. A resumed sandbox has a new `machine_id`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TunnelIdentity {
    /// Stable sandbox id: `[a-z0-9][a-z0-9-]{0,62}`.
    pub sandbox_id: String,
    /// Canonical thread key: `TH-` and a positive integer without leading zeros.
    pub thread_key: String,
    /// Provider machine id: `[A-Za-z0-9._-]{1,128}`.
    pub machine_id: String,
}

impl TunnelIdentity {
    /// Constructs and validates an identity.
    ///
    /// # Errors
    /// Returns [`TunnelError::Identity`] when any field fails its grammar.
    pub fn new(
        sandbox_id: impl Into<String>,
        thread_key: impl Into<String>,
        machine_id: impl Into<String>,
    ) -> Result<Self, TunnelError> {
        let identity = Self {
            sandbox_id: sandbox_id.into(),
            thread_key: thread_key.into(),
            machine_id: machine_id.into(),
        };
        identity.validate()?;
        Ok(identity)
    }

    /// Checks the identity, including identities deserialized or built with public fields.
    ///
    /// # Errors
    /// Returns [`TunnelError::Identity`] for an invalid field.
    pub fn validate(&self) -> Result<(), TunnelError> {
        let sandbox = self.sandbox_id.as_bytes();
        if !(1..=63).contains(&sandbox.len())
            || !sandbox[0].is_ascii_lowercase() && !sandbox[0].is_ascii_digit()
            || !sandbox
                .iter()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
        {
            return Err(TunnelError::Identity("invalid sandbox id"));
        }
        let number = self.thread_key.strip_prefix("TH-").unwrap_or_default();
        if number.is_empty()
            || number.starts_with('0')
            || !number.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(TunnelError::Identity("invalid thread key"));
        }
        if !(1..=128).contains(&self.machine_id.len())
            || !self
                .machine_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(TunnelError::Identity("invalid machine id"));
        }
        Ok(())
    }

    /// The canonical URI SAN. Call [`Self::validate`] after mutating public fields.
    #[must_use]
    pub fn to_uri(&self) -> String {
        format!(
            "{URI_PREFIX}{}:{}:{}",
            self.sandbox_id, self.thread_key, self.machine_id
        )
    }

    /// Parses the exact canonical URI, with no percent decoding, extra components or whitespace.
    ///
    /// # Errors
    /// Returns [`TunnelError::Identity`] for a noncanonical URI or invalid identity.
    pub fn from_uri(uri: &str) -> Result<Self, TunnelError> {
        let mut parts = uri
            .strip_prefix(URI_PREFIX)
            .ok_or(TunnelError::Identity("invalid URI prefix"))?
            .split(':');
        let sandbox = parts
            .next()
            .ok_or(TunnelError::Identity("missing sandbox id"))?;
        let thread = parts
            .next()
            .ok_or(TunnelError::Identity("missing thread key"))?;
        let machine = parts
            .next()
            .ok_or(TunnelError::Identity("missing machine id"))?;
        if parts.next().is_some() {
            return Err(TunnelError::Identity("extra URI component"));
        }
        Self::new(sandbox, thread, machine)
    }
}

/// Extracts an identity from a peer certificate already verified by the mTLS transport.
///
/// This parses identity only; the caller verifies trust, validity and client-auth usage before
/// calling it. Exactly one URI SAN is allowed, in our namespace, and exactly one matching CN.
///
/// # Errors
/// Returns [`TunnelError`] for malformed DER, ambiguous SANs, invalid identity or a CN mismatch.
pub fn identity_from_cert_der(der: &[u8]) -> Result<TunnelIdentity, TunnelError> {
    let error =
        || TunnelError::Certificate("expected one tunnel URI SAN and its sandbox CN".into());
    let (rest, cert) = X509Certificate::from_der(der).map_err(|_| error())?;
    if !rest.is_empty() {
        return Err(error());
    }
    let san = cert
        .subject_alternative_name()
        .map_err(|_| error())?
        .ok_or_else(error)?;
    let mut uris = san
        .value
        .general_names
        .iter()
        .filter_map(|name| match name {
            GeneralName::URI(uri) => Some(*uri),
            _ => None,
        });
    let identity = TunnelIdentity::from_uri(uris.next().ok_or_else(error)?)?;
    if uris.next().is_some() {
        return Err(error());
    }
    let mut names = cert.subject().iter_common_name();
    let cn = names
        .next()
        .ok_or_else(error)?
        .as_str()
        .map_err(|_| error())?;
    if names.next().is_some() || cn != identity.sandbox_id {
        return Err(error());
    }
    Ok(identity)
}
