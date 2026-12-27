//! Connecting: the refresh token is exchanged and validated with read calls, accounts are
//! discovered (also through managers), the descriptor says what the provider is.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::{ACCESS_TOKEN, CLIENT_SECRET, REFRESH_TOKEN, Rig, fixture, later};
use wrapt_integrations_api::dto::{AuthMode, ScopeKind, Status};
use wrapt_integrations_api::sdk::{Connector, ConnectorError};

async fn mount_direct(rig: &Rig) {
    rig.mount_token(200, "token").await;
    rig.mount_accessible(200, "accessible_two").await;
    rig.mount_search(
        "1110000001",
        None,
        "FROM customer",
        200,
        "customer_1110000001",
    )
    .await;
    rig.mount_search(
        "1110000002",
        None,
        "FROM customer",
        200,
        "customer_1110000002",
    )
    .await;
}

#[tokio::test]
async fn the_descriptor_is_an_org_api_key_provider_with_a_refresh_token() {
    let rig = Rig::new().await;
    let d = rig.connector.descriptor();
    assert_eq!(d.id, "google_ads");
    assert_eq!(d.auth_mode, AuthMode::ApiKey);
    assert_eq!(d.scope_kinds, vec![ScopeKind::Org]);
    assert_eq!(d.secret_names, vec!["ads_refresh_token".to_owned()]);
    assert_eq!(d.required_secrets, vec!["ads_refresh_token".to_owned()]);
    assert_eq!(d.streams, vec!["google_ad_report_day".to_owned()]);
    assert_eq!(d.config_schema["additionalProperties"], json!(false));
    assert!(
        d.config_schema["properties"]
            .get("login_customer_id")
            .is_some()
    );
    assert!(d.config_schema["properties"].get("adset_level").is_some());
}

#[tokio::test]
async fn connect_exchanges_the_refresh_token_and_discovers_the_accounts() {
    let rig = Rig::new().await;
    mount_direct(&rig).await;

    let found = rig.connect(Some(REFRESH_TOKEN), json!({})).await.unwrap();
    assert_eq!(found.external_account_id, "1110000001");
    assert!(found.display_name.contains("Google Ads"));
    assert_eq!(
        found.granted_scopes,
        vec!["https://www.googleapis.com/auth/adwords".to_owned()]
    );
    let accounts = found.metadata["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 2);
    assert_eq!(accounts[0]["id"], "1110000001");
    assert_eq!(accounts[0]["currency"], "EUR");
    assert_eq!(accounts[0]["time_zone"], "Europe/Berlin");
    assert_eq!(accounts[1]["currency"], "USD");
    assert!(found.credentials.is_empty());
    let shown = format!("{found:?}");
    assert!(!shown.contains(REFRESH_TOKEN) && !shown.contains(ACCESS_TOKEN));

    // One token exchange with the refresh-token grant and the app's client.
    let tokens = rig.token_calls().await;
    assert_eq!(
        tokens.len(),
        1,
        "the access token is cached across the calls"
    );
    let form = String::from_utf8(tokens[0].body.clone()).unwrap();
    assert!(form.contains("grant_type=refresh_token"));
    assert!(form.contains(&format!("client_secret={CLIENT_SECRET}")));
    assert!(form.contains("refresh_token=1%2F%2Ffictional"));

    // Every API call carries the access token (never the refresh token), no developer token and
    // no login-customer-id.
    for call in rig
        .calls()
        .await
        .iter()
        .filter(|r| r.url.path() != "/token")
    {
        assert_eq!(
            call.headers.get("authorization").unwrap().to_str().unwrap(),
            format!("Bearer {ACCESS_TOKEN}")
        );
        assert!(call.headers.get("developer-token").is_none());
        assert!(call.headers.get("login-customer-id").is_none());
    }
}

#[tokio::test]
async fn only_read_calls_are_ever_sent() {
    let rig = Rig::new().await;
    mount_direct(&rig).await;
    rig.connect(Some(REFRESH_TOKEN), json!({})).await.unwrap();
    rig.connector
        .connect()
        .rediscover(&rig.ctx(json!({})))
        .await
        .unwrap();
    for call in rig.calls().await {
        let p = call.url.path().to_owned();
        let m = call.method.to_string();
        let ok = (m == "POST" && p == "/token")
            || (m == "GET" && p == "/v26/customers:listAccessibleCustomers")
            || (m == "POST"
                && p.starts_with("/v26/customers/")
                && p.ends_with("/googleAds:searchStream"));
        assert!(ok, "{m} {p}");
        if p.ends_with("searchStream") {
            let body: Value = serde_json::from_slice(&call.body).unwrap();
            assert!(body["query"].as_str().unwrap().starts_with("SELECT"));
        }
    }
}

#[tokio::test]
async fn the_access_token_is_cached_until_a_minute_before_it_expires() {
    let rig = Rig::new().await;
    mount_direct(&rig).await;
    let d = rig.connector.connect();
    d.rediscover(&rig.ctx(json!({}))).await.unwrap();
    assert_eq!(rig.token_calls().await.len(), 1);
    // Still valid (the token lives 3599 s): no new exchange.
    d.rediscover(&rig.ctx_at(json!({}), later(3000)))
        .await
        .unwrap();
    assert_eq!(rig.token_calls().await.len(), 1);
    // Within the last minute: a new exchange.
    d.rediscover(&rig.ctx_at(json!({}), later(3560)))
        .await
        .unwrap();
    assert_eq!(rig.token_calls().await.len(), 2);
}

#[tokio::test]
async fn a_rotated_refresh_token_is_exchanged_again() {
    let rig = Rig::new().await;
    mount_direct(&rig).await;
    rig.connect(Some(REFRESH_TOKEN), json!({})).await.unwrap();
    rig.connect(Some("1//another-fictional-refresh-token"), json!({}))
        .await
        .unwrap();
    assert_eq!(rig.token_calls().await.len(), 2);
}

#[tokio::test]
async fn a_rejected_access_token_is_refreshed_once() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_accessible_once(401, "error_auth_expired").await;
    rig.mount_accessible(200, "accessible_none").await;
    let err = rig
        .connect(Some(REFRESH_TOKEN), json!({}))
        .await
        .unwrap_err();
    // The second attempt (after a fresh exchange) worked and found no accounts.
    assert!(
        matches!(&err, ConnectorError::Permanent { code, .. } if code == "no_accounts"),
        "{err:?}"
    );
    assert_eq!(rig.token_calls().await.len(), 2);
}

#[tokio::test]
async fn invalid_grant_is_an_invalid_grant_without_the_token() {
    let rig = Rig::new().await;
    rig.mount_token(400, "token_invalid_grant").await;
    let err = rig
        .connect(Some(REFRESH_TOKEN), json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
    let shown = format!("{err:?} {err}");
    assert!(!shown.contains(REFRESH_TOKEN) && !shown.contains(CLIENT_SECRET));
}

#[tokio::test]
async fn a_misconfigured_oauth_client_needs_setup() {
    let rig = Rig::new().await;
    rig.mount_token(401, "token_invalid_client").await;
    let err = rig
        .connect(Some(REFRESH_TOKEN), json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, .. } if code == "needs_setup"),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_refused_api_token_is_an_invalid_grant() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_accessible(401, "error_auth_revoked").await;
    let err = rig
        .connect(Some(REFRESH_TOKEN), json!({}))
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)), "{err:?}");
}

#[tokio::test]
async fn connect_refuses_a_missing_secret_and_a_bad_config() {
    let rig = Rig::new().await;
    for secret in [None, Some("   ")] {
        let err = rig.connect(secret, json!({})).await.unwrap_err();
        assert!(
            matches!(&err, ConnectorError::Permanent { code, .. } if code == "missing_secret"),
            "{err:?}"
        );
    }
    for config in [json!({"login_customer_id": "abc"}), json!({"surprise": 1})] {
        let err = rig.connect(Some(REFRESH_TOKEN), config).await.unwrap_err();
        assert!(
            matches!(&err, ConnectorError::Permanent { code, .. } if code == "bad_config"),
            "{err:?}"
        );
    }
    assert!(
        rig.calls().await.is_empty(),
        "nothing is called before the input is valid"
    );
}

#[tokio::test]
async fn the_configured_manager_is_sent_as_login_customer_id() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_accessible(200, "accessible_manager_only").await;
    rig.mount_search(
        "9990000001",
        Some("9990000001"),
        "FROM customer",
        200,
        "customer_manager",
    )
    .await;
    rig.mount_search(
        "9990000001",
        Some("9990000001"),
        "FROM customer_client",
        200,
        "customer_clients",
    )
    .await;
    let found = rig
        .connect(
            Some(REFRESH_TOKEN),
            json!({"login_customer_id": "999-000-0001"}),
        )
        .await
        .unwrap();
    // The configured manager names the connection.
    assert_eq!(found.external_account_id, "9990000001");
    for call in rig
        .calls()
        .await
        .iter()
        .filter(|r| r.url.path().ends_with("searchStream"))
    {
        assert_eq!(
            call.headers
                .get("login-customer-id")
                .unwrap()
                .to_str()
                .unwrap(),
            "9990000001"
        );
    }
}

#[tokio::test]
async fn accounts_only_reachable_through_a_manager_are_discovered() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_accessible(200, "accessible_manager_only").await;
    rig.mount_search("9990000001", None, "FROM customer", 200, "customer_manager")
        .await;
    rig.mount_search(
        "9990000001",
        Some("9990000001"),
        "FROM customer_client",
        200,
        "customer_clients",
    )
    .await;

    let found = rig.connect(Some(REFRESH_TOKEN), json!({})).await.unwrap();
    let accounts = found.metadata["accounts"].as_array().unwrap();
    let ids: Vec<_> = accounts.iter().map(|a| a["id"].as_str().unwrap()).collect();
    // Enabled non-manager clients only: not the manager itself, not the cancelled client, not
    // the sub-manager.
    assert_eq!(ids, ["1110000001", "2220000001", "2220000004"]);
    for a in accounts {
        assert_eq!(a["via_manager"], "9990000001");
    }
    assert_eq!(accounts[1]["currency"], "JPY");
    assert_eq!(accounts[1]["name"], "Client One");
    // The connection is named by the manager that gives access.
    assert_eq!(found.external_account_id, "9990000001");
}

#[tokio::test]
async fn an_account_both_direct_and_under_a_manager_is_listed_once_and_stays_direct() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_accessible(200, "accessible_direct_and_manager")
        .await;
    rig.mount_search(
        "1110000001",
        None,
        "FROM customer",
        200,
        "customer_1110000001",
    )
    .await;
    rig.mount_search("9990000001", None, "FROM customer", 200, "customer_manager")
        .await;
    rig.mount_search(
        "9990000001",
        Some("9990000001"),
        "FROM customer_client",
        200,
        "customer_clients",
    )
    .await;

    let found = rig.connect(Some(REFRESH_TOKEN), json!({})).await.unwrap();
    let accounts = found.metadata["accounts"].as_array().unwrap();
    let ids: Vec<_> = accounts.iter().map(|a| a["id"].as_str().unwrap()).collect();
    assert_eq!(ids, ["1110000001", "2220000001", "2220000004"]);
    assert!(
        accounts[0].get("via_manager").is_none_or(Value::is_null),
        "{:?}",
        accounts[0]
    );
    assert_eq!(accounts[1]["via_manager"], "9990000001");
}

#[tokio::test]
async fn an_unreadable_account_is_skipped_and_the_rest_are_listed() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_accessible(200, "accessible_two").await;
    rig.mount_search(
        "1110000001",
        None,
        "FROM customer",
        403,
        "error_permission_denied",
    )
    .await;
    rig.mount_search(
        "1110000002",
        None,
        "FROM customer",
        200,
        "customer_1110000002",
    )
    .await;
    let found = rig.connect(Some(REFRESH_TOKEN), json!({})).await.unwrap();
    let accounts = found.metadata["accounts"].as_array().unwrap();
    assert_eq!(accounts.len(), 1);
    assert_eq!(accounts[0]["id"], "1110000002");
}

#[tokio::test]
async fn a_token_with_no_accounts_is_refused() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_accessible(200, "accessible_none").await;
    let err = rig
        .connect(Some(REFRESH_TOKEN), json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(&err, ConnectorError::Permanent { code, .. } if code == "no_accounts"),
        "{err:?}"
    );
}

#[tokio::test]
async fn throttling_while_connecting_is_a_rate_limit() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_accessible(429, "error_quota_short").await;
    let err = rig
        .connect(Some(REFRESH_TOKEN), json!({}))
        .await
        .unwrap_err();
    assert!(
        matches!(err, ConnectorError::RateLimited { retry_after } if retry_after.as_secs() == 30),
        "{err:?}"
    );
}

#[tokio::test]
async fn rediscover_is_active_with_fresh_accounts_or_an_invalid_grant() {
    let rig = Rig::new().await;
    mount_direct(&rig).await;
    let r = rig
        .connector
        .connect()
        .rediscover(&rig.ctx(json!({})))
        .await
        .unwrap();
    assert_eq!(r.status, Status::Active);
    assert_eq!(r.metadata["accounts"].as_array().unwrap().len(), 2);

    let rig = Rig::new().await;
    rig.mount_token(400, "token_invalid_grant").await;
    let err = rig
        .connector
        .connect()
        .rediscover(&rig.ctx(json!({})))
        .await
        .unwrap_err();
    assert!(matches!(err, ConnectorError::InvalidGrant(_)));
}

#[tokio::test]
async fn the_connector_and_its_context_never_print_a_secret() {
    let rig = Rig::new().await;
    let ctx = rig.ctx(json!({}));
    let printed = format!(
        "{:?} {:?} {:?}",
        rig.connector,
        ctx,
        wrapt_integrations_api::sdk::ConnectInput {
            config: serde_json::Map::new(),
            secrets: std::collections::BTreeMap::from([(
                "ads_refresh_token".to_owned(),
                secrecy::SecretString::from(REFRESH_TOKEN)
            )]),
        }
    );
    assert!(!printed.contains(REFRESH_TOKEN) && !printed.contains(CLIENT_SECRET));
}

/// A token source whose stored secret can be replaced while a call is in flight.
struct Swappable(std::sync::Mutex<String>);

#[async_trait::async_trait]
impl wrapt_integrations_api::sdk::TokenSource for Swappable {
    async fn access_token(&self) -> Result<secrecy::SecretString, ConnectorError> {
        Ok(secrecy::SecretString::from(self.0.lock().unwrap().clone()))
    }

    async fn rejected(&self, _used: &secrecy::SecretString) {}
}

#[tokio::test]
async fn an_old_invalid_grant_that_lands_after_a_reconnect_does_not_kill_the_new_token() {
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, ResponseTemplate};
    let rig = Rig::new().await;
    // The exchange with the old refresh token is slow and ends in invalid_grant; the new token
    // works at once.
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=old-rt"))
        .respond_with(
            ResponseTemplate::new(400)
                .set_body_raw(fixture("token_invalid_grant"), "application/json")
                .set_delay(std::time::Duration::from_millis(400)),
        )
        .mount(&rig.server)
        .await;
    Mock::given(method("POST"))
        .and(path("/token"))
        .and(body_string_contains("refresh_token=new-rt"))
        .respond_with(ResponseTemplate::new(200).set_body_raw(fixture("token"), "application/json"))
        .mount(&rig.server)
        .await;
    rig.mount_accessible(200, "accessible_manager_only").await;

    let tokens = std::sync::Arc::new(Swappable(std::sync::Mutex::new("old-rt".to_owned())));
    let swap = tokens.clone();
    let replace = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        *swap.0.lock().unwrap() = "new-rt".to_owned();
    });
    let mut reader = rig
        .client
        .reader(wrapt_integrations_google_ads::client::Via {
            base: &rig.base,
            gate: &*rig.gate,
            tokens: &*tokens,
            now: support::now(),
            gate_key: "google_ads:test",
            login_customer_id: None,
        });
    let ids = reader.list_accessible_customers().await;
    replace.await.unwrap();
    assert_eq!(
        ids,
        Ok(vec!["9990000001".to_owned()]),
        "the stale invalid_grant is not the new token's verdict"
    );
}
