//! The GitHub App's JWT (D15): RS256 signed with `aws-lc-rs` from the App's PEM key. Not
//! `jsonwebtoken`: its RS256 path uses the `rsa` crate (RUSTSEC-2023-0071).

use std::fmt;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::json;
use wrapt_core::time::Timestamp;

/// Why a key could not be loaded or used. Never carries key material.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyError {
    /// No PEM block, or one that is not a private key.
    NotPem,
    /// The PEM body is not valid base64.
    BadEncoding,
    /// The bytes are not an acceptable RSA private key (2048 bits or more).
    Rejected,
    /// Signing failed.
    Signing,
}

impl fmt::Display for KeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::NotPem => "not a PEM private key",
            Self::BadEncoding => "the PEM body is not valid base64",
            Self::Rejected => "not an acceptable RSA private key",
            Self::Signing => "signing failed",
        })
    }
}

impl std::error::Error for KeyError {}

/// The App's private key.
pub struct AppKey {
    pair: RsaKeyPair,
}

impl fmt::Debug for AppKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("AppKey([redacted])")
    }
}

impl AppKey {
    /// Parses a PEM private key: `RSA PRIVATE KEY` (PKCS#1) or `PRIVATE KEY` (PKCS#8).
    ///
    /// # Errors
    /// [`KeyError`] for anything else.
    pub fn from_pem(pem: &str) -> Result<Self, KeyError> {
        let mut label = None;
        let mut body = String::new();
        let mut ended = false;
        for line in pem.lines().map(str::trim) {
            if let Some(rest) = line.strip_prefix("-----BEGIN ") {
                if label.is_some() {
                    break;
                }
                label = rest.strip_suffix("-----");
            } else if line.starts_with("-----END ") {
                ended = true;
                break;
            } else if label.is_some() {
                body.push_str(line);
            }
        }
        let label = label.filter(|_| ended).ok_or(KeyError::NotPem)?;
        let der = STANDARD.decode(body).map_err(|_| KeyError::BadEncoding)?;
        let pair = match label {
            "RSA PRIVATE KEY" => RsaKeyPair::from_der(&der),
            "PRIVATE KEY" => RsaKeyPair::from_pkcs8(&der),
            _ => return Err(KeyError::NotPem),
        }
        .map_err(|_| KeyError::Rejected)?;
        Ok(Self { pair })
    }

    /// A JWT for `app_id` valid from a minute ago (clock skew) to nine minutes from `now`, so
    /// it lives inside GitHub's ten-minute limit.
    ///
    /// # Errors
    /// [`KeyError::Signing`].
    pub fn app_jwt(&self, app_id: &str, now: Timestamp) -> Result<String, KeyError> {
        let now = now.as_jiff().as_second();
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = json!({"iat": now - 60, "exp": now + 9 * 60, "iss": app_id});
        let claims = URL_SAFE_NO_PAD.encode(claims.to_string());
        let input = format!("{header}.{claims}");
        let mut signature = vec![0_u8; self.pair.public_modulus_len()];
        self.pair
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                input.as_bytes(),
                &mut signature,
            )
            .map_err(|_| KeyError::Signing)?;
        Ok(format!("{input}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}
