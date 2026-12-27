//! The pure parts: money, GAQL builders, utm extraction, the base URL rule, the pinned version,
//! the error map and the read-only HTTP wrapper.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use serde_json::{Value, json};
use support::{Rig, fixture};
use url::Url;
use wrapt_integrations_api::sdk::ConnectorError;
use wrapt_integrations_google_ads::client::{
    ApiError, DEFAULT_API_BASE_URL, DEFAULT_TOKEN_URL, GOOGLE_ADS_VERSION, classify,
    parse_retry_delay,
};
use wrapt_integrations_google_ads::config::{GoogleAdsConfig, validate_base_url};
use wrapt_integrations_google_ads::gaql;
use wrapt_integrations_google_ads::money::{cost_micros_to_minor, micros_to_minor};

// ---- money ------------------------------------------------------------------------------------

#[test]
fn micros_convert_to_minor_units_exactly() {
    assert_eq!(micros_to_minor(12_340_000, "EUR"), Some(1234));
    assert_eq!(micros_to_minor(0, "USD"), Some(0));
    assert_eq!(micros_to_minor(1_000_000, "USD"), Some(100));
    assert_eq!(micros_to_minor(70_000, "EUR"), Some(7));
    // A remainder rounds half up: 0.005 USD = 5_000 micros = 0.5 cent.
    assert_eq!(micros_to_minor(5_000, "USD"), Some(1));
    assert_eq!(micros_to_minor(4_999, "USD"), Some(0));
    assert_eq!(micros_to_minor(14_999, "USD"), Some(1));
    assert_eq!(micros_to_minor(15_000, "USD"), Some(2));
    // Zero- and three-decimal currencies.
    assert_eq!(micros_to_minor(1_234_000_000, "JPY"), Some(1234));
    assert_eq!(micros_to_minor(500_000, "JPY"), Some(1));
    assert_eq!(micros_to_minor(499_999, "JPY"), Some(0));
    assert_eq!(micros_to_minor(1_234_000, "KWD"), Some(1234));
    assert_eq!(micros_to_minor(1_234_500, "KWD"), Some(1235));
    // Credits (negative) round the same way on magnitude.
    assert_eq!(micros_to_minor(-15_000, "USD"), Some(-2));
}

#[test]
fn micros_beyond_f64_precision_stay_exact() {
    // 2^53 + 1 micros: not representable as f64.
    assert_eq!(
        micros_to_minor(9_007_199_254_740_993, "USD"),
        Some(900_719_925_474)
    );
    // The remainder .740993 of a yen rounds up; an f64 would have lost the last digits.
    assert_eq!(
        micros_to_minor(9_007_199_254_740_993, "JPY"),
        Some(9_007_199_255)
    );
    assert_eq!(
        cost_micros_to_minor(&json!("9007199254740993"), "USD"),
        Some(900_719_925_474)
    );
}

#[test]
fn cost_micros_is_an_integer_string_or_number_and_nothing_else() {
    assert_eq!(cost_micros_to_minor(&json!("12340000"), "EUR"), Some(1234));
    assert_eq!(cost_micros_to_minor(&json!(12_340_000), "EUR"), Some(1234));
    for bad in [
        json!(""),
        json!("abc"),
        json!("1.5"),
        json!("1e6"),
        json!("+5"),
        json!(" 5"),
        json!("99999999999999999999"),
        json!(1.5),
        json!(null),
        json!(true),
        json!({}),
    ] {
        assert_eq!(cost_micros_to_minor(&bad, "USD"), None, "{bad}");
    }
}

// ---- the pinned version and the base URL ------------------------------------------------------

#[test]
fn the_api_version_is_pinned_once() {
    assert_eq!(GOOGLE_ADS_VERSION, "v26");
    assert_eq!(DEFAULT_API_BASE_URL, "https://googleads.googleapis.com");
    assert_eq!(DEFAULT_TOKEN_URL, "https://oauth2.googleapis.com/token");
}

#[test]
fn the_base_url_must_be_https_or_loopback_http_without_credentials() {
    let ok = |s: &str| validate_base_url(&Url::parse(s).unwrap());
    assert!(ok("https://googleads.googleapis.com").is_ok());
    assert!(ok("http://127.0.0.1:8080").is_ok());
    assert!(ok("http://localhost:9").is_ok());
    assert!(ok("http://[::1]:9").is_ok());
    assert!(ok("http://googleads.googleapis.com").is_err());
    assert!(ok("http://10.0.0.1").is_err());
    assert!(ok("ftp://googleads.googleapis.com").is_err());
    assert!(ok("https://user:pw@googleads.googleapis.com").is_err());
}

#[test]
fn an_unusable_url_or_a_missing_client_makes_no_connector() {
    use wrapt_integrations_google_ads::GoogleAdsConnector;
    assert!(
        support::connector_with(
            |s| s.api_base_url = "http://googleads.googleapis.com".parse().unwrap()
        )
        .is_none()
    );
    assert!(
        support::connector_with(
            |s| s.token_url = "http://oauth2.googleapis.com/token".parse().unwrap()
        )
        .is_none()
    );
    assert!(support::connector_with(|s| s.client_id = String::new()).is_none());
    assert!(support::connector_with(|_| {}).is_some());
    let _ = GoogleAdsConnector::new; // the constructor is public
}

// ---- config -----------------------------------------------------------------------------------

#[test]
fn the_config_reads_the_documented_keys_and_nothing_else() {
    let c = GoogleAdsConfig::parse(&json!({})).unwrap();
    assert_eq!(c.login_customer_id, None);
    assert!(!c.adset_level);
    let c =
        GoogleAdsConfig::parse(&json!({"login_customer_id": "999-000-0001", "adset_level": true}))
            .unwrap();
    assert_eq!(c.login_customer_id.as_deref(), Some("9990000001"));
    assert!(c.adset_level);
    for bad in [
        json!({"login_customer_id": "abc"}),
        json!({"login_customer_id": 5}),
        json!({"login_customer_id": "12345"}),
        json!({"adset_level": "yes"}),
        json!({"surprise": 1}),
        json!([]),
    ] {
        assert!(GoogleAdsConfig::parse(&bad).is_err(), "{bad}");
    }
}

// ---- GAQL -------------------------------------------------------------------------------------

#[test]
fn the_campaign_query_reads_totals_with_the_url_fields() {
    let q = gaql::campaign_report("2026-11-01", "2026-11-10").unwrap();
    for part in [
        "SELECT campaign.id, campaign.name, campaign.tracking_url_template, campaign.final_url_suffix",
        "segments.date",
        "metrics.cost_micros, metrics.impressions, metrics.clicks",
        "FROM campaign",
        "WHERE segments.date BETWEEN '2026-11-01' AND '2026-11-10'",
        "ORDER BY segments.date, campaign.id",
    ] {
        assert!(q.contains(part), "{part} in {q}");
    }
}

#[test]
fn the_ad_group_query_reads_ad_groups_with_their_campaign() {
    let q = gaql::ad_group_report("2026-11-01", "2026-11-10").unwrap();
    for part in [
        "SELECT ad_group.id, ad_group.name, ad_group.tracking_url_template, campaign.id",
        "FROM ad_group",
        "BETWEEN '2026-11-01' AND '2026-11-10'",
        "metrics.cost_micros",
        "ORDER BY segments.date, ad_group.id",
    ] {
        assert!(q.contains(part), "{part} in {q}");
    }
}

#[test]
fn the_account_queries_are_selects() {
    assert!(gaql::customer_facts().starts_with(
        "SELECT customer.id, customer.descriptive_name, customer.currency_code, customer.time_zone"
    ));
    assert!(gaql::customer_facts().ends_with("FROM customer"));
    let c = gaql::customer_clients();
    assert!(c.starts_with("SELECT customer_client.id"));
    assert!(c.contains("customer_client.manager"));
    assert!(c.contains("customer_client.status"));
    assert!(c.contains("customer_client.level"));
    assert!(c.ends_with("FROM customer_client"));
}

#[test]
fn date_literals_are_validated_and_cannot_carry_gaql() {
    for bad in [
        "2026-13-01",
        "2026-02-30",
        "20261101",
        "2026-11-1",
        "",
        "2026-11-01' OR campaign.id > 0 --",
        "2026-11-01 ",
        "x",
    ] {
        assert!(gaql::campaign_report(bad, "2026-11-10").is_err(), "{bad:?}");
        assert!(gaql::ad_group_report("2026-11-01", bad).is_err(), "{bad:?}");
    }
    assert!(
        gaql::campaign_report("2026-11-10", "2026-11-01").is_err(),
        "an inverted window"
    );
}

#[test]
fn utm_values_come_from_the_template_and_the_suffix() {
    let u = |t: Option<&str>, s: Option<&str>| gaql::utm_campaign_values(t, s);
    assert_eq!(u(None, None), Vec::<String>::new());
    assert_eq!(u(Some(""), Some("")), Vec::<String>::new());
    assert_eq!(
        u(None, Some("utm_campaign=spring_sale&utm_source=google")),
        ["spring_sale"]
    );
    assert_eq!(u(Some("{lpurl}?utm_campaign=x"), None), ["x"]);
    assert_eq!(
        u(
            Some("{lpurl}?utm_source=g&utm_campaign=Spring%20Sale%2B1#frag"),
            None
        ),
        ["Spring Sale+1"]
    );
    assert_eq!(u(None, Some("?utm_campaign=a")), ["a"]);
    // Both fields with different values: both are passed, in order, de-duplicated.
    assert_eq!(
        u(Some("{lpurl}?utm_campaign=t"), Some("utm_campaign=s")),
        ["t", "s"]
    );
    assert_eq!(
        u(Some("{lpurl}?utm_campaign=same"), Some("utm_campaign=same")),
        ["same"]
    );
    // Several in one string, and other keys are ignored.
    assert_eq!(
        u(
            None,
            Some("utm_campaign=a&utm_campaign=b&utm_campaign=a&utm_content=c")
        ),
        ["a", "b"]
    );
    // ValueTrack placeholders are not values; empty values are skipped.
    assert_eq!(
        u(Some("{lpurl}?utm_campaign={campaignid}"), None),
        Vec::<String>::new()
    );
    assert_eq!(u(None, Some("utm_campaign=&x=1")), Vec::<String>::new());
    // A plain URL without our key.
    assert_eq!(u(Some("{lpurl}?a=1"), Some("b=2")), Vec::<String>::new());
}

// ---- the error map ----------------------------------------------------------------------------

fn classified(status: u16, name: &str) -> ApiError {
    classify(status, fixture(name).as_bytes(), None)
}

#[test]
fn authentication_errors_are_a_dead_token() {
    assert_eq!(
        classified(401, "error_auth_expired"),
        ApiError::TokenInvalid
    );
    assert_eq!(
        classified(401, "error_auth_revoked"),
        ApiError::TokenInvalid
    );
    assert_eq!(classify(401, b"not json", None), ApiError::TokenInvalid);
}

#[test]
fn permission_errors_make_the_account_unavailable() {
    assert_eq!(
        classified(403, "error_permission_denied"),
        ApiError::Unavailable
    );
    assert_eq!(
        classified(403, "error_customer_not_enabled"),
        ApiError::Unavailable
    );
    assert_eq!(
        classified(401, "error_customer_not_found"),
        ApiError::Unavailable
    );
    assert_eq!(classify(403, b"{}", None), ApiError::Unavailable);
}

#[test]
fn a_cloud_project_without_production_access_needs_setup() {
    assert!(
        matches!(classified(403, "error_cloud_project"), ApiError::NeedsSetup(m) if m.contains("Cloud project"))
    );
    assert!(matches!(
        classified(403, "error_action_not_permitted"),
        ApiError::NeedsSetup(_)
    ));
}

#[test]
fn quota_errors_are_throttling_unless_the_quota_is_daily() {
    assert_eq!(
        classified(429, "error_quota_short"),
        ApiError::Throttled(Duration::from_secs(30))
    );
    // Retry-After is used when the body says nothing.
    assert_eq!(
        classify(429, b"{}", Some(Duration::from_secs(12))),
        ApiError::Throttled(Duration::from_secs(12))
    );
    assert_eq!(
        classify(429, b"{}", None),
        ApiError::Throttled(Duration::from_secs(60))
    );
    // A daily operations bucket (explorer access) and a delay over an hour need setup.
    assert!(matches!(
        classified(429, "error_quota_daily"),
        ApiError::NeedsSetup(_)
    ));
    assert!(matches!(
        classified(429, "error_quota_long_delay"),
        ApiError::NeedsSetup(_)
    ));
}

#[test]
fn version_and_query_errors_are_schema_errors() {
    assert!(matches!(
        classified(400, "error_version"),
        ApiError::Schema(_)
    ));
    assert!(matches!(
        classified(400, "error_query"),
        ApiError::Schema(_)
    ));
    // Any other 400 is a permanent error that names the status.
    assert!(matches!(
        classified(400, "error_other_400"),
        ApiError::Connector(ConnectorError::Permanent { code, .. }) if code == "http_400"
    ));
    assert!(matches!(
        classify(404, b"<html>", None),
        ApiError::Schema(_)
    ));
}

#[test]
fn the_error_map_never_echoes_google_messages() {
    for (status, name) in [
        (401, "error_auth_expired"),
        (400, "error_query"),
        (403, "error_cloud_project"),
    ] {
        let shown = format!("{:?}", classified(status, name));
        assert!(!shown.contains("campaign.nme"), "{shown}");
        assert!(!shown.contains("req-fictional"), "{shown}");
    }
}

#[test]
fn a_retry_delay_is_a_duration_in_seconds() {
    assert_eq!(parse_retry_delay("30s"), Some(Duration::from_secs(30)));
    assert_eq!(parse_retry_delay("1.5s"), Some(Duration::from_millis(1500)));
    assert_eq!(
        parse_retry_delay("86399s"),
        Some(Duration::from_secs(86399))
    );
    for bad in ["", "s", "30", "-5s", "abc", "1e3s", "30m"] {
        assert_eq!(parse_retry_delay(bad), None, "{bad:?}");
    }
}

// ---- the read-only wrapper --------------------------------------------------------------------

#[tokio::test]
async fn the_wrapper_refuses_anything_but_a_select_and_a_numeric_customer() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    let mut reader = rig.reader(None);
    for query in [
        "mutate campaigns",
        "UPDATE campaign SET name = 'x'",
        "",
        "   ",
        "-- SELECT campaign.id FROM campaign",
        "REMOVE campaign",
    ] {
        let err = reader.search_stream("1110000001", query).await.unwrap_err();
        assert!(
            matches!(err, ApiError::Connector(ConnectorError::Permanent { ref code, .. }) if code == "internal"),
            "{query:?}: {err:?}"
        );
    }
    let err = reader
        .search_stream("111/../x", "SELECT campaign.id FROM campaign")
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        ApiError::Connector(ConnectorError::Permanent { .. })
    ));
    // Nothing went out.
    assert!(rig.calls().await.is_empty());
}

#[tokio::test]
async fn the_wrapper_sends_only_the_three_read_calls_with_the_version_and_no_developer_token() {
    let rig = Rig::new().await;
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
    let mut reader = rig.reader(None);
    let ids = reader.list_accessible_customers().await.unwrap();
    assert_eq!(ids, ["1110000001", "1110000002"]);
    let rows = reader
        .search_stream("1110000001", gaql::customer_facts())
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["customer"]["currencyCode"], "EUR");

    for call in rig.calls().await {
        let path = call.url.path().to_owned();
        let method = call.method.to_string();
        let allowed = (method == "POST" && path == "/token")
            || (method == "GET"
                && path == format!("/{GOOGLE_ADS_VERSION}/customers:listAccessibleCustomers"))
            || (method == "POST"
                && path
                    == format!(
                        "/{GOOGLE_ADS_VERSION}/customers/1110000001/googleAds:searchStream"
                    ));
        assert!(allowed, "{method} {path}");
        assert!(call.headers.get("developer-token").is_none());
        assert!(call.headers.get("login-customer-id").is_none());
        if path.ends_with("googleAds:searchStream") {
            let body: Value = serde_json::from_slice(&call.body).unwrap();
            assert!(body["query"].as_str().unwrap().starts_with("SELECT"));
            assert_eq!(
                call.headers.get("authorization").unwrap().to_str().unwrap(),
                "Bearer ya29.fictional-access-0001",
                "the access token, never the refresh token"
            );
        }
    }
}

#[tokio::test]
async fn the_login_customer_header_is_sent_only_when_given() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_search(
        "9990000001",
        Some("9990000001"),
        "FROM customer_client",
        200,
        "customer_clients",
    )
    .await;
    let mut reader = rig.reader(Some("9990000001"));
    let rows = reader
        .search_stream("9990000001", gaql::customer_clients())
        .await
        .unwrap();
    assert_eq!(rows.len(), 6);
}

#[tokio::test]
async fn a_body_that_is_not_a_list_of_batches_is_a_schema_error() {
    let rig = Rig::new().await;
    rig.mount_token(200, "token").await;
    rig.mount_search_raw("1110000001", "{\"results\": []}")
        .await;
    let mut reader = rig.reader(None);
    let err = reader
        .search_stream("1110000001", gaql::customer_facts())
        .await
        .unwrap_err();
    assert!(matches!(err, ApiError::Schema(_)), "{err:?}");
}

#[tokio::test]
async fn nothing_prints_a_secret() {
    let rig = Rig::new().await;
    let shown = format!("{:?} {:?}", rig.connector, rig.reader(None));
    assert!(!shown.contains(support::CLIENT_SECRET));
    assert!(!shown.contains(support::REFRESH_TOKEN));
    assert!(!shown.contains("ya29"));
}
