//! D5: envelope encryption.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use async_trait::async_trait;
use secrecy::ExposeSecret;
use uuid::Uuid;
use wrapt_core::time::{Clock, ManualClock, Timestamp};
use wrapt_integrations::crypto::{
    CryptoError, EncContext, KeyProvider, LocalKeyProvider, Sealer, Wrapped,
};
use wrapt_integrations_api::sdk::CredentialKind;
use zeroize::Zeroizing;

fn clock() -> Arc<ManualClock> {
    Arc::new(ManualClock::new(Timestamp::from_jiff(
        "2026-10-26T12:00:00Z".parse().unwrap(),
    )))
}

fn ctx(kind: CredentialKind) -> EncContext {
    EncContext {
        credential_id: Uuid::from_u128(0x0192_f000_0000_7000_8000_0000_0000_0001),
        kind,
    }
}

/// Counts unwraps so the cache is observable.
struct Counting {
    inner: LocalKeyProvider,
    unwraps: AtomicU32,
}

#[async_trait]
impl KeyProvider for Counting {
    async fn wrap(&self, dek: &[u8; 32], ctx: &EncContext) -> Result<Wrapped, CryptoError> {
        self.inner.wrap(dek, ctx).await
    }
    async fn unwrap(
        &self,
        key_ref: &str,
        blob: &[u8],
        ctx: &EncContext,
    ) -> Result<Zeroizing<[u8; 32]>, CryptoError> {
        self.unwraps.fetch_add(1, Ordering::SeqCst);
        self.inner.unwrap(key_ref, blob, ctx).await
    }
}

fn sealer(key: [u8; 32], clock: &Arc<ManualClock>) -> Sealer {
    let clock: Arc<dyn Clock> = clock.clone();
    Sealer::new(Arc::new(LocalKeyProvider::new(key)), clock)
}

#[tokio::test]
async fn seal_open_round_trip() {
    let s = sealer([7; 32], &clock());
    let c = ctx(CredentialKind::ApiKey);
    let sealed = s.seal(&c, 1, b"ghs_example_token").await.unwrap();
    assert_eq!(sealed.enc_version, 1);
    assert_eq!(sealed.nonce.len(), 12);
    assert!(sealed.key_ref.starts_with("local:"));
    assert!(!sealed.ciphertext.windows(8).any(|w| w == b"ghs_exam"));
    let opened = s.open(&c, 1, &sealed, "test").await.unwrap();
    assert_eq!(opened.expose_secret(), "ghs_example_token");
}

#[tokio::test]
async fn two_seals_of_one_secret_differ() {
    let s = sealer([7; 32], &clock());
    let c = ctx(CredentialKind::ApiKey);
    let a = s.seal(&c, 1, b"same").await.unwrap();
    let b = s.seal(&c, 1, b"same").await.unwrap();
    assert_ne!(a.ciphertext, b.ciphertext);
    assert_ne!(a.wrapped_dek, b.wrapped_dek);
    assert_ne!(a.nonce, b.nonce);
}

#[tokio::test]
async fn aad_binds_id_kind_version() {
    let s = sealer([7; 32], &clock());
    let c = ctx(CredentialKind::ApiKey);
    let sealed = s.seal(&c, 3, b"secret").await.unwrap();
    assert!(s.open(&c, 3, &sealed, "test").await.is_ok());
    // another version
    assert!(s.open(&c, 4, &sealed, "test").await.is_err());
    // another kind
    assert!(
        s.open(&ctx(CredentialKind::Oauth), 3, &sealed, "test")
            .await
            .is_err()
    );
    // another credential id
    let other = EncContext {
        credential_id: Uuid::from_u128(2),
        kind: CredentialKind::ApiKey,
    };
    assert!(s.open(&other, 3, &sealed, "test").await.is_err());
    // a flipped ciphertext bit
    let mut tampered = sealed.clone();
    tampered.ciphertext[0] ^= 1;
    assert!(s.open(&c, 3, &tampered, "test").await.is_err());
}

#[tokio::test]
async fn wrong_master_key_is_key_mismatch() {
    let clock = clock();
    let c = ctx(CredentialKind::ApiKey);
    let sealed = sealer([7; 32], &clock)
        .seal(&c, 1, b"secret")
        .await
        .unwrap();
    let err = sealer([8; 32], &clock)
        .open(&c, 1, &sealed, "test")
        .await
        .unwrap_err();
    assert!(matches!(err, CryptoError::KeyMismatch), "{err:?}");
}

#[tokio::test]
async fn dek_cache_expires_after_five_minutes() {
    let clock = clock();
    let counting = Arc::new(Counting {
        inner: LocalKeyProvider::new([7; 32]),
        unwraps: AtomicU32::new(0),
    });
    let dyn_clock: Arc<dyn Clock> = clock.clone();
    let s = Sealer::new(counting.clone(), dyn_clock);
    let c = ctx(CredentialKind::ApiKey);
    let sealed = s.seal(&c, 1, b"secret").await.unwrap();
    s.open(&c, 1, &sealed, "test").await.unwrap();
    s.open(&c, 1, &sealed, "test").await.unwrap();
    assert_eq!(
        counting.unwraps.load(Ordering::SeqCst),
        1,
        "second open is cached"
    );
    clock.advance(jiff::SignedDuration::from_secs(299));
    s.open(&c, 1, &sealed, "test").await.unwrap();
    assert_eq!(
        counting.unwraps.load(Ordering::SeqCst),
        1,
        "still inside five minutes"
    );
    clock.advance(jiff::SignedDuration::from_secs(2));
    s.open(&c, 1, &sealed, "test").await.unwrap();
    assert_eq!(
        counting.unwraps.load(Ordering::SeqCst),
        2,
        "expired after five minutes"
    );
}

#[tokio::test]
async fn the_kms_provider_stub_refuses_to_work() {
    let kms = wrapt_integrations::crypto::KmsKeyProvider::new();
    let err = kms
        .wrap(&[0; 32], &ctx(CredentialKind::ApiKey))
        .await
        .unwrap_err();
    assert!(matches!(err, CryptoError::Provider(_)));
}
