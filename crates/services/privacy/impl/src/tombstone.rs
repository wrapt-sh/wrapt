//! Tombstone hashes (ADR-0019 §3; plan D10).
//!
//! A tombstone records that an identifier was erased without keeping the identifier:
//! `HMAC-SHA256(pepper, kind ‖ ':' ‖ normalized value)`. Callers pass the normalized value
//! ([`SubjectIdentifiers::hashable`](wrapt_privacy_api::SubjectIdentifiers::hashable)); the
//! kind prefix keeps an email and a person reference with the same text apart.

use hmac::{Hmac, Mac};
use sha2::Sha256;
use wrapt_privacy_api::IdentifierKind;

/// The tombstone hash of `normalized_value` under `pepper`.
#[must_use]
pub fn hash(pepper: &[u8], kind: IdentifierKind, normalized_value: &str) -> [u8; 32] {
    // HMAC accepts keys of any length, so `new_from_slice` cannot fail.
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(pepper)
        .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"));
    mac.update(kind.as_str().as_bytes());
    mac.update(b":");
    mac.update(normalized_value.as_bytes());
    mac.finalize().into_bytes().into()
}
