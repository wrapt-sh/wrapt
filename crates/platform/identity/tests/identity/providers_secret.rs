//! The sealed client secret of a database-sourced sign-in provider (OS6b, ADR-0120 section 4).
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sqlx::query_scalar;
use support::{MAYA, admin_cx, another, base_config, fixture_with, seeds};
use wrapt_config::Secret;
use wrapt_identity::{IdentityConfig, IdentityError, NewAuthProvider};

const SENTINEL: &str = "client-secret-sentinel-9f3a";

fn key(byte: u8) -> Secret {
    Secret::new(STANDARD.encode([byte; 32]))
}

fn keyed(byte: u8) -> IdentityConfig {
    let mut c = base_config();
    c.provider_secret_key = Some(key(byte));
    c
}

async fn env(config: IdentityConfig) -> support::Fixture {
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f
}

async fn provider(f: &support::Fixture, slug: &str) -> uuid::Uuid {
    let admin = admin_cx(f, MAYA, 60);
    f.identity
        .create_auth_provider(
            &admin,
            NewAuthProvider::oidc(slug, "Acme", "https://idp.example", "client-1"),
        )
        .await
        .unwrap()
        .id
        .unwrap()
}

#[tokio::test]
async fn the_secret_is_sealed_never_stored_as_plaintext_and_opens_for_the_web_layer() {
    let f = env(keyed(7)).await;
    let id = provider(&f, "acme").await;
    let admin = admin_cx(&f, MAYA, 60);
    let shown = f
        .identity
        .set_auth_provider_secret(&admin, id, Secret::new(SENTINEL), None)
        .await
        .unwrap();
    assert!(shown.has_secret);
    assert_eq!(shown.revision, 2);

    let (ciphertext, nonce): (Vec<u8>, Vec<u8>) = sqlx::query_as(
        "SELECT ciphertext, nonce FROM identity.auth_provider_secret WHERE provider_id = $1",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(nonce.len(), 12);
    assert_eq!(ciphertext.len(), SENTINEL.len() + 16, "the tag is appended");
    assert!(
        !ciphertext
            .windows(SENTINEL.len())
            .any(|w| w == SENTINEL.as_bytes())
    );

    let provider = f.identity.get_auth_provider(&admin, id).await.unwrap();
    let credentials = f.identity.provider_credentials(&provider).await.unwrap();
    assert_eq!(credentials.client_id, "client-1");
    assert_eq!(credentials.issuer_url, "https://idp.example");
    assert_eq!(
        credentials.client_secret.as_ref().unwrap().expose(),
        SENTINEL
    );
    // A new value gets a fresh nonce.
    f.identity
        .set_auth_provider_secret(&admin, id, Secret::new(SENTINEL), None)
        .await
        .unwrap();
    let nonce2: Vec<u8> =
        query_scalar("SELECT nonce FROM identity.auth_provider_secret WHERE provider_id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_ne!(nonce, nonce2);
}

#[tokio::test]
async fn the_associated_data_binds_the_provider_so_a_moved_ciphertext_fails_to_open() {
    let f = env(keyed(7)).await;
    let a = provider(&f, "acme").await;
    let b = provider(&f, "beta").await;
    let admin = admin_cx(&f, MAYA, 60);
    f.identity
        .set_auth_provider_secret(&admin, a, Secret::new(SENTINEL), None)
        .await
        .unwrap();
    // Move A's sealed value to B's row.
    sqlx::query(
        "INSERT INTO identity.auth_provider_secret (provider_id, ciphertext, nonce, key_id, updated_at) \
         SELECT $2, ciphertext, nonce, key_id, updated_at FROM identity.auth_provider_secret WHERE provider_id = $1",
    )
    .bind(a)
    .bind(b)
    .execute(f.test.admin())
    .await
    .unwrap();
    let beta = f.identity.get_auth_provider(&admin, b).await.unwrap();
    let e = f.identity.provider_credentials(&beta).await.unwrap_err();
    assert!(matches!(e, IdentityError::Internal(_)), "{e:?}");
    // The original still opens.
    let alpha = f.identity.get_auth_provider(&admin, a).await.unwrap();
    assert!(f.identity.provider_credentials(&alpha).await.is_ok());
}

#[tokio::test]
async fn another_key_cannot_open_the_value() {
    let f = env(keyed(7)).await;
    let id = provider(&f, "acme").await;
    let admin = admin_cx(&f, MAYA, 60);
    f.identity
        .set_auth_provider_secret(&admin, id, Secret::new(SENTINEL), None)
        .await
        .unwrap();
    let provider = f.identity.get_auth_provider(&admin, id).await.unwrap();
    let (other, _) = another(&f, keyed(8));
    assert!(other.provider_credentials(&provider).await.is_err());
    let (unkeyed, _) = another(&f, base_config());
    assert!(matches!(
        unkeyed.provider_credentials(&provider).await,
        Err(IdentityError::ServiceUnavailable(
            "secret_store_unconfigured"
        ))
    ));
}

#[tokio::test]
async fn without_the_key_saving_a_secret_is_secret_store_unconfigured_and_stores_nothing() {
    let f = env(base_config()).await;
    let id = provider(&f, "acme").await;
    let admin = admin_cx(&f, MAYA, 60);
    let e = f
        .identity
        .set_auth_provider_secret(&admin, id, Secret::new(SENTINEL), None)
        .await
        .unwrap_err();
    assert!(
        matches!(
            e,
            IdentityError::ServiceUnavailable("secret_store_unconfigured")
        ),
        "{e:?}"
    );
    let n: i64 = query_scalar("SELECT count(*) FROM identity.auth_provider_secret")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn the_secret_is_in_no_returned_struct_event_or_debug_output() {
    let f = env(keyed(7)).await;
    let id = provider(&f, "acme").await;
    let admin = admin_cx(&f, MAYA, 60);
    f.sink.take();
    let shown = f
        .identity
        .set_auth_provider_secret(&admin, id, Secret::new(SENTINEL), None)
        .await
        .unwrap();
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    let eff = f.identity.effective_providers().await.unwrap();
    let provider = f.identity.get_auth_provider(&admin, id).await.unwrap();
    let credentials = f.identity.provider_credentials(&provider).await.unwrap();
    let events = f.sink.take();
    let text = format!(
        "{shown:?} {list:?} {eff:?} {provider:?} {credentials:?} {events:?} {:?}",
        f.identity
    );
    assert!(!text.contains(SENTINEL), "{text}");
    // The secret change is an update that names the field only.
    assert!(text.contains("client_secret"));
    // And in no table other than the sealed one.
    let tables = [
        "SELECT count(*) FROM identity.auth_provider WHERE row_to_json(auth_provider)::text LIKE '%' || $1 || '%'",
    ];
    for sql in tables {
        let n: i64 = query_scalar(sql)
            .bind(SENTINEL)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0);
    }
}

#[tokio::test]
async fn the_configured_key_must_be_32_bytes_of_base64() {
    let mut c = base_config();
    c.provider_secret_key = Some(Secret::new("not-a-key"));
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let result = support::build_result(&test, c);
    assert!(matches!(result, Err(IdentityError::Config(_))));
    // URL-safe and unpadded spellings are accepted.
    for text in [
        STANDARD.encode([9u8; 32]),
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode([251u8; 32]),
    ] {
        let mut c = base_config();
        c.provider_secret_key = Some(Secret::new(text));
        assert!(support::build_result(&test, c).is_ok());
    }
}

#[tokio::test]
async fn a_configuration_sourced_provider_reads_its_credentials_from_the_configuration() {
    let mut c = keyed(7);
    c.google.client_id = "google-client.example".to_owned();
    c.google.client_secret = Secret::new("google-secret-sentinel");
    let f = env(c).await;
    let admin = admin_cx(&f, MAYA, 60);
    let list = f.identity.list_auth_providers(&admin).await.unwrap();
    let google = list.iter().find(|p| p.slug == "google").unwrap();
    assert!(google.has_secret);
    let credentials = f.identity.provider_credentials(google).await.unwrap();
    assert_eq!(credentials.client_id, "google-client.example");
    assert_eq!(
        credentials.client_secret.as_ref().unwrap().expose(),
        "google-secret-sentinel"
    );
    // A configuration-sourced row needs no key.
    let mut c = base_config();
    c.google.client_id = "google-client.example".to_owned();
    c.google.client_secret = Secret::new("google-secret-sentinel");
    let f = env(c).await;
    let eff = f.identity.effective_providers().await.unwrap();
    let google = eff.iter().find(|p| p.slug == "google").unwrap();
    assert!(f.identity.provider_credentials(google).await.is_ok());
}
