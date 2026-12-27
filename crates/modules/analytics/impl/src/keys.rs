//! Key material: browser keys (public, `hxpk_`) and server write keys (secret, `hxsk_`, stored as
//! SHA-256 only), from the operating system's CSPRNG.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};

use wrapt_analytics_api::AnalyticsError;

/// The prefix of a public browser key.
pub(crate) const BROWSER_PREFIX: &str = "hxpk_";
/// The prefix of a server write key.
pub(crate) const WRITE_PREFIX: &str = "hxsk_";

pub(crate) fn random<const N: usize>() -> Result<[u8; N], AnalyticsError> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|e| {
        tracing::error!(error = %e, "the system random source failed");
        AnalyticsError::Internal
    })?;
    Ok(bytes)
}

/// A new browser key: `hxpk_` and 128 random bits as hex.
pub(crate) fn browser_key() -> Result<String, AnalyticsError> {
    Ok(format!("{BROWSER_PREFIX}{}", hex(&random::<16>()?)))
}

/// A new write key secret: `hxsk_` and 256 random bits, URL-safe base64.
pub(crate) fn write_key() -> Result<String, AnalyticsError> {
    Ok(format!(
        "{WRITE_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(random::<32>()?)
    ))
}

/// The SHA-256 of a secret, as stored.
pub(crate) fn hash(secret: &str) -> [u8; 32] {
    Sha256::digest(secret.as_bytes()).into()
}

/// The SHA-256 of bytes.
pub(crate) fn hash_bytes(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// Lower-case hex.
pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_prefixes_and_differ() {
        let (a, b) = (browser_key().unwrap(), browser_key().unwrap());
        assert!(a.starts_with("hxpk_") && a.len() == 5 + 32);
        assert_ne!(a, b);
        let w = write_key().unwrap();
        assert!(w.starts_with("hxsk_") && w.len() > 40);
        assert_eq!(hex(&hash("abc"))[..8], *"ba7816bf");
    }
}
