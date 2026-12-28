//! A11: the HTTP routes (plan DT3 D5, D6, D13; ADR-0063 status codes) against fake sinks. Time is
//! paused so the batcher's 500 ms seal runs in virtual time. Fictional data only.

#![allow(clippy::unwrap_used, clippy::expect_used, unused_must_use)]

use crate::support;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, Response, StatusCode};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256};
use support::fixtures::{ANON, consent, msg_id, page, pipeline_arc, snapshot, track, ts};
use support::sinks::{FakeSink, FakeStore};
use tower::ServiceExt;
use wrapt_analytics_api::CollectSnapshot;
use wrapt_collect::batch::Ingestor;
use wrapt_collect::clock::Clock;
use wrapt_collect::config::{BatchConfig, ScriptsConfig};
use wrapt_collect::policy::{PolicySigner, generate_keypair, verify_policy};
use wrapt_collect::sinks::Table;
use wrapt_collect::snapshot::SnapshotHandle;
use wrapt_collect::{EdgeState, HttpSettings, Readiness, ScriptFiles, edge_router};

const WRITE_KEY: &str = "hxs_example_write_key";
const BROWSER_KEY: &str = "hxk_example";
const HOST: &str = "www.shop.example";
const S_JS: &str = "/* s.js fixture */\nconsole.log('s');\n";

fn sha256_hex(text: &str) -> String {
    Sha256::digest(text.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn fixture_snapshot() -> CollectSnapshot {
    let mut snap = snapshot();
    snap.properties[0].write_key_hashes = vec![sha256_hex(WRITE_KEY)];
    snap
}

struct Options {
    trust: bool,
    queue_bytes: u64,
    ready: bool,
    signer: bool,
    snapshot: CollectSnapshot,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            trust: true,
            queue_bytes: 100_000_000,
            ready: true,
            signer: false,
            snapshot: fixture_snapshot(),
        }
    }
}

struct Rig {
    app: Router,
    sink: Arc<FakeSink>,
    store: Arc<FakeStore>,
    ingestor: Arc<Ingestor>,
    dir: PathBuf,
    public_key: String,
}

impl Drop for Rig {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.dir);
    }
}

fn write_scripts() -> (PathBuf, ScriptFiles) {
    let dir = std::env::temp_dir().join(format!("hx-ingest-http-{}", uuid::Uuid::new_v4()));
    let (scripts, flags) = (dir.join("dist"), dir.join("flags-dist"));
    std::fs::create_dir_all(&scripts).unwrap();
    std::fs::create_dir_all(&flags).unwrap();
    std::fs::write(scripts.join("s.js"), S_JS).unwrap();
    std::fs::write(scripts.join("a.js"), "/* a.js */").unwrap();
    // f.js is deliberately missing: its route answers 404.
    std::fs::write(flags.join("sx.js"), "/* sx.js fixture */").unwrap();
    std::fs::write(flags.join("x.js"), "/* x.js */").unwrap();
    let files = ScriptFiles::load(&ScriptsConfig {
        dir: scripts,
        flags_dir: flags,
    });
    (dir, files)
}

fn rig(options: Options) -> Rig {
    let sink = Arc::new(FakeSink::default());
    let store = Arc::new(FakeStore::default());
    let cfg = BatchConfig {
        queue_bytes: options.queue_bytes,
        ..BatchConfig::default()
    };
    let clock = Clock::starting_at(ts("2026-10-27T10:00:00Z"));
    // The limiters' clock stands still: how many tokens the key has depends on the requests only,
    // never on how fast the machine runs.
    let ingestor = Arc::new(Ingestor::start_with_limiter_clock(
        cfg,
        "edge-test",
        clock,
        sink.clone(),
        store.clone(),
        wrapt_collect::limits::LimiterClock::manual(),
    ));
    let readiness = Readiness::new();
    let handle = SnapshotHandle::default();
    handle.set(options.snapshot);
    if options.ready {
        readiness.set_ready();
    }
    let (seed, public_key) = generate_keypair();
    let (dir, scripts) = write_scripts();
    let state = EdgeState {
        readiness,
        snapshot: handle,
        pipeline: pipeline_arc(options.trust).clone(),
        ingestor: ingestor.clone(),
        clock,
        settings: Arc::new(HttpSettings {
            country_header: "CloudFront-Viewer-Country".into(),
            region_header: "CloudFront-Viewer-Country-Region".into(),
            trust_country_header: options.trust,
            trust_forwarded_host: false,
            way: wrapt_collect::Way::Edge,
        }),
        policy: options
            .signer
            .then(|| Arc::new(PolicySigner::from_seed(&seed, "policy-test-1").unwrap())),
        scripts: Arc::new(scripts),
    };
    Rig {
        app: edge_router(state),
        sink,
        store,
        ingestor,
        dir,
        public_key,
    }
}

struct Answer {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
    fn text(&self) -> String {
        String::from_utf8(self.body.clone()).unwrap()
    }
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(|v| v.to_str().unwrap())
    }
    fn cookies(&self) -> Vec<String> {
        self.headers
            .get_all("set-cookie")
            .iter()
            .map(|v| v.to_str().unwrap().to_owned())
            .collect()
    }
}

async fn send(app: &Router, request: Request<Body>) -> Answer {
    let response: Response<Body> = app.clone().oneshot(request).await.unwrap();
    let (parts, body) = response.into_parts();
    Answer {
        status: parts.status,
        headers: parts.headers,
        body: body.collect().await.unwrap().to_bytes().to_vec(),
    }
}

fn basic(key: &str) -> String {
    format!("Basic {}", STANDARD.encode(format!("{key}:")))
}

fn server_request(auth: Option<&str>, body: &Value) -> Request<Body> {
    let mut b = Request::post("/v1/batch").header("content-type", "application/json");
    if let Some(auth) = auth {
        b = b.header("authorization", auth);
    }
    b.body(Body::from(body.to_string())).unwrap()
}

fn server_message(n: u32) -> Value {
    json!({
        "type": "track", "event": "invoice_paid", "userId": "user-42",
        "messageId": msg_id(n), "timestamp": "2026-10-27T09:59:59Z",
        "properties": {"amount": 12}
    })
}

fn browser_body(key: &str, messages: &[Value]) -> String {
    json!({"writeKey": key, "sentAt": "2026-10-27T10:00:00Z", "batch": messages}).to_string()
}

/// A US visitor comes from New York: the policy has a stricter entry for California.
fn browser_request(path: &str, body: String, country: &str) -> Request<Body> {
    let region = if country == "US" { "NY" } else { "" };
    Request::post(path)
        .header("content-type", "text/plain")
        .header("cloudfront-viewer-country", country)
        .header("cloudfront-viewer-country-region", region)
        .header("user-agent", support::fixtures::UA)
        .header("origin", format!("https://{HOST}"))
        .body(Body::from(body))
        .unwrap()
}

async fn settle() {
    // Past the 500 ms seal; paused time advances on its own.
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
}

// ---------------------------------------------------------------------------------------------
// POST /v1/batch

#[tokio::test(start_paused = true)]
async fn a_server_batch_is_acknowledged_with_per_message_rejections_once_durable() {
    let r = rig(Options::default());
    let bad = json!({"type": "track", "userId": "user-42", "messageId": msg_id(2),
                     "timestamp": "2026-10-27T09:59:59Z"});
    let body = json!({"batch": [server_message(1), bad], "sentAt": "2026-10-27T10:00:00Z"});
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &body)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.text());
    let json = answer.json();
    assert_eq!(json["accepted"], 1);
    assert_eq!(
        json["rejected"],
        json!([{"index": 1, "messageId": msg_id(2), "reason": "missing_event"}])
    );
    // It waited for durability: the row is in ClickHouse before the answer.
    assert_eq!(r.sink.inserted_into(Table::Events).len(), 1);
    assert_eq!(r.sink.inserted_into(Table::Events)[0].rows, 1);
}

#[tokio::test(start_paused = true)]
async fn a_server_batch_with_only_rejected_messages_is_still_a_200() {
    let r = rig(Options::default());
    let body = json!({"batch": [{"type": "track", "userId": "u", "messageId": msg_id(1)}]});
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &body)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.json()["accepted"], 0);
    assert!(r.sink.inserted().is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_malformed_server_body_is_a_400() {
    let r = rig(Options::default());
    for body in ["{", "[]", r#"{"batch": 3}"#, r#"{"events": []}"#] {
        let request = Request::post("/v1/batch")
            .header("authorization", basic(WRITE_KEY))
            .body(Body::from(body))
            .unwrap();
        assert_eq!(
            send(&r.app, request).await.status,
            StatusCode::BAD_REQUEST,
            "{body}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_missing_or_wrong_write_key_is_a_401() {
    let r = rig(Options::default());
    let body = json!({"batch": [server_message(1)]});
    let browser_key_as_server = basic(BROWSER_KEY);
    for auth in [
        None,
        Some(basic("hxs_wrong").as_str()),
        Some(browser_key_as_server.as_str()),
        Some("Bearer hxs_example_write_key"),
        Some("Basic !!!"),
    ] {
        let answer = send(&r.app, server_request(auth, &body)).await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{auth:?}");
    }
    assert!(r.sink.inserted().is_empty());
    // The Segment form with the key as the username and an empty password, or without a colon.
    let bare = format!("Basic {}", STANDARD.encode(WRITE_KEY));
    assert_eq!(
        send(&r.app, server_request(Some(&bare), &body))
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test(start_paused = true)]
async fn an_oversized_server_request_is_a_413() {
    let r = rig(Options::default());
    // Over 512 KB.
    let filler = "x".repeat(600 * 1024);
    let big = json!({"batch": [], "pad": filler});
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &big)).await;
    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
    // Over 2,500 messages, under 512 KB.
    let many: Vec<Value> = (0..2_501).map(|_| json!({"type": "track"})).collect();
    let body = json!({"batch": many});
    assert!(body.to_string().len() < 512 * 1024);
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &body)).await;
    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test(start_paused = true)]
async fn an_oversized_message_is_rejected_in_the_200_body() {
    let r = rig(Options::default());
    let mut huge = server_message(1);
    huge["properties"] = json!({"blob": "x".repeat(40_000)});
    let body = json!({"batch": [huge, server_message(2)]});
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &body)).await;
    assert_eq!(answer.status, StatusCode::OK);
    assert_eq!(answer.json()["accepted"], 1);
    assert_eq!(answer.json()["rejected"][0]["reason"], "too_large");
}

#[tokio::test(start_paused = true)]
async fn back_pressure_answers_429_with_retry_after() {
    // A queue so small that one request does not fit: the batcher refuses the server request.
    let r = rig(Options {
        queue_bytes: 1024,
        ..Options::default()
    });
    let body = json!({"batch": [server_message(1), server_message(2), server_message(3)]});
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &body)).await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(answer.header("retry-after"), Some("5"));
    assert!(r.sink.inserted().is_empty());
}

#[tokio::test(start_paused = true)]
async fn the_limiter_answers_429_only_above_half_full() {
    let r = rig(Options {
        queue_bytes: 8 * 1024 * 1024,
        ..Options::default()
    });
    // The request is as large as a second's budget (the 2,000/s floor).
    let second_budget: Vec<Value> = (0..2_000).map(|n| server_message(n + 1)).collect();
    let budget = json!({"batch": second_budget});
    // Below half full nothing is limited, however often the key sends.
    for _ in 0..3 {
        let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &budget)).await;
        assert_eq!(answer.status, StatusCode::OK);
    }
    // Hold the queue above 50 % with browser rows that cannot be delivered (both sinks down:
    // they stay queued and retried, and browser rows are never refused below 100 %).
    r.sink.set_down(true);
    r.store.set_down(true);
    let filler = json!({"type": "track", "event": "fill", "anonymousId": ANON,
        "messageId": msg_id(900), "timestamp": "2026-10-27T09:59:59Z",
        "properties": {"blob": "x".repeat(30_000)},
        "context": {"page": {"url": "https://www.shop.example/", "path": "/"}}});
    let mut sent = 0;
    while r.ingestor.pressure().level() < wrapt_collect::batch::PressureLevel::Limiting {
        let messages = [filler.clone(), filler.clone()];
        let answer = send(
            &r.app,
            browser_request("/v1/e", browser_body(BROWSER_KEY, &messages), "US"),
        )
        .await;
        assert_eq!(answer.status, StatusCode::ACCEPTED);
        sent += 1;
        assert!(sent < 200, "the queue never filled");
    }
    // The first request spends the key's whole second (it is not durable: 503, not 429) ...
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &budget)).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    // ... so the next one is limited (the limiter's clock stands still, so nothing refills).
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &budget)).await;
    assert_eq!(answer.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(answer.header("retry-after").is_some());
    assert!(r.ingestor.counters().requests_rate_limited >= 1);
}

#[tokio::test(start_paused = true)]
async fn a_server_request_gets_503_with_retry_after_when_nothing_is_durable() {
    let r = rig(Options::default());
    r.sink.set_down(true);
    r.store.set_down(true);
    let body = json!({"batch": [server_message(1)]});
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &body)).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(answer.header("retry-after").is_some());
}

#[tokio::test(start_paused = true)]
async fn the_ingest_routes_are_503_until_the_first_snapshot_has_loaded() {
    let r = rig(Options {
        ready: false,
        ..Options::default()
    });
    let body = json!({"batch": [server_message(1)]});
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &body)).await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(answer.header("retry-after").is_some());
    let answer = send(
        &r.app,
        browser_request("/v1/e", browser_body(BROWSER_KEY, &[]), "US"),
    )
    .await;
    assert_eq!(answer.status, StatusCode::SERVICE_UNAVAILABLE);
}

// ---------------------------------------------------------------------------------------------
// Browser endpoints

fn without_values(cookies: &[String]) -> Vec<String> {
    // Names and attributes without the (random) values.
    cookies
        .iter()
        .map(|c| {
            let (name, rest) = c.split_once('=').unwrap();
            let attrs = rest.split_once(';').map_or("", |(_, a)| a);
            format!("{name};{attrs}")
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn v1_e_and_hx_e_behave_identically() {
    let r = rig(Options::default());
    let body = browser_body(BROWSER_KEY, &[page(1, consent("granted"))]);
    let a = send(&r.app, browser_request("/v1/e", body.clone(), "US")).await;
    let b = send(&r.app, browser_request("/_hx/e", body, "US")).await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text());
    assert_eq!(a.status, b.status);
    assert_eq!(a.json(), b.json());
    assert_eq!(
        a.header("access-control-allow-origin"),
        b.header("access-control-allow-origin")
    );
    assert_eq!(without_values(&a.cookies()), without_values(&b.cookies()));
    // The linker's UUIDv7 is adopted, so the identifier cookie is identical too.
    assert!(
        a.cookies()
            .iter()
            .any(|c| c.starts_with(&format!("_hx_id={ANON};")))
    );
    assert!(
        b.cookies()
            .iter()
            .any(|c| c.starts_with(&format!("_hx_id={ANON};")))
    );
    settle().await;
    let stored: usize = r
        .sink
        .inserted_into(Table::Events)
        .iter()
        .map(|i| i.rows)
        .sum();
    assert_eq!(stored, 2);
}

#[tokio::test(start_paused = true)]
async fn a_browser_request_sets_the_cookies_of_the_id_rule() {
    let r = rig(Options::default());
    let message = page(1, consent("granted"));
    let answer = send(
        &r.app,
        browser_request("/v1/e", browser_body(BROWSER_KEY, &[message]), "US"),
    )
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
    let cookies = answer.cookies();
    let id = cookies.iter().find(|c| c.starts_with("_hx_id=")).unwrap();
    assert!(id.contains("; Domain=.shop.example"), "{id}");
    assert!(id.contains("; Path=/"), "{id}");
    assert!(id.contains("; Max-Age=34128000"), "{id}");
    assert!(
        id.contains("; Secure") && id.contains("; SameSite=Lax"),
        "{id}"
    );
    assert!(!id.contains("HttpOnly"));
    let sid = cookies.iter().find(|c| c.starts_with("_hx_sid=")).unwrap();
    assert!(sid.contains("; Max-Age=1800"), "{sid}");
}

#[tokio::test(start_paused = true)]
async fn consent_required_regions_get_no_cookie_and_store_nothing_without_consent() {
    let r = rig(Options::default());
    let answer = send(
        &r.app,
        browser_request(
            "/v1/e",
            browser_body(BROWSER_KEY, &[page(1, consent("unknown"))]),
            "DE",
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
    assert!(answer.cookies().is_empty(), "{:?}", answer.cookies());
    settle().await;
    assert!(r.sink.inserted().is_empty());
}

#[tokio::test(start_paused = true)]
async fn browser_errors_use_the_adr_status_codes() {
    let r = rig(Options::default());
    // 401: a key that is not a browser key (a server write key does not work either).
    for key in ["hxk_unknown", WRITE_KEY] {
        let answer = send(
            &r.app,
            browser_request(
                "/v1/e",
                browser_body(key, &[page(1, consent("granted"))]),
                "US",
            ),
        )
        .await;
        assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{key}");
    }
    // 400: not JSON, or not the browser body.
    for body in ["{", "[1]", r#"{"batch": []}"#] {
        let answer = send(&r.app, browser_request("/v1/e", body.to_owned(), "US")).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{body}");
    }
    // 413: over 64 KB.
    let pad = "x".repeat(70 * 1024);
    let body = json!({"writeKey": BROWSER_KEY, "batch": [], "pad": pad}).to_string();
    let answer = send(&r.app, browser_request("/_hx/e", body, "US")).await;
    assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test(start_paused = true)]
async fn a_full_queue_drops_browser_rows_but_still_answers_202() {
    let r = rig(Options {
        queue_bytes: 1024,
        ..Options::default()
    });
    let answer = send(
        &r.app,
        browser_request(
            "/v1/e",
            browser_body(
                BROWSER_KEY,
                &[page(1, consent("granted")), page(2, consent("granted"))],
            ),
            "US",
        ),
    )
    .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
    assert!(r.ingestor.counters().browser_rows_overflowed >= 1);
}

#[tokio::test(start_paused = true)]
async fn cors_echoes_an_origin_on_the_property_host_list() {
    let r = rig(Options::default());
    let body = browser_body(BROWSER_KEY, &[track(1, "signup", consent("granted"))]);
    let answer = send(&r.app, browser_request("/v1/e", body.clone(), "US")).await;
    assert_eq!(
        answer.header("access-control-allow-origin"),
        Some("https://www.shop.example")
    );
    assert_eq!(
        answer.header("access-control-allow-credentials"),
        Some("true")
    );
    assert!(answer.header("vary").unwrap().contains("Origin"));
    // A wildcard host entry admits its subdomains.
    let mut request = browser_request("/v1/e", body.clone(), "US");
    request
        .headers_mut()
        .insert("origin", "https://a.docs.shop.example".parse().unwrap());
    let answer = send(&r.app, request).await;
    assert_eq!(
        answer.header("access-control-allow-origin"),
        Some("https://a.docs.shop.example")
    );
    // A foreign origin gets no CORS headers.
    let mut request = browser_request("/v1/e", body, "US");
    request
        .headers_mut()
        .insert("origin", "https://evil.example".parse().unwrap());
    let answer = send(&r.app, request).await;
    assert_eq!(answer.header("access-control-allow-origin"), None);
    // The preflight of a JSON content type.
    let preflight = Request::options("/v1/e")
        .header("origin", "https://www.shop.example")
        .header("access-control-request-method", "POST")
        .body(Body::empty())
        .unwrap();
    let answer = send(&r.app, preflight).await;
    assert_eq!(answer.status, StatusCode::NO_CONTENT);
    assert_eq!(
        answer.header("access-control-allow-origin"),
        Some("https://www.shop.example")
    );
    assert!(
        answer
            .header("access-control-allow-methods")
            .unwrap()
            .contains("POST")
    );
    let foreign = Request::options("/_hx/e")
        .header("origin", "https://evil.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&r.app, foreign)
            .await
            .header("access-control-allow-origin"),
        None
    );
}

// ---------------------------------------------------------------------------------------------
// Scripts

fn script_request(path: &str, country: Option<&str>, region: Option<&str>) -> Request<Body> {
    let mut b = Request::get(path).header("host", HOST);
    if let Some(c) = country {
        b = b.header("cloudfront-viewer-country", c);
    }
    if let Some(s) = region {
        b = b.header("cloudfront-viewer-country-region", s);
    }
    b.body(Body::empty()).unwrap()
}

fn prefix(mode: &str) -> String {
    format!("self.__hxp={{\"mode\":\"{mode}\",\"version\":3}};")
}

#[tokio::test(start_paused = true)]
async fn s_js_and_sx_js_carry_the_visitors_region_policy() {
    let r = rig(Options::default());
    for (country, mode) in [
        ("DE", "consent_required"),
        ("FR", "exempt_measurement"),
        ("JP", "full"),
    ] {
        let a = send(&r.app, script_request("/_hx/s.js", Some(country), None)).await;
        assert_eq!(a.status, StatusCode::OK, "{country}");
        assert_eq!(
            a.header("content-type"),
            Some("text/javascript; charset=utf-8")
        );
        let text = a.text();
        assert!(text.starts_with(&prefix(mode)), "{country}: {text}");
        assert!(text.ends_with(S_JS), "{country}");
        let b = send(&r.app, script_request("/_hx/sx.js", Some(country), None)).await;
        let text = b.text();
        assert!(text.starts_with(&prefix(mode)), "{country}: {text}");
        assert!(text.ends_with("/* sx.js fixture */"));
    }
    // A subdivision entry decides when the trusted region header names it.
    let a = send(&r.app, script_request("/_hx/s.js", Some("US"), Some("CA"))).await;
    assert!(a.text().starts_with(&prefix("consent_required")));
    let a = send(&r.app, script_request("/_hx/s.js", Some("US"), Some("NY"))).await;
    assert!(a.text().starts_with(&prefix("full")));
}

#[tokio::test(start_paused = true)]
async fn the_region_script_for_an_unknown_host_is_a_404() {
    let r = rig(Options::default());
    let request = Request::get("/_hx/s.js")
        .header("host", "other.example")
        .header("cloudfront-viewer-country", "DE")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&r.app, request).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test(start_paused = true)]
async fn the_cache_headers_follow_what_selected_the_mode() {
    let r = rig(Options::default());
    // A trusted country header and no subdivision entries for DE: shared cache, varying on it.
    let a = send(&r.app, script_request("/_hx/s.js", Some("DE"), None)).await;
    assert_eq!(a.header("cache-control"), Some("public, max-age=300"));
    let vary = a.header("vary").unwrap().to_ascii_lowercase();
    assert!(vary.contains("cloudfront-viewer-country"), "{vary}");
    assert!(!vary.contains("country-region"), "{vary}");
    // US has a subdivision entry: without the region header the mode could come from GeoIP.
    let a = send(&r.app, script_request("/_hx/s.js", Some("US"), None)).await;
    assert_eq!(a.header("cache-control"), Some("private, max-age=300"));
    // With the trusted region header it is shared again, varying on both headers.
    let a = send(&r.app, script_request("/_hx/s.js", Some("US"), Some("CA"))).await;
    assert_eq!(a.header("cache-control"), Some("public, max-age=300"));
    let vary = a.header("vary").unwrap().to_ascii_lowercase();
    assert!(vary.contains("cloudfront-viewer-country-region"), "{vary}");
    // No country header: the mode comes from the default (or GeoIP): private.
    let a = send(&r.app, script_request("/_hx/s.js", None, None)).await;
    assert_eq!(a.header("cache-control"), Some("private, max-age=300"));
    // sx.js follows the same rule.
    let a = send(&r.app, script_request("/_hx/sx.js", Some("DE"), None)).await;
    assert_eq!(a.header("cache-control"), Some("public, max-age=300"));
    let a = send(&r.app, script_request("/_hx/sx.js", Some("US"), None)).await;
    assert_eq!(a.header("cache-control"), Some("private, max-age=300"));
}

#[tokio::test(start_paused = true)]
async fn an_untrusted_country_header_or_a_geoip_fallback_is_private() {
    let r = rig(Options {
        trust: false,
        ..Options::default()
    });
    // The header is ignored: the geo database decides (198.51.100.0/24 is US-CA).
    let mut request = script_request("/_hx/s.js", Some("JP"), Some("NY"));
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([198, 51, 100, 7], 4433))));
    let a = send(&r.app, request).await;
    assert!(
        a.text().starts_with(&prefix("consent_required")),
        "{}",
        a.text()
    );
    assert_eq!(a.header("cache-control"), Some("private, max-age=300"));
    // No address at all: the country is unknown, so the strictest mode, still private.
    let a = send(&r.app, script_request("/_hx/s.js", Some("JP"), None)).await;
    assert!(a.text().starts_with(&prefix("consent_required")));
    assert_eq!(a.header("cache-control"), Some("private, max-age=300"));
}

#[tokio::test(start_paused = true)]
async fn the_static_modules_are_served_as_built_and_a_missing_file_is_a_404() {
    let r = rig(Options::default());
    let a = send(
        &r.app,
        Request::get("/_hx/a.js").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK);
    assert_eq!(a.text(), "/* a.js */");
    assert_eq!(a.header("cache-control"), Some("public, max-age=300"));
    assert_eq!(
        a.header("content-type"),
        Some("text/javascript; charset=utf-8")
    );
    let x = send(
        &r.app,
        Request::get("/_hx/x.js").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(x.text(), "/* x.js */");
    let f = send(
        &r.app,
        Request::get("/_hx/f.js").body(Body::empty()).unwrap(),
    )
    .await;
    assert_eq!(f.status, StatusCode::NOT_FOUND);
}

// ---------------------------------------------------------------------------------------------
// Policy

#[tokio::test(start_paused = true)]
async fn the_policy_route_serves_a_jws_the_public_key_verifies() {
    let r = rig(Options {
        signer: true,
        ..Options::default()
    });
    let a = send(
        &r.app,
        Request::get("/_hx/policy")
            .header("host", HOST)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(a.status, StatusCode::OK);
    assert_eq!(a.header("content-type"), Some("application/jose"));
    // The forwarded host selects the property, which a shared cache may not know.
    assert_eq!(a.header("cache-control"), Some("private, max-age=300"));
    let keys =
        std::collections::BTreeMap::from([("policy-test-1".to_owned(), r.public_key.clone())]);
    // The clock started at 2026-10-27T10:00:00Z.
    let now = ts("2026-10-27T10:00:30Z").as_second();
    let policy = verify_policy(&a.text(), &keys, now).unwrap();
    assert_eq!(policy.version, 3);
    assert_eq!(policy.default_mode, "full");
    assert_eq!(policy.modes["DE"], "consent_required");
    assert_eq!(policy.modes["FR"], "exempt_measurement");
    assert!(!policy.modes.contains_key("US-CA"));
    // Unknown host.
    let unknown = Request::get("/_hx/policy")
        .header("host", "other.example")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&r.app, unknown).await.status, StatusCode::NOT_FOUND);
}

#[tokio::test(start_paused = true)]
async fn the_policy_route_is_503_without_a_signing_key() {
    let r = rig(Options::default());
    let a = send(
        &r.app,
        Request::get("/_hx/policy")
            .header("host", HOST)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(a.status, StatusCode::SERVICE_UNAVAILABLE);
}

// ---------------------------------------------------------------------------------------------
// Per-property counters (D17)

#[tokio::test(start_paused = true)]
async fn the_routes_count_per_property_accepted_rejected_dropped_bot_and_pii_messages() {
    let r = rig(Options::default());
    let id = fixture_snapshot().properties[0].id;

    // Accepted, personal data removed, and one refused message.
    let mut tracked = track(2, "signup", consent("granted"));
    tracked["properties"] = json!({"note": "mail maya@mail.shop.example now"});
    let mut refused = track(3, "x", consent("granted"));
    refused.as_object_mut().unwrap().remove("event");
    let a = send(
        &r.app,
        browser_request(
            "/v1/e",
            browser_body(
                BROWSER_KEY,
                &[page(1, consent("granted")), tracked, refused],
            ),
            "US",
        ),
    )
    .await;
    assert_eq!(a.status, StatusCode::ACCEPTED, "{}", a.text());

    // Dropped for missing consent.
    send(
        &r.app,
        browser_request(
            "/v1/e",
            browser_body(BROWSER_KEY, &[page(4, consent("unknown"))]),
            "DE",
        ),
    )
    .await;

    // A bot.
    let mut bot = browser_request(
        "/v1/e",
        browser_body(BROWSER_KEY, &[page(5, consent("granted"))]),
        "US",
    );
    bot.headers_mut().insert(
        "user-agent",
        "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"
            .parse()
            .unwrap(),
    );
    send(&r.app, bot).await;

    let stats = r.ingestor.stats();
    let c = stats
        .totals()
        .remove(&id)
        .expect("the property has counters");
    assert_eq!((c.received, c.accepted), (5, 4));
    assert_eq!(c.rejected, [("missing_event", 1)].into());
    assert_eq!(c.dropped, [("consent_not_granted", 1)].into());
    assert_eq!(c.dropped_by_consent(), 1);
    assert_eq!(c.bots, 1);
    assert_eq!(c.pii_removals, [("email", 1)].into());
    assert_eq!(c.rate_limited, 0);

    // The report is the change since the previous one.
    assert_eq!(stats.take_report().remove(&id).unwrap().received, 5);
    assert!(stats.take_report().is_empty());
    stats.record_rate_limited(id);
    let again = stats.take_report().remove(&id).unwrap();
    assert_eq!((again.received, again.rate_limited), (0, 1));
}

#[tokio::test(start_paused = true)]
async fn a_server_batch_counts_for_its_property_too() {
    let r = rig(Options::default());
    let id = fixture_snapshot().properties[0].id;
    let body = json!({"batch": [server_message(1), server_message(2)]});
    let answer = send(&r.app, server_request(Some(&basic(WRITE_KEY)), &body)).await;
    assert_eq!(answer.status, StatusCode::OK);
    let c = r.ingestor.stats().totals().remove(&id).unwrap();
    assert_eq!((c.received, c.accepted), (2, 2));
}
