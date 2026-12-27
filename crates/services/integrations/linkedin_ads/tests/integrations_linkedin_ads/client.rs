//! The client: headers, GET only, the 401 rule, error classification, and that no response body
//! or token ever reaches an error.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::json;
use support::{Gate, Key, Refreshing, Rig, TOKEN, now};
use url::Url;
use wiremock::matchers::{method, path};
use wiremock::{Mock, ResponseTemplate};
use wrapt_integrations_api::sdk::{CallOutcome, ConnectorError, TokenSource};
use wrapt_integrations_linkedin_ads::api::{
    ApiError, Client, LINKEDIN_VERSION, Query, Via, rest_url,
};
use wrapt_integrations_linkedin_ads::config::LinkedinSettings;

struct Setup {
    rig: Rig,
    client: Client,
    base: Url,
}

async fn setup() -> Setup {
    let rig = Rig::new().await;
    let base = Url::parse(&rig.server.uri()).unwrap();
    Setup {
        rig,
        client: Client::new().unwrap(),
        base,
    }
}

async fn get_with(
    s: &Setup,
    tokens: &dyn TokenSource,
    p: &str,
) -> Result<serde_json::Value, ApiError> {
    let via = Via {
        base: &s.base,
        gate: &*s.rig.gate,
        tokens,
        now: now(),
        gate_key: "k",
    };
    let url = rest_url(&s.base, &[p], &Query::new().raw("q", "search"));
    s.client.reader(via).get(url).await
}

async fn get(s: &Setup, p: &str) -> Result<serde_json::Value, ApiError> {
    get_with(s, &Key(TOKEN.to_owned()), p).await
}

#[tokio::test]
async fn every_request_is_a_get_with_the_version_headers_and_the_bearer() {
    let s = setup().await;
    s.rig
        .mount("/rest/adAccounts", &[], 200, "adaccounts_one")
        .await;
    get(&s, "adAccounts").await.unwrap();
    let calls = s.rig.calls().await;
    assert_eq!(calls.len(), 1);
    let r = &calls[0];
    assert_eq!(r.method, wiremock::http::Method::GET);
    let h = |name: &str| r.headers.get(name).unwrap().to_str().unwrap().to_owned();
    assert_eq!(h("linkedin-version"), LINKEDIN_VERSION);
    assert_eq!(h("linkedin-version"), "202611");
    assert_eq!(h("x-restli-protocol-version"), "2.0.0");
    assert_eq!(h("authorization"), format!("Bearer {TOKEN}"));
    assert!(
        !r.url.as_str().contains(TOKEN),
        "the token never travels in the URL"
    );
    let admitted = s.rig.gate.admitted.lock().unwrap().clone();
    assert_eq!(admitted, vec![("k".to_owned(), 60)]);
    assert!(matches!(
        s.rig.gate.outcomes.lock().unwrap().as_slice(),
        [CallOutcome::Ok]
    ));
}

#[tokio::test]
async fn an_empty_success_body_is_an_empty_answer() {
    let s = setup().await;
    s.rig
        .mount_body("/rest/adAccounts", &[], &[], 200, String::new(), &[])
        .await;
    assert_eq!(
        get(&s, "adAccounts").await.unwrap(),
        serde_json::Value::Null
    );
}

#[tokio::test]
async fn rest_li_arguments_keep_their_structure_and_encode_their_values() {
    let base = Url::parse("https://api.linkedin.example").unwrap();
    let url = rest_url(
        &base,
        &["adAnalytics"],
        &Query::new()
            .raw(
                "dateRange",
                "(start:(year:2026,month:11,day:1),end:(year:2026,month:11,day:30))",
            )
            .raw("accounts", "List(urn%3Ali%3AsponsoredAccount%3A5100000001)")
            .encoded("pageToken", "a=b/c+d"),
    );
    assert_eq!(
        url.as_str(),
        "https://api.linkedin.example/rest/adAnalytics?dateRange=(start:(year:2026,month:11,day:1),end:(year:2026,month:11,day:30))&accounts=List(urn%3Ali%3AsponsoredAccount%3A5100000001)&pageToken=a%3Db%2Fc%2Bd"
    );
}

#[tokio::test]
async fn a_401_refreshes_once_and_retries_with_the_new_token() {
    let s = setup().await;
    let new = "AQX-fictional-second-token";
    Mock::given(method("GET"))
        .and(path("/rest/adAccounts"))
        .and(wiremock::matchers::header(
            "authorization",
            format!("Bearer {new}"),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(s.rig.body("adaccounts_one"), "application/json"),
        )
        .mount(&s.rig.server)
        .await;
    s.rig
        .mount("/rest/adAccounts", &[], 401, "error_unauthorized")
        .await;
    let tokens = Refreshing::new(&[TOKEN, new]);
    let body = get_with(&s, &*tokens, "adAccounts").await.unwrap();
    assert!(body.get("elements").is_some());
    assert_eq!(tokens.rejected_calls.load(Ordering::SeqCst), 1);
    assert_eq!(s.rig.calls().await.len(), 2, "one retry, not more");
}

#[tokio::test]
async fn a_second_401_is_a_dead_token() {
    let s = setup().await;
    s.rig
        .mount("/rest/adAccounts", &[], 401, "error_unauthorized")
        .await;
    let tokens = Refreshing::new(&[TOKEN, "AQX-fictional-second-token"]);
    assert_eq!(
        get_with(&s, &*tokens, "adAccounts").await.unwrap_err(),
        ApiError::TokenInvalid
    );
    assert_eq!(s.rig.calls().await.len(), 2);
}

#[tokio::test]
async fn a_401_with_a_token_that_did_not_change_is_not_retried() {
    let s = setup().await;
    s.rig
        .mount("/rest/adAccounts", &[], 401, "error_unauthorized")
        .await;
    assert_eq!(
        get(&s, "adAccounts").await.unwrap_err(),
        ApiError::TokenInvalid
    );
    assert_eq!(s.rig.calls().await.len(), 1);
}

// A refresh that fails for a transient reason after a 401 leaves the old token in
// place; that is not a second 401, so the failure is the transient one (the run stays requested)
// and a later retry with the refreshed token works.
#[tokio::test]
async fn a_transient_refresh_failure_after_a_401_is_not_a_dead_token() {
    let s = setup().await;
    let new = "AQX-fictional-refreshed-token";
    Mock::given(method("GET"))
        .and(path("/rest/adAccounts"))
        .and(wiremock::matchers::header(
            "authorization",
            format!("Bearer {new}"),
        ))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(s.rig.body("adaccounts_one"), "application/json"),
        )
        .mount(&s.rig.server)
        .await;
    s.rig
        .mount("/rest/adAccounts", &[], 401, "error_unauthorized")
        .await;
    let tokens = Refreshing::new(&[TOKEN, new]);
    *tokens.refresh_hiccup.lock().unwrap() =
        Some(ConnectorError::Transient("LinkedIn answered 503".into()));
    let error = get_with(&s, &*tokens, "adAccounts").await.unwrap_err();
    assert_eq!(
        error,
        ApiError::Connector(ConnectorError::Transient("LinkedIn answered 503".into()))
    );
    assert_eq!(s.rig.calls().await.len(), 1, "no second request");
    // A rate-limited refresh keeps its delay.
    *tokens.refresh_hiccup.lock().unwrap() = Some(ConnectorError::RateLimited {
        retry_after: Duration::from_secs(7),
    });
    assert_eq!(
        get_with(&s, &*tokens, "adAccounts").await.unwrap_err(),
        ApiError::Throttled(Duration::from_secs(7))
    );
    // The next attempt refreshes for real and reads.
    let body = get_with(&s, &*tokens, "adAccounts").await.unwrap();
    assert!(body.get("elements").is_some());
}

#[tokio::test]
async fn a_refused_refresh_after_a_401_is_a_dead_token() {
    let s = setup().await;
    s.rig
        .mount("/rest/adAccounts", &[], 401, "error_unauthorized")
        .await;
    let tokens = Refreshing::new(&[TOKEN, "x"]);
    *tokens.refresh_error.lock().unwrap() =
        Some(ConnectorError::InvalidGrant("token_expired".into()));
    assert_eq!(
        get_with(&s, &*tokens, "adAccounts").await.unwrap_err(),
        ApiError::TokenInvalid
    );
}

#[tokio::test]
async fn forbidden_and_missing_are_unavailable() {
    let s = setup().await;
    s.rig
        .mount("/rest/adAccounts", &[], 403, "error_forbidden")
        .await;
    assert_eq!(
        get(&s, "adAccounts").await.unwrap_err(),
        ApiError::Unavailable
    );
    s.server_reset().await;
    s.rig
        .mount("/rest/adAccounts", &[], 404, "error_forbidden")
        .await;
    assert_eq!(
        get(&s, "adAccounts").await.unwrap_err(),
        ApiError::Unavailable
    );
}

impl Setup {
    async fn server_reset(&self) {
        self.rig.server.reset().await;
    }
}

#[tokio::test]
async fn throttling_honours_retry_after_and_is_not_a_failure_for_the_breaker() {
    let s = setup().await;
    s.rig
        .mount_body(
            "/rest/adAccounts",
            &[],
            &[],
            429,
            s.rig.body("error_throttled"),
            &[("Retry-After", "120")],
        )
        .await;
    assert_eq!(
        get(&s, "adAccounts").await.unwrap_err(),
        ApiError::Throttled(Duration::from_secs(120))
    );
    assert!(matches!(
        s.rig.gate.outcomes.lock().unwrap().as_slice(),
        [CallOutcome::RateLimited { retry_after }] if *retry_after == Duration::from_secs(120)
    ));
    s.server_reset().await;
    s.rig
        .mount("/rest/adAccounts", &[], 429, "error_throttled")
        .await;
    assert_eq!(
        get(&s, "adAccounts").await.unwrap_err(),
        ApiError::Throttled(Duration::from_secs(60)),
        "a default wait when LinkedIn says none"
    );
}

#[tokio::test]
async fn a_503_is_throttled_and_another_5xx_is_transient() {
    let s = setup().await;
    s.rig
        .mount("/rest/adAccounts", &[], 503, "error_throttled")
        .await;
    assert!(matches!(
        get(&s, "adAccounts").await.unwrap_err(),
        ApiError::Throttled(_)
    ));
    s.server_reset().await;
    s.rig
        .mount("/rest/adAccounts", &[], 500, "error_throttled")
        .await;
    assert!(matches!(
        get(&s, "adAccounts").await.unwrap_err(),
        ApiError::Connector(ConnectorError::Transient(_))
    ));
    assert!(matches!(
        s.rig.gate.outcomes.lock().unwrap().last(),
        Some(CallOutcome::Failure)
    ));
}

#[tokio::test]
async fn a_version_error_or_a_bad_request_is_a_schema_error() {
    let s = setup().await;
    s.rig
        .mount("/rest/adAccounts", &[], 400, "error_version")
        .await;
    let error = get(&s, "adAccounts").await.unwrap_err();
    assert!(
        matches!(&error, ApiError::Schema(m) if m.contains("version")),
        "{error:?}"
    );
    s.server_reset().await;
    s.rig
        .mount_body("/rest/adAccounts", &[], &[], 400, "{}".to_owned(), &[])
        .await;
    assert!(matches!(
        get(&s, "adAccounts").await.unwrap_err(),
        ApiError::Schema(_)
    ));
    s.server_reset().await;
    s.rig
        .mount_body("/rest/adAccounts", &[], &[], 200, "<html>".to_owned(), &[])
        .await;
    assert!(matches!(
        get(&s, "adAccounts").await.unwrap_err(),
        ApiError::Schema(_)
    ));
}

#[tokio::test]
async fn no_response_body_or_token_reaches_an_error() {
    let s = setup().await;
    let marker = "BODY-MARKER-should-never-be-copied";
    for status in [400_u16, 403, 404, 409, 429, 500, 503] {
        s.server_reset().await;
        s.rig
            .mount_body(
                "/rest/adAccounts",
                &[],
                &[],
                status,
                json!({"message": marker, "token": TOKEN}).to_string(),
                &[],
            )
            .await;
        let error = get(&s, "adAccounts").await.unwrap_err();
        let shown = format!("{error:?} {}", ConnectorError::from(error.clone()));
        assert!(!shown.contains(marker), "{status}: {shown}");
        assert!(!shown.contains(TOKEN), "{status}: {shown}");
    }
}

#[tokio::test]
async fn the_connector_refuses_a_base_url_that_is_not_https_or_loopback() {
    let rig = Rig::new().await;
    let handle = wrapt_integrations_api::ads::AdImportHandle::new();
    let settings = |base: &str, token: &str| LinkedinSettings {
        base_url: Url::parse(base).unwrap(),
        token_url: Url::parse(token).unwrap(),
        client_id: None,
        client_secret: None,
    };
    let make = |s: LinkedinSettings| {
        wrapt_integrations_linkedin_ads::LinkedinAdsConnector::new(
            s,
            handle.clone(),
            rig.clock.clone(),
        )
    };
    assert!(
        make(settings(
            "https://api.linkedin.com",
            "https://www.linkedin.com/oauth/v2/accessToken"
        ))
        .is_some()
    );
    assert!(make(settings("http://127.0.0.1:1", "http://localhost:1/t")).is_some());
    assert!(
        make(settings(
            "http://api.linkedin.com",
            "https://www.linkedin.com/t"
        ))
        .is_none()
    );
    assert!(
        make(settings(
            "https://api.linkedin.com",
            "http://www.linkedin.com/t"
        ))
        .is_none()
    );
    let _ = Arc::new(Gate::default());
}
