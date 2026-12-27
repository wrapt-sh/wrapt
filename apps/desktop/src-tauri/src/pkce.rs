//! PKCE values for the desktop sign-in (RFC 7636, S256). No Tauri types.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

/// A value that must never be logged: a verifier, a binding, a code, a ticket or a token.
/// `Debug` prints a placeholder; there is no `Display` and no `Serialize`.
#[derive(Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    #[must_use]
    pub const fn new(value: String) -> Self {
        Self(value)
    }

    /// The raw value. Use only to send it where it belongs.
    #[must_use]
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// The system random source failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the system random source failed")]
pub struct EntropyError;

fn random_b64<const N: usize>() -> Result<String, EntropyError> {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).map_err(|_| EntropyError)?;
    Ok(URL_SAFE_NO_PAD.encode(bytes))
}

/// 43 characters (32 random bytes).
///
/// # Errors
/// [`EntropyError`].
pub fn new_verifier() -> Result<Secret, EntropyError> {
    random_b64::<32>().map(Secret)
}

/// 43 characters (32 random bytes).
///
/// # Errors
/// [`EntropyError`].
pub fn new_binding() -> Result<Secret, EntropyError> {
    random_b64::<32>().map(Secret)
}

/// 32 characters (24 random bytes).
///
/// # Errors
/// [`EntropyError`].
pub fn new_state() -> Result<String, EntropyError> {
    random_b64::<24>()
}

/// `BASE64URL(SHA-256(value))`, 43 characters.
#[must_use]
pub fn s256(value: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(value.as_bytes()))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn rfc7636_example() {
        assert_eq!(
            s256("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    fn url_safe(s: &str) -> bool {
        s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    }

    #[test]
    fn lengths_match_the_server_bounds() {
        let v = new_verifier().unwrap();
        assert!((43..=128).contains(&v.expose().len()) && url_safe(v.expose()));
        let b = new_binding().unwrap();
        assert!((43..=128).contains(&b.expose().len()) && url_safe(b.expose()));
        let s = new_state().unwrap();
        assert!((16..=128).contains(&s.len()) && url_safe(&s));
    }

    #[test]
    fn values_are_fresh() {
        assert_ne!(
            new_verifier().unwrap().expose(),
            new_verifier().unwrap().expose()
        );
        assert_ne!(new_state().unwrap(), new_state().unwrap());
    }

    #[test]
    fn challenge_is_43_chars() {
        assert_eq!(s256("x").len(), 43);
    }

    #[test]
    fn secret_debug_is_redacted() {
        let s = Secret::new("hunter2-very-secret".to_owned());
        assert!(!format!("{s:?}").contains("hunter2"));
        assert!(!format!("{:?}", Some(&s)).contains("hunter2"));
    }
}
