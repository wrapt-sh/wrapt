//! Seat secrets at rest and the health probe seam (plan D6, D7).
//!
//! [`SeatSecrets`] is the **interim** store for subscription-seat credentials until the
//! ADR-0015 secrets store exists: AES-256-GCM under `[threads] seat_key`, a fresh random nonce per
//! value, the credential type as associated data (a sealed Claude token cannot be opened as a
//! Codex `auth.json`). Plaintext leaves this module only as a [`SeatSecret`], whose `Debug` is
//! redacted, and only to the sandbox that holds the live lease (`pool::deliver_seat`). The
//! ciphertext, the nonce and the key id are stored; the secret never reaches a log line, an
//! event payload or a REST body.
//!
//! [`SeatProbe`] checks that a seat still works. Production calls the provider's endpoint from
//! the composition root; tests use a fake and the probe never runs in them.

use async_trait::async_trait;
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use ring::digest::{SHA256, digest};
use ring::rand::{SecureRandom, SystemRandom};
use wrapt_threads_api::{BucketProvider, CredentialType, ThreadsError, internal::SeatSecret};

use crate::service::unavailable;

/// A sealed secret as stored in `threads.pool_credential`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sealed {
    /// Ciphertext with the authentication tag appended.
    pub ciphertext: Vec<u8>,
    /// The 96-bit nonce.
    pub nonce: Vec<u8>,
    /// Which key sealed it (a short digest of the key, for rotation).
    pub key_id: String,
    /// The last four characters of the secret, to tell credentials apart.
    pub fingerprint: String,
}

/// The seat secret store (plan D7). Replaced by the ADR-0015 store when it lands.
pub trait SeatSecrets: Send + Sync {
    /// Whether a key is configured.
    fn configured(&self) -> bool;
    /// Seals `plaintext`; [`ThreadsError::SeatStoreUnconfigured`] without a key.
    ///
    /// # Errors
    /// Without a key, or when the system random source fails.
    fn seal(&self, credential: CredentialType, plaintext: &str) -> Result<Sealed, ThreadsError>;
    /// Opens a sealed value.
    ///
    /// # Errors
    /// Without a key, or when the value does not authenticate (wrong key or type).
    fn open(
        &self,
        credential: CredentialType,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> Result<SeatSecret, ThreadsError>;

    /// Seals other secrets of the module that live at rest under the same key (OV4c: Wrapt's
    /// link key). The caller names the associated data, so a value sealed for one purpose never
    /// opens for another. [`Sealed::fingerprint`] is empty.
    ///
    /// # Errors
    /// Without a key (the default), or when the system random source fails.
    fn seal_bytes(&self, _aad: &[u8], _plaintext: &[u8]) -> Result<Sealed, ThreadsError> {
        Err(ThreadsError::SeatStoreUnconfigured)
    }

    /// Opens a value sealed by [`seal_bytes`](Self::seal_bytes) under the same `aad`.
    ///
    /// # Errors
    /// Without a key (the default), or when the value does not authenticate (wrong key or `aad`).
    fn open_bytes(
        &self,
        _aad: &[u8],
        _ciphertext: &[u8],
        _nonce: &[u8],
    ) -> Result<Vec<u8>, ThreadsError> {
        Err(ThreadsError::SeatStoreUnconfigured)
    }
}

/// `ring` AES-256-GCM under the configured key.
pub struct AesSeatSecrets {
    key: Option<(LessSafeKey, String)>,
    random: SystemRandom,
}

impl std::fmt::Debug for AesSeatSecrets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AesSeatSecrets")
            .field("configured", &self.key.is_some())
            .finish()
    }
}

impl AesSeatSecrets {
    /// A store under `key` (`None`: every operation answers `seat_store_unconfigured`).
    #[must_use]
    pub fn new(key: Option<[u8; 32]>) -> Self {
        let key = key.and_then(|bytes| {
            let id: String = digest(&SHA256, &bytes)
                .as_ref()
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
}

fn aad(credential: CredentialType) -> Aad<Vec<u8>> {
    Aad::from(format!("harness.threads.seat.{}", credential.as_str()).into_bytes())
}

impl SeatSecrets for AesSeatSecrets {
    fn configured(&self) -> bool {
        self.key.is_some()
    }

    fn seal(&self, credential: CredentialType, plaintext: &str) -> Result<Sealed, ThreadsError> {
        let (key, key_id) = self
            .key
            .as_ref()
            .ok_or(ThreadsError::SeatStoreUnconfigured)?;
        let mut nonce = [0u8; NONCE_LEN];
        self.random.fill(&mut nonce).map_err(unavailable)?;
        let mut buffer = plaintext.as_bytes().to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            aad(credential),
            &mut buffer,
        )
        .map_err(unavailable)?;
        let tail: Vec<char> = plaintext.chars().rev().take(4).collect();
        Ok(Sealed {
            ciphertext: buffer,
            nonce: nonce.to_vec(),
            key_id: key_id.clone(),
            fingerprint: tail.into_iter().rev().collect(),
        })
    }

    fn seal_bytes(&self, aad: &[u8], plaintext: &[u8]) -> Result<Sealed, ThreadsError> {
        let (key, key_id) = self
            .key
            .as_ref()
            .ok_or(ThreadsError::SeatStoreUnconfigured)?;
        let mut nonce = [0u8; NONCE_LEN];
        self.random.fill(&mut nonce).map_err(unavailable)?;
        let mut buffer = plaintext.to_vec();
        key.seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(aad.to_vec()),
            &mut buffer,
        )
        .map_err(unavailable)?;
        Ok(Sealed {
            ciphertext: buffer,
            nonce: nonce.to_vec(),
            key_id: key_id.clone(),
            fingerprint: String::new(),
        })
    }

    fn open_bytes(
        &self,
        aad: &[u8],
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> Result<Vec<u8>, ThreadsError> {
        let (key, _) = self
            .key
            .as_ref()
            .ok_or(ThreadsError::SeatStoreUnconfigured)?;
        let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(unavailable)?;
        let mut buffer = ciphertext.to_vec();
        let plain = key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(aad.to_vec()),
                &mut buffer,
            )
            .map_err(unavailable)?;
        Ok(plain.to_vec())
    }

    fn open(
        &self,
        credential: CredentialType,
        ciphertext: &[u8],
        nonce: &[u8],
    ) -> Result<SeatSecret, ThreadsError> {
        let (key, _) = self
            .key
            .as_ref()
            .ok_or(ThreadsError::SeatStoreUnconfigured)?;
        let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(unavailable)?;
        let mut buffer = ciphertext.to_vec();
        let plain = key
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                aad(credential),
                &mut buffer,
            )
            .map_err(unavailable)?;
        let text = std::str::from_utf8(plain).map_err(unavailable)?;
        Ok(SeatSecret::new(text))
    }
}

/// The move's key probe (OV4f plan D5): reads one live `threads.pool_credential` row and opens
/// it with the seat key this instance was built with. `Empty` when no seat is stored; `Failed`
/// (naming the store, never a value) when there is a row and the key is missing or does not open
/// it. A blanked row (the ciphertext of a removed seat after the retention window) holds nothing
/// sealed and does not count.
///
/// # Errors
/// A database failure.
pub async fn probe_pool_credential(
    db: &wrapt_db::Db,
    cx: &wrapt_core::Ctx,
    seats: &dyn SeatSecrets,
) -> Result<wrapt_core::KeyProbe, wrapt_db::DbError> {
    use wrapt_core::KeyProbe;
    const STORE: &str = "threads.pool_credential";
    let mut tx = wrapt_db::Tx::begin(db, crate::SCHEMA, cx).await?;
    let row: Option<(String, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT credential_type, ciphertext, nonce FROM threads.pool_credential
         WHERE octet_length(ciphertext) > 0
         ORDER BY (revoked_at IS NULL) DESC, created_at, id LIMIT 1",
    )
    .fetch_optional(&mut *tx)
    .await?;
    tx.rollback().await?;
    let Some((kind, ciphertext, nonce)) = row else {
        return Ok(KeyProbe::Empty);
    };
    let Ok(kind) = kind.parse::<CredentialType>() else {
        return Ok(KeyProbe::Failed(format!(
            "{STORE} holds an unknown credential type"
        )));
    };
    Ok(match seats.open(kind, &ciphertext, &nonce) {
        Ok(_) => KeyProbe::Ok,
        Err(ThreadsError::SeatStoreUnconfigured) => {
            KeyProbe::Failed(format!("{STORE} has rows but no seat key is configured"))
        }
        Err(_) => KeyProbe::Failed(format!(
            "{STORE} cannot be opened with the configured seat key"
        )),
    })
}

/// The store of a deployment without `[threads] seat_key`.
#[must_use]
pub fn unconfigured_seats() -> std::sync::Arc<dyn SeatSecrets> {
    std::sync::Arc::new(AesSeatSecrets::new(None))
}

/// What a probe found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The provider accepted the credential.
    Healthy,
    /// The provider refused it: the bucket is `unhealthy`. A provider API refuses with 401 or 403;
    /// ChatGPT's backend, which checks a Codex ChatGPT login, with 401 only (its 403 can be a bot
    /// challenge, ADR-0054 amendment 2026-12-09).
    Refused,
    /// Any other failure (network, 5xx, rate limit): recorded as `last_error`, nothing else.
    Failed(String),
}

/// What a credential says about its account. Both parts are optional: an unknown value is empty,
/// never an error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AccountInfo {
    /// The account's email.
    pub email: Option<String>,
    /// The plan label, such as `Claude Max`.
    pub plan: Option<String>,
}

/// Checks that a seat credential still works (`GET /v1/models` at the provider; a Codex ChatGPT
/// login at ChatGPT's backend, `GET /wham/usage`, as Codex checks it). Implementations send the
/// credential and a generic `User-Agent` only: no personal data, no thread content.
#[async_trait]
pub trait SeatProbe: Send + Sync {
    /// Probes one credential.
    async fn check(
        &self,
        provider: BucketProvider,
        credential: CredentialType,
        secret: &SeatSecret,
    ) -> ProbeOutcome;

    /// Asks the provider whose account a credential is (a Claude access token: plan and email).
    /// Any failure is an empty [`AccountInfo`]; the default asks nothing.
    async fn profile(
        &self,
        _provider: BucketProvider,
        _credential: CredentialType,
        _secret: &SeatSecret,
    ) -> AccountInfo {
        AccountInfo::default()
    }
}

/// The probe of a process that has none: it reports a failure without any network call.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoProbe;

#[async_trait]
impl SeatProbe for NoProbe {
    async fn check(
        &self,
        _provider: BucketProvider,
        _credential: CredentialType,
        _secret: &SeatSecret,
    ) -> ProbeOutcome {
        ProbeOutcome::Failed("the seat probe is not configured".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seals_and_opens_and_binds_the_type() {
        let store = AesSeatSecrets::new(Some([7u8; 32]));
        let sealed = store
            .seal(
                CredentialType::ClaudeOauthToken,
                "sk-ant-oat01-fictional-1234",
            )
            .unwrap();
        assert_ne!(sealed.ciphertext, b"sk-ant-oat01-fictional-1234");
        assert_eq!(sealed.fingerprint, "1234");
        assert_eq!(sealed.nonce.len(), 12);
        let open = store
            .open(
                CredentialType::ClaudeOauthToken,
                &sealed.ciphertext,
                &sealed.nonce,
            )
            .unwrap();
        assert_eq!(open.expose(), "sk-ant-oat01-fictional-1234");
        assert!(
            store
                .open(
                    CredentialType::CodexAuthJson,
                    &sealed.ciphertext,
                    &sealed.nonce
                )
                .is_err()
        );
        let other = AesSeatSecrets::new(Some([8u8; 32]));
        assert!(
            other
                .open(
                    CredentialType::ClaudeOauthToken,
                    &sealed.ciphertext,
                    &sealed.nonce
                )
                .is_err()
        );
    }

    #[test]
    fn a_fresh_nonce_per_value() {
        let store = AesSeatSecrets::new(Some([7u8; 32]));
        let a = store
            .seal(CredentialType::ClaudeOauthToken, "same")
            .unwrap();
        let b = store
            .seal(CredentialType::ClaudeOauthToken, "same")
            .unwrap();
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.ciphertext, b.ciphertext);
    }

    #[test]
    fn without_a_key_sealing_is_refused() {
        let store = AesSeatSecrets::new(None);
        assert!(!store.configured());
        assert_eq!(
            store.seal(CredentialType::ClaudeOauthToken, "x"),
            Err(ThreadsError::SeatStoreUnconfigured)
        );
    }
}

#[cfg(test)]
mod legacy_pins {
    use super::*;

    /// ADR-0113 keep-list: the associated data of sealed seat secrets is part of the stored
    /// ciphertext's identity; renaming it would make every stored seat secret undecryptable.
    #[test]
    fn the_seat_secret_associated_data_is_the_pre_rename_text() {
        let aad = aad(CredentialType::ClaudeOauthToken);
        assert!(
            aad.as_ref().starts_with(b"harness.threads.seat."),
            "the associated data must keep its pre-rename prefix"
        );
    }
}
