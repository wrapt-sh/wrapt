//! `[privacy]` settings (plan D10).
//!
//! The pepper keys the tombstone hashes and the sealed replay records. It is required outside
//! `development` and `test`; there a fixed, documented development pepper is used (with one
//! warning per process) so the owner's app keeps starting. The development pepper is public:
//! never rely on it for anything that matters.

use std::sync::Once;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde::Deserialize;
use wrapt_config::Secret;

/// The shortest pepper, after base64 decoding.
pub const MIN_PEPPER_BYTES: usize = 32;

/// The pepper used in `development` and `test` when none is configured. Public by design.
pub const DEV_PEPPER: &[u8] = b"harness-development-pepper-is-public-0001";

/// Environments in which the fallback pepper is allowed.
const FALLBACK_ENVIRONMENTS: [&str; 2] = ["development", "test"];

static WARN_ONCE: Once = Once::new();

/// The `[privacy]` section. An absent section is valid in `development` and `test`.
#[derive(Debug, Default, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub struct PrivacyConfig {
    /// The tombstone pepper: at least 32 random bytes as base64 (`openssl rand -base64 32`).
    /// Environment variable `WRAPT__PRIVACY__PEPPER`.
    #[serde(default)]
    pub pepper: Option<Secret>,
}

fn decode(text: &str) -> Option<Vec<u8>> {
    STANDARD
        .decode(text.trim())
        .ok()
        .filter(|b| b.len() >= MIN_PEPPER_BYTES)
}

impl PrivacyConfig {
    /// The pepper bytes for the environment `env_name`: the configured pepper, or the
    /// development pepper in `development` and `test` (a warning is logged once).
    ///
    /// # Errors
    /// A message for the configuration report when the pepper is missing outside development and
    /// test, or is not base64 of at least 32 bytes.
    pub fn pepper_bytes(&self, env_name: &str) -> Result<Vec<u8>, String> {
        match &self.pepper {
            Some(secret) => decode(secret.expose()).ok_or_else(|| {
                format!(
                    "privacy.pepper: must be base64 of at least {MIN_PEPPER_BYTES} bytes \
                     (openssl rand -base64 32)"
                )
            }),
            None if FALLBACK_ENVIRONMENTS.contains(&env_name) => {
                WARN_ONCE.call_once(|| {
                    tracing::warn!(
                        environment = env_name,
                        "privacy.pepper is not set: using the public development pepper; \
                         set WRAPT__PRIVACY__PEPPER outside development"
                    );
                });
                Ok(DEV_PEPPER.to_vec())
            }
            None => Err(format!(
                "privacy.pepper: required in the `{env_name}` environment \
                 (WRAPT__PRIVACY__PEPPER, openssl rand -base64 32)"
            )),
        }
    }

    /// Cross-field checks, as field messages for the app's configuration report.
    #[must_use]
    pub fn check(&self, env_name: &str) -> Vec<String> {
        self.pepper_bytes(env_name).err().into_iter().collect()
    }
}

#[cfg(test)]
mod pepper_compat_tests {
    /// Tombstones hashed in development before the rename were keyed with this pepper.
    #[test]
    fn the_dev_pepper_is_the_pre_rename_value() {
        assert_eq!(
            super::DEV_PEPPER,
            b"harness-development-pepper-is-public-0001"
        );
    }
}
