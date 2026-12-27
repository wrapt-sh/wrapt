//! The move's signing-secret probe (OV4f plan D5): one sealed webhook signing secret is opened
//! through the vault. Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::World;
use uuid::Uuid;
use wrapt_core::KeyProbe;
use wrapt_testkit::system_ctx;

/// Writes a credential row the way `mint_credentials` does, around the foreign keys (the plugin
/// row is not the point of this test).
async fn credential(w: &World, plugin: &str, sealed: &str) {
    let mut conn = w.test.admin().acquire().await.unwrap();
    sqlx::query("SET session_replication_role = replica")
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO plugins.service_credential
             (service_account_id, plugin_id, token_prefix, signing_secret_ref, generation)
         VALUES ($1, $2, $3, $4, 1)",
    )
    .bind(Uuid::now_v7())
    .bind(plugin)
    .bind(format!("wpt_{plugin}"))
    .bind(sealed)
    .execute(&mut *conn)
    .await
    .unwrap();
}

#[tokio::test]
async fn the_signing_secret_probe_opens_a_sealed_secret_through_the_vault() {
    let w = World::with_service().await;
    let cx = system_ctx(w.clock.clone());
    assert_eq!(
        w.plugins.probe_signing_secret(&cx).await.unwrap(),
        KeyProbe::Empty
    );
    // A secret sealed by the vault the way the service seals it.
    use wrapt_plugins_api::ServiceVault as _;
    let sealed = w.vault.seal("acme-sync", "whsec_example").await.unwrap();
    credential(&w, "acme-sync", &sealed).await;
    assert_eq!(
        w.plugins.probe_signing_secret(&cx).await.unwrap(),
        KeyProbe::Ok
    );

    // A secret this vault cannot open: failed, naming the store.
    credential(&w, "other-sync", "sealed:somebody-else:x").await;
    sqlx::query(
        "UPDATE plugins.service_credential SET revoked_at = now() WHERE plugin_id = 'acme-sync'",
    )
    .execute(w.test.admin())
    .await
    .unwrap();
    match w.plugins.probe_signing_secret(&cx).await.unwrap() {
        KeyProbe::Failed(reason) => assert!(reason.contains("plugins.service_credential")),
        other => panic!("{other:?}"),
    }
}

#[tokio::test]
async fn without_a_service_tier_a_stored_secret_cannot_be_read() {
    let w = World::new().await;
    let cx = system_ctx(w.clock.clone());
    credential(&w, "acme-sync", "sealed:acme-sync:x").await;
    match w.plugins.probe_signing_secret(&cx).await.unwrap() {
        KeyProbe::Failed(reason) => assert!(reason.contains("no vault"), "{reason}"),
        other => panic!("{other:?}"),
    }
}
