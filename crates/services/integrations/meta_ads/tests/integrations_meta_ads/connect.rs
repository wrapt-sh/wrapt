//! Connecting: the token is validated with a read call, the descriptor says what the provider is.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::{Rig, TOKEN};
use wrapt_integrations_api::dto::{AuthMode, ScopeKind, Status};
use wrapt_integrations_api::sdk::{Connector, ConnectorError};

#[tokio::test]
async fn the_descriptor_is_an_org_api_key_provider_with_one_polled_stream() {
    let rig = Rig::new().await;
    let d = rig.connector.descriptor();
    assert_eq!(d.id, "meta_ads");
    assert_eq!(d.auth_mode, AuthMode::ApiKey);
    assert_eq!(d.scope_kinds, vec![ScopeKind::Org]);
    assert_eq!(d.secret_names, vec!["access_token".to_owned()]);
    assert_eq!(d.required_secrets, vec!["access_token".to_owned()]);
    assert_eq!(d.streams, vec!["meta_ad_report_day".to_owned()]);
    // The config schema allows the documented keys and nothing else.
    assert_eq!(d.config_schema["additionalProperties"], json!(false));
    assert!(
        d.config_schema["properties"]
            .get("enabled_accounts")
            .is_some()
    );
    assert!(d.config_schema["properties"].get("adset_level").is_some());
}

#[tokio::test]
async fn connect_reads_the_user_and_the_ad_accounts_with_the_given_token() {
    let rig = Rig::new().await;
    rig.mount("/v26.0/me", &[], 200, "me").await;
    rig.mount("/v26.0/me/adaccounts", &[], 200, "adaccounts")
        .await;

    let found = rig.connect(Some(TOKEN), json!({})).await.unwrap();
    assert_eq!(found.external_account_id, "9000000000001");
    assert!(found.display_name.contains("Meta Ads"));
    assert_eq!(found.granted_scopes, vec!["ads_read".to_owned()]);
    assert_eq!(found.metadata["accounts"].as_array().unwrap().len(), 2);
    assert!(found.credentials.is_empty());
    assert!(
        !format!("{found:?}").contains(TOKEN),
        "the token is not in the result"
    );
    let calls = rig.calls().await;
    assert!(
        calls
            .iter()
            .all(|r| r.method == wiremock::http::Method::GET)
    );
    assert!(calls.iter().all(|r| {
        r.headers
            .get("authorization")
            .map(|v| v.to_str().unwrap().to_owned())
            == Some(format!("Bearer {TOKEN}"))
    }));
}

#[tokio::test]
async fn connect_refuses_a_rejected_token_and_a_missing_one() {
    let rig = Rig::new().await;
    rig.mount("/v26.0/me", &[], 400, "error_190").await;
    let err = rig.connect(Some(TOKEN), json!({})).await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    assert!(!format!("{err:?} {err}").contains(TOKEN));

    let err = rig.connect(None, json!({})).await.unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, .. } if code == "missing_secret"),
        "{err:?}"
    );
    let err = rig.connect(Some("   "), json!({})).await.unwrap_err();
    assert!(matches!(&err, ConnectorError::Permanent { code, .. } if code == "missing_secret"));
}

#[tokio::test]
async fn connect_refuses_a_bad_config() {
    let rig = Rig::new().await;
    let err = rig
        .connect(Some(TOKEN), json!({"enabled_accounts": ["not an id"]}))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, .. } if code == "bad_config"),
        "{err:?}"
    );
    let err = rig
        .connect(Some(TOKEN), json!({"surprise": 1}))
        .await
        .unwrap_err();
    assert!(matches!(&err, ConnectorError::Permanent { code, .. } if code == "bad_config"));
}

#[tokio::test]
async fn rediscover_is_active_or_an_invalid_grant() {
    let rig = Rig::new().await;
    rig.mount("/v26.0/me", &[], 200, "me").await;
    let ctx = rig.ctx(json!({}));
    let r = rig.connector.connect().rediscover(&ctx).await.unwrap();
    assert_eq!(r.status, Status::Active);

    let rig = Rig::new().await;
    rig.mount("/v26.0/me", &[], 400, "error_190").await;
    let ctx = rig.ctx(json!({}));
    let err = rig.connector.connect().rediscover(&ctx).await.unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)));
}

#[tokio::test]
async fn the_connector_and_its_context_never_print_the_token() {
    let rig = Rig::new().await;
    let ctx = rig.ctx(json!({}));
    let printed = format!(
        "{:?} {:?} {:?}",
        rig.connector,
        ctx,
        wrapt_integrations_api::sdk::ConnectInput {
            config: serde_json::Map::new(),
            secrets: std::collections::BTreeMap::from([(
                "access_token".to_owned(),
                secrecy::SecretString::from(TOKEN)
            )]),
        }
    );
    assert!(!printed.contains(TOKEN));
}

/// The `fields` list of a call, split.
fn fields(request: &wiremock::Request) -> Vec<String> {
    request
        .url
        .query_pairs()
        .find(|(k, _)| k == "fields")
        .map(|(_, v)| v.split(',').map(str::to_owned).collect())
        .unwrap_or_default()
}

// CM6a fix M1: an AdAccount's currency field is `currency`; `account_currency` exists only on
// Insights rows.
#[tokio::test]
async fn the_ad_account_request_asks_for_currency_and_never_account_currency() {
    let rig = Rig::new().await;
    rig.mount("/v26.0/me", &[], 200, "me").await;
    rig.mount("/v26.0/me/adaccounts", &[], 200, "adaccounts")
        .await;
    let found = rig.connect(Some(TOKEN), json!({})).await.unwrap();
    let asked: Vec<_> = rig
        .calls()
        .await
        .into_iter()
        .filter(|r| r.url.path().ends_with("/me/adaccounts"))
        .map(|r| fields(&r))
        .collect();
    assert_eq!(asked.len(), 1);
    assert!(asked[0].contains(&"currency".to_owned()), "{asked:?}");
    assert!(
        !asked[0].contains(&"account_currency".to_owned()),
        "{asked:?}"
    );
    // The recorded answer (which has `currency`) is read into the summary.
    let accounts = found.metadata["accounts"].as_array().unwrap();
    assert_eq!(accounts[0]["currency"], "EUR");
    assert_eq!(accounts[1]["currency"], "USD");
}
