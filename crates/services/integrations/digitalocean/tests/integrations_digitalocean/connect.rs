//! Discovery and re-discovery through `GET /v2/account`, and the stand-in without a client
//! (plan D2, D8).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{World, input};
use wrapt_integrations_api::dto::{AuthMode, ScopeKind, Status};
use wrapt_integrations_api::sdk::ConnectorError;
use wrapt_integrations_digitalocean::{PROVIDER, descriptor, unconfigured};

#[tokio::test]
async fn the_descriptor_and_capabilities() {
    let world = World::new().await;
    let connector = world.dyn_connector();
    let d = connector.descriptor();
    assert_eq!(PROVIDER, "digitalocean");
    assert_eq!(d.id, "digitalocean");
    assert_eq!(d.name, "DigitalOcean");
    assert_eq!(d.auth_mode, AuthMode::Oauth2);
    assert_eq!(d.scope_kinds, vec![ScopeKind::Org, ScopeKind::User]);
    assert!(d.streams.is_empty());
    assert!(d.secret_names.is_empty() && d.required_secrets.is_empty());
    assert!(connector.oauth().is_some());
    assert!(connector.refresher().is_some());
    assert!(connector.sync().is_none());
    assert_eq!(descriptor().id, d.id);
}

#[tokio::test]
async fn connect_labels_the_connection_from_the_account() {
    let world = World::new().await;
    let token = world.fake.issue_access_token();
    let cx = world.ctx();
    let found = world
        .dyn_connector()
        .connect()
        .connect(&world.connect_ctx(&cx, ScopeKind::Org), &input(&token))
        .await
        .expect("discovered");
    assert_eq!(found.display_name, "Example Team (ops@example.com)");
    assert_eq!(found.external_account_id, world.fake.team_uuid());
    assert_eq!(found.metadata["email"], "ops@example.com");
    assert_eq!(found.metadata["team_name"], "Example Team");
    assert_eq!(found.metadata["label"], "Example Team (ops@example.com)");
    assert!(found.credentials.is_empty());
}

#[tokio::test]
async fn an_account_without_a_team_is_labelled_by_its_email() {
    let world = World::new().await;
    world.fake.set_account_without_team();
    let token = world.fake.issue_access_token();
    let cx = world.ctx();
    let found = world
        .dyn_connector()
        .connect()
        .connect(&world.connect_ctx(&cx, ScopeKind::User), &input(&token))
        .await
        .expect("discovered");
    assert_eq!(found.display_name, "ops@example.com");
    assert_eq!(found.external_account_id, world.fake.account_uuid());
}

#[tokio::test]
async fn connect_with_a_rejected_token_is_invalid_grant() {
    let world = World::new().await;
    let cx = world.ctx();
    let error = world
        .dyn_connector()
        .connect()
        .connect(
            &world.connect_ctx(&cx, ScopeKind::Org),
            &input("not-a-token"),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn rediscover_keeps_the_connection_active() {
    let world = World::new().await;
    let (ctx, _) = world.conn_ctx(&world.fake.issue_access_token());
    let found = world
        .dyn_connector()
        .connect()
        .rediscover(&ctx)
        .await
        .expect("rediscovered");
    assert_eq!(found.status, Status::Active);
    assert_eq!(found.metadata["email"], "ops@example.com");
}

#[tokio::test]
async fn rediscover_after_the_grant_is_gone_needs_a_new_consent() {
    let world = World::new().await;
    let (ctx, tokens) = world.conn_ctx(&world.fake.issue_access_token());
    world.fake.expire_access_tokens();
    *tokens.reject_error.lock().unwrap() = Some(ConnectorError::InvalidGrant("gone".to_owned()));
    let error = world
        .dyn_connector()
        .connect()
        .rediscover(&ctx)
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn the_stand_in_without_a_client_has_no_oauth() {
    let stand_in = unconfigured();
    assert_eq!(stand_in.descriptor().id, "digitalocean");
    assert!(stand_in.oauth().is_none());
    assert!(stand_in.refresher().is_none());
}
