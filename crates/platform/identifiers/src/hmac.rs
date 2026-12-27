//! The shared email key (moved verbatim from Analytics' `identity.rs`, DR2a, CC6 D16).

use hmac::{Hmac, Mac};
use sha2::Sha256;

use crate::email::canonical_email;

/// HMAC-SHA256 of the [`canonical_email`] with the shared pepper, 64 lower-case hex characters.
/// `None` without a pepper (or with an empty one) and for an invalid email. It is the key
/// Analytics and the CRM exports use for a person, so no caller can feed it a differently
/// normalised string.
#[must_use]
pub fn email_hmac(raw_email: &str, pepper: Option<&[u8]>) -> Option<String> {
    use std::fmt::Write as _;
    let email = canonical_email(raw_email)?;
    let key = pepper.filter(|p| !p.is_empty())?;
    let mut mac = Hmac::<Sha256>::new_from_slice(key).ok()?;
    mac.update(email.as_bytes());
    Some(
        mac.finalize()
            .into_bytes()
            .iter()
            .fold(String::with_capacity(64), |mut out, b| {
                let _ = write!(out, "{b:02x}");
                out
            }),
    )
}
