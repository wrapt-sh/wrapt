//! The pairing token and the claim and status signatures (D3, D4).

use std::{fmt, time::SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    handshake::PROTOCOL,
    key::{Error, MachineKey, PublicKey},
    metadata::{Metadata, MetadataError, parse_canonical},
    wire::{b64, lp, random, unb64_array, within_window},
};

const TOKEN_PREFIX: &str = "wrpt_pair_";

/// The one-time token of "a server you create yourself": `wrpt_pair_` and 32 random bytes in
/// base64url. `Debug` is redacted.
#[derive(Clone)]
pub struct PairingToken(String);

impl PairingToken {
    /// A new random token.
    ///
    /// # Errors
    /// [`Error::Randomness`].
    pub fn generate() -> Result<Self, Error> {
        Ok(Self(format!("{TOKEN_PREFIX}{}", b64(&random::<32>()?))))
    }

    /// Reads a token.
    ///
    /// # Errors
    /// [`Error::InvalidKey`] (reused for "not a token") when the shape is wrong.
    pub fn parse(text: &str) -> Result<Self, Error> {
        let body = text.strip_prefix(TOKEN_PREFIX).ok_or(Error::InvalidKey)?;
        unb64_array::<32>(body).ok_or(Error::InvalidKey)?;
        Ok(Self(text.to_string()))
    }

    /// The token's 32 random bytes (the key material of `pair.v2-token`).
    pub(crate) fn secret_bytes(&self) -> [u8; 32] {
        self.0
            .strip_prefix(TOKEN_PREFIX)
            .and_then(unb64_array::<32>)
            .unwrap_or([0; 32])
    }

    /// The token text (show once, never log).
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// SHA-256 of the token text: what the core stores.
    #[must_use]
    pub fn hash(&self) -> [u8; 32] {
        Sha256::digest(self.0.as_bytes()).into()
    }
}

impl fmt::Debug for PairingToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PairingToken(<redacted>)")
    }
}

/// A claim or status signature failed.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ClaimError {
    /// Not `pair.v1`.
    #[error("protocol mismatch")]
    Protocol,
    /// Token, key or signature is malformed.
    #[error("malformed request")]
    Encoding,
    /// The timestamp is outside ±300 s.
    #[error("timestamp outside the window")]
    Expired,
    /// The signature does not verify.
    #[error("signature invalid")]
    Signature,
    /// The metadata is invalid or not canonical.
    #[error("metadata invalid: {0}")]
    Metadata(#[from] MetadataError),
}

/// `POST {core_url}/api/internal/runner-pairing/v1/claim`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimRequest {
    /// `pair.v1`.
    pub protocol: String,
    /// The pairing token (a secret: never log this body).
    pub token: String,
    /// The machine's OpenSSH public key line.
    pub machine_key: String,
    /// The canonical metadata text.
    pub metadata: String,
    /// Unix seconds.
    pub t: i64,
    /// Ed25519, base64url.
    pub signature: String,
}

/// A claim whose signature verified.
#[derive(Debug, Clone)]
pub struct VerifiedClaim {
    /// The token the machine presented.
    pub token: PairingToken,
    /// Its SHA-256, for the database lookup.
    pub token_hash: [u8; 32],
    /// The machine's key.
    pub public_key: PublicKey,
    /// The parsed metadata.
    pub metadata: Metadata,
    /// The exact canonical text that was signed.
    pub metadata_json: String,
}

fn claim_message(token: &PairingToken, machine_key: &str, metadata: &str, t: i64) -> Vec<u8> {
    let mut m = Vec::new();
    lp(&mut m, b"pair.v1/claim");
    lp(&mut m, &token.hash());
    lp(&mut m, machine_key.as_bytes());
    lp(&mut m, metadata.as_bytes());
    lp(&mut m, &t.to_be_bytes());
    m
}

/// Signs a claim.
#[must_use]
pub fn sign_claim(
    key: &MachineKey,
    token: &PairingToken,
    metadata_json: &str,
    t: i64,
) -> ClaimRequest {
    let machine_key = key.public_line();
    let signature = key.sign_b64(&claim_message(token, &machine_key, metadata_json, t));
    ClaimRequest {
        protocol: PROTOCOL.into(),
        token: token.as_str().to_string(),
        machine_key,
        metadata: metadata_json.to_string(),
        t,
        signature,
    }
}

/// Verifies a claim at `now`.
///
/// # Errors
/// See [`ClaimError`].
pub fn verify_claim(req: &ClaimRequest, now: SystemTime) -> Result<VerifiedClaim, ClaimError> {
    if req.protocol != PROTOCOL {
        return Err(ClaimError::Protocol);
    }
    let token = PairingToken::parse(&req.token).map_err(|_| ClaimError::Encoding)?;
    let public_key = PublicKey::parse(&req.machine_key).map_err(|_| ClaimError::Encoding)?;
    let signature = unb64_array::<64>(&req.signature).ok_or(ClaimError::Encoding)?;
    if !within_window(req.t, now) {
        return Err(ClaimError::Expired);
    }
    let message = claim_message(&token, &req.machine_key, &req.metadata, req.t);
    if !public_key.verify(&message, &signature) {
        return Err(ClaimError::Signature);
    }
    let metadata = parse_canonical(&req.metadata)?;
    Ok(VerifiedClaim {
        token_hash: token.hash(),
        token,
        public_key,
        metadata,
        metadata_json: req.metadata.clone(),
    })
}

/// `POST {core_url}/api/internal/runner-pairing/v1/status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusRequest {
    /// The pairing id.
    pub pairing_id: String,
    /// Unix seconds.
    pub t: i64,
    /// Ed25519, base64url.
    pub signature: String,
}

fn status_message(pairing_id: &str, t: i64) -> Vec<u8> {
    let mut m = Vec::new();
    lp(&mut m, b"pair.v1/status");
    lp(&mut m, pairing_id.as_bytes());
    lp(&mut m, &t.to_be_bytes());
    m
}

/// Signs a status request.
#[must_use]
pub fn sign_status(key: &MachineKey, pairing_id: &str, t: i64) -> StatusRequest {
    StatusRequest {
        pairing_id: pairing_id.to_string(),
        t,
        signature: key.sign_b64(&status_message(pairing_id, t)),
    }
}

/// Verifies a status request against the pairing's recorded public key line.
///
/// # Errors
/// See [`ClaimError`].
pub fn verify_status(
    req: &StatusRequest,
    recorded_public_line: &str,
    now: SystemTime,
) -> Result<(), ClaimError> {
    let key = PublicKey::parse(recorded_public_line).map_err(|_| ClaimError::Encoding)?;
    let signature = unb64_array::<64>(&req.signature).ok_or(ClaimError::Encoding)?;
    if !within_window(req.t, now) {
        return Err(ClaimError::Expired);
    }
    if key.verify(&status_message(&req.pairing_id, req.t), &signature) {
        Ok(())
    } else {
        Err(ClaimError::Signature)
    }
}

/// The state a pairing reports to the machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingState {
    /// Waiting for an admin to confirm.
    Pending,
    /// Confirmed: the response carries the token.
    Confirmed,
    /// Cancelled by an admin.
    Cancelled,
    /// Replaced by a newer pairing.
    Replaced,
}

/// The `status` response. `token` is a secret: send with `Cache-Control: no-store`.
#[derive(Clone, Serialize, Deserialize)]
pub struct StatusResponse {
    /// The state.
    pub state: PairingState,
    /// The profile the machine serves (confirmed only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// The account token (confirmed only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
    /// The core's URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub core_url: Option<String>,
    /// Where threads' plain HTTP is forwarded (verified TLS upstream).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_core_url: Option<String>,
    /// Where the console tunnel bytes are forwarded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_console_addr: Option<String>,
}

impl fmt::Debug for StatusResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StatusResponse")
            .field("state", &self.state)
            .field("profile", &self.profile)
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .field("core_url", &self.core_url)
            .field("thread_core_url", &self.thread_core_url)
            .field("thread_console_addr", &self.thread_console_addr)
            .finish()
    }
}
