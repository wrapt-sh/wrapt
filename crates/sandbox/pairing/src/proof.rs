//! The `Wrapt-Runner-Proof` header of a paired runner's requests (D6).

use std::time::SystemTime;

use crate::{
    key::{MachineKey, PublicKey},
    wire::{b64, lp, unb64, unb64_array, unix_secs, within_window},
};

/// The header's name.
pub const PROOF_HEADER: &str = "Wrapt-Runner-Proof";

/// The verifier's verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProofCheck {
    /// The recorded key signed this request.
    Valid,
    /// Another key, with a signature that verifies under it, signed this request.
    OtherKey {
        /// `SHA256:<base64>` of the other key.
        fingerprint: String,
    },
    /// The recorded key signed this request, but `t` is outside the clock window.
    OutsideWindow {
        /// `t - now` in seconds: positive when the machine's clock is ahead.
        offset_secs: i64,
    },
    /// Missing, malformed, not verifying, or another key's proof outside the window.
    Invalid,
}

fn message(method: &str, path_and_query: &str, t: i64) -> Vec<u8> {
    let mut m = Vec::new();
    lp(&mut m, b"wrapt-runner-proof/v1");
    lp(&mut m, method.as_bytes());
    lp(&mut m, path_and_query.as_bytes());
    lp(&mut m, &t.to_be_bytes());
    m
}

/// Builds the header value `v1 k=<key> t=<unix seconds> s=<signature>`.
#[must_use]
pub fn sign_proof(key: &MachineKey, method: &str, path_and_query: &str, t: i64) -> String {
    format!(
        "v1 k={} t={t} s={}",
        b64(key.public().as_bytes()),
        key.sign_b64(&message(method, path_and_query, t))
    )
}

/// Checks a header against the recorded key.
#[must_use]
pub fn verify_proof(
    header: Option<&str>,
    recorded_public_line: &str,
    method: &str,
    path_and_query: &str,
    now: SystemTime,
) -> ProofCheck {
    let Some(header) = header else {
        return ProofCheck::Invalid;
    };
    let mut parts = header.split(' ');
    if parts.next() != Some("v1") {
        return ProofCheck::Invalid;
    }
    let (mut k, mut t, mut s) = (None, None, None);
    for part in parts {
        match part.split_once('=') {
            Some(("k", v)) if k.is_none() => k = Some(v),
            Some(("t", v)) if t.is_none() => t = Some(v),
            Some(("s", v)) if s.is_none() => s = Some(v),
            _ => return ProofCheck::Invalid,
        }
    }
    let (Some(k), Some(t), Some(s)) = (k, t, s) else {
        return ProofCheck::Invalid;
    };
    let (Some(k), Ok(t), Some(s)) = (unb64_array::<32>(k), t.parse::<i64>(), unb64(s)) else {
        return ProofCheck::Invalid;
    };
    let (Ok(presented), Ok(recorded)) = (
        PublicKey::from_bytes(k),
        PublicKey::parse(recorded_public_line),
    ) else {
        return ProofCheck::Invalid;
    };
    if !presented.verify(&message(method, path_and_query, t), &s) {
        return ProofCheck::Invalid;
    }
    if !within_window(t, now) {
        // Only the recorded key's own, verifying proof may learn the difference; anything else
        // stays "invalid", so a caller without the key learns nothing.
        return if presented == recorded {
            ProofCheck::OutsideWindow {
                offset_secs: t - unix_secs(now),
            }
        } else {
            ProofCheck::Invalid
        };
    }
    if presented == recorded {
        ProofCheck::Valid
    } else {
        ProofCheck::OtherKey {
            fingerprint: presented.fingerprint(),
        }
    }
}
