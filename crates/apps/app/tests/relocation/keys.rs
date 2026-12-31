//! The key registry and the source self-check (plan D5): every key the self-hosting docs name has
//! a check value and a probed store; a store with rows whose key is not configured, or whose row
//! does not open, blocks the move; empty stores pass.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use uuid::Uuid;
use wrapt_app::relocation::keys::{KeysReport, REGISTRY};
use wrapt_core::KeyProbe;
use wrapt_threads::seats::{AesSeatSecrets, SeatSecrets};
use wrapt_threads_api::CredentialType;

use crate::fx::World;
use crate::support::build::{in_this_build, of_this_build};

fn store<'a>(report: &'a KeysReport, name: &str) -> &'a wrapt_app::relocation::keys::StoreReport {
    report
        .keys
        .iter()
        .flat_map(|k| &k.stores)
        .find(|s| s.name == name)
        .unwrap_or_else(|| panic!("no store {name}"))
}

/// Runs `sql` with foreign keys off for the connection (the rows under test are not the point of
/// their parents).
type Query = sqlx::query::Query<'static, sqlx::Postgres, sqlx::postgres::PgArguments>;

async fn insert(w: &World, sql: &'static str, bind: impl FnOnce(Query) -> Query) {
    let mut conn = w.t.test.admin().acquire().await.unwrap();
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut *conn)
        .await
        .unwrap();
    bind(sqlx::query(sql)).execute(&mut *conn).await.unwrap();
}

#[test]
fn the_registry_lists_every_key_of_the_plan_with_its_stores() {
    let names: Vec<&str> = REGISTRY.iter().map(|k| k.name).collect();
    assert_eq!(
        names,
        of_this_build(&[
            "privacy_pepper",
            "provider_secret_key",
            "revenue_archive_key",
            "integrations_master_key",
            "threads_seat_key",
            "media_grant_key",
            "ticket_signing_key",
            "console_ssh_ca_key",
            "analytics_email_pepper",
        ])
    );
    let stores = |name: &str| -> Vec<&str> {
        REGISTRY
            .iter()
            .find(|k| k.name == name)
            .unwrap()
            .stores
            .iter()
            .map(|s| s.name)
            .collect()
    };
    assert_eq!(stores("privacy_pepper"), ["privacy.replay"]);
    assert_eq!(
        stores("provider_secret_key"),
        ["identity.auth_provider_secret"]
    );
    if cfg!(feature = "bundled-plugins") {
        assert_eq!(stores("revenue_archive_key"), ["revenue.pii_key"]);
    }
    assert_eq!(
        stores("integrations_master_key"),
        [
            "integrations.credential",
            "integrations.issued_token",
            "plugins.service_credential"
        ]
    );
    assert_eq!(stores("threads_seat_key"), ["threads.pool_credential"]);
    // Keys with no store, and hash-only stores, need only the check value.
    for none in [
        "media_grant_key",
        "ticket_signing_key",
        "console_ssh_ca_key",
        "analytics_email_pepper",
    ]
    .into_iter()
    .filter(|name| in_this_build(name))
    {
        assert!(stores(none).is_empty(), "{none}");
    }
    // Every key has its setting named for the docs and a setter for the overlay.
    assert!(REGISTRY.iter().all(|k| k.setting.starts_with("WRAPT__")));
}

#[tokio::test]
async fn an_instance_with_empty_stores_passes_and_reports_check_values_not_keys() {
    let w = World::with(&[
        ("WRAPT__THREADS__SEAT_KEY", &crate::mv::seat_key(7)),
        (
            "WRAPT__IDENTITY__PROVIDER_SECRET_KEY",
            &crate::mv::seat_key(8),
        ),
    ])
    .await;
    let report = w.t.app.platform.key_report().await.unwrap();
    assert!(report.passes(), "{:?}", report.failures());
    assert!(
        report
            .keys
            .iter()
            .flat_map(|k| &k.stores)
            .all(|s| !s.has_rows)
    );
    // Check values are 32 hex characters, differ per key, and never equal the key.
    let [one, other] = if cfg!(feature = "bundled-plugins") {
        ["analytics_email_pepper", "revenue_archive_key"]
    } else {
        ["threads_seat_key", "provider_secret_key"]
    }
    .map(|name| report.keys.iter().find(|k| k.name == name).unwrap());
    assert!(one.configured && other.configured);
    let check = one.check.clone().unwrap();
    assert_eq!(check.len(), 32);
    assert!(!check.contains("development-email-pepper"));
    assert_ne!(other.check, one.check);
    // A key that is not configured has no check value and is said not to be configured.
    let ca = report
        .keys
        .iter()
        .find(|k| k.name == "console_ssh_ca_key")
        .unwrap();
    assert!(!ca.configured && ca.check.is_none());
    // The manifest entries carry the same.
    let keys = report.manifest_keys();
    assert_eq!(keys.len(), REGISTRY.len());
    assert!(keys.iter().any(|k| k.name == one.name && k.check == check));
    assert!(
        keys.iter()
            .any(|k| k.name == "console_ssh_ca_key" && !k.configured && k.check.is_empty())
    );
    // One of the stores is of the Revenue plugin.
    let stores = if cfg!(feature = "bundled-plugins") {
        7
    } else {
        6
    };
    assert_eq!(report.manifest_stores().len(), stores);
}

#[tokio::test]
async fn an_integrations_credential_row_with_no_master_key_configured_blocks() {
    let w = World::with_config(&[], |c| c.integrations.local_master_key = None).await;
    insert(
        &w,
        "INSERT INTO integrations.credential
             (id, connection_id, kind, version, active, ciphertext, nonce, wrapped_dek, kms_key_arn,
              enc_version, created_at)
         VALUES ($1, $2, 'api_key', 1, true, $3, $4, $5, 'local:00000000', 1, now())",
        |q| {
            q.bind(Uuid::now_v7())
                .bind(Uuid::now_v7())
                .bind(vec![1_u8; 32])
                .bind(vec![2_u8; 12])
                .bind(vec![3_u8; 60])
        },
    )
    .await;
    let report = w.t.app.platform.key_report().await.unwrap();
    assert!(!report.passes());
    let found = store(&report, "integrations.credential");
    assert!(found.has_rows);
    match &found.probe {
        KeyProbe::Failed(reason) => assert!(reason.contains("no key is configured"), "{reason}"),
        other => panic!("{other:?}"),
    }
    // The other integrations stores are empty and do not fail.
    assert_eq!(
        store(&report, "integrations.issued_token").probe,
        KeyProbe::Empty
    );
    assert_eq!(report.failures().len(), 1);
}

fn seat_key() -> String {
    STANDARD.encode([6_u8; 32])
}

async fn seat_row(w: &World, ciphertext: Vec<u8>, nonce: Vec<u8>) {
    insert(
        w,
        "INSERT INTO threads.pool_credential
             (id, bucket_id, credential_type, ciphertext, nonce, key_id, fingerprint, created_by)
         VALUES ($1, $2, 'claude_oauth_token', $3, $4, 'aaaaaaaa', '1234', $5)",
        |q| {
            q.bind(Uuid::now_v7())
                .bind(Uuid::now_v7())
                .bind(ciphertext)
                .bind(nonce)
                .bind(Uuid::now_v7())
        },
    )
    .await;
}

#[tokio::test]
async fn a_seat_key_that_cannot_open_its_row_blocks_and_one_that_can_passes() {
    let key = seat_key();
    let w = World::with(&[("WRAPT__THREADS__SEAT_KEY", &key)]).await;
    // A row sealed by the module with another key: it cannot be read with this one.
    let other = AesSeatSecrets::new(Some([9_u8; 32]));
    let foreign = other
        .seal(CredentialType::ClaudeOauthToken, "sk-ant-fictional-0001")
        .unwrap();
    seat_row(&w, foreign.ciphertext, foreign.nonce).await;
    let report = w.t.app.platform.key_report().await.unwrap();
    assert!(!report.passes());
    match &store(&report, "threads.pool_credential").probe {
        KeyProbe::Failed(reason) => assert!(reason.contains("threads.pool_credential"), "{reason}"),
        other => panic!("{other:?}"),
    }

    // The same store with a row the module wrote under the configured key: ok.
    let w = World::with(&[("WRAPT__THREADS__SEAT_KEY", &key)]).await;
    let mine = AesSeatSecrets::new(Some([6_u8; 32]));
    let sealed = mine
        .seal(CredentialType::ClaudeOauthToken, "sk-ant-fictional-0002")
        .unwrap();
    seat_row(&w, sealed.ciphertext, sealed.nonce).await;
    let report = w.t.app.platform.key_report().await.unwrap();
    assert!(report.passes(), "{:?}", report.failures());
    let found = store(&report, "threads.pool_credential");
    assert!(found.has_rows);
    assert_eq!(found.probe, KeyProbe::Ok);
    assert!(
        report
            .manifest_stores()
            .iter()
            .any(|s| s.name == "threads.pool_credential"
                && s.key == "threads_seat_key"
                && s.has_rows)
    );
}

#[tokio::test]
async fn a_pepper_that_does_not_open_the_replay_record_blocks() {
    let w = World::new().await;
    // A replay object sealed under another pepper, as a restore with the wrong .env leaves it.
    let bucket = format!(
        "{}-privacy-replay",
        w.t.app.platform.files.config.bucket_prefix
    );
    let sealed = wrapt_privacy::seal::seal(b"another-pepper-than-this-instance!!", b"{}").unwrap();
    w.t.app
        .platform
        .files
        .store
        .put_object(
            &bucket,
            "replay/00000000-0000-7000-8000-000000000001.json",
            "application/octet-stream",
            sealed,
        )
        .await
        .unwrap();
    let report = w.t.app.platform.key_report().await.unwrap();
    assert!(!report.passes());
    assert!(
        matches!(&store(&report, "privacy.replay").probe, KeyProbe::Failed(r) if r.contains("privacy.replay"))
    );
}
