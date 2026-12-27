//! Signing and verifying webhook deliveries (PL8 plan D4).
//!
//! Core sends `Workplace-Signature: t=<unix seconds>,v1=<hex hmac-sha256 of "<t>.<body>">`.
//! A plugin author verifies it with [`verify`] before trusting a delivery. The comparison is
//! constant time (the `hmac` crate's `verify_slice`), and the timestamp must be within a
//! tolerance of the receiver's clock so a captured delivery cannot be replayed later.

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// The HTTP header that carries the signature.
pub const HEADER: &str = "Workplace-Signature";
/// The tolerance a receiver should use by default: five minutes either way.
pub const TOLERANCE_SECS: i64 = 300;

type HmacSha256 = Hmac<Sha256>;

/// Why a signature was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SignatureError {
    /// The header is not `t=<int>,v1=<hex>`.
    #[error("malformed signature header")]
    Malformed,
    /// The timestamp is further from `now` than the tolerance.
    #[error("signature timestamp is outside the tolerance")]
    TimestampOutOfTolerance,
    /// No `v1` value matches the body and secret.
    #[error("signature does not match")]
    Mismatch,
}

fn mac(secret: &[u8], timestamp: i64, body: &[u8]) -> HmacSha256 {
    // HMAC accepts keys of any length, so `new_from_slice` cannot fail.
    let mut mac = HmacSha256::new_from_slice(secret).unwrap_or_else(|_| unreachable!());
    mac.update(timestamp.to_string().as_bytes());
    mac.update(b".");
    mac.update(body);
    mac
}

fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return None;
    }
    text.as_bytes()
        .chunks(2)
        .map(|pair| {
            let digit = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            Some(digit(pair[0])? << 4 | digit(pair[1])?)
        })
        .collect()
}

/// The header value for `body`, signed with `secret` at `timestamp` (unix seconds).
#[must_use]
pub fn sign(secret: &[u8], timestamp: i64, body: &[u8]) -> String {
    let tag = mac(secret, timestamp, body).finalize().into_bytes();
    format!("t={timestamp},v1={}", to_hex(&tag))
}

/// Verify a `Workplace-Signature` header value against the raw request body.
///
/// `now` is the receiver's unix time; the signed timestamp must be within `tolerance_secs` of it
/// (both directions). Unknown schemes in the header are ignored; several `v1` values are
/// accepted (secret rotation) and any one that matches is enough.
///
/// # Errors
/// [`SignatureError`] naming the first failing check.
pub fn verify(
    secret: &[u8],
    header: &str,
    body: &[u8],
    now: i64,
    tolerance_secs: i64,
) -> Result<(), SignatureError> {
    let mut timestamp: Option<i64> = None;
    let mut candidates: Vec<Vec<u8>> = Vec::new();
    for part in header.split(',') {
        let (key, value) = part
            .trim()
            .split_once('=')
            .ok_or(SignatureError::Malformed)?;
        match key {
            "t" => {
                if timestamp.is_some() {
                    return Err(SignatureError::Malformed);
                }
                timestamp = Some(value.parse().map_err(|_| SignatureError::Malformed)?);
            }
            "v1" => candidates.push(from_hex(value).ok_or(SignatureError::Malformed)?),
            _ => {}
        }
    }
    let timestamp = timestamp.ok_or(SignatureError::Malformed)?;
    if candidates.is_empty() || candidates.iter().any(Vec::is_empty) {
        return Err(SignatureError::Malformed);
    }
    if timestamp.abs_diff(now) > tolerance_secs.unsigned_abs() {
        return Err(SignatureError::TimestampOutOfTolerance);
    }
    let matched = candidates
        .iter()
        .any(|c| mac(secret, timestamp, body).verify_slice(c).is_ok());
    if matched {
        Ok(())
    } else {
        Err(SignatureError::Mismatch)
    }
}

/// [`verify`] under the name the plan and the author guide use.
///
/// # Errors
/// As [`verify`].
pub fn verify_signature(
    secret: &[u8],
    header: &str,
    body: &[u8],
    now: i64,
    tolerance_secs: i64,
) -> Result<(), SignatureError> {
    verify(secret, header, body, now, tolerance_secs)
}
