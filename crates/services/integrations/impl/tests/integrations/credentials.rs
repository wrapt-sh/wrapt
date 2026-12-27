//! D6: the write-only versioned credential store.
#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use crate::support;

use secrecy::{ExposeSecret, SecretString};
use sqlx::Row;
use support::World;
use wrapt_db::Tx;
use wrapt_integrations::{PutOptions, SCHEMA};
use wrapt_integrations_api::sdk::CredentialKind;

fn secret(s: &str) -> SecretString {
    SecretString::from(s.to_owned())
}

#[tokio::test]
async fn put_secret_versions_and_deactivates() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    let mut tx = w.tx().await;
    let creds = w.svc.credentials();
    let v1 = creds
        .put_secret(
            &mut tx,
            id,
            CredentialKind::Oauth,
            &secret("one"),
            PutOptions::default(),
        )
        .await
        .unwrap();
    let v2 = creds
        .put_secret(
            &mut tx,
            id,
            CredentialKind::Oauth,
            &secret("two"),
            PutOptions::default(),
        )
        .await
        .unwrap();
    assert_eq!((v1, v2), (1, 2));
    let active = creds
        .active_secrets(&mut tx, id, CredentialKind::Oauth, "test")
        .await
        .unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].expose_secret(), "two");
    tx.commit().await.unwrap();
    let rows = sqlx::query(
        "SELECT version, active, deactivated_at FROM integrations.credential \
         WHERE connection_id = $1 AND kind = 'oauth' ORDER BY version",
    )
    .bind(id.as_uuid())
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(!rows[0].get::<bool, _>("active"));
    assert!(
        rows[0]
            .get::<Option<wrapt_core::Timestamp>, _>("deactivated_at")
            .is_some()
    );
    assert!(rows[1].get::<bool, _>("active"));
    assert!(
        rows[1]
            .get::<Option<wrapt_core::Timestamp>, _>("deactivated_at")
            .is_none()
    );
}

#[tokio::test]
async fn keep_previous_active_keeps_two() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    let mut tx = w.tx().await;
    let creds = w.svc.credentials();
    creds
        .put_secret(
            &mut tx,
            id,
            CredentialKind::WebhookSecret,
            &secret("old"),
            PutOptions::default(),
        )
        .await
        .unwrap();
    creds
        .put_secret(
            &mut tx,
            id,
            CredentialKind::WebhookSecret,
            &secret("new"),
            PutOptions {
                keep_previous_active: true,
                ..PutOptions::default()
            },
        )
        .await
        .unwrap();
    let active = creds
        .active_secrets(&mut tx, id, CredentialKind::WebhookSecret, "test")
        .await
        .unwrap();
    let texts: Vec<&str> = active.iter().map(ExposeSecret::expose_secret).collect();
    assert_eq!(texts, ["new", "old"], "newest first, both active");
    let newest = creds
        .newest_active(&mut tx, id, CredentialKind::WebhookSecret, "test")
        .await
        .unwrap()
        .unwrap();
    assert_eq!((newest.version, newest.secret.expose_secret()), (2, "new"));
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn concurrent_put_secret_gets_distinct_versions() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    let mut tasks = Vec::new();
    for n in 0..3 {
        let svc = w.svc.clone();
        let db = w.db.clone();
        let cx = w.system();
        tasks.push(tokio::spawn(async move {
            let mut tx = Tx::begin(&db, SCHEMA, &cx).await.unwrap();
            let v = svc
                .credentials()
                .put_secret(
                    &mut tx,
                    id,
                    CredentialKind::Oauth,
                    &secret(&format!("secret-{n}")),
                    PutOptions::default(),
                )
                .await
                .unwrap();
            tx.commit().await.unwrap();
            v
        }));
    }
    let mut versions = Vec::new();
    for t in tasks {
        versions.push(t.await.unwrap());
    }
    versions.sort_unstable();
    assert_eq!(versions, [1, 2, 3]);
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM integrations.credential WHERE connection_id = $1 AND kind = 'oauth' AND active",
    )
    .bind(id.as_uuid())
    .fetch_one(w.test.admin())
    .await
    .unwrap();
    assert_eq!(active, 1, "exactly one version is active");
}

#[tokio::test]
async fn inactive_versions_purged_after_seven_days() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    let mut tx = w.tx().await;
    let creds = w.svc.credentials();
    for s in ["one", "two"] {
        creds
            .put_secret(
                &mut tx,
                id,
                CredentialKind::Oauth,
                &secret(s),
                PutOptions::default(),
            )
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let cx = w.system();
    w.advance(6 * 24 * 3600);
    assert_eq!(creds.purge_inactive(&w.db, &cx).await.unwrap(), 0);
    w.advance(2 * 24 * 3600);
    assert_eq!(creds.purge_inactive(&w.db, &cx).await.unwrap(), 1);
    let left = w.credentials(id).await;
    assert!(left.contains(&("oauth".to_owned(), 2, true)));
    assert!(!left.contains(&("oauth".to_owned(), 1, false)));
}

#[tokio::test]
async fn no_plaintext_in_table() {
    let w = World::new().await;
    let id = w.connect_fake("acct-1").await;
    let needle = "super-secret-needle-0123456789";
    let mut tx = w.tx().await;
    w.svc
        .credentials()
        .put_secret(
            &mut tx,
            id,
            CredentialKind::Oauth,
            &secret(needle),
            PutOptions::default(),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let rows = sqlx::query(
        "SELECT ciphertext, nonce, wrapped_dek, kms_key_arn FROM integrations.credential",
    )
    .fetch_all(w.test.admin())
    .await
    .unwrap();
    assert!(!rows.is_empty());
    for row in rows {
        for column in ["ciphertext", "nonce", "wrapped_dek"] {
            let bytes: Vec<u8> = row.get(column);
            assert!(
                !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                "{column} holds the plaintext"
            );
        }
        let key_ref: String = row.get("kms_key_arn");
        assert!(key_ref.starts_with("local:"));
    }
}

#[tokio::test]
async fn without_a_key_writes_are_refused() {
    let w = World::with_config(serde_json::from_value(serde_json::json!({})).unwrap()).await;
    assert!(!w.svc.key_configured());
}
