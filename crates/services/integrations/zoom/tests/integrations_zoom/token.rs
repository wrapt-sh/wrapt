//! Access tokens (CC1b D7): the `account_credentials` grant, caching, the single re-mint on a
//! `401`, and a refused app.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::atomic::Ordering;

use serde_json::json;
use support::{Rig, ts_plus};
use wrapt_integrations_api::sdk::{ConnectorError, CredentialKind, SyncMode};

#[tokio::test]
async fn token_is_minted_with_account_credentials_and_cached() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    rig.run(&conn, SyncMode::Backfill, 50, None, None).await;
    rig.run(&conn, SyncMode::Reconcile, 50, None, None).await;

    assert_eq!(rig.fake.tokens_minted(), 1, "one mint serves every call");
    let mints = rig.fake.requests_to("/oauth/token");
    assert_eq!(mints.len(), 1);
    let mint = &mints[0];
    assert_eq!(mint.method, "POST");
    assert_eq!(mint.param("grant_type"), Some("account_credentials"));
    assert_eq!(
        mint.param("account_id"),
        Some(rig.fake.account_id().as_str())
    );
    assert!(mint.basic, "HTTP Basic client credentials");
    assert!(mint.bearer.is_none());
    for r in rig
        .fake
        .requests()
        .iter()
        .filter(|r| r.path.starts_with("/v2/"))
    {
        assert_eq!(r.bearer.as_deref(), Some("fake-zoom-token-1"));
        assert!(
            !r.basic,
            "the client secret goes to the token endpoint only"
        );
        assert_eq!(r.user_agent.as_deref(), Some("wrapt-integrations"));
    }
    assert_eq!(mint.user_agent.as_deref(), Some("wrapt-integrations"));
    assert!(rig.gate.keys().contains(&"zoom:oauth".to_owned()));
}

#[tokio::test]
async fn token_remint_on_401_once() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    rig.run(&conn, SyncMode::Backfill, 50, None, None).await;
    assert_eq!(rig.fake.tokens_minted(), 1);

    // The token stops working: the next call mints a fresh one and goes on.
    rig.fake.expire_tokens();
    let run = rig.run(&conn, SyncMode::Reconcile, 50, None, None).await;
    assert_eq!(rig.fake.tokens_minted(), 2);
    assert!(run.cursor.is_some());
    assert_eq!(rig.minter.mints.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_second_401_is_invalid_grant_after_exactly_one_remint() {
    let rig = Rig::new().await;
    let conn = rig.conn();
    let fake = rig.fake.clone();
    // Admissions: 1 mint, 2 first API call (fails), 3 re-mint, 4 second API call (fails).
    rig.gate.on_admit(move |n| {
        if n == 2 || n == 4 {
            fake.fail_next(401);
        }
    });
    let error = rig
        .sync(&conn, SyncMode::Backfill, None, rig.budget(10, None))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
    assert_eq!(rig.fake.tokens_minted(), 2, "one re-mint, not a loop");
}

#[tokio::test]
async fn invalid_client_is_an_invalid_grant_the_core_turns_into_needs_reauth() {
    let rig = Rig::new().await;
    rig.fake.revoke_app();
    let conn = rig.conn();
    let error = rig
        .sync(&conn, SyncMode::Backfill, None, rig.budget(10, None))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ConnectorError::InvalidGrant("zoom_app_rejected".to_owned())
    );
    // Connecting is refused the same way.
    let error = rig
        .connect(json!({"account_id": rig.fake.account_id()}))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
    // And a wrong secret on a working app is the same refusal.
    let other = Rig::new().await;
    let mut settings = support::settings_for(&other.fake, 30);
    settings.client_secret = secrecy::SecretString::from("wrong-secret");
    let connector = wrapt_integrations_zoom::ZoomConnector::new(settings).unwrap();
    let error = connector.mint(&*other.gate, other.now()).await.unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn connect_mints_and_returns_an_app_installation_credential() {
    let rig = Rig::new().await;
    let found = rig
        .connect(json!({"account_id": rig.fake.account_id()}))
        .await
        .unwrap();
    assert_eq!(found.external_account_id, rig.fake.account_id());
    assert_eq!(found.credentials.len(), 1);
    let cred = &found.credentials[0];
    assert_eq!(cred.kind, CredentialKind::AppInstallation);
    assert_eq!(
        cred.access_expires_at,
        Some(ts_plus(rig.now(), 3600)),
        "expires_in from Zoom"
    );
    assert!(
        found
            .granted_scopes
            .iter()
            .any(|s| s == "cloud_recording:read:list_user_recordings:admin")
    );
    // Another account, or none, is a bad config.
    for bad in [json!({"account_id": "someone-else"}), json!({})] {
        let error = rig.connect(bad).await.unwrap_err();
        assert!(
            matches!(&error, ConnectorError::Permanent { code, .. } if code == "bad_config"),
            "{error:?}"
        );
    }
}

#[tokio::test]
async fn debug_output_never_shows_the_client_secret() {
    let rig = Rig::new().await;
    let text = format!("{:?} {:?}", rig.connector, rig.connector.settings());
    assert!(!text.contains(&rig.fake.client_secret()));
}
