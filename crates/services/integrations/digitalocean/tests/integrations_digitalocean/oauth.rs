//! The OAuth provider against the fake DigitalOcean: the authorization URL, the code exchange
//! with PKCE, error mapping and revocation (plan D2, B1).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use secrecy::{ExposeSecret, SecretString};
use support::{REDIRECT, World, auth_request, s256, ts};
use url::Url;
use wrapt_integrations_api::dto::ScopeKind;
use wrapt_integrations_api::sdk::{ConnectorError, TokenSet};

fn pairs(url: &Url) -> Vec<(String, String)> {
    url.query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn param<'a>(pairs: &'a [(String, String)], key: &str) -> &'a str {
    pairs
        .iter()
        .find(|(k, _)| k == key)
        .map_or("", |(_, v)| v.as_str())
}

async fn exchange(world: &World, code: &str, verifier: &str) -> Result<TokenSet, ConnectorError> {
    let cx = world.ctx();
    world
        .dyn_connector()
        .oauth()
        .unwrap()
        .exchange(
            &world.connect_ctx(&cx, ScopeKind::Org),
            code,
            verifier,
            &Url::parse(REDIRECT).unwrap(),
        )
        .await
}

#[tokio::test]
async fn scopes_default_to_read_and_write() {
    let world = World::new().await;
    let connector = world.dyn_connector();
    let oauth = connector.oauth().unwrap();
    assert_eq!(oauth.scopes(), vec!["read", "write"]);
    assert!(oauth.required_scopes().is_empty());
    assert!(connector.refresher().is_some());
}

#[tokio::test]
async fn authorize_url_carries_every_member() {
    let world = World::new().await;
    let challenge = s256("some-verifier");
    let url = world
        .dyn_connector()
        .oauth()
        .unwrap()
        .authorize_url(&auth_request("state-xyz", &challenge));
    assert_eq!(url.path(), "/v1/oauth/authorize");
    assert_eq!(url.host_str(), world.fake.auth_url().host_str());
    let q = pairs(&url);
    assert_eq!(param(&q, "client_id"), world.fake.client_id());
    assert_eq!(param(&q, "redirect_uri"), REDIRECT);
    assert_eq!(param(&q, "response_type"), "code");
    assert_eq!(param(&q, "scope"), "read write");
    assert_eq!(param(&q, "state"), "state-xyz");
    assert_eq!(param(&q, "code_challenge"), challenge);
    assert_eq!(param(&q, "code_challenge_method"), "S256");
    assert!(!url.as_str().contains("client_secret"));
}

#[tokio::test]
async fn the_configured_scopes_are_the_ones_asked_for() {
    let world = World::with_settings(|s| {
        s.scopes = vec![
            "droplet:create".to_owned(),
            "droplet:read".to_owned(),
            "droplet:delete".to_owned(),
        ];
    })
    .await;
    let connector = world.dyn_connector();
    let oauth = connector.oauth().unwrap();
    assert_eq!(
        oauth.scopes(),
        vec!["droplet:create", "droplet:read", "droplet:delete"]
    );
}

#[tokio::test]
async fn exchange_sends_the_verifier_and_secret_and_parses_the_token_set() {
    let world = World::new().await;
    let (code, verifier) = world.authorize("state-1").await;
    let set = exchange(&world, &code, &verifier).await.expect("tokens");
    assert!(set.access_token.expose_secret().len() > 8);
    assert!(set.refresh_token.as_ref().unwrap().expose_secret().len() > 8);
    // The access token lives 30 days.
    assert_eq!(set.expires_at, Some(ts("2027-01-02T09:00:00Z")));
    assert_eq!(set.scopes, vec!["read", "write"]);
    assert!(
        world
            .gate
            .keys()
            .iter()
            .any(|(key, _)| key == "digitalocean:oauth")
    );
    let debug = format!("{set:?}");
    assert!(!debug.contains(set.access_token.expose_secret()));
    // The fake saw the authorization request with PKCE.
    let seen = world.fake.authorizations();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].code_challenge_method, "S256");
    assert_eq!(seen[0].code_challenge, s256(&verifier));
}

#[tokio::test]
async fn exchange_with_a_wrong_verifier_is_invalid_grant() {
    let world = World::new().await;
    let (code, _) = world.authorize("state-1").await;
    let error = exchange(&world, &code, &"w".repeat(50)).await.unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_code_works_once() {
    let world = World::new().await;
    let (code, verifier) = world.authorize("state-1").await;
    exchange(&world, &code, &verifier).await.expect("tokens");
    let error = exchange(&world, &code, &verifier).await.unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn an_exchange_without_a_refresh_token_is_refused() {
    let world = World::new().await;
    world.fake.omit_refresh_token(true);
    let (code, verifier) = world.authorize("state-1").await;
    let error = exchange(&world, &code, &verifier).await.unwrap_err();
    assert!(
        matches!(&error, ConnectorError::Permanent { code, .. } if code == "no_refresh_token"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_rejected_client_is_permanent_client_rejected() {
    let world = World::with_settings(|s| s.client_secret = SecretString::from("wrong")).await;
    let (code, verifier) = world.authorize("state-1").await;
    let error = exchange(&world, &code, &verifier).await.unwrap_err();
    assert!(
        matches!(&error, ConnectorError::Permanent { code, .. } if code == "client_rejected"),
        "{error:?}"
    );
}

#[tokio::test]
async fn revoke_calls_the_revoke_endpoint_with_the_token() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    let connector = world.dyn_connector();
    connector
        .oauth()
        .unwrap()
        .revoke(world.gate.as_ref(), &set.access_token)
        .await
        .expect("revoked");
    assert_eq!(
        world.fake.revoked_tokens(),
        vec![set.access_token.expose_secret().to_owned()]
    );
}
