//! The sealed client secret (ADR-0120 section 4, interim vault): AES-256-GCM under
//! `[identity] provider_secret_key`, a fresh random nonce per value, the provider id and slug as
//! associated data so a ciphertext moved to another row does not open. The plaintext only leaves this
//! module as a [`Secret`] to the web layer.

use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::rand::{SecureRandom, SystemRandom};
use uuid::Uuid;
use wrapt_config::Secret;

use crate::IdentityError;
use crate::secrets::sha256;

/// A sealed value as stored in `identity.auth_provider_secret`.
pub(crate) struct Sealed {
    /// Ciphertext with the authentication tag appended.
    pub ciphertext: Vec<u8>,
    /// The 96-bit nonce.
    pub nonce: Vec<u8>,
    /// A short digest of the key that sealed it (for rotation).
    pub key_id: String,
}

pub(crate) struct ProviderSecrets {
    key: Option<(LessSafeKey, String)>,
    random: SystemRandom,
}

impl std::fmt::Debug for ProviderSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProviderSecrets")
            .field("configured", &self.key.is_some())
            .finish()
    }
}

const UNCONFIGURED: IdentityError = IdentityError::ServiceUnavailable("secret_store_unconfigured");

fn aad(provider: Uuid, slug: &str) -> Aad<Vec<u8>> {
    Aad::from(format!("workplace.identity.auth_provider.{provider}.{slug}").into_bytes())
}

impl ProviderSecrets {
    /// A store under `key`; `None` refuses every operation with `secret_store_unconfigured`.
    pub fn new(key: Option<[u8; 32]>) -> Self {
        let key = key.and_then(|bytes| {
            let id: String = sha256(&bytes)
                .iter()
                .take(4)
                .map(|b| format!("{b:02x}"))
                .collect();
            UnboundKey::new(&AES_256_GCM, &bytes)
                .ok()
                .map(|k| (LessSafeKey::new(k), id))
        });
        Self {
            key,
            random: SystemRandom::new(),
        }
    }

    pub fn seal(
        &self,
        provider: Uuid,
        slug: &str,
        plaintext: &Secret,
    ) -> Result<Sealed, IdentityError> {
        let (key, key_id) = self.key.as_ref().ok_or(UNCONFIGURED)?;
        let mut nonce = [0u8; NONCE_LEN];
        self.random
            .fill(&mut nonce)
            .map_err(|_| IdentityError::Internal("the system random source failed"))?;
        let mut buffer = plaintext.expose().as_bytes().to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            aad(provider, slug),
            &mut buffer,
        )
        .map_err(|_| IdentityError::Internal("the provider secret could not be sealed"))?;
        Ok(Sealed {
            ciphertext: buffer,
            nonce: nonce.to_vec(),
            key_id: key_id.clone(),
        })
    }

    pub fn open(
        &self,
        provider: Uuid,
        slug: &str,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> Result<Secret, IdentityError> {
        const FAILED: IdentityError =
            IdentityError::Internal("the sealed provider secret did not open");
        let (key, _) = self.key.as_ref().ok_or(UNCONFIGURED)?;
        let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| FAILED)?;
        let mut buffer = ciphertext.to_vec();
        let plain = key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                aad(provider, slug),
                &mut buffer,
            )
            .map_err(|_| FAILED)?;
        let text = std::str::from_utf8(plain).map_err(|_| FAILED)?;
        Ok(Secret::new(text))
    }
}
