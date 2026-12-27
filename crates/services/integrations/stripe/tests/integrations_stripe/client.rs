//! The client against a mock server (DT7a D2, D3, D6, D7, D8): headers, bytes, errors, retries,
//! idempotency, redirects and error hygiene.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::common;

use std::sync::Arc;
use std::time::Duration;

use common::MemGate;
use secrecy::SecretString;
use wiremock::matchers::{header, header_exists, method, path, query_param};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};
use wrapt_core::time::{Clock, ManualClock, SystemClock, Timestamp};
use wrapt_integrations_api::sdk::{CallGate, CallOutcome, ConnectorError};
use wrapt_integrations_stripe::{
    ClientMetrics, IdempotencyKey, Limiter, RateProfile, RetryPolicy, StripeClient,
    StripeClientConfig, StripeError,
};

const KEY: &str = "sk_test_dt7a_fake_key_0001";
const EMAIL: &str = "jane.roe@acme.example";
const HOLDER: &str = "Jane Q. Roe";
const NOW: &str = "2026-10-27T12:30:00Z";

struct Rig {
    server: MockServer,
    client: StripeClient,
    metrics: Arc<ClientMetrics>,
    gate: Arc<MemGate>,
    clock: Arc<ManualClock>,
}

fn config(base: &str) -> StripeClientConfig {
    let mut c = StripeClientConfig::new(SecretString::from(KEY.to_owned()), "stripe:acme");
    c.base_url = base.parse().unwrap();
    c.retry = RetryPolicy {
        max_retries: 3,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(5),
    };
    c
}

async fn rig_with(edit: impl FnOnce(&mut StripeClientConfig)) -> Rig {
    let server = MockServer::start().await;
    let mut cfg = config(&server.uri());
    edit(&mut cfg);
    let wall: Arc<dyn Clock> = Arc::new(SystemClock);
    let gate = MemGate::new(wall.clone());
    let limiter = Arc::new(Limiter::new(
        gate.clone() as Arc<dyn CallGate>,
        wall,
        cfg.gate_key.clone(),
        cfg.profile,
        cfg.max_wait,
    ));
    let clock = Arc::new(ManualClock::new(NOW.parse::<Timestamp>().unwrap()));
    let metrics = Arc::new(ClientMetrics::default());
    let client = StripeClient::new(cfg, limiter, clock.clone(), metrics.clone())
        .unwrap()
        .with_jitter_seed(7);
    Rig {
        server,
        client,
        metrics,
        gate,
        clock,
    }
}

async fn rig() -> Rig {
    rig_with(|_| {}).await
}

fn customer_body() -> &'static str {
    r#"{"id":"cus_DT7aFixture0001","object":"customer"}"#
}

async fn requests(server: &MockServer) -> Vec<Request> {
    server.received_requests().await.unwrap()
}

fn error_body(message: &str) -> serde_json::Value {
    serde_json::json!({"error": {
        "type": "invalid_request_error",
        "code": "resource_missing",
        "param": "customer",
        "message": message,
    }})
}

// ---------------------------------------------------------------------------------------------
// Headers and bytes

#[tokio::test]
async fn every_request_carries_the_documented_headers() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .and(path("/v1/customers/cus_1"))
        .and(header("stripe-version", "2024-11-20.acacia"))
        .and(header("authorization", format!("Bearer {KEY}").as_str()))
        .and(header("user-agent", "wrapt-integrations"))
        .and(header("accept", "application/json"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    rig.client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .unwrap()
        .unwrap();
    let sent = requests(&rig.server).await;
    assert_eq!(sent.len(), 1);
    assert!(sent[0].headers.get("idempotency-key").is_none());
}

#[tokio::test]
async fn the_api_version_can_be_overridden_per_source() {
    let rig = rig_with(|c| c.api_version = "2025-01-27.acacia".to_owned()).await;
    Mock::given(method("GET"))
        .and(header("stripe-version", "2025-01-27.acacia"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    let fetched = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched.api_version, "2025-01-27.acacia");
}

#[tokio::test]
async fn retrieve_returns_the_body_exactly_as_received() {
    let rig = rig().await;
    let body = " \n{\"zeta\": 1,\n \"id\" :\"cus_DT7aFixture0001\",\t\"object\":\"customer\" ,\"a\":[1, 2]}\r\n \n";
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Request-Id", "req_DT7aTest0001")
                .set_body_raw(body.as_bytes().to_vec(), "application/json"),
        )
        .mount(&rig.server)
        .await;
    let fetched = rig
        .client
        .retrieve("/v1/customers/cus_DT7aFixture0001", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched.value.bytes().as_ref(), body.as_bytes());
    assert_eq!(fetched.value.get(), body);
    assert_eq!(fetched.value.id(), Some("cus_DT7aFixture0001"));
    assert_eq!(fetched.value.object(), Some("customer"));
    assert_eq!(fetched.fetched_at, rig.clock.now());
    assert_eq!(fetched.request_id.as_deref(), Some("req_DT7aTest0001"));
    assert_eq!(fetched.api_version, "2024-11-20.acacia");
    assert!(!fetched.replayed);
}

#[tokio::test]
async fn the_served_version_is_the_response_header_when_stripe_sends_one() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .and(path("/v1/customers/cus_1"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Stripe-Version", "2024-11-20.acacia")
                .set_body_string(customer_body()),
        )
        .mount(&rig.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/customers/cus_2"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    let with = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(with.served_version.as_deref(), Some("2024-11-20.acacia"));
    let without = rig
        .client
        .retrieve("/v1/customers/cus_2", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(without.served_version, None);
}

#[tokio::test]
async fn fetched_at_is_read_from_the_injected_clock() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    rig.clock
        .set("2026-11-01T00:00:00Z".parse::<Timestamp>().unwrap());
    let fetched = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fetched.fetched_at.to_string(), "2026-11-01T00:00:00Z");
}

#[tokio::test]
async fn a_missing_resource_is_none() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(404).set_body_json(error_body("No such customer")))
        .mount(&rig.server)
        .await;
    let found = rig
        .client
        .retrieve("/v1/customers/cus_missing", &[])
        .await
        .unwrap();
    assert!(found.is_none());
    assert_eq!(requests(&rig.server).await.len(), 1);
    assert_eq!(rig.gate.outcomes(), vec![CallOutcome::Ok]);
}

#[tokio::test]
async fn expand_goes_out_as_expand_brackets() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .and(path("/v1/prices/price_1"))
        .and(query_param("expand[]", "tiers"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    rig.client
        .retrieve("/v1/prices/price_1", &["tiers"])
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn a_base_url_with_a_path_prefix_is_kept() {
    let server = MockServer::start().await;
    let mut cfg = config(&format!("{}/proxy/", server.uri()));
    cfg.retry.max_retries = 0;
    let wall: Arc<dyn Clock> = Arc::new(SystemClock);
    let limiter = Arc::new(Limiter::new(
        MemGate::new(wall.clone()) as Arc<dyn CallGate>,
        wall.clone(),
        "stripe:acme",
        RateProfile::Backfill,
        Duration::from_secs(5),
    ));
    let client = StripeClient::new(cfg, limiter, wall, Arc::new(ClientMetrics::default())).unwrap();
    Mock::given(method("GET"))
        .and(path("/proxy/v1/customers/cus_1"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&server)
        .await;
    client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn bad_paths_and_configs_are_refused_before_anything_is_sent() {
    let rig = rig().await;
    for bad in [
        "v1/customers",
        "/v2/customers",
        "/customers",
        "/v1/customers?limit=1",
        "/v1/customers#x",
        "/v1/../account",
        "/v1/a b",
        "",
    ] {
        let error = rig.client.retrieve(bad, &[]).await.expect_err(bad);
        assert!(
            matches!(error, StripeError::InvalidRequest(_)),
            "{bad}: {error:?}"
        );
    }
    assert!(requests(&rig.server).await.is_empty());
    assert!(rig.gate.admissions().is_empty());

    let wall: Arc<dyn Clock> = Arc::new(SystemClock);
    let limiter = Arc::new(Limiter::new(
        MemGate::new(wall.clone()) as Arc<dyn CallGate>,
        wall.clone(),
        "stripe:acme",
        RateProfile::Backfill,
        Duration::from_secs(5),
    ));
    let mut cfg = config("http://api.stripe.example");
    cfg.retry.max_retries = 0;
    let refused = StripeClient::new(cfg, limiter, wall, Arc::new(ClientMetrics::default()));
    assert!(matches!(refused, Err(StripeError::InvalidRequest(_))));
}

// ---------------------------------------------------------------------------------------------
// Error mapping

async fn mount_status(rig: &Rig, status: u16, extra: Option<(&str, &str)>) {
    let mut template = ResponseTemplate::new(status)
        .insert_header("Request-Id", "req_DT7aTest0002")
        .set_body_json(error_body("No such customer: 'x'"));
    if let Some((k, v)) = extra {
        template = template.insert_header(k, v);
    }
    Mock::given(method("GET"))
        .respond_with(template)
        .mount(&rig.server)
        .await;
}

#[tokio::test]
async fn statuses_map_to_the_d6_errors() {
    for (status, check) in [
        (400_u16, "invalid"),
        (401, "unauthorized"),
        (402, "invalid"),
        (403, "forbidden"),
        (409, "transient"),
        (429, "rate_limited"),
        (500, "transient"),
    ] {
        let rig = rig_with(|c| c.retry.max_retries = 0).await;
        mount_status(&rig, status, None).await;
        let error = rig
            .client
            .retrieve("/v1/customers/cus_1", &[])
            .await
            .err()
            .unwrap_or_else(|| panic!("{status} should fail"));
        let ok = match check {
            "invalid" => {
                matches!(&error, StripeError::InvalidRequest(d) if d.status == Some(status))
            }
            "unauthorized" => matches!(error, StripeError::Unauthorized(_)),
            "forbidden" => matches!(error, StripeError::Forbidden(_)),
            "transient" => {
                matches!(&error, StripeError::Transient(k) if *k == format!("http_{status}"))
            }
            _ => matches!(error, StripeError::RateLimited { .. }),
        };
        assert!(ok, "{status}: {error:?}");
        assert_eq!(requests(&rig.server).await.len(), 1, "{status}");
    }
}

#[tokio::test]
async fn a_404_outside_retrieve_is_not_found() {
    let rig = rig().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(404).set_body_json(error_body("No such thing")))
        .mount(&rig.server)
        .await;
    let error = rig
        .client
        .post_form("/v1/customers/cus_x", &[], &IdempotencyKey::generate())
        .await
        .err()
        .unwrap();
    assert!(
        matches!(error, StripeError::NotFound(d) if d.code.as_deref() == Some("resource_missing"))
    );
}

#[tokio::test]
async fn gate_outcomes_follow_the_statuses() {
    let rig = rig_with(|c| c.retry.max_retries = 0).await;
    Mock::given(method("GET"))
        .and(path("/v1/ok"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/bad"))
        .respond_with(ResponseTemplate::new(400).set_body_json(error_body("x")))
        .mount(&rig.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/down"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&rig.server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/slow"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "2"))
        .mount(&rig.server)
        .await;
    for p in ["/v1/ok", "/v1/bad", "/v1/down", "/v1/slow"] {
        let _ = rig.client.retrieve(p, &[]).await;
    }
    assert_eq!(
        rig.gate.outcomes(),
        vec![
            CallOutcome::Ok,
            CallOutcome::Ok,
            CallOutcome::Failure,
            CallOutcome::RateLimited {
                retry_after: Duration::from_secs(2)
            }
        ]
    );
    let snap = rig.metrics.snapshot();
    assert_eq!(snap.requests.get("2xx"), Some(&1));
    assert_eq!(snap.requests.get("4xx"), Some(&2));
    assert_eq!(snap.requests.get("5xx"), Some(&1));
}

#[tokio::test]
async fn a_dead_server_is_a_transient_connect_error() {
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let rig = rig_with(|c| c.base_url = format!("http://127.0.0.1:{port}").parse().unwrap()).await;
    let error = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&error, StripeError::Transient(k) if k == "connect"),
        "{error:?}"
    );
    assert!(!error.to_string().contains(&port.to_string()));
    assert_eq!(rig.gate.outcomes().len(), 4);
    assert!(
        rig.gate
            .outcomes()
            .iter()
            .all(|o| *o == CallOutcome::Failure)
    );
    assert_eq!(rig.metrics.snapshot().retries, 3);
}

#[tokio::test]
async fn an_open_breaker_sends_nothing() {
    let rig = rig().await;
    let until: Timestamp = "2026-10-27T12:35:00Z".parse().unwrap();
    rig.gate.always(ConnectorError::Unavailable { until });
    let error = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .err()
        .unwrap();
    assert_eq!(
        error,
        StripeError::Gate(ConnectorError::Unavailable { until })
    );
    assert!(requests(&rig.server).await.is_empty());
}

#[tokio::test]
async fn a_2xx_body_that_is_not_an_object_is_a_bad_response() {
    let rig = rig().await;
    for body in ["[1]", "\"x\"", "", "{\"id\":", "null"] {
        Mock::given(method("GET"))
            .and(path(format!("/v1/odd/{}", body.len())))
            .respond_with(ResponseTemplate::new(200).set_body_string(body))
            .mount(&rig.server)
            .await;
        let error = rig
            .client
            .retrieve(&format!("/v1/odd/{}", body.len()), &[])
            .await
            .expect_err(body);
        assert!(
            matches!(error, StripeError::BadResponse(_)),
            "{body}: {error:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Retries

#[tokio::test]
async fn a_5xx_is_retried_until_it_works() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .up_to_n_times(2)
        .expect(2)
        .mount(&rig.server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    rig.client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(requests(&rig.server).await.len(), 3);
    assert_eq!(rig.metrics.snapshot().retries, 2);
    assert_eq!(
        rig.gate.outcomes(),
        vec![CallOutcome::Failure, CallOutcome::Failure, CallOutcome::Ok]
    );
}

#[tokio::test]
async fn retries_stop_at_max_retries() {
    let rig = rig_with(|c| c.retry.max_retries = 2).await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(502))
        .mount(&rig.server)
        .await;
    let error = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .err()
        .unwrap();
    assert_eq!(error, StripeError::Transient("http_502".to_owned()));
    assert_eq!(requests(&rig.server).await.len(), 3);
}

#[tokio::test]
async fn should_retry_true_overrides_the_status() {
    let rig = rig_with(|c| c.retry.max_retries = 2).await;
    mount_status(&rig, 400, Some(("Stripe-Should-Retry", "true"))).await;
    let error = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .err()
        .unwrap();
    assert!(matches!(error, StripeError::InvalidRequest(_)));
    assert_eq!(requests(&rig.server).await.len(), 3);
}

#[tokio::test]
async fn should_retry_false_stops_a_5xx() {
    let rig = rig().await;
    mount_status(&rig, 500, Some(("Stripe-Should-Retry", "false"))).await;
    let error = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .err()
        .unwrap();
    assert!(matches!(error, StripeError::Transient(_)));
    assert_eq!(requests(&rig.server).await.len(), 1);
}

#[tokio::test]
async fn client_errors_are_never_retried_without_the_header() {
    for status in [400_u16, 401, 402, 403] {
        let rig = rig().await;
        mount_status(&rig, status, None).await;
        let _ = rig.client.retrieve("/v1/customers/cus_1", &[]).await;
        assert_eq!(requests(&rig.server).await.len(), 1, "{status}");
    }
}

#[tokio::test]
async fn a_409_is_retried() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(409))
        .up_to_n_times(1)
        .mount(&rig.server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    rig.client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(requests(&rig.server).await.len(), 2);
}

#[tokio::test]
async fn a_429_waits_for_retry_after_and_records_the_reason() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "1")
                .insert_header("Stripe-Rate-Limited-Reason", "global-rate"),
        )
        .up_to_n_times(1)
        .mount(&rig.server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    let started = std::time::Instant::now();
    rig.client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .unwrap()
        .unwrap();
    assert!(started.elapsed() >= Duration::from_secs(1));
    assert_eq!(requests(&rig.server).await.len(), 2);
    let snap = rig.metrics.snapshot();
    assert_eq!(snap.rate_limited.get("global-rate"), Some(&1));
    assert_eq!(snap.retries, 1);
    assert_eq!(
        rig.gate.outcomes(),
        vec![
            CallOutcome::RateLimited {
                retry_after: Duration::from_secs(1)
            },
            CallOutcome::Ok
        ]
    );
}

#[tokio::test]
async fn an_exhausted_429_reports_retry_after_and_reason() {
    let rig = rig_with(|c| c.retry.max_retries = 0).await;
    Mock::given(method("GET"))
        .respond_with(
            ResponseTemplate::new(429)
                .insert_header("Retry-After", "3")
                .insert_header("Stripe-Rate-Limited-Reason", "Not A Reason!"),
        )
        .mount(&rig.server)
        .await;
    let error = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&error, StripeError::RateLimited { retry_after, reason: None, .. } if *retry_after == Duration::from_secs(3)),
        "{error:?}"
    );
    assert_eq!(rig.metrics.snapshot().rate_limited.get("unknown"), Some(&1));
    assert_eq!(
        ConnectorError::from(error),
        ConnectorError::RateLimited {
            retry_after: Duration::from_secs(3)
        }
    );
}

#[tokio::test]
async fn a_wait_beyond_max_wait_is_not_slept() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "120"))
        .mount(&rig.server)
        .await;
    let error = tokio::time::timeout(
        Duration::from_secs(4),
        rig.client.retrieve("/v1/customers/cus_1", &[]),
    )
    .await
    .expect("must return at once, not sleep for 120 s")
    .err()
    .unwrap();
    assert!(
        matches!(error, StripeError::RateLimited { retry_after, .. } if retry_after == Duration::from_secs(120))
    );
    assert_eq!(requests(&rig.server).await.len(), 1);
}

#[tokio::test]
async fn a_backoff_beyond_max_wait_returns_the_error_at_once() {
    let rig = rig_with(|c| {
        c.max_wait = Duration::ZERO;
        c.retry.base_delay = Duration::from_secs(1);
        c.retry.max_delay = Duration::from_secs(8);
    })
    .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(503))
        .mount(&rig.server)
        .await;
    let error = tokio::time::timeout(
        Duration::from_secs(4),
        rig.client.retrieve("/v1/customers/cus_1", &[]),
    )
    .await
    .expect("no sleep")
    .err()
    .unwrap();
    assert_eq!(error, StripeError::Transient("http_503".to_owned()));
    assert_eq!(requests(&rig.server).await.len(), 1);
}

// ---------------------------------------------------------------------------------------------
// POST and idempotency

#[tokio::test]
async fn post_sends_one_idempotency_key_on_every_retry_and_a_form_body() {
    let rig = rig().await;
    Mock::given(method("POST"))
        .and(path("/v1/customers"))
        .respond_with(ResponseTemplate::new(500))
        .up_to_n_times(2)
        .mount(&rig.server)
        .await;
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .insert_header("Idempotent-Replayed", "true")
                .set_body_string(customer_body()),
        )
        .mount(&rig.server)
        .await;
    let key = IdempotencyKey::new("dt7a-test-0001").unwrap();
    let form = vec![
        ("email".to_owned(), EMAIL.to_owned()),
        ("metadata[order]".to_owned(), "7 a&b".to_owned()),
    ];
    let fetched = rig
        .client
        .post_form("/v1/customers", &form, &key)
        .await
        .unwrap();
    assert!(fetched.replayed);
    assert_eq!(fetched.value.id(), Some("cus_DT7aFixture0001"));
    let sent = requests(&rig.server).await;
    assert_eq!(sent.len(), 3);
    for r in &sent {
        assert_eq!(r.headers.get("idempotency-key").unwrap(), "dt7a-test-0001");
        assert_eq!(
            r.headers.get("content-type").unwrap(),
            "application/x-www-form-urlencoded"
        );
        assert_eq!(
            std::str::from_utf8(&r.body).unwrap(),
            "email=jane.roe%40acme.example&metadata%5Border%5D=7+a%26b"
        );
    }
}

#[tokio::test]
async fn a_first_post_is_not_marked_replayed() {
    let rig = rig().await;
    Mock::given(method("POST"))
        .and(header_exists("idempotency-key"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    let fetched = rig
        .client
        .post_form("/v1/customers", &[], &IdempotencyKey::generate())
        .await
        .unwrap();
    assert!(!fetched.replayed);
}

#[test]
fn idempotency_keys_are_checked() {
    let a = IdempotencyKey::generate();
    let b = IdempotencyKey::generate();
    assert_ne!(a.as_str(), b.as_str());
    assert_eq!(a.as_str().len(), 36);
    assert_eq!(a.as_str().as_bytes()[14], b'7', "UUIDv7: {}", a.as_str());
    assert!(IdempotencyKey::new("x").is_ok());
    assert!(IdempotencyKey::new(&"k".repeat(255)).is_ok());
    for bad in [
        String::new(),
        "k".repeat(256),
        "line\nbreak".to_owned(),
        "é".to_owned(),
    ] {
        assert!(
            matches!(
                IdempotencyKey::new(&bad),
                Err(StripeError::InvalidRequest(_))
            ),
            "{bad:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Redirects and hygiene

#[tokio::test]
async fn redirects_are_not_followed() {
    let rig = rig().await;
    Mock::given(method("GET"))
        .and(path("/v1/customers/cus_1"))
        .respond_with(ResponseTemplate::new(302).insert_header("Location", "/v1/elsewhere"))
        .mount(&rig.server)
        .await;
    Mock::given(path("/v1/elsewhere"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&rig.server)
        .await;
    let error = rig
        .client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&error, StripeError::InvalidRequest(d) if d.status == Some(302)),
        "{error:?}"
    );
    let sent = requests(&rig.server).await;
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].url.path(), "/v1/customers/cus_1");
}

fn all_texts(error: &StripeError) -> Vec<String> {
    let converted = ConnectorError::from(error.clone());
    vec![
        error.to_string(),
        format!("{error:?}"),
        converted.to_string(),
        format!("{converted:?}"),
    ]
}

#[tokio::test]
async fn errors_hold_no_message_text_personal_data_or_keys() {
    let message = format!(
        "No such customer: '{EMAIL}'. Card holder {HOLDER} was declined. Key {KEY} is invalid."
    );
    for status in [400_u16, 401, 402, 403, 404, 409, 429, 500] {
        for hostile in [false, true] {
            let rig = rig_with(|c| c.retry.max_retries = 0).await;
            let error_obj = if hostile {
                serde_json::json!({"error": {
                    "type": "Card Error", "code": EMAIL, "decline_code": HOLDER,
                    "param": format!("email={EMAIL}"), "message": message,
                }})
            } else {
                serde_json::json!({"error": {
                    "type": "card_error", "code": "card_declined",
                    "decline_code": "generic_decline", "param": "source",
                    "message": message,
                }})
            };
            let request_id = if hostile {
                format!("req_{EMAIL}")
            } else {
                "req_DT7aTest0003".to_owned()
            };
            Mock::given(method("POST"))
                .respond_with(
                    ResponseTemplate::new(status)
                        .insert_header("Request-Id", request_id.as_str())
                        .insert_header("Stripe-Rate-Limited-Reason", EMAIL)
                        .set_body_json(error_obj),
                )
                .mount(&rig.server)
                .await;
            let error = rig
                .client
                .post_form("/v1/customers", &[], &IdempotencyKey::generate())
                .await
                .err()
                .unwrap();
            for text in all_texts(&error) {
                for forbidden in [
                    EMAIL,
                    HOLDER,
                    KEY,
                    "sk_test",
                    "No such customer",
                    "was declined",
                    "jane",
                ] {
                    assert!(
                        !text.contains(forbidden),
                        "{forbidden:?} leaked at {status} (hostile {hostile}): {text}"
                    );
                }
            }
            if !hostile && status == 402 {
                let text = error.to_string();
                for kept in [
                    "status 402",
                    "type card_error",
                    "code card_declined",
                    "decline_code generic_decline",
                    "param source",
                    "request req_DT7aTest0003",
                ] {
                    assert!(text.contains(kept), "{kept}: {text}");
                }
            }
            if let (
                true,
                StripeError::InvalidRequest(d)
                | StripeError::Unauthorized(d)
                | StripeError::Forbidden(d)
                | StripeError::NotFound(d),
            ) = (hostile, &error)
            {
                assert_eq!(
                    (&d.code, &d.error_type, &d.param, &d.request_id),
                    (&None, &None, &None, &None)
                );
            }
        }
    }
}

#[tokio::test]
async fn the_key_is_never_in_the_client_debug_output() {
    let rig = rig().await;
    let shown = format!("{:?}", rig.client);
    assert!(
        !shown.contains(KEY) && !shown.contains("sk_test"),
        "{shown}"
    );
}

// ---------------------------------------------------------------------------------------------
// One wait budget per call

/// A client whose limiter runs on a real-time clock that starts on a second boundary, so the
/// gate waits below are not shortened by the wall clock's position in its second.
fn budget_rig(server: &MockServer, max_wait: Duration) -> (StripeClient, Arc<MemGate>) {
    let mut cfg = config(&server.uri());
    cfg.max_wait = max_wait;
    cfg.retry.max_retries = 3;
    let clock: Arc<dyn Clock> = Arc::new(wrapt_integrations_stripe::fake::TokioClock::new(
        "2026-10-27T12:00:00Z".parse::<Timestamp>().unwrap(),
    ));
    let gate = MemGate::new(clock.clone());
    let limiter = Arc::new(Limiter::new(
        gate.clone() as Arc<dyn CallGate>,
        clock.clone(),
        cfg.gate_key.clone(),
        cfg.profile,
        cfg.max_wait,
    ));
    let client = StripeClient::new(cfg, limiter, clock, Arc::new(ClientMetrics::default()))
        .unwrap()
        .with_jitter_seed(7);
    (client, gate)
}

fn gate_waits(gate: &MemGate, n: usize, each: Duration) {
    for _ in 0..n {
        gate.force(Err(ConnectorError::RateLimited { retry_after: each }));
    }
}

#[tokio::test]
async fn gate_waits_and_a_retry_after_share_max_wait() {
    let server = MockServer::start().await;
    let (client, gate) = budget_rig(&server, Duration::from_secs(2));
    // 0.9 s of gate waiting, then a 429 that asks for 2 s: 2.9 s is more than max_wait = 2 s.
    // One gate wait only: a gate wait is capped at the next second of the clock, so two waits
    // would be cut short and leave the sum on the budget's edge (CI saw 1.0 s + 1 s = 2 s).
    gate_waits(&gate, 1, Duration::from_millis(900));
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "2"))
        .mount(&server)
        .await;
    let started = std::time::Instant::now();
    let error = client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .err()
        .unwrap();
    assert!(
        matches!(&error, StripeError::RateLimited { retry_after, .. } if *retry_after == Duration::from_secs(2)),
        "{error:?}"
    );
    assert_eq!(requests(&server).await.len(), 1);
    assert!(
        started.elapsed() < Duration::from_millis(1900),
        "slept the Retry-After"
    );
}

#[tokio::test]
async fn a_retry_that_fits_the_rest_of_the_budget_still_happens() {
    let server = MockServer::start().await;
    let (client, gate) = budget_rig(&server, Duration::from_secs(3));
    gate_waits(&gate, 1, Duration::from_millis(400));
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(429).insert_header("Retry-After", "1"))
        .up_to_n_times(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string(customer_body()))
        .mount(&server)
        .await;
    client
        .retrieve("/v1/customers/cus_1", &[])
        .await
        .unwrap()
        .unwrap();
    assert_eq!(requests(&server).await.len(), 2);
}
