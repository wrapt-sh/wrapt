//! The refresher: DigitalOcean's refresh tokens are single use (plan D2, B1).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use secrecy::{ExposeSecret, SecretString};
use support::{World, ts};
use wrapt_core::time::Clock;
use wrapt_integrations_api::sdk::{ConnectorError, CredentialKind, IssuedToken, RefreshCtx};

async fn refresh(
    world: &World,
    current: Option<&SecretString>,
) -> Result<IssuedToken, ConnectorError> {
    let (ctx, _) = world.conn_ctx("unused");
    let rcx = RefreshCtx {
        connection: &ctx.connection,
        kind: CredentialKind::Oauth,
        gate: world.gate.clone(),
        now: world.clock.now(),
    };
    world
        .dyn_connector()
        .refresher()
        .unwrap()
        .refresh(&rcx, current)
        .await
}

#[tokio::test]
async fn refresh_replaces_both_tokens() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    let first_access = set.access_token.expose_secret().to_owned();
    let first_refresh = set
        .refresh_token
        .as_ref()
        .unwrap()
        .expose_secret()
        .to_owned();
    let issued = refresh(&world, set.refresh_token.as_ref())
        .await
        .expect("issued");
    assert_ne!(issued.token.expose_secret(), first_access);
    let rotated = issued.refresh_token.clone().expect("a new refresh token");
    assert_ne!(rotated.expose_secret(), first_refresh);
    assert_eq!(issued.expires_at, Some(ts("2027-01-02T09:00:00Z")));
    assert!(!format!("{issued:?}").contains(issued.token.expose_secret()));
    // The new pair works on the next refresh.
    refresh(&world, Some(&rotated))
        .await
        .expect("second refresh");
}

#[tokio::test]
async fn a_reused_refresh_token_is_invalid_grant() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    refresh(&world, set.refresh_token.as_ref())
        .await
        .expect("first use");
    let error = refresh(&world, set.refresh_token.as_ref())
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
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
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_server_error_is_transient() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    world.fake.fail_token_next(1, 503);
    let error = refresh(&world, set.refresh_token.as_ref())
        .await
        .unwrap_err();
    assert!(matches!(error, ConnectorError::Transient(_)), "{error:?}");
}
