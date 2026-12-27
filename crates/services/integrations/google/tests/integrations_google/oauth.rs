//! The OAuth provider against the fake Google: the authorization URL, the code exchange with
//! PKCE, error mapping and revocation (plan D6).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use secrecy::{ExposeSecret, SecretString};
use support::{REDIRECT, World, auth_request, auth_request_with_email, s256, ts};
use url::Url;
use wrapt_integrations_api::dto::GMAIL_SEND_SCOPE;
use wrapt_integrations_api::sdk::{CallOutcome, ConnectorError};
use wrapt_integrations_google::{CALENDAR_SCOPE, GoogleSettings};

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

async fn exchange(
    world: &World,
    code: &str,
    verifier: &str,
) -> Result<wrapt_integrations_api::sdk::TokenSet, ConnectorError> {
    let cx = world.ctx();
    let connector = world.dyn_connector();
    connector
        .oauth()
        .unwrap()
        .exchange(
            &world.connect_ctx(&cx),
            code,
            verifier,
            &Url::parse(REDIRECT).unwrap(),
        )
        .await
}

#[tokio::test]
async fn scopes_and_required_scopes() {
    let world = World::new().await;
    let connector = world.dyn_connector();
    let oauth = connector.oauth().unwrap();
    assert_eq!(
        oauth.scopes(),
        vec![
            "openid",
            "email",
            CALENDAR_SCOPE,
            wrapt_integrations_google::MEET_SCOPE,
            wrapt_integrations_google::DRIVE_MEET_SCOPE
        ]
    );
    assert_eq!(oauth.required_scopes(), vec![CALENDAR_SCOPE]);
}

#[tokio::test]
async fn authorize_url_carries_every_member() {
    let world = World::new().await;
    let challenge = s256("some-verifier");
    let connector = world.dyn_connector();
    let url = connector
        .oauth()
        .unwrap()
        .authorize_url(&auth_request("state-xyz", &challenge));
    assert_eq!(url.path(), "/o/oauth2/v2/auth");
    assert_eq!(url.host_str(), world.fake.auth_url().host_str());
    let q = pairs(&url);
    assert_eq!(param(&q, "client_id"), world.fake.client_id());
    assert_eq!(param(&q, "redirect_uri"), REDIRECT);
    assert_eq!(param(&q, "response_type"), "code");
    assert_eq!(param(&q, "scope"), format!("openid email {CALENDAR_SCOPE}"));
    assert_eq!(param(&q, "state"), "state-xyz");
    assert_eq!(param(&q, "code_challenge"), challenge);
    assert_eq!(param(&q, "code_challenge_method"), "S256");
    assert_eq!(param(&q, "access_type"), "offline");
    assert_eq!(param(&q, "prompt"), "consent");
    assert!(!url.as_str().contains("client_secret"));
}

#[tokio::test]
async fn exchange_sends_the_verifier_and_redirect_uri_and_parses_the_token_set() {
    let world = World::new().await;
    let (code, verifier) = world.authorize("state-1").await;
    let set = exchange(&world, &code, &verifier).await.expect("tokens");
    assert!(set.access_token.expose_secret().len() > 8);
    assert!(set.refresh_token.as_ref().unwrap().expose_secret().len() > 8);
    assert_eq!(set.expires_at, Some(ts("2026-11-02T09:59:59Z")));
    assert_eq!(set.refresh_expires_at, None);
    assert!(set.scopes.iter().any(|s| s == CALENDAR_SCOPE));
    assert!(set.scopes.iter().any(|s| s == "openid"));
    assert!(set.scopes.iter().all(|s| !s.contains(' ')));
    // the token call carried the gate key and limit
    assert!(
        world
            .gate
            .keys()
            .contains(&("google:oauth".to_owned(), 600))
    );
    assert_eq!(world.gate.outcomes(), vec![CallOutcome::Ok]);
    // and no secret in Debug
    let debug = format!("{set:?}");
    assert!(!debug.contains(set.access_token.expose_secret()));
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
async fn exchange_replaying_a_code_is_invalid_grant() {
    let world = World::new().await;
    let (code, verifier) = world.authorize("state-1").await;
    exchange(&world, &code, &verifier).await.unwrap();
    let error = exchange(&world, &code, &verifier).await.unwrap_err();
    assert!(
        matches!(error, ConnectorError::InvalidGrant(_)),
        "{error:?}"
    );
}

#[tokio::test]
async fn exchange_with_a_rejected_client_is_permanent_client_rejected() {
    let world =
        World::with_settings(|s| s.client_secret = SecretString::from("wrong-secret")).await;
    let (code, verifier) = world.authorize("state-1").await;
    let error = exchange(&world, &code, &verifier).await.unwrap_err();
    assert!(
        matches!(&error, ConnectorError::Permanent { code, .. } if code == "client_rejected"),
        "{error:?}"
    );
}

#[tokio::test]
async fn exchange_5xx_is_transient_and_429_is_rate_limited() {
    let world = World::new().await;
    let (code, verifier) = world.authorize("state-1").await;
    world.fake.fail_next(1, 503);
    let error = exchange(&world, &code, &verifier).await.unwrap_err();
    assert!(matches!(error, ConnectorError::Transient(_)), "{error:?}");
    assert_eq!(world.gate.outcomes(), vec![CallOutcome::Failure]);

    world.fake.fail_next(1, 429);
    let error = exchange(&world, &code, &verifier).await.unwrap_err();
    assert_eq!(
        error,
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(7)
        }
    );
    // the code was never spent by the failed calls
    exchange(&world, &code, &verifier).await.expect("tokens");
}

#[tokio::test]
async fn exchange_to_a_dead_server_is_transient() {
    let world = World::new().await;
    let (code, verifier) = world.authorize("state-1").await;
    let dead = World::with_settings(|s| {
        s.token_url = Url::parse("http://127.0.0.1:1/token").unwrap();
    })
    .await;
    let cx = dead.ctx();
    let connector = dead.dyn_connector();
    let error = connector
        .oauth()
        .unwrap()
        .exchange(
            &dead.connect_ctx(&cx),
            &code,
            &verifier,
            &Url::parse(REDIRECT).unwrap(),
        )
        .await
        .unwrap_err();
    assert!(matches!(error, ConnectorError::Transient(_)), "{error:?}");
    drop(world);
}

#[tokio::test]
async fn revoke_posts_the_token_and_treats_an_already_gone_token_as_done() {
    let world = World::new().await;
    let set = world.connect_tokens().await;
    let refresh = set.refresh_token.unwrap();
    let connector = world.dyn_connector();
    let oauth = connector.oauth().unwrap();
    oauth.revoke(world.gate.as_ref(), &refresh).await.unwrap();
    assert_eq!(
        world.fake.revoked_tokens(),
        vec![refresh.expose_secret().to_owned()]
    );
    // the second revoke gets `400 invalid_token` and still succeeds
    oauth.revoke(world.gate.as_ref(), &refresh).await.unwrap();
    assert!(
        world
            .gate
            .keys()
            .iter()
            .all(|(key, limit)| key == "google:oauth" && *limit == 600)
    );
}

#[tokio::test]
async fn revoke_5xx_is_transient() {
    let world = World::new().await;
    world.fake.fail_next(1, 500);
    let connector = world.dyn_connector();
    let error = connector
        .oauth()
        .unwrap()
        .revoke(world.gate.as_ref(), &SecretString::from("whatever"))
        .await
        .unwrap_err();
    assert!(matches!(error, ConnectorError::Transient(_)), "{error:?}");
}

#[test]
fn settings_refuse_remote_http_and_hide_the_secret() {
    let mut settings = GoogleSettings::new("client.example", SecretString::from("s3cret-value"));
    settings.validate().expect("the defaults are valid");
    settings.token_url = Url::parse("http://accounts.example/token").unwrap();
    assert!(settings.validate().is_err(), "remote http is refused");
    settings.token_url = Url::parse("http://127.0.0.1:9/token").unwrap();
    settings.validate().expect("loopback http is allowed");
    settings.push_base_url = Some(Url::parse("http://hooks.example/").unwrap());
    assert!(settings.validate().is_err(), "the push base is https only");
    assert!(!format!("{settings:?}").contains("s3cret-value"));
}

#[tokio::test]
async fn email_feature_adds_gmail_send_and_incremental_authorization() {
    let world = World::new().await;
    let connector = world.dyn_connector();
    let oauth = connector.oauth().unwrap();
    assert_eq!(
        oauth.feature_scopes("email"),
        Some(vec![GMAIL_SEND_SCOPE.to_owned()])
    );
    assert_eq!(oauth.feature_scopes("calendar_write"), None);
    // Gmail send is never part of the base scopes: a person without email is a healthy connection.
    assert!(!oauth.scopes().iter().any(|s| s == GMAIL_SEND_SCOPE));
    assert_eq!(oauth.required_scopes(), vec![CALENDAR_SCOPE]);

    let challenge = s256("some-verifier");
    let url = oauth.authorize_url(&auth_request_with_email("state-xyz", &challenge));
    let q = pairs(&url);
    assert!(
        param(&q, "scope").split(' ').any(|s| s == GMAIL_SEND_SCOPE),
        "{q:?}"
    );
    assert_eq!(param(&q, "include_granted_scopes"), "true");
    assert_eq!(param(&q, "access_type"), "offline");
    assert_eq!(param(&q, "prompt"), "consent");
    assert_eq!(param(&q, "code_challenge"), challenge);
    assert_eq!(param(&q, "code_challenge_method"), "S256");
}

#[tokio::test]
async fn a_plain_connect_does_not_ask_for_incremental_authorization() {
    let world = World::new().await;
    let connector = world.dyn_connector();
    let url = connector
        .oauth()
        .unwrap()
        .authorize_url(&auth_request("state-xyz", &s256("v")));
    let q = pairs(&url);
    assert!(q.iter().all(|(k, _)| k != "include_granted_scopes"));
    assert!(!param(&q, "scope").contains("gmail"));
}

#[tokio::test]
async fn the_fake_returns_previously_granted_scopes_with_incremental_authorization() {
    let world = World::new().await;
    // A first, calendar-only grant.
    let (code, verifier) = world.authorize("state-1").await;
    let first = exchange(&world, &code, &verifier).await.unwrap();
    assert!(!first.scopes.iter().any(|s| s == GMAIL_SEND_SCOPE));
    // The email consent adds gmail.send; Google reports the union.
    let verifier = format!("verifier-two-{}", "v".repeat(40));
    let url = world
        .dyn_connector()
        .oauth()
        .unwrap()
        .authorize_url(&auth_request_with_email("state-2", &s256(&verifier)));
    let reply = support::get(url.as_str(), None).await;
    let location = Url::parse(reply.header("location").as_deref().unwrap()).unwrap();
    let code = location
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    let second = exchange(&world, &code, &verifier).await.unwrap();
    assert!(second.scopes.iter().any(|s| s == GMAIL_SEND_SCOPE));
    assert!(second.scopes.iter().any(|s| s == CALENDAR_SCOPE));
}

#[tokio::test]
async fn unticking_gmail_send_leaves_it_out_of_the_grant() {
    let world = World::new().await;
    world.fake.deny_gmail_scope();
    let verifier = format!("verifier-three-{}", "v".repeat(40));
    let url = world
        .dyn_connector()
        .oauth()
        .unwrap()
        .authorize_url(&auth_request_with_email("state-3", &s256(&verifier)));
    let reply = support::get(url.as_str(), None).await;
    let location = Url::parse(reply.header("location").as_deref().unwrap()).unwrap();
    let code = location
        .query_pairs()
        .find(|(k, _)| k == "code")
        .map(|(_, v)| v.into_owned())
        .unwrap();
    let set = exchange(&world, &code, &verifier).await.unwrap();
    assert!(!set.scopes.iter().any(|s| s == GMAIL_SEND_SCOPE));
    assert!(set.scopes.iter().any(|s| s == CALENDAR_SCOPE));
}
