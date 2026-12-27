//! T12: rate limiting (plan D15). A fake clock drives the `governor` buckets; the injected
//! manual clock dates the daily write cap.

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use axum::routing::{get, post};
use governor::clock::FakeRelativeClock;
use jiff::SignedDuration;
use rstest::rstest;
use serde_json::{Value, json};
use support::{Wrapt, authenticated_as, body_json, config, header_str, send, user_actor, wrapt_cx};
use wrapt_core::actor::{Actor, AgentInfo, AgentKind};
use wrapt_core::auth::{Authenticated, Authenticator, Authorization, Credentials, Listener};
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::PrincipalKind;
use wrapt_core::refs::Ref;
use wrapt_core::time::Clock;
use wrapt_http::HttpConfig;
use wrapt_http::RouteTable;
use wrapt_http::ratelimit::{RateLimitConfig, RateQuota, RateRefusal};
use wrapt_http::testing::StaticAuthenticator;

/// A quota of `burst` requests that refills one per second.
fn tight(burst: u32) -> RateQuota {
    RateQuota::new(1, 1, burst)
}

/// So many requests per second that no test reaches it.
fn loose() -> RateQuota {
    RateQuota::new(100_000, 1, 100_000)
}

/// Every class loose, so a test tightens only the one it examines.
fn all_loose() -> RateLimitConfig {
    RateLimitConfig {
        session: loose(),
        token: loose(),
        agent: loose(),
        agent_write: loose(),
        expensive: loose(),
        anonymous_auth: loose(),
        ..RateLimitConfig::default()
    }
}

fn agent_actor() -> Actor {
    agent_actor_of(UserId::new())
}

fn agent_actor_of(user_id: UserId) -> Actor {
    Actor::Agent {
        user_id,
        agent: AgentInfo {
            kind: AgentKind::Thread,
            reference: "TH-1".parse::<Ref>().unwrap(),
            grant_id: GrantId::new(),
            provider: "claude_code".to_owned(),
        },
    }
}

fn who(actor: &Actor, kind: PrincipalKind) -> Authenticated {
    authenticated_as(actor, kind, "fp")
}

fn router() -> Router {
    async fn ok() -> &'static str {
        "ok"
    }
    Router::new()
        .route("/r", get(ok).post(ok))
        .route("/r:query", post(ok))
        .route("/api/v1/search/x", get(ok))
        .route("/api/v1/other", get(ok))
        .route("/auth/login", post(ok).get(ok))
}

struct Fx {
    h: Wrapt,
    fake: FakeRelativeClock,
}

fn fx(limits: RateLimitConfig) -> Fx {
    let fake = FakeRelativeClock::default();
    let mut config: HttpConfig = config();
    config.rate_limits = limits;
    let same_user = UserId::new();
    let auth = StaticAuthenticator::new()
        .with_session("sess-1", who(&user_actor(), PrincipalKind::Session))
        .with_session("sess-2", who(&user_actor(), PrincipalKind::Session))
        .with_token("pat-1", who(&user_actor(), PrincipalKind::Pat))
        .with_token("pat-2", who(&user_actor(), PrincipalKind::Pat))
        .with_token("agent-1", who(&agent_actor(), PrincipalKind::Agent))
        .with_token("agent-2", who(&agent_actor(), PrincipalKind::Agent))
        .with_token("ticket-1", who(&user_actor(), PrincipalKind::Ticket))
        .with_token(
            "same-user-a",
            who(&agent_actor_of(same_user), PrincipalKind::Agent),
        )
        .with_token(
            "same-user-b",
            who(&agent_actor_of(same_user), PrincipalKind::Agent),
        );
    let clock = fake.clone();
    let h = wrapt_cx(router(), &RouteTable::new(), config, auth, move |cx| {
        cx.with_rate_limit_clock(clock)
    });
    Fx { h, fake }
}

impl Fx {
    async fn send(&self, req: Request<Body>) -> Response {
        send(&self.h.app, req).await
    }

    fn advance(&self, by: Duration) {
        self.fake.advance(by);
    }
}

fn as_token(method: &str, path: &str, token: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::empty())
        .unwrap()
}

fn as_session(path: &str, session: &str) -> Request<Body> {
    Request::builder()
        .uri(path)
        .header(
            header::COOKIE,
            format!("__Host-workplace_session={session}"),
        )
        .body(Body::empty())
        .unwrap()
}

fn from_ip(mut req: Request<Body>, ip: &str) -> Request<Body> {
    let addr: SocketAddr = format!("{ip}:4000").parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    req
}

fn anonymous(method: &str, path: &str) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(path)
        .body(Body::empty())
        .unwrap()
}

async fn assert_limited(res: Response) -> u64 {
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(header_str(&res, "content-type"), "application/problem+json");
    assert!(res.headers().contains_key("x-request-id"));
    let retry: u64 = header_str(&res, "retry-after").parse().unwrap();
    assert!(retry >= 1, "Retry-After is whole seconds, at least 1");
    let body = body_json(res).await;
    assert_eq!(body["code"], "rate_limited");
    assert!(body["request_id"].is_string());
    retry
}

// --- structured fields (the IETF draft's form) ---

/// A tiny parser for `"name";key=<integer>;...`.
fn parse_item(value: &str) -> (String, Vec<(String, u64)>) {
    let mut parts = value.split(';');
    let name = parts.next().unwrap().trim();
    assert!(
        name.len() >= 2 && name.starts_with('"') && name.ends_with('"'),
        "a quoted string: {value}"
    );
    let params = parts
        .map(|p| {
            let (k, v) = p.split_once('=').expect("key=value");
            assert!(k.bytes().all(|b| b.is_ascii_lowercase()), "key: {k}");
            (k.to_owned(), v.parse::<u64>().expect("an integer"))
        })
        .collect();
    (name[1..name.len() - 1].to_owned(), params)
}

fn param(params: &[(String, u64)], key: &str) -> u64 {
    params.iter().find(|(k, _)| k == key).unwrap().1
}

// --- per class: burst, refusal, recovery ---

#[derive(Clone, Copy)]
enum Class {
    Session,
    Token,
    Agent,
    Anonymous,
}

fn limited(class: Class, burst: u32) -> RateLimitConfig {
    let mut c = all_loose();
    match class {
        Class::Session => c.session = tight(burst),
        Class::Token => c.token = tight(burst),
        Class::Agent => c.agent = tight(burst),
        Class::Anonymous => c.session = tight(burst),
    }
    c
}

fn request_for(class: Class) -> Request<Body> {
    match class {
        Class::Session => as_session("/r", "sess-1"),
        Class::Token => as_token("GET", "/r", "pat-1"),
        Class::Agent => as_token("GET", "/r", "agent-1"),
        Class::Anonymous => from_ip(anonymous("GET", "/r"), "203.0.113.7"),
    }
}

#[rstest]
#[case::session(Class::Session)]
#[case::token(Class::Token)]
#[case::agent(Class::Agent)]
#[case::anonymous(Class::Anonymous)]
#[tokio::test]
async fn the_burst_passes_the_next_request_is_429_and_time_restores_it(#[case] class: Class) {
    let f = fx(limited(class, 3));
    for n in 0..3 {
        let res = f.send(request_for(class)).await;
        assert_ne!(res.status(), StatusCode::TOO_MANY_REQUESTS, "request {n}");
    }
    let retry = assert_limited(f.send(request_for(class)).await).await;
    assert_eq!(retry, 1);

    f.advance(Duration::from_secs(1));
    let res = f.send(request_for(class)).await;
    assert_ne!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_limited(f.send(request_for(class)).await).await;
}

#[tokio::test]
async fn retry_after_rounds_up_to_whole_seconds() {
    let mut c = all_loose();
    c.token = RateQuota::new(1, 10, 1);
    let f = fx(c);
    f.send(as_token("GET", "/r", "pat-1")).await;
    f.advance(Duration::from_millis(3500));
    let retry = assert_limited(f.send(as_token("GET", "/r", "pat-1")).await).await;
    assert_eq!(retry, 7, "6.5 seconds left, rounded up");
}

#[tokio::test]
async fn subjects_are_independent() {
    let f = fx(limited(Class::Token, 1));
    assert_eq!(f.send(as_token("GET", "/r", "pat-1")).await.status(), 200);
    assert_limited(f.send(as_token("GET", "/r", "pat-1")).await).await;
    assert_eq!(f.send(as_token("GET", "/r", "pat-2")).await.status(), 200);
    // The session class is a different bucket from the token class.
    assert_eq!(f.send(as_session("/r", "sess-1")).await.status(), 200);
}

#[tokio::test]
async fn agent_writes_are_limited_separately_from_agent_reads() {
    let mut c = all_loose();
    c.agent_write = tight(2);
    let f = fx(c);
    for _ in 0..2 {
        assert_eq!(
            f.send(as_token("POST", "/r", "agent-1")).await.status(),
            200
        );
    }
    assert_limited(f.send(as_token("POST", "/r", "agent-1")).await).await;
    for _ in 0..5 {
        assert_eq!(f.send(as_token("GET", "/r", "agent-1")).await.status(), 200);
    }
    // Another agent grant has its own write bucket.
    assert_eq!(
        f.send(as_token("POST", "/r", "agent-2")).await.status(),
        200
    );
    // A user's writes are not agent writes.
    assert_eq!(f.send(as_token("POST", "/r", "pat-1")).await.status(), 200);
}

#[tokio::test]
async fn an_agent_query_post_counts_as_a_read() {
    let mut c = all_loose();
    c.agent_write = tight(1);
    let f = fx(c);
    for _ in 0..4 {
        assert_eq!(
            f.send(as_token("POST", "/r:query", "agent-1"))
                .await
                .status(),
            200
        );
    }
    assert_eq!(
        f.send(as_token("POST", "/r", "agent-1")).await.status(),
        200
    );
    assert_limited(f.send(as_token("POST", "/r", "agent-1")).await).await;
}

// --- the daily write cap ---

#[tokio::test]
async fn the_daily_cap_refuses_the_501st_write_of_a_utc_day() {
    let f = fx(all_loose());
    // The manual clock starts at 2026-10-20T13:06:11Z: 10h 53m 49s to midnight.
    let to_midnight: i64 = 10 * 3600 + 53 * 60 + 49;
    for n in 0..500 {
        let res = f.send(as_token("POST", "/r", "agent-1")).await;
        assert_eq!(res.status(), StatusCode::OK, "write {n}");
    }
    // Reads are not writes.
    assert_eq!(f.send(as_token("GET", "/r", "agent-1")).await.status(), 200);
    assert_eq!(
        f.send(as_token("POST", "/r:query", "agent-1"))
            .await
            .status(),
        200
    );

    let retry = assert_limited(f.send(as_token("POST", "/r", "agent-1")).await).await;
    assert_eq!(retry, to_midnight.unsigned_abs());

    // Another grant has its own count.
    assert_eq!(
        f.send(as_token("POST", "/r", "agent-2")).await.status(),
        200
    );

    // Still refused at the last second of the same day, with one second to wait.
    f.h.clock
        .advance(SignedDuration::from_secs(to_midnight - 1));
    let retry = assert_limited(f.send(as_token("POST", "/r", "agent-1")).await).await;
    assert_eq!(retry, 1);

    // Allowed again at 00:00:00 of the next day, and counting afresh.
    f.h.clock.advance(SignedDuration::from_secs(1));
    assert_eq!(
        f.send(as_token("POST", "/r", "agent-1")).await.status(),
        200
    );
}

#[tokio::test]
async fn a_smaller_daily_cap_can_be_configured() {
    let mut c = all_loose();
    c.agent_daily_writes = 2;
    let f = fx(c);
    for _ in 0..2 {
        assert_eq!(
            f.send(as_token("POST", "/r", "agent-1")).await.status(),
            200
        );
    }
    assert_limited(f.send(as_token("POST", "/r", "agent-1")).await).await;
}

#[tokio::test]
async fn an_older_timestamp_never_resets_todays_daily_cap() {
    let mut c = all_loose();
    c.agent_daily_writes = 1;
    let f = fx(c);
    let at = |s: &str| s.parse::<wrapt_core::time::Timestamp>().unwrap();
    f.h.clock.set(at("2026-10-21T00:00:05Z"));
    assert_eq!(
        f.send(as_token("POST", "/r", "agent-1")).await.status(),
        200
    );
    // A request stamped before midnight reaches the limiter late: it must not reset today's count.
    f.h.clock.set(at("2026-10-20T23:59:59Z"));
    let retry = assert_limited(f.send(as_token("POST", "/r", "agent-1")).await).await;
    assert_eq!(retry, 86_400, "counted against the stored day, to its end");
    f.h.clock.set(at("2026-10-21T00:00:10Z"));
    assert_limited(f.send(as_token("POST", "/r", "agent-1")).await).await;
}

// --- expensive routes and anonymous callers ---

#[tokio::test]
async fn an_expensive_prefix_has_its_own_bucket() {
    let mut c = all_loose();
    c.expensive = tight(2);
    let f = fx(c);
    for _ in 0..2 {
        assert_eq!(
            f.send(as_token("GET", "/api/v1/search/x", "pat-1"))
                .await
                .status(),
            200
        );
    }
    assert_limited(f.send(as_token("GET", "/api/v1/search/x", "pat-1")).await).await;
    // Other routes of the same principal and other principals are unaffected.
    assert_eq!(
        f.send(as_token("GET", "/api/v1/other", "pat-1"))
            .await
            .status(),
        200
    );
    assert_eq!(
        f.send(as_token("GET", "/api/v1/search/x", "pat-2"))
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn login_without_credentials_is_limited_per_ip() {
    let mut c = all_loose();
    c.anonymous_auth = tight(2);
    let f = fx(c);
    let login = |ip| from_ip(anonymous("POST", "/auth/login"), ip);
    for _ in 0..2 {
        assert_eq!(f.send(login("203.0.113.7")).await.status(), 200);
    }
    assert_limited(f.send(login("203.0.113.7")).await).await;
    assert_eq!(
        f.send(login("203.0.113.8")).await.status(),
        200,
        "IPs are independent"
    );
    // Other routes are not under the login limit.
    assert_eq!(
        f.send(from_ip(anonymous("GET", "/r"), "203.0.113.7"))
            .await
            .status(),
        200
    );
    // Without a peer address the key is `unknown`, one shared bucket.
    assert_eq!(f.send(anonymous("POST", "/auth/login")).await.status(), 200);
    assert_eq!(f.send(anonymous("POST", "/auth/login")).await.status(), 200);
    assert_limited(f.send(anonymous("POST", "/auth/login")).await).await;
    f.advance(Duration::from_secs(1));
    assert_eq!(f.send(login("203.0.113.7")).await.status(), 200);
}

#[tokio::test]
async fn an_invalid_credential_uses_the_anonymous_bucket_of_its_ip() {
    let mut c = all_loose();
    c.session = tight(2);
    let f = fx(c);
    let bad = |ip| from_ip(as_token("GET", "/r", "no-such-token"), ip);
    for _ in 0..2 {
        assert_eq!(f.send(bad("203.0.113.7")).await.status(), 200);
    }
    assert_limited(f.send(bad("203.0.113.7")).await).await;
    assert_eq!(f.send(bad("203.0.113.9")).await.status(), 200);
    // An authenticated caller from the same address is not affected by it.
    assert_eq!(
        f.send(from_ip(as_token("GET", "/r", "pat-1"), "203.0.113.7"))
            .await
            .status(),
        200
    );
}

// --- headers ---

#[tokio::test]
async fn limited_routes_carry_the_policy_and_the_remaining_budget() {
    let mut c = all_loose();
    c.token = RateQuota::new(2, 1, 10);
    let f = fx(c);
    let first = f.send(as_token("GET", "/r", "pat-1")).await;
    let (name, policy) = parse_item(header_str(&first, "ratelimit-policy"));
    assert_eq!(name, "token");
    assert_eq!(param(&policy, "q"), 10);
    assert_eq!(
        param(&policy, "w"),
        5,
        "ten requests refill in five seconds"
    );
    let (name, now) = parse_item(header_str(&first, "ratelimit"));
    assert_eq!(name, "token");
    assert_eq!(param(&now, "r"), 9);
    assert_eq!(param(&now, "t"), 1);

    let second = f.send(as_token("GET", "/r", "pat-1")).await;
    let (_, now) = parse_item(header_str(&second, "ratelimit"));
    assert_eq!(param(&now, "r"), 8);
}

#[tokio::test]
async fn the_tightest_class_is_reported_and_a_429_carries_the_headers() {
    let mut c = all_loose();
    c.agent = RateQuota::new(1, 1, 50);
    c.agent_write = RateQuota::new(1, 1, 2);
    let f = fx(c);
    let res = f.send(as_token("POST", "/r", "agent-1")).await;
    let (name, now) = parse_item(header_str(&res, "ratelimit"));
    assert_eq!(name, "agent_write", "the write bucket is the tightest");
    assert_eq!(param(&now, "r"), 1);
    let (name, policy) = parse_item(header_str(&res, "ratelimit-policy"));
    assert_eq!(name, "agent_write");
    assert_eq!(param(&policy, "q"), 2);

    f.send(as_token("POST", "/r", "agent-1")).await;
    let limited = f.send(as_token("POST", "/r", "agent-1")).await;
    let (name, now) = parse_item(header_str(&limited, "ratelimit"));
    assert_eq!(name, "agent_write");
    assert_eq!(param(&now, "r"), 0);
    assert!(limited.headers().contains_key("ratelimit-policy"));
    assert_limited(limited).await;
}

#[tokio::test]
async fn headers_are_on_problems_from_inner_layers_too() {
    let f = fx(all_loose());
    let res = f.send(anonymous("GET", "/nope")).await;
    assert_eq!(res.status(), StatusCode::NOT_FOUND);
    assert!(res.headers().contains_key("ratelimit-policy"));
}

// --- configuration ---

#[test]
fn defaults_are_the_adr_table() {
    let c = RateLimitConfig::default();
    assert_eq!(c.session, RateQuota::new(50, 1, 100));
    assert_eq!(c.token, RateQuota::new(20, 1, 40));
    assert_eq!(c.agent, RateQuota::new(300, 60, 20));
    assert_eq!(c.agent_write, RateQuota::new(2, 1, 10));
    assert_eq!(c.agent_daily_writes, 500);
    assert_eq!(c.expensive, RateQuota::new(5, 1, 5));
    assert_eq!(c.anonymous_auth, RateQuota::new(10, 60, 10));
    assert_eq!(
        c.expensive_prefixes,
        vec!["/api/v1/search".to_owned(), "/api/v1/analytics".to_owned()]
    );
    assert_eq!(HttpConfig::new("https://wrapt.example").rate_limits, c);
}

#[test]
fn config_validation_rejects_zero_rates_and_unknown_keys() {
    use garde::Validate;
    assert!(RateLimitConfig::default().validate().is_ok());

    let changed = |f: fn(&mut RateLimitConfig)| {
        let mut c = RateLimitConfig::default();
        f(&mut c);
        c
    };
    assert!(
        changed(|c| c.token = RateQuota::new(0, 1, 10))
            .validate()
            .is_err()
    );
    assert!(
        changed(|c| c.agent = RateQuota::new(300, 0, 20))
            .validate()
            .is_err()
    );
    assert!(
        changed(|c| c.session = RateQuota::new(50, 1, 0))
            .validate()
            .is_err()
    );
    assert!(changed(|c| c.agent_daily_writes = 0).validate().is_err());
    assert!(
        changed(|c| c.expensive_prefixes = vec!["search".to_owned()])
            .validate()
            .is_err()
    );

    // Nested in HttpConfig.
    let mut http = HttpConfig::new("https://wrapt.example");
    http.rate_limits.token = RateQuota::new(0, 1, 10);
    assert!(http.validate().is_err());

    let unknown = serde_json::from_value::<RateLimitConfig>(json!({"sessions": {}}));
    assert!(unknown.is_err());
    let nested = serde_json::from_value::<RateLimitConfig>(
        json!({"token": {"requests": 5, "per_seconds": 1, "burst": 5, "extra": 1}}),
    );
    assert!(nested.is_err());
    let partial: RateLimitConfig =
        serde_json::from_value(json!({"agent_daily_writes": 7})).unwrap();
    assert_eq!(partial.agent_daily_writes, 7);
    assert_eq!(partial.session, RateLimitConfig::default().session);
    let _: Value = serde_json::to_value(&partial).unwrap();
}

#[tokio::test]
async fn unmatched_paths_keep_their_prefix_classes() {
    let mut c = all_loose();
    c.anonymous_auth = tight(2);
    c.expensive = tight(2);
    let f = fx(c);
    for _ in 0..2 {
        assert_eq!(
            f.send(anonymous("POST", "/auth/nowhere")).await.status(),
            404
        );
    }
    assert_limited(f.send(anonymous("POST", "/auth/nowhere")).await).await;
    for _ in 0..2 {
        assert_eq!(
            f.send(as_token("GET", "/api/v1/search/nowhere", "pat-1"))
                .await
                .status(),
            404
        );
    }
    assert_limited(
        f.send(as_token("GET", "/api/v1/search/nowhere", "pat-1"))
            .await,
    )
    .await;
}

// --- the class follows the principal kind; an agent's subject is its grant ---

#[tokio::test]
async fn a_ticket_principal_is_counted_in_the_session_class() {
    let f = fx(limited(Class::Session, 1));
    assert_eq!(
        f.send(as_token("GET", "/r", "ticket-1")).await.status(),
        200
    );
    assert_limited(f.send(as_token("GET", "/r", "ticket-1")).await).await;

    // With only the token class tight, a ticket is not limited at all.
    let f = fx(limited(Class::Token, 1));
    for _ in 0..3 {
        assert_eq!(
            f.send(as_token("GET", "/r", "ticket-1")).await.status(),
            200
        );
    }
}

#[tokio::test]
async fn two_agent_grants_of_one_user_have_independent_budgets() {
    let f = fx(limited(Class::Agent, 1));
    assert_eq!(
        f.send(as_token("GET", "/r", "same-user-a")).await.status(),
        200
    );
    assert_limited(f.send(as_token("GET", "/r", "same-user-a")).await).await;
    assert_eq!(
        f.send(as_token("GET", "/r", "same-user-b")).await.status(),
        200,
        "the other grant of the same user still has its burst"
    );
}

#[tokio::test]
async fn two_agent_grants_of_one_user_have_independent_daily_caps() {
    let mut c = all_loose();
    c.agent_daily_writes = 2;
    let f = fx(c);
    for _ in 0..2 {
        assert_eq!(
            f.send(as_token("POST", "/r", "same-user-a")).await.status(),
            200
        );
    }
    assert_limited(f.send(as_token("POST", "/r", "same-user-a")).await).await;
    for _ in 0..2 {
        assert_eq!(
            f.send(as_token("POST", "/r", "same-user-b")).await.status(),
            200
        );
    }
    assert_limited(f.send(as_token("POST", "/r", "same-user-b")).await).await;
}

// --- charge_agent_write: the gateway's per-tool-call charge ---

#[tokio::test]
async fn charging_an_agent_write_consumes_the_write_bucket_and_the_daily_cap() {
    let mut c = all_loose();
    c.agent_write = tight(1);
    let f = fx(c);
    let agent = who(&agent_actor(), PrincipalKind::Agent);
    let now = f.h.clock.now();
    assert_eq!(f.h.cx.charge_agent_write(&agent, now), Ok(()));
    let refused = f.h.cx.charge_agent_write(&agent, now).unwrap_err();
    assert_eq!(
        refused,
        RateRefusal {
            retry_after_secs: 1
        }
    );
    f.advance(Duration::from_secs(1));
    assert_eq!(f.h.cx.charge_agent_write(&agent, now), Ok(()));
}

#[tokio::test]
async fn a_daily_cap_of_one_refuses_the_second_charge_with_the_time_to_midnight() {
    let mut c = all_loose();
    c.agent_daily_writes = 1;
    let f = fx(c);
    let agent = who(&agent_actor(), PrincipalKind::Agent);
    let other = who(&agent_actor(), PrincipalKind::Agent);
    let now = f.h.clock.now();
    assert_eq!(f.h.cx.charge_agent_write(&agent, now), Ok(()));
    let refused = f.h.cx.charge_agent_write(&agent, now).unwrap_err();
    assert!(
        (1..=86_400).contains(&refused.retry_after_secs),
        "{refused:?}"
    );
    // Another grant has its own cap.
    assert_eq!(f.h.cx.charge_agent_write(&other, now), Ok(()));
}

#[tokio::test]
async fn a_charge_does_not_touch_the_all_calls_bucket() {
    let mut c = all_loose();
    c.agent = tight(1);
    let f = fx(c);
    let agent = who(&agent_actor(), PrincipalKind::Agent);
    let now = f.h.clock.now();
    for _ in 0..5 {
        assert_eq!(f.h.cx.charge_agent_write(&agent, now), Ok(()));
    }
}

#[tokio::test]
async fn only_agents_are_charged() {
    let mut c = all_loose();
    c.agent_write = tight(1);
    c.agent_daily_writes = 1;
    c.token = tight(1);
    let f = fx(c);
    let now = f.h.clock.now();
    for kind in [
        PrincipalKind::Pat,
        PrincipalKind::Session,
        PrincipalKind::ServiceAccount,
    ] {
        let caller = who(&user_actor(), kind);
        for _ in 0..5 {
            assert_eq!(f.h.cx.charge_agent_write(&caller, now), Ok(()), "{kind:?}");
        }
    }
}

#[tokio::test]
async fn charges_and_write_requests_share_the_daily_cap_of_a_grant() {
    let mut c = all_loose();
    c.agent_daily_writes = 2;
    let f = fx(c);
    // `agent-1` is registered with the authenticator; send one real write, then charge the
    // same grant.
    let res = f.send(as_token("POST", "/r", "agent-1")).await;
    assert_eq!(res.status(), 200);
    let creds = Credentials {
        listener: Listener::Public,
        session: None,
        authorization: Some(Authorization::Bearer("agent-1".to_owned())),
        client_ip: None,
        sandbox: None,
    };
    let agent = f.h.auth.authenticate(&creds).await.unwrap();
    let now = f.h.clock.now();
    assert_eq!(f.h.cx.charge_agent_write(&agent, now), Ok(()));
    assert!(f.h.cx.charge_agent_write(&agent, now).is_err());
}

// --- charge_expensive: the MCP gateway's charge against the REST `expensive` bucket ---

async fn authenticated(f: &Fx, token: &str) -> Authenticated {
    let creds = Credentials {
        listener: Listener::Public,
        session: None,
        authorization: Some(Authorization::Bearer(token.to_owned())),
        client_ip: None,
        sandbox: None,
    };
    f.h.auth.authenticate(&creds).await.unwrap()
}

#[tokio::test]
async fn rest_calls_and_charges_share_the_default_expensive_quota() {
    // ADR-0004's default (5/s, burst 5) on the fake clock: 3 REST calls + 3 charges in one
    // second refuse the sixth.
    let f = fx(RateLimitConfig::default());
    let pat = authenticated(&f, "pat-1").await;
    let now = f.h.clock.now();
    for _ in 0..3 {
        assert_eq!(
            f.send(as_token("GET", "/api/v1/search/x", "pat-1"))
                .await
                .status(),
            200
        );
    }
    assert_eq!(f.h.cx.charge_expensive(&pat, now), Ok(()));
    assert_eq!(f.h.cx.charge_expensive(&pat, now), Ok(()));
    let refused = f.h.cx.charge_expensive(&pat, now).unwrap_err();
    assert_eq!(
        refused,
        RateRefusal {
            retry_after_secs: 1
        }
    );
    // The REST route is refused too: it is one bucket.
    assert_limited(f.send(as_token("GET", "/api/v1/search/x", "pat-1")).await).await;
    f.advance(Duration::from_secs(1));
    assert_eq!(f.h.cx.charge_expensive(&pat, now), Ok(()));
}

#[tokio::test]
async fn a_charge_uses_the_configured_expensive_quota_and_the_principal_key() {
    let mut c = all_loose();
    c.expensive = tight(2);
    let f = fx(c);
    let pat = authenticated(&f, "pat-1").await;
    let other = authenticated(&f, "pat-2").await;
    let now = f.h.clock.now();
    assert_eq!(f.h.cx.charge_expensive(&pat, now), Ok(()));
    assert_eq!(
        f.send(as_token("GET", "/api/v1/search/x", "pat-1"))
            .await
            .status(),
        200
    );
    assert!(f.h.cx.charge_expensive(&pat, now).is_err());
    // Another principal has its own bucket, and the charge leaves other classes alone.
    assert_eq!(f.h.cx.charge_expensive(&other, now), Ok(()));
    assert_eq!(
        f.send(as_token("GET", "/api/v1/other", "pat-1"))
            .await
            .status(),
        200
    );
}

#[tokio::test]
async fn every_principal_kind_is_charged_like_the_rest_class() {
    let mut c = all_loose();
    c.expensive = tight(1);
    let f = fx(c);
    let now = f.h.clock.now();
    for token in ["pat-1", "agent-1", "ticket-1"] {
        let caller = authenticated(&f, token).await;
        assert_eq!(f.h.cx.charge_expensive(&caller, now), Ok(()), "{token}");
        assert!(f.h.cx.charge_expensive(&caller, now).is_err(), "{token}");
    }
    let session = authenticated_as(&user_actor(), PrincipalKind::Session, "fp");
    assert_eq!(f.h.cx.charge_expensive(&session, now), Ok(()));
    assert!(f.h.cx.charge_expensive(&session, now).is_err());
}
