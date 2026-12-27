//! Discovery and re-discovery through `userinfo` and a calendar probe (plan D6, D8).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;

use secrecy::{ExposeSecret, SecretString};
use serde_json::json;
use support::{SUB, World};
use wrapt_integrations_api::dto::{AuthMode, ScopeKind, Status};
use wrapt_integrations_api::sdk::{ConnectInput, ConnectorError, CredentialKind};
use wrapt_integrations_google::{PROVIDER, STREAM, unconfigured};

fn input(token: &str) -> ConnectInput {
    let mut secrets = BTreeMap::new();
    secrets.insert("access_token".to_owned(), SecretString::from(token));
    ConnectInput {
        config: serde_json::Map::new(),
        secrets,
    }
}

#[tokio::test]
async fn the_descriptor_and_capabilities() {
    let world = World::new().await;
    let connector = world.dyn_connector();
    let d = connector.descriptor();
    assert_eq!(PROVIDER, "google");
    assert_eq!(d.id, "google");
    assert_eq!(d.name, "Google Calendar");
    assert_eq!(d.auth_mode, AuthMode::Oauth2);
    assert_eq!(d.scope_kinds, vec![ScopeKind::User]);
    assert_eq!(
        d.config_schema,
        json!({"type": "object", "additionalProperties": false})
    );
    assert!(d.secret_names.is_empty() && d.required_secrets.is_empty());
    assert_eq!(
        d.streams,
        vec![STREAM.to_owned(), "google_meet_recording".to_owned()]
    );
    assert_eq!(STREAM, "google_calendar_event");
    assert_eq!(d.max_body_bytes, 1024 * 1024);
    assert!(connector.webhooks().is_some());
    assert!(connector.refresher().is_some());
    assert!(connector.oauth().is_some());
    assert!(connector.sync().is_some(), "the stream is read by sync");
}

#[tokio::test]
async fn connect_discovers_the_account_and_creates_one_webhook_secret() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    let cx = world.ctx();
    let connector = world.dyn_connector();
    let found = connector
        .connect()
        .connect(
            &world.connect_ctx(&cx),
            &input(set.access_token.expose_secret()),
        )
        .await
        .expect("discovered");
    assert_eq!(found.external_account_id, SUB);
    assert_eq!(found.display_name, "maya@wrapt.example");
    assert!(
        found.granted_scopes.is_empty(),
        "the core fills the granted scopes"
    );
    assert_eq!(found.metadata["email"], "maya@wrapt.example");
    assert_eq!(found.metadata["email_verified"], true);
    assert_eq!(found.metadata["hd"], "wrapt.example");
    assert_eq!(found.credentials.len(), 1);
    let credential = &found.credentials[0];
    assert_eq!(credential.kind, CredentialKind::WebhookSecret);
    assert_eq!(credential.access_expires_at, None);
    assert_eq!(credential.refresh_expires_at, None);
    let secret = credential.secret.expose_secret();
    assert_eq!(
        secret.len(),
        43,
        "32 random bytes, base64url without padding"
    );
    assert!(
        secret
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    );
    // exchange, then userinfo: both on the OAuth key
    assert_eq!(world.gate.keys(), vec![("google:oauth".to_owned(), 600); 2]);

    let again = connector
        .connect()
        .connect(
            &world.connect_ctx(&cx),
            &input(set.access_token.expose_secret()),
        )
        .await
        .unwrap();
    assert_ne!(again.credentials[0].secret.expose_secret(), secret);
}

#[tokio::test]
async fn connect_with_a_rejected_token_is_invalid_grant() {
    let world = World::new().await;
    let cx = world.ctx();
    let connector = world.dyn_connector();
    let error = connector
        .connect()
        .connect(&world.connect_ctx(&cx), &input("not-a-token"))
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn connect_without_the_access_token_secret_is_permanent() {
    let world = World::new().await;
    let cx = world.ctx();
    let connector = world.dyn_connector();
    let error = connector
        .connect()
        .connect(&world.connect_ctx(&cx), &ConnectInput::default())
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::Permanent { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn rediscover_is_active_when_userinfo_and_the_calendar_answer() {
    let world = World::new().await;
    let connector = world.dyn_connector();
    let found = connector
        .connect()
        .rediscover(&world.conn_ctx())
        .await
        .unwrap();
    assert_eq!(found.status, Status::Active);
    assert_eq!(found.detail, None);
    assert_eq!(found.metadata["email"], "maya@wrapt.example");
    let keys = world.gate.keys();
    assert!(keys.contains(&("google:oauth".to_owned(), 600)));
    assert!(keys.contains(&("google:calendar".to_owned(), 1200)));
    let probe = &world
        .fake
        .requests_to("/calendar/v3/calendars/primary/events")[0];
    assert!(probe.query.contains("maxResults=1"), "{}", probe.query);
}

#[tokio::test]
async fn rediscover_after_the_grant_was_revoked_is_invalid_grant() {
    let world = World::new().await;
    world.fake.revoke_grant();
    let connector = world.dyn_connector();
    let error = connector
        .connect()
        .rediscover(&world.conn_ctx())
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
    assert_eq!(
        world.tokens.rejected().len(),
        2,
        "rejected, one retry, rejected"
    );
}

#[tokio::test]
async fn rediscover_retries_once_with_a_fresh_token_after_a_401() {
    let world = World::new().await;
    world.fake.expire_access_tokens();
    let fresh = world.fake.issue_access_token();
    *world.tokens.after_reject.lock().unwrap() = Some(fresh);
    let connector = world.dyn_connector();
    let found = connector
        .connect()
        .rediscover(&world.conn_ctx())
        .await
        .unwrap();
    assert_eq!(found.status, Status::Active);
    assert_eq!(world.tokens.rejected().len(), 1);
}

#[tokio::test]
async fn rediscover_with_the_calendar_forbidden_is_calendar_access_lost_then_active_again() {
    let world = World::new().await;
    world.fake.revoke_calendar_access();
    let connector = world.dyn_connector();
    let error = connector
        .connect()
        .rediscover(&world.conn_ctx())
        .await
        .unwrap_err();
    assert_eq!(
        error,
        ConnectorError::InvalidGrant("calendar_access_lost".to_owned())
    );
    world.fake.restore_calendar_access();
    let found = connector
        .connect()
        .rediscover(&world.conn_ctx())
        .await
        .unwrap();
    assert_eq!(found.status, Status::Active);
}

#[tokio::test]
async fn rediscover_rate_limited_by_the_calendar_is_rate_limited() {
    let world = World::new().await;
    world.fake.rate_limit_next(1);
    let connector = world.dyn_connector();
    let error = connector
        .connect()
        .rediscover(&world.conn_ctx())
        .await
        .unwrap_err();
    assert!(
        matches!(error, ConnectorError::RateLimited { .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn unconfigured_has_the_same_descriptor_and_no_oauth() {
    let world = World::new().await;
    let configured = world.dyn_connector();
    let stand_in = unconfigured();
    assert_eq!(stand_in.descriptor(), configured.descriptor());
    assert!(stand_in.oauth().is_none());
    let cx = world.ctx();
    let error = stand_in
        .connect()
        .connect(&world.connect_ctx(&cx), &ConnectInput::default())
        .await
        .unwrap_err();
    assert!(
        matches!(&error, ConnectorError::Permanent { code, .. } if code == "not_configured"),
        "{error:?}"
    );
}

#[test]
fn the_descriptor_carries_the_tile_mark_and_no_logo() {
    let d = wrapt_integrations_google::descriptor();
    assert_eq!(d.mark.as_deref(), Some("G"));
    assert_eq!(d.logo, None);
}
