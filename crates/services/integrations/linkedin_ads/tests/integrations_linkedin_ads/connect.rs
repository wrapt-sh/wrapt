//! Connecting (the token is validated with a read call, its real expiry is learned), the
//! descriptor, rediscovery and the refresh grant.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeMap;

use secrecy::ExposeSecret;
use serde_json::json;
use support::{CLIENT_ID, CLIENT_SECRET, REFRESH, Rig, TOKEN, no_secret, now, ts};
use wrapt_integrations_api::dto::{AuthMode, ScopeKind, Status};
use wrapt_integrations_api::sdk::{ConnectorError, CredentialKind, IssuedToken, RefreshCtx};

fn plus(secs: i64) -> wrapt_core::time::Timestamp {
    wrapt_core::time::Timestamp::from_jiff(now().as_jiff() + jiff::SignedDuration::from_secs(secs))
}

const EXPIRES: &str = "2027-01-15T08:00:00Z";
const REFRESH_EXPIRES: &str = "2027-11-01T00:00:00Z";

#[tokio::test]
async fn the_descriptor_is_an_org_api_key_provider_with_one_polled_stream() {
    use wrapt_integrations_api::sdk::Connector;
    let rig = Rig::new().await;
    let d = rig.connector.descriptor();
    assert_eq!(d.id, "linkedin_ads");
    assert_eq!(d.name, "LinkedIn Ads");
    assert_eq!(d.auth_mode, AuthMode::ApiKey);
    assert_eq!(d.scope_kinds, vec![ScopeKind::Org]);
    assert_eq!(
        d.secret_names,
        vec!["access_token".to_owned(), "refresh_token".to_owned()]
    );
    assert_eq!(d.required_secrets, vec!["access_token".to_owned()]);
    assert_eq!(d.streams, vec!["linkedin_ad_report_day".to_owned()]);
    assert_eq!(d.config_schema["additionalProperties"], json!(false));
    for key in [
        "enabled_accounts",
        "access_token_expires_at",
        "refresh_token_expires_at",
    ] {
        assert!(d.config_schema["properties"].get(key).is_some(), "{key}");
    }
    assert!(
        rig.connector.refresher().is_some(),
        "always offered: a dead token must reach needs_reauth"
    );
}

#[tokio::test]
async fn connect_validates_the_token_with_one_read_and_stores_its_real_expiry() {
    let rig = Rig::new().await;
    rig.mount(
        "/rest/adAccounts",
        &[("q", "search"), ("pageSize", "1")],
        200,
        "adaccounts_one",
    )
    .await;
    let found = rig
        .connect(Some(TOKEN), json!({"access_token_expires_at": EXPIRES}))
        .await
        .unwrap();
    assert_eq!(found.external_account_id, "linkedin-ads");
    assert_eq!(found.display_name, "LinkedIn Ads");
    assert_eq!(
        found.granted_scopes,
        vec!["r_ads_reporting".to_owned(), "r_ads".to_owned()]
    );
    assert_eq!(found.metadata["refresh_token"], json!(false));
    // The access token is stored in the series the core's token source reads, with its expiry.
    assert_eq!(found.credentials.len(), 1);
    let access = &found.credentials[0];
    assert_eq!(access.kind, CredentialKind::ApiKey);
    assert_eq!(access.secret.expose_secret(), TOKEN);
    assert_eq!(access.access_expires_at, Some(ts(EXPIRES)));
    assert!(!format!("{found:?}").contains(TOKEN));
    let calls = rig.calls().await;
    assert_eq!(calls.len(), 1, "one read");
    assert!(
        calls
            .iter()
            .all(|r| r.method == wiremock::http::Method::GET)
    );
    assert_eq!(
        calls[0]
            .headers
            .get("authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        format!("Bearer {TOKEN}")
    );
}

#[tokio::test]
async fn a_refresh_token_is_stored_as_its_own_credential_with_its_expiry() {
    let rig = Rig::new().await;
    rig.mount("/rest/adAccounts", &[], 200, "adaccounts_one")
        .await;
    let found = rig
        .connect_with(
            &[("access_token", TOKEN), ("refresh_token", REFRESH)],
            json!({"access_token_expires_at": EXPIRES, "refresh_token_expires_at": REFRESH_EXPIRES}),
        )
        .await
        .unwrap();
    assert_eq!(found.metadata["refresh_token"], json!(true));
    assert_eq!(found.credentials.len(), 2);
    let refresh = found
        .credentials
        .iter()
        .find(|c| c.kind == CredentialKind::OauthRefresh)
        .unwrap();
    assert_eq!(refresh.secret.expose_secret(), REFRESH);
    assert_eq!(refresh.refresh_expires_at, Some(ts(REFRESH_EXPIRES)));
    assert!(no_secret(&format!("{found:?}")));
}

#[tokio::test]
async fn without_app_credentials_the_expiry_must_be_given_not_guessed() {
    let rig = Rig::new().await;
    rig.mount("/rest/adAccounts", &[], 200, "adaccounts_one")
        .await;
    let err = rig.connect(Some(TOKEN), json!({})).await.unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, message }
            if code == "bad_config" && message.contains("access_token_expires_at")),
        "{err:?}"
    );
    let err = rig
        .connect_with(
            &[("access_token", TOKEN), ("refresh_token", REFRESH)],
            json!({"access_token_expires_at": EXPIRES}),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, message }
            if code == "bad_config" && message.contains("refresh_token_expires_at")),
        "{err:?}"
    );
    // A token that is already past its expiry is refused.
    let err = rig
        .connect(
            Some(TOKEN),
            json!({"access_token_expires_at": "2026-11-01T00:00:00Z"}),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    let err = rig
        .connect_with(
            &[("access_token", TOKEN), ("refresh_token", REFRESH)],
            json!({"access_token_expires_at": EXPIRES, "refresh_token_expires_at": "2026-11-01T00:00:00Z"}),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
}

#[tokio::test]
async fn with_app_credentials_the_token_is_introspected_for_its_expiry() {
    let rig = Rig::with_client().await;
    rig.mount("/rest/adAccounts", &[], 200, "adaccounts_one")
        .await;
    rig.mount_post("/oauth/v2/introspectToken", 200, "introspect_active")
        .await;
    let found = rig
        .connect_with(
            &[("access_token", TOKEN), ("refresh_token", REFRESH)],
            json!({}),
        )
        .await
        .unwrap();
    assert_eq!(found.credentials[0].access_expires_at, Some(ts(EXPIRES)));
    // The refresh token's expiry is not guessed either: none stored when none was given.
    let refresh = &found.credentials[1];
    assert_eq!(refresh.kind, CredentialKind::OauthRefresh);
    assert_eq!(refresh.refresh_expires_at, None);
    let post: Vec<_> = rig
        .calls()
        .await
        .into_iter()
        .filter(|r| r.method == wiremock::http::Method::POST)
        .collect();
    assert_eq!(post.len(), 1);
    let form: BTreeMap<String, String> = url::form_urlencoded::parse(&post[0].body)
        .into_owned()
        .collect();
    assert_eq!(form["client_id"], CLIENT_ID);
    assert_eq!(form["client_secret"], CLIENT_SECRET);
    assert_eq!(form["token"], TOKEN);
}

#[tokio::test]
async fn an_inactive_token_is_refused_at_connect() {
    let rig = Rig::with_client().await;
    rig.mount("/rest/adAccounts", &[], 200, "adaccounts_one")
        .await;
    rig.mount_post("/oauth/v2/introspectToken", 200, "introspect_inactive")
        .await;
    let err = rig.connect(Some(TOKEN), json!({})).await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    assert!(!format!("{err:?} {err}").contains(TOKEN));
}

#[tokio::test]
async fn connect_refuses_a_rejected_token_a_missing_one_and_a_bad_config() {
    let rig = Rig::new().await;
    rig.mount("/rest/adAccounts", &[], 401, "error_unauthorized")
        .await;
    let err = rig
        .connect(Some(TOKEN), json!({"access_token_expires_at": EXPIRES}))
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    assert!(!format!("{err:?} {err}").contains(TOKEN));

    for missing in [None, Some("   ")] {
        let err = rig.connect(missing, json!({})).await.unwrap_err();
        assert!(
            matches!(&err, ConnectorError::Permanent { code, .. } if code == "missing_secret"),
            "{err:?}"
        );
    }
    for bad in [
        json!({"nope": 1}),
        json!({"enabled_accounts": ["x"]}),
        json!({"access_token_expires_at": "soon"}),
    ] {
        let err = rig.connect(Some(TOKEN), bad).await.unwrap_err();
        assert!(
            matches!(&err, ConnectorError::Permanent { code, .. } if code == "bad_config"),
            "{err:?}"
        );
    }
}

#[tokio::test]
async fn rediscover_reads_once_and_keeps_the_metadata() {
    use wrapt_integrations_api::sdk::Connector;
    let rig = Rig::new().await;
    rig.mount("/rest/adAccounts", &[], 200, "adaccounts_one")
        .await;
    let ctx = rig.ctx(json!({}));
    let found = rig.connector.connect().rediscover(&ctx).await.unwrap();
    assert_eq!(found.status, Status::Active);
    assert_eq!(found.metadata, ctx.connection.metadata);
    assert_eq!(rig.calls().await.len(), 1);
    rig.server.reset().await;
    rig.mount("/rest/adAccounts", &[], 401, "error_unauthorized")
        .await;
    let err = rig.connector.connect().rediscover(&ctx).await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)));
}

// ---------------------------------------------------------------------------------------------
// The refresh grant

fn refresh_ctx(rig: &Rig, has_refresh: bool) -> wrapt_integrations_api::sdk::ConnectionInfo {
    rig.ctx_with(
        json!({}),
        json!({"refresh_token": has_refresh}),
        std::sync::Arc::new(support::Key(TOKEN.to_owned())),
    )
    .connection
}

async fn refresh(
    rig: &Rig,
    has_refresh: bool,
    current: Option<&str>,
) -> Result<IssuedToken, ConnectorError> {
    use wrapt_integrations_api::sdk::Connector;
    let info = refresh_ctx(rig, has_refresh);
    let rcx = RefreshCtx {
        connection: &info,
        kind: CredentialKind::ApiKey,
        gate: rig.gate.clone(),
        now: now(),
    };
    let current = current.map(secrecy::SecretString::from);
    rig.connector
        .refresher()
        .expect("always offered")
        .refresh(&rcx, current.as_ref())
        .await
}

#[tokio::test]
async fn refresh_sends_the_stored_refresh_token_and_returns_the_rotation() {
    let rig = Rig::with_client().await;
    rig.mount_post("/oauth/v2/accessToken", 200, "token_refresh")
        .await;
    let issued = refresh(&rig, true, Some(REFRESH)).await.unwrap();
    assert_eq!(issued.token.expose_secret(), "AQX-fictional-new-access");
    assert_eq!(issued.expires_at, Some(plus(5_183_999)));
    assert_eq!(
        issued.refresh_token.as_ref().unwrap().expose_secret(),
        "AQX-fictional-new-refresh"
    );
    // The rotated refresh token keeps the remaining life LinkedIn reports, not a new year.
    assert_eq!(issued.refresh_expires_at, Some(plus(29_000_000)));
    let posts: Vec<_> = rig.calls().await;
    assert_eq!(posts.len(), 1);
    assert_eq!(posts[0].method, wiremock::http::Method::POST);
    let form: BTreeMap<String, String> = url::form_urlencoded::parse(&posts[0].body)
        .into_owned()
        .collect();
    assert_eq!(form["grant_type"], "refresh_token");
    assert_eq!(form["refresh_token"], REFRESH);
    assert_eq!(form["client_id"], CLIENT_ID);
    assert_eq!(form["client_secret"], CLIENT_SECRET);
    assert!(!format!("{issued:?}").contains("AQX-fictional-new"));
}

#[tokio::test]
async fn refresh_without_app_credentials_or_a_stored_refresh_token_is_token_expired() {
    let expired = ConnectorError::InvalidGrant("token_expired".to_owned());
    // No server client credentials.
    let rig = Rig::new().await;
    assert_eq!(
        refresh(&rig, true, Some(REFRESH)).await.unwrap_err(),
        expired
    );
    assert!(rig.calls().await.is_empty(), "nothing is sent");
    // Credentials, but no refresh token stored (the access token is all there is).
    let rig = Rig::with_client().await;
    assert_eq!(
        refresh(&rig, false, Some(TOKEN)).await.unwrap_err(),
        expired
    );
    assert_eq!(refresh(&rig, true, None).await.unwrap_err(), expired);
    assert!(rig.calls().await.is_empty(), "nothing is sent");
}

#[tokio::test]
async fn a_refused_refresh_is_invalid_grant_and_other_failures_are_not() {
    let rig = Rig::with_client().await;
    rig.mount_post("/oauth/v2/accessToken", 400, "token_invalid_grant")
        .await;
    let err = refresh(&rig, true, Some(REFRESH)).await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    assert!(no_secret(&format!("{err:?} {err}")));
    assert!(
        !format!("{err}").contains("provided refresh token"),
        "the body is not copied"
    );

    rig.server.reset().await;
    rig.mount_post("/oauth/v2/accessToken", 401, "token_invalid_client")
        .await;
    let err = refresh(&rig, true, Some(REFRESH)).await.unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, .. } if code == "client_rejected"),
        "{err:?}"
    );

    rig.server.reset().await;
    rig.mount_post("/oauth/v2/accessToken", 503, "token_invalid_grant")
        .await;
    let err = refresh(&rig, true, Some(REFRESH)).await.unwrap_err();
    assert!(matches!(err, ConnectorError::Transient(_)), "{err:?}");
}
