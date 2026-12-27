//! Randomness, hashing and encodings shared by sessions and tokens.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use wrapt_core::time::Timestamp;

use crate::IdentityError;

/// `N` bytes from the operating system's CSPRNG.
pub(crate) fn random<const N: usize>() -> Result<[u8; N], IdentityError> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes)
        .map_err(|_| IdentityError::Internal("the system random source failed"))?;
    Ok(bytes)
}

/// SHA-256 of `data`.
pub(crate) fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

/// Base64url without padding.
pub(crate) fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// The 32 bytes a 43-character base64url value stands for, or `None` for anything else.
pub(crate) fn b64_32(value: &str) -> Option<[u8; 32]> {
    if value.len() != 43 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(value).ok()?;
    bytes.try_into().ok()
}

/// `at` moved by `secs` seconds (saturating at `at` on overflow).
pub(crate) fn plus(at: Timestamp, secs: i64) -> Timestamp {
    at.as_jiff()
        .checked_add(jiff::SignedDuration::from_secs(secs))
        .map_or(at, Timestamp::from_jiff)
}
