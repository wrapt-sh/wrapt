//! Envelope encryption of stored credentials (D5, ADR-0015).
//!
//! Every secret is sealed with AES-256-GCM under a fresh random data key (DEK). The DEK is wrapped
//! by a [`KeyProvider`]: [`LocalKeyProvider`] in development (a master key from the git-ignored
//! `.env`), a KMS provider in production (a stub until that track exists). The secret's associated
//! data is `credential_id ‖ kind ‖ version`, so a ciphertext cannot be moved to another row, kind
//! or version. Unwrapped DEKs are cached for five minutes (by the service clock) and zeroed when
//! they leave the cache. Every decrypt writes an audit event to the log; never the plaintext.

use std::fmt;
use std::sync::Arc;

use async_trait::async_trait;
use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use aws_lc_rs::rand;
use secrecy::SecretString;
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::time::{Clock, Timestamp};
use wrapt_integrations_api::sdk::CredentialKind;
use zeroize::Zeroizing;

/// The layout of the stored envelope; `integrations.credential.enc_version`.
pub const ENC_VERSION: i32 = 1;

/// How long an unwrapped DEK stays cached.
pub const DEK_TTL_SECS: i64 = 5 * 60;

const DEK_AAD_PREFIX: &[u8] = b"harness.integrations.dek";
const CACHE_CAPACITY: u64 = 4096;

/// What went wrong sealing or opening.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum CryptoError {
    /// The credential was wrapped under a key this provider does not hold (another master key).
    #[error("the credential was sealed under a different key")]
    KeyMismatch,
    /// The ciphertext does not authenticate (tampered, or moved to another id, kind or version).
    #[error("the credential does not authenticate")]
    Decrypt,
    /// The key provider failed or is not available.
    #[error("key provider: {0}")]
    Provider(String),
    /// The stored envelope is malformed or uses an unknown layout.
    #[error("malformed envelope: {0}")]
    Malformed(&'static str),
    /// The system random source or the cipher failed.
    #[error("crypto failure: {0}")]
    Internal(&'static str),
}

/// What binds a wrapped DEK: the credential it protects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EncContext {
    /// The credential row id.
    pub credential_id: Uuid,
    /// The credential kind.
    pub kind: CredentialKind,
}

/// A DEK wrapped by a [`KeyProvider`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wrapped {
    /// Names the key that wrapped it (`integrations.credential.kms_key_arn`).
    pub key_ref: String,
    /// The provider's opaque blob.
    pub blob: Vec<u8>,
}

/// A sealed secret as `integrations.credential` stores it.
#[derive(Clone, PartialEq, Eq)]
pub struct Sealed {
    /// The secret under the DEK, authentication tag appended.
    pub ciphertext: Vec<u8>,
    /// The 96-bit nonce.
    pub nonce: Vec<u8>,
    /// The DEK under the provider's key.
    pub wrapped_dek: Vec<u8>,
    /// The provider's key reference.
    pub key_ref: String,
    /// The envelope layout.
    pub enc_version: i32,
}

impl fmt::Debug for Sealed {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sealed")
            .field("key_ref", &self.key_ref)
            .field("enc_version", &self.enc_version)
            .finish_non_exhaustive()
    }
}

/// Wraps and unwraps data keys under a long-lived key.
#[async_trait]
pub trait KeyProvider: Send + Sync {
    /// Wraps `dek` for the credential in `ctx`.
    ///
    /// # Errors
    /// [`CryptoError::Provider`] and [`CryptoError::Internal`].
    async fn wrap(&self, dek: &[u8; 32], ctx: &EncContext) -> Result<Wrapped, CryptoError>;

    /// Unwraps a DEK that [`wrap`](Self::wrap) produced.
    ///
    /// # Errors
    /// [`CryptoError::KeyMismatch`] when `key_ref` names a key this provider does not hold;
    /// [`CryptoError::Decrypt`] when the blob does not authenticate.
    async fn unwrap(
        &self,
        key_ref: &str,
        blob: &[u8],
        ctx: &EncContext,
    ) -> Result<Zeroizing<[u8; 32]>, CryptoError>;
}

fn gcm_key(key: &[u8; 32]) -> Result<LessSafeKey, CryptoError> {
    UnboundKey::new(&AES_256_GCM, key)
        .map(LessSafeKey::new)
        .map_err(|_| CryptoError::Internal("cipher key"))
}

fn random_nonce() -> Result<[u8; NONCE_LEN], CryptoError> {
    let mut nonce = [0u8; NONCE_LEN];
    rand::fill(&mut nonce).map_err(|_| CryptoError::Internal("random source"))?;
    Ok(nonce)
}

/// AES-256-GCM seal: `nonce` is chosen by the caller; the result has the tag appended.
fn gcm_seal(
    key: &[u8; 32],
    nonce: [u8; NONCE_LEN],
    aad: &[u8],
    plaintext: &[u8],
) -> Result<Vec<u8>, CryptoError> {
    let key = gcm_key(key)?;
    let mut buffer = plaintext.to_vec();
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::from(aad),
        &mut buffer,
    )
    .map_err(|_| CryptoError::Internal("seal"))?;
    Ok(buffer)
}

/// AES-256-GCM open; the plaintext is zeroed when dropped.
fn gcm_open(
    key: &[u8; 32],
    nonce: &[u8],
    aad: &[u8],
    ciphertext: &[u8],
) -> Result<Zeroizing<Vec<u8>>, CryptoError> {
    let nonce: [u8; NONCE_LEN] = nonce
        .try_into()
        .map_err(|_| CryptoError::Malformed("nonce length"))?;
    let key = gcm_key(key)?;
    let mut buffer = Zeroizing::new(ciphertext.to_vec());
    let len = key
        .open_in_place(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad),
            &mut buffer,
        )
        .map_err(|_| CryptoError::Decrypt)?
        .len();
    buffer.truncate(len);
    Ok(buffer)
}

/// The development key provider: one master key, AES-256-GCM wrapping.
pub struct LocalKeyProvider {
    key: Zeroizing<[u8; 32]>,
    key_ref: String,
}

impl fmt::Debug for LocalKeyProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalKeyProvider")
            .field("key_ref", &self.key_ref)
            .finish_non_exhaustive()
    }
}

impl LocalKeyProvider {
    /// A provider under `master_key`. Its key reference is `local:` and the first eight hex
    /// digits of the key's SHA-256.
    #[must_use]
    pub fn new(master_key: [u8; 32]) -> Self {
        let digest = Sha256::digest(master_key);
        let key_ref = format!("local:{}", hex(&digest[..4]));
        Self {
            key: Zeroizing::new(master_key),
            key_ref,
        }
    }

    /// The key reference stored with credentials this provider wraps.
    #[must_use]
    pub fn key_ref(&self) -> &str {
        &self.key_ref
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

fn dek_aad(ctx: &EncContext) -> Vec<u8> {
    let kind = ctx.kind.as_str().as_bytes();
    let mut aad = Vec::with_capacity(DEK_AAD_PREFIX.len() + 16 + kind.len());
    aad.extend_from_slice(DEK_AAD_PREFIX);
    aad.extend_from_slice(ctx.credential_id.as_bytes());
    aad.extend_from_slice(kind);
    aad
}

#[async_trait]
impl KeyProvider for LocalKeyProvider {
    async fn wrap(&self, dek: &[u8; 32], ctx: &EncContext) -> Result<Wrapped, CryptoError> {
        let nonce = random_nonce()?;
        let mut blob = nonce.to_vec();
        blob.extend(gcm_seal(&self.key, nonce, &dek_aad(ctx), dek)?);
        Ok(Wrapped {
            key_ref: self.key_ref.clone(),
            blob,
        })
    }

    async fn unwrap(
        &self,
        key_ref: &str,
        blob: &[u8],
        ctx: &EncContext,
    ) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
        if key_ref != self.key_ref {
            return Err(CryptoError::KeyMismatch);
        }
        if blob.len() <= NONCE_LEN {
            return Err(CryptoError::Malformed("wrapped key length"));
        }
        let (nonce, ciphertext) = blob.split_at(NONCE_LEN);
        let plain = gcm_open(&self.key, nonce, &dek_aad(ctx), ciphertext)?;
        let dek: [u8; 32] = plain
            .as_slice()
            .try_into()
            .map_err(|_| CryptoError::Malformed("key length"))?;
        Ok(Zeroizing::new(dek))
    }
}

/// The production key provider (AWS KMS). Not built yet: configuration refuses
/// `key_provider = "kms"`, and this stub fails every call.
#[derive(Debug, Default)]
pub struct KmsKeyProvider;

impl KmsKeyProvider {
    /// The stub.
    #[must_use]
    pub const fn new() -> Self {
        Self
    }
}

const KMS_UNAVAILABLE: &str = "the KMS key provider is not built yet (production track)";

#[async_trait]
impl KeyProvider for KmsKeyProvider {
    async fn wrap(&self, _dek: &[u8; 32], _ctx: &EncContext) -> Result<Wrapped, CryptoError> {
        Err(CryptoError::Provider(KMS_UNAVAILABLE.to_owned()))
    }

    async fn unwrap(
        &self,
        _key_ref: &str,
        _blob: &[u8],
        _ctx: &EncContext,
    ) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
        Err(CryptoError::Provider(KMS_UNAVAILABLE.to_owned()))
    }
}

struct CachedDek {
    at: Timestamp,
    dek: Zeroizing<[u8; 32]>,
}

/// Seals and opens secrets with envelope encryption and a short-lived DEK cache.
#[derive(Clone)]
pub struct Sealer {
    provider: Arc<dyn KeyProvider>,
    clock: Arc<dyn Clock>,
    // moka bounds the size; the five-minute lifetime is checked against `clock` so tests (and a
    // process whose clock is adjusted) see the same expiry as the rest of the service.
    cache: moka::future::Cache<[u8; 32], Arc<CachedDek>>,
}

impl fmt::Debug for Sealer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Sealer").finish_non_exhaustive()
    }
}

impl Sealer {
    /// A sealer over `provider`; DEK lifetimes are measured on `clock`.
    #[must_use]
    pub fn new(provider: Arc<dyn KeyProvider>, clock: Arc<dyn Clock>) -> Self {
        Self {
            provider,
            clock,
            cache: moka::future::Cache::builder()
                .max_capacity(CACHE_CAPACITY)
                .build(),
        }
    }

    /// Seals `plaintext` under a fresh DEK for credential `ctx` at `version`.
    ///
    /// # Errors
    /// [`CryptoError`] from the provider or the random source.
    pub async fn seal(
        &self,
        ctx: &EncContext,
        version: i32,
        plaintext: &[u8],
    ) -> Result<Sealed, CryptoError> {
        self.seal_bound(ctx, &secret_aad(ctx, version), plaintext)
            .await
    }

    /// As [`seal`](Self::seal) with caller-chosen associated data: for secrets that are not
    /// credential versions (the PKCE verifier of a pending OAuth flow). `ctx` still binds the
    /// wrapped DEK.
    ///
    /// # Errors
    /// [`CryptoError`] from the provider or the random source.
    pub async fn seal_bound(
        &self,
        ctx: &EncContext,
        aad: &[u8],
        plaintext: &[u8],
    ) -> Result<Sealed, CryptoError> {
        let mut dek = Zeroizing::new([0u8; 32]);
        rand::fill(dek.as_mut_slice()).map_err(|_| CryptoError::Internal("random source"))?;
        let nonce = random_nonce()?;
        let ciphertext = gcm_seal(&dek, nonce, aad, plaintext)?;
        let wrapped = self.provider.wrap(&dek, ctx).await?;
        Ok(Sealed {
            ciphertext,
            nonce: nonce.to_vec(),
            wrapped_dek: wrapped.blob,
            key_ref: wrapped.key_ref,
            enc_version: ENC_VERSION,
        })
    }

    /// Opens a sealed secret. `purpose` names why, for the audit event.
    ///
    /// # Errors
    /// [`CryptoError::KeyMismatch`] for a credential sealed under another key,
    /// [`CryptoError::Decrypt`] when it does not authenticate, [`CryptoError::Malformed`] for an
    /// unknown layout or non-text plaintext.
    pub async fn open(
        &self,
        ctx: &EncContext,
        version: i32,
        sealed: &Sealed,
        purpose: &str,
    ) -> Result<SecretString, CryptoError> {
        self.open_bound(ctx, &secret_aad(ctx, version), version, sealed, purpose)
            .await
    }

    /// As [`open`](Self::open) for a secret sealed by [`seal_bound`](Self::seal_bound) under
    /// `aad`. `version` only labels the audit event.
    ///
    /// # Errors
    /// As [`open`](Self::open).
    pub async fn open_bound(
        &self,
        ctx: &EncContext,
        aad: &[u8],
        version: i32,
        sealed: &Sealed,
        purpose: &str,
    ) -> Result<SecretString, CryptoError> {
        if sealed.enc_version != ENC_VERSION {
            return Err(CryptoError::Malformed("unknown envelope version"));
        }
        let dek = self.dek(ctx, sealed).await?;
        let plain = gcm_open(&dek, &sealed.nonce, aad, &sealed.ciphertext)?;
        tracing::info!(
            target: "wrapt_integrations::audit",
            credential_id = %ctx.credential_id,
            kind = ctx.kind.as_str(),
            version,
            purpose,
            "credential decrypted"
        );
        let text = std::str::from_utf8(&plain)
            .map_err(|_| CryptoError::Malformed("plaintext is not text"))?;
        Ok(SecretString::from(text.to_owned()))
    }

    async fn dek(
        &self,
        ctx: &EncContext,
        sealed: &Sealed,
    ) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
        let cache_key: [u8; 32] = Sha256::digest(&sealed.wrapped_dek).into();
        let now = self.clock.now();
        if let Some(hit) = self.cache.get(&cache_key).await {
            let age = now.as_jiff().duration_since(hit.at.as_jiff()).as_secs();
            if (0..DEK_TTL_SECS).contains(&age) {
                return Ok(hit.dek.clone());
            }
            self.cache.invalidate(&cache_key).await;
        }
        let dek = self
            .provider
            .unwrap(&sealed.key_ref, &sealed.wrapped_dek, ctx)
            .await?;
        self.cache
            .insert(
                cache_key,
                Arc::new(CachedDek {
                    at: now,
                    dek: dek.clone(),
                }),
            )
            .await;
        Ok(dek)
    }
}

/// `credential_id (16 bytes) ‖ kind (UTF-8) ‖ version (4 bytes big-endian)`.
fn secret_aad(ctx: &EncContext, version: i32) -> Vec<u8> {
    let kind = ctx.kind.as_str().as_bytes();
    let mut aad = Vec::with_capacity(16 + kind.len() + 4);
    aad.extend_from_slice(ctx.credential_id.as_bytes());
    aad.extend_from_slice(kind);
    aad.extend_from_slice(&version.to_be_bytes());
    aad
}

#[cfg(test)]
mod legacy_pins {
    /// ADR-0113 keep-list: stored data-encryption keys are bound to this associated data.
    #[test]
    fn the_dek_associated_data_prefix_is_the_pre_rename_text() {
        assert_eq!(super::DEK_AAD_PREFIX, b"harness.integrations.dek");
    }
}
