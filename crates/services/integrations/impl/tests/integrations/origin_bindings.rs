//! The registrations that hold the instance's origin (OV4g D6): the OAuth redirect of each OAuth
//! connector, the webhook path of each connection that has one, and Google Calendar push.
#![allow(clippy::unwrap_used)]

use crate::support;

use serde_json::json;
use support::{World, config_from};
use wrapt_integrations::testing::FakeConnector;
use wrapt_integrations_api::dto::{OriginBindingKind, ScopeKind};
use wrapt_integrations_api::{IntegrationsError, IntegrationsService as _};

#[tokio::test]
async fn origin_bindings_name_the_oauth_webhook_and_push_registrations() {
    let config = config_from(json!({
        "local_master_key": support::MASTER_KEY,
        "google": {"client_id": "client-1", "client_secret": "secret-1",
                   "push_base_url": "https://push.wrapt.example"},
    }));
    let w = World::with_config_and_extra(config, vec![FakeConnector::new("google")]).await;
    let id = w.connect_hooked("acct-1").await;
    let token = w.webhook_token(id).await;

    let found = w.svc.origin_bindings(&w.admin()).await.unwrap();

    let webhook = found
        .iter()
        .find(|b| b.kind == OriginBindingKind::Webhook)
        .unwrap();
    assert_eq!(webhook.provider, "fake");
    assert_eq!(webhook.name, "Fake fake");
    assert_eq!(webhook.connection, Some(id));
    assert_eq!(webhook.connections, 1);
    assert_eq!(
        webhook.webhook_path.as_deref(),
        Some(format!("/v1/fake/{token}").as_str())
    );
    assert_eq!(webhook.path, "/v1/fake/{token}");
    // The token never reaches a debug line.
    assert!(!format!("{webhook:?}").contains(&token));

    let push = found
        .iter()
        .find(|b| b.kind == OriginBindingKind::Push)
        .unwrap();
    assert_eq!(push.provider, "google");
    assert!(push.configured);
    // A Google connection is covered by the push item, never listed as a webhook.
    assert!(
        found
            .iter()
            .filter(|b| b.kind == OriginBindingKind::Webhook)
            .all(|b| b.provider != "google")
    );
}

#[tokio::test]
async fn oauth_connectors_are_listed_with_whether_they_are_configured_here() {
    let w = World::with_oauth().await;
    let found = w.svc.origin_bindings(&w.admin()).await.unwrap();
    let oauth: Vec<_> = found
        .iter()
        .filter(|b| b.kind == OriginBindingKind::OauthRedirect)
        .collect();
    let mut ids: Vec<_> = oauth.iter().map(|b| b.provider.as_str()).collect();
    ids.sort_unstable();
    assert_eq!(ids, ["oauthorg", "oauthy"]);
    assert!(oauth.iter().all(|b| b.configured));
    assert!(
        oauth
            .iter()
            .all(|b| b.path == "/api/v1/integrations/oauth/callback")
    );
    assert!(oauth.iter().all(|b| b.webhook_path.is_none()));
    let _ = ScopeKind::Org;
}

#[tokio::test]
async fn push_is_not_configured_without_a_push_address_and_members_are_refused() {
    let config = config_from(json!({
        "local_master_key": support::MASTER_KEY,
        "google": {"client_id": "client-1", "client_secret": "secret-1"},
    }));
    let w = World::with_config_and_extra(config, vec![FakeConnector::new("google")]).await;
    let found = w.svc.origin_bindings(&w.admin()).await.unwrap();
    let push = found
        .iter()
        .find(|b| b.kind == OriginBindingKind::Push)
        .unwrap();
    assert!(!push.configured);
    assert_eq!(
        w.svc.origin_bindings(&w.member()).await.unwrap_err(),
        IntegrationsError::Forbidden
    );
    assert_eq!(
        w.svc.origin_bindings(&w.guest()).await.unwrap_err(),
        IntegrationsError::Forbidden
    );
}
