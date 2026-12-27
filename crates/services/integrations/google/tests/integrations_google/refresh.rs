//! The refresher: the refresh grant against the fake (plan D6).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use support::{World, ts};
use wrapt_integrations_api::sdk::{ConnectorError, CredentialKind, RefreshCtx};

async fn refresh(
    world: &World,
    current: Option<&SecretString>,
) -> Result<wrapt_integrations_api::sdk::IssuedToken, ConnectorError> {
    let ctx = world.conn_ctx();
    let rcx = RefreshCtx {
        connection: &ctx.connection,
        kind: CredentialKind::Oauth,
        gate: world.gate.clone(),
        now: world.clock_now(),
    };
    let connector = world.dyn_connector();
    connector.refresher().unwrap().refresh(&rcx, current).await
}

#[tokio::test]
async fn refresh_issues_a_token_with_its_expiry() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    let first_access = set.access_token.expose_secret().to_owned();
    let issued = refresh(&world, set.refresh_token.as_ref())
        .await
        .expect("issued");
    assert_ne!(issued.token.expose_secret(), first_access);
    assert_eq!(issued.expires_at, Some(ts("2026-11-02T09:59:59Z")));
    assert!(
        issued.refresh_token.is_none(),
        "Google does not rotate by default"
    );
    assert_eq!(issued.refresh_expires_at, None);
    assert!(
        world
            .gate
            .keys()
            .contains(&("google:oauth".to_owned(), 600))
    );
    assert!(!format!("{issued:?}").contains(issued.token.expose_secret()));
}

#[tokio::test]
async fn refresh_without_a_refresh_token_is_invalid_grant() {
    let world = World::new().await;
    let error = refresh(&world, None).await.unwrap_err();
    assert_eq!(
        error,
        ConnectorError::InvalidGrant("no_refresh_token".to_owned())
    );
}

#[tokio::test]
async fn refresh_after_the_grant_was_revoked_is_invalid_grant() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    world.fake.revoke_grant();
    let error = refresh(&world, set.refresh_token.as_ref())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ConnectorError::InvalidGrant("google_grant_revoked".to_owned())
    );
}

#[tokio::test]
async fn refresh_with_a_rejected_client_is_permanent_client_rejected() {
    let world = World::with_settings(|s| s.client_secret = SecretString::from("wrong")).await;
    let refresh_token = SecretString::from("1//whatever");
    let error = refresh(&world, Some(&refresh_token)).await.unwrap_err();
    assert!(
        matches!(&error, ConnectorError::Permanent { code, .. } if code == "client_rejected"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_rotated_refresh_token_is_returned() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    world.fake.rotate_refresh_tokens(true);
    let issued = refresh(&world, set.refresh_token.as_ref()).await.unwrap();
    let rotated = issued.refresh_token.expect("a rotated token");
    assert_ne!(
        rotated.expose_secret(),
        set.refresh_token.unwrap().expose_secret()
    );
}

#[tokio::test]
async fn refresh_5xx_is_transient_and_429_is_rate_limited() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    world.fake.fail_next(1, 502);
    let error = refresh(&world, set.refresh_token.as_ref())
        .await
        .unwrap_err();
    assert!(matches!(error, ConnectorError::Transient(_)), "{error:?}");
    world.fake.fail_next(1, 429);
    let error = refresh(&world, set.refresh_token.as_ref())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
}
