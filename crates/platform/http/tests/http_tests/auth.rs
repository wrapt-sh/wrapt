//! T6: authentication, `Ctx`, CSRF and `AgentContext` (plan D7).

#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::support;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::extract::{ConnectInfo, State};
use axum::http::{Request, StatusCode};
use axum::routing::{get, post};
use rstest::rstest;
use serde_json::{Value, json};
use support::{
    Wrapt, authenticated, authenticated_principal, body_json, config, get as get_request,
    header_str, send, wrapt_with,
};
use uuid::Uuid;
use wrapt_core::actor::Actor;
use wrapt_core::auth::{Authenticated, Authorization, Listener};
use wrapt_core::id::UserId;
use wrapt_core::principal::{Principal, PrincipalKind, Role};
use wrapt_http::HttpConfig;
use wrapt_http::testing::StaticAuthenticator;
use wrapt_http::{AgentContext, Auth, Ctx, RequestInfo};

const SESSION: &str = "fake-session-alice";
const TOKEN: &str = "hrn_pat_fakefakefake";
const COOKIE: &str = "__Host-workplace_session=fake-session-alice";

#[derive(Clone, Default)]
struct Writes(Arc<AtomicUsize>);

fn router(writes: &Writes) -> Router {
    async fn me(ctx: Ctx, auth: Auth) -> axum::Json<Value> {
        let Actor::User { user_id } = ctx.actor() else {
            panic!("a user in these tests");
        };
        axum::Json(json!({
            "user_id": user_id.to_string(),
            "request_id": ctx.request_id().to_string(),
            "correlation_id": ctx.correlation_id().to_string(),
            "now": ctx.now().to_string(),
            "deadline": ctx.deadline().map(|d| d.to_string()),
            "kind": format!("{:?}", auth.0.principal.kind),
        }))
    }
    async fn who(ctx: Ctx) -> axum::Json<Value> {
        let p = ctx.principal();
        axum::Json(json!({
            "principal_user": p.user_id.to_string(),
            "principal_kind": format!("{:?}", p.kind),
            "principal_role": format!("{:?}", p.role),
            "groups": p.principal_ids.iter().map(ToString::to_string).collect::<Vec<_>>(),
            "actor_user": ctx.actor().user_id().to_string(),
        }))
    }
    async fn public(info: RequestInfo) -> String {
        info.request_id.to_string()
    }
    async fn write(State(w): State<Writes>) -> StatusCode {
        w.0.fetch_add(1, Ordering::SeqCst);
        StatusCode::OK
    }
    async fn agent(ctx: AgentContext) -> axum::Json<Value> {
        axum::Json(json!({"reason": ctx.reason, "confidence": ctx.confidence}))
    }
    async fn peer(ConnectInfo(addr): ConnectInfo<SocketAddr>) -> String {
        addr.to_string()
    }
    Router::new()
        .route("/me", get(me))
        .route("/who", get(who))
        .route("/public", get(public))
        .route("/agent", get(agent))
        .route("/peer", get(peer))
        .route("/write", post(write).patch(write).delete(write).get(write))
        .with_state(writes.clone())
}

fn app(auth: StaticAuthenticator) -> (Wrapt, Writes) {
    let writes = Writes::default();
    (wrapt_with(router(&writes), config(), auth), writes)
}

fn alice() -> (StaticAuthenticator, Authenticated, Authenticated) {
    let session = authenticated(PrincipalKind::Session);
    let pat = authenticated(PrincipalKind::Pat);
    let auth = StaticAuthenticator::new()
        .with_session(SESSION, session.clone())
        .with_token(TOKEN, pat.clone());
    (auth, session, pat)
}

fn user_id(who: &Authenticated) -> String {
    let Actor::User { user_id } = &who.actor() else {
        unreachable!()
    };
    user_id.to_string()
}

fn with_headers(path: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut b = Request::builder().uri(path);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn no_credential_is_a_401_with_www_authenticate_and_request_info_still_works() {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    let res = send(&h.app, get_request("/me")).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED);
    assert_eq!(
        header_str(&res, "www-authenticate"),
        "Bearer realm=\"wrapt\""
    );
    assert_eq!(body_json(res).await["code"], "unauthenticated");

    let res = send(&h.app, get_request("/public")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(h.auth.calls(), 0, "no credential, no authenticator call");
}

#[tokio::test]
async fn a_bearer_token_builds_a_ctx_with_actor_request_id_and_deadline() {
    let (auth, _, pat) = alice();
    let (h, _) = app(auth);
    let res = send(
        &h.app,
        with_headers(
            "/me",
            &[
                ("authorization", &format!("Bearer {TOKEN}")),
                ("x-request-id", "0194b3c2-d5e0-7a3e-8f1c-2d3e4f5a6b7c"),
            ],
        ),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["user_id"], user_id(&pat));
    assert_eq!(body["request_id"], "0194b3c2-d5e0-7a3e-8f1c-2d3e4f5a6b7c");
    assert_eq!(
        body["correlation_id"],
        "0194b3c2-d5e0-7a3e-8f1c-2d3e4f5a6b7c"
    );
    assert_eq!(body["now"], "2026-10-20T13:06:11Z");
    assert_eq!(
        body["deadline"], "2026-10-20T13:06:21Z",
        "now + the 10 s timeout"
    );
    assert_eq!(body["kind"], "Pat");
}

#[tokio::test]
async fn a_session_cookie_authenticates() {
    let (auth, session, _) = alice();
    let (h, _) = app(auth);
    let res = send(
        &h.app,
        with_headers(
            "/me",
            &[("cookie", &format!("theme=dark; {COOKIE}; other=1"))],
        ),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["user_id"], user_id(&session));
    assert_eq!(body["kind"], "Session");
}

#[rstest]
#[case("Basic dXNlcjpwYXNz")]
#[case("Bearer ")]
#[case("Bearer")]
#[case("Token abc")]
#[case("Bearer two tokens")]
#[tokio::test]
async fn other_schemes_and_malformed_values_reach_the_authenticator_as_other(#[case] value: &str) {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    let res = send(&h.app, with_headers("/me", &[("authorization", value)])).await;
    assert_eq!(res.status(), StatusCode::UNAUTHORIZED, "{value}");
    assert_eq!(
        h.auth.last_credentials().unwrap().authorization,
        Some(Authorization::Other),
        "{value}"
    );
    assert_eq!(h.auth.calls(), 1);
}

#[rstest]
#[case("Basic dXNlcjpwYXNz")]
#[case("Bearer hrn_pat_wrongwrongwrong")]
#[case("Bearer ")]
#[tokio::test]
async fn a_valid_public_cookie_wins_over_any_authorization_header(#[case] value: &str) {
    let (auth, session, _) = alice();
    let (h, _) = app(auth);
    let res = send(
        &h.app,
        with_headers("/me", &[("cookie", COOKIE), ("authorization", value)]),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK, "{value}");
    assert_eq!(
        body_json(res).await["user_id"],
        user_id(&session),
        "{value}"
    );
}

#[tokio::test]
async fn an_unavailable_authenticator_is_a_503() {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    h.auth.set_unavailable(true);
    let res = send(
        &h.app,
        with_headers("/me", &[("authorization", &format!("Bearer {TOKEN}"))]),
    )
    .await;
    assert_eq!(res.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body_json(res).await["code"], "service_unavailable");
    // A route that needs no identity is unaffected.
    let res = send(
        &h.app,
        with_headers("/public", &[("authorization", &format!("Bearer {TOKEN}"))]),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn the_authenticator_is_called_once_per_request() {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    // `/me` extracts both `Ctx` and `Auth`.
    let res = send(
        &h.app,
        with_headers("/me", &[("authorization", &format!("Bearer {TOKEN}"))]),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(h.auth.calls(), 1);
    send(&h.app, get_request("/me")).await;
    assert_eq!(h.auth.calls(), 1, "an anonymous request does not call it");
}

#[tokio::test]
async fn the_listener_and_the_client_ip_reach_the_authenticator() {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    let mut req = with_headers("/me", &[("authorization", &format!("Bearer {TOKEN}"))]);
    let addr: SocketAddr = "192.0.2.44:51000".parse().unwrap();
    req.extensions_mut().insert(ConnectInfo(addr));
    send(&h.app, req).await;
    let seen = h.auth.last_credentials().unwrap();
    assert_eq!(seen.listener, Listener::Public);
    assert_eq!(seen.client_ip, Some("192.0.2.44".parse().unwrap()));
    assert_eq!(
        seen.authorization,
        Some(Authorization::Bearer(TOKEN.to_owned()))
    );
    assert_eq!(seen.session, None);

    let mut cfg = config();
    cfg.listener = Listener::Sandbox;
    let (auth, ..) = alice();
    let (h, _) = {
        let writes = Writes::default();
        (wrapt_with(router(&writes), cfg, auth), writes)
    };
    send(
        &h.app,
        with_headers("/me", &[("authorization", &format!("Bearer {TOKEN}"))]),
    )
    .await;
    let seen = h.auth.last_credentials().unwrap();
    assert_eq!(seen.listener, Listener::Sandbox);
    assert_eq!(seen.client_ip, None);
}

async fn sandbox_seen(listener: Listener, headers: &[(&str, &str)]) -> Option<String> {
    let mut cfg = config();
    cfg.listener = listener;
    let (auth, ..) = alice();
    let writes = Writes::default();
    let h = wrapt_with(router(&writes), cfg, auth);
    let bearer = format!("Bearer {TOKEN}");
    let mut all = vec![("authorization", bearer.as_str())];
    all.extend_from_slice(headers);
    send(&h.app, with_headers("/me", &all)).await;
    h.auth.last_credentials().unwrap().sandbox
}

#[rstest]
#[case(&[("x-workplace-sandbox", "sb-fictional-1")], Some("sb-fictional-1"))]
#[case(&[("x-workplace-sandbox", "a")], Some("a"))]
#[case(&[], None)]
#[case(&[("x-workplace-sandbox", "")], None)]
#[case(&[("x-workplace-sandbox", "has space")], None)]
#[case(&[("x-workplace-sandbox", "sb-1"), ("x-workplace-sandbox", "sb-2")], None)]
// The new name (ADR-0124), then the older generations read for one release (ADR-0113, ADR-0124).
#[case(&[("x-wrapt-sandbox", "sb-new-1")], Some("sb-new-1"))]
#[case(&[("x-wrapt-sandbox", "sb-new-1"), ("x-workplace-sandbox", "sb-old-2")], Some("sb-new-1"))]
#[case(&[("x-wrapt-sandbox", "sb-new-1"), ("x-harness-sandbox", "sb-old-1")], Some("sb-new-1"))]
#[case(&[("x-wrapt-sandbox", "sb-1"), ("x-wrapt-sandbox", "sb-2")], None)]
#[case(&[("x-harness-sandbox", "sb-old-1")], Some("sb-old-1"))]
#[case(&[("x-harness-sandbox", "sb-old-1"), ("x-workplace-sandbox", "sb-new-1")], Some("sb-new-1"))]
#[case(&[("x-harness-sandbox", "sb-1"), ("x-harness-sandbox", "sb-2")], None)]
#[tokio::test]
async fn the_sandbox_listener_passes_one_visible_ascii_sandbox_header(
    #[case] headers: &[(&str, &str)],
    #[case] expected: Option<&str>,
) {
    assert_eq!(
        sandbox_seen(Listener::Sandbox, headers).await.as_deref(),
        expected
    );
    // The public listener never reads it: a client cannot name a sandbox.
    assert_eq!(sandbox_seen(Listener::Public, headers).await, None);
}

#[tokio::test]
async fn the_sandbox_header_has_a_128_character_limit_and_refuses_non_ascii() {
    let max = "s".repeat(128);
    let over = "s".repeat(129);
    assert_eq!(
        sandbox_seen(Listener::Sandbox, &[("x-workplace-sandbox", &max)])
            .await
            .as_deref(),
        Some(max.as_str())
    );
    assert_eq!(
        sandbox_seen(Listener::Sandbox, &[("x-workplace-sandbox", &over)]).await,
        None
    );
    let mut req = with_headers("/me", &[("authorization", &format!("Bearer {TOKEN}"))]);
    req.headers_mut().insert(
        "x-workplace-sandbox",
        axum::http::HeaderValue::from_bytes("sb-é".as_bytes()).unwrap(),
    );
    let mut cfg = config();
    cfg.listener = Listener::Sandbox;
    let (auth, ..) = alice();
    let h = wrapt_with(router(&Writes::default()), cfg, auth);
    send(&h.app, req).await;
    assert_eq!(h.auth.last_credentials().unwrap().sandbox, None);
}

fn csrf_request(method: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri("/write")
        .header("cookie", COOKIE);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.header("content-length", "2")
        .body(Body::from("{}"))
        .unwrap()
}

fn bodyless_request(method: &str, headers: &[(&str, &str)]) -> Request<Body> {
    let mut b = Request::builder()
        .method(method)
        .uri("/write")
        .header("cookie", COOKIE);
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::empty()).unwrap()
}

const GOOD: [(&str, &str); 3] = [
    ("x-csrf-token", "csrf-fictional-1"),
    ("origin", "https://wrapt.example"),
    ("content-type", "application/json"),
];

fn without(name: &str) -> Vec<(&'static str, &'static str)> {
    GOOD.iter().copied().filter(|(k, _)| *k != name).collect()
}

fn replaced(name: &str, value: &'static str) -> Vec<(&'static str, &'static str)> {
    let mut v = without(name);
    v.push((GOOD.iter().find(|(k, _)| *k == name).unwrap().0, value));
    v
}

#[rstest]
#[tokio::test]
async fn a_cookie_session_with_all_three_conditions_passes(
    #[values("POST", "PATCH", "DELETE")] method: &str,
) {
    let (auth, ..) = alice();
    let (h, writes) = app(auth);
    let res = send(&h.app, csrf_request(method, &GOOD)).await;
    assert_eq!(res.status(), StatusCode::OK, "{method}");
    assert_eq!(writes.0.load(Ordering::SeqCst), 1);

    let mut merge = without("content-type");
    merge.push(("content-type", "application/merge-patch+json"));
    let res = send(&h.app, csrf_request(method, &merge)).await;
    assert_eq!(res.status(), StatusCode::OK, "{method} with a +json type");

    let mut same_origin = without("origin");
    same_origin.push(("sec-fetch-site", "same-origin"));
    let res = send(&h.app, csrf_request(method, &same_origin)).await;
    assert_eq!(res.status(), StatusCode::OK, "{method} with Sec-Fetch-Site");
    assert_eq!(writes.0.load(Ordering::SeqCst), 3);
}

#[rstest]
#[case::wrong_token(replaced("x-csrf-token", "csrf-fictional-2"))]
#[case::missing_token(without("x-csrf-token"))]
#[case::wrong_origin(replaced("origin", "https://evil.example"))]
#[case::cross_site_without_origin({
    let mut v = without("origin");
    v.push(("sec-fetch-site", "cross-site"));
    v
})]
#[case::no_origin_at_all(without("origin"))]
#[case::form_content_type(replaced("content-type", "application/x-www-form-urlencoded"))]
#[case::text_content_type(replaced("content-type", "text/plain"))]
#[case::no_content_type(without("content-type"))]
#[tokio::test]
async fn a_cookie_session_failing_any_condition_is_a_403_and_the_handler_does_not_run(
    #[case] headers: Vec<(&'static str, &'static str)>,
    #[values("POST", "PATCH", "DELETE")] method: &str,
) {
    let (auth, ..) = alice();
    let (h, writes) = app(auth);
    let res = send(&h.app, csrf_request(method, &headers)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "{method}");
    let body = body_json(res).await;
    assert_eq!(body["code"], "forbidden");
    assert_eq!(body["detail"], "CSRF check failed");
    assert_eq!(writes.0.load(Ordering::SeqCst), 0, "{method}");
}

const TOKEN_AND_ORIGIN: [(&str, &str); 2] = [
    ("x-csrf-token", "csrf-fictional-1"),
    ("origin", "https://wrapt.example"),
];

#[rstest]
#[tokio::test]
async fn a_bodyless_unsafe_request_passes_on_the_token_and_the_origin(
    #[values("POST", "DELETE")] method: &str,
    #[values(None, Some("0"))] content_length: Option<&str>,
) {
    let (auth, ..) = alice();
    let (h, writes) = app(auth);
    let mut ok = TOKEN_AND_ORIGIN.to_vec();
    if let Some(len) = content_length {
        ok.push(("content-length", len));
    }
    let res = send(&h.app, bodyless_request(method, &ok)).await;
    assert_eq!(res.status(), StatusCode::OK, "{method} {content_length:?}");
    assert_eq!(writes.0.load(Ordering::SeqCst), 1);

    let mut no_token = ok.clone();
    no_token.retain(|(k, _)| *k != "x-csrf-token");
    let mut foreign = ok.clone();
    foreign.retain(|(k, _)| *k != "origin");
    foreign.push(("origin", "https://evil.example"));
    for headers in [no_token, foreign] {
        let res = send(&h.app, bodyless_request(method, &headers)).await;
        assert_eq!(res.status(), StatusCode::FORBIDDEN, "{method} {headers:?}");
        let body = body_json(res).await;
        assert_eq!(body["code"], "forbidden");
        assert_eq!(body["detail"], "CSRF check failed");
    }
    assert_eq!(writes.0.load(Ordering::SeqCst), 1);
}

#[rstest]
#[case::text_body(&[("content-length", "5"), ("content-type", "text/plain")])]
#[case::chunked_without_a_type(&[("transfer-encoding", "chunked")])]
#[case::body_without_a_type(&[("content-length", "5")])]
#[tokio::test]
async fn a_request_with_a_body_must_be_json(#[case] extra: &[(&str, &str)]) {
    let (auth, ..) = alice();
    let (h, writes) = app(auth);
    let mut headers = TOKEN_AND_ORIGIN.to_vec();
    headers.extend_from_slice(extra);
    let res = send(&h.app, bodyless_request("POST", &headers)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(writes.0.load(Ordering::SeqCst), 0);

    headers.retain(|(k, _)| *k != "content-type");
    headers.push(("content-type", "application/json"));
    let res = send(&h.app, bodyless_request("POST", &headers)).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(writes.0.load(Ordering::SeqCst), 1);
}

/// A body that no header announces (HTTP/2 needs neither `Content-Length` nor
/// `Transfer-Encoding`; a `Content-Length: 0` next to `Transfer-Encoding`) is still a body: the
/// stream decides as well as the headers.
#[rstest]
#[case(&[])]
#[case(&[("content-length", "0"), ("transfer-encoding", "chunked")])]
#[tokio::test]
async fn an_unannounced_body_must_be_json_too(#[case] extra: &[(&str, &str)]) {
    let (auth, ..) = alice();
    let (h, writes) = app(auth);
    let build = |content_type: Option<&str>| {
        let mut b = Request::builder()
            .method("POST")
            .uri("/write")
            .header("cookie", COOKIE);
        for (k, v) in TOKEN_AND_ORIGIN.iter().chain(extra) {
            b = b.header(*k, *v);
        }
        if let Some(t) = content_type {
            b = b.header("content-type", t);
        }
        b.body(Body::from("title=Brass+hinge")).unwrap()
    };
    let res = send(&h.app, build(Some("application/x-www-form-urlencoded"))).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    let res = send(&h.app, build(None)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(writes.0.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn the_csrf_origin_comparison_accepts_an_ipv6_app_origin() {
    let (auth, ..) = alice();
    let writes = Writes::default();
    let h = wrapt_with(router(&writes), HttpConfig::new("http://[::1]:5173"), auth);
    let headers = [
        ("x-csrf-token", "csrf-fictional-1"),
        ("origin", "http://[::1]:5173"),
        ("content-type", "application/json"),
    ];
    let res = send(&h.app, csrf_request("POST", &headers)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let wrong = replaced_in(&headers, "origin", "http://[::1]:5174");
    let res = send(&h.app, csrf_request("POST", &wrong)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

fn replaced_in(
    headers: &[(&'static str, &'static str)],
    name: &str,
    value: &'static str,
) -> Vec<(&'static str, &'static str)> {
    let mut v: Vec<_> = headers
        .iter()
        .copied()
        .filter(|(k, _)| *k != name)
        .collect();
    v.push((headers.iter().find(|(k, _)| *k == name).unwrap().0, value));
    v
}

#[tokio::test]
async fn safe_methods_and_bearer_credentials_skip_csrf() {
    let (auth, ..) = alice();
    let (h, writes) = app(auth);
    let res = send(&h.app, with_headers("/write", &[("cookie", COOKIE)])).await;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "GET with a cookie needs no token"
    );

    let res = send(
        &h.app,
        Request::builder()
            .method("POST")
            .uri("/write")
            .header("authorization", format!("Bearer {TOKEN}"))
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK, "a bearer POST needs none");
    assert_eq!(writes.0.load(Ordering::SeqCst), 2);
}

#[rstest]
#[case(&[], None, None)]
#[case(&[("workplace-confidence", "0")], None, Some(0.0))]
#[case(&[("workplace-confidence", "1")], None, Some(1.0))]
#[case(&[("workplace-confidence", "0.75")], None, Some(0.75))]
#[case(&[("workplace-reason", "Matched the invoice to the order")], Some("Matched the invoice to the order"), None)]
#[tokio::test]
async fn agent_context_accepts_valid_headers(
    #[case] headers: &[(&str, &str)],
    #[case] reason: Option<&str>,
    #[case] confidence: Option<f64>,
) {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    let res = send(&h.app, with_headers("/agent", headers)).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["reason"], json!(reason));
    assert_eq!(body["confidence"], json!(confidence));
}

#[tokio::test]
async fn agent_context_accepts_a_500_character_reason_and_rejects_501() {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    let ok = "r".repeat(500);
    let res = send(&h.app, with_headers("/agent", &[("workplace-reason", &ok)])).await;
    assert_eq!(res.status(), StatusCode::OK);
    let long = "r".repeat(501);
    let res = send(
        &h.app,
        with_headers("/agent", &[("workplace-reason", &long)]),
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST);
    assert_eq!(body_json(res).await["code"], "malformed_request");
}

#[rstest]
#[case("1.5")]
#[case("-0.1")]
#[case("NaN")]
#[case("inf")]
#[case("abc")]
#[case("")]
#[tokio::test]
async fn agent_context_rejects_a_bad_confidence(#[case] value: &str) {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    let res = send(
        &h.app,
        with_headers("/agent", &[("workplace-confidence", value)]),
    )
    .await;
    assert_eq!(res.status(), StatusCode::BAD_REQUEST, "{value:?}");
    assert_eq!(body_json(res).await["code"], "malformed_request");
}

#[tokio::test]
async fn connect_info_is_passed_through_to_handlers() {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    let mut req = get_request("/peer");
    req.extensions_mut()
        .insert(ConnectInfo("192.0.2.9:1".parse::<SocketAddr>().unwrap()));
    let res = send(&h.app, req).await;
    assert_eq!(res.status(), StatusCode::OK);
}

// --- the configurable session cookie name ---

fn cookie_app(name: Option<&'static str>) -> Wrapt {
    let (auth, _, _) = alice();
    let writes = Writes::default();
    support::wrapt_cx(
        router(&writes),
        &wrapt_http::RouteTable::new(),
        config(),
        auth,
        move |cx| match name {
            Some(name) => cx.with_session_cookie(name),
            None => cx,
        },
    )
}

async fn me_with_cookie(h: &Wrapt, cookie: &str) -> StatusCode {
    let req = Request::builder()
        .uri("/me")
        .header("cookie", format!("{cookie}={SESSION}"))
        .body(Body::empty())
        .unwrap();
    send(&h.app, req).await.status()
}

#[tokio::test]
async fn a_configured_cookie_name_is_the_only_one_read() {
    let h = cookie_app(Some("wrapt_session"));
    assert_eq!(h.cx.session_cookie(), "wrapt_session");
    assert_eq!(me_with_cookie(&h, "wrapt_session").await, StatusCode::OK);
    assert_eq!(
        me_with_cookie(&h, "__Host-wrapt_session").await,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        h.auth.calls(),
        1,
        "the ignored cookie never reached the authenticator"
    );
}

#[tokio::test]
async fn the_default_cookie_name_ignores_the_dev_name() {
    let h = cookie_app(None);
    assert_eq!(h.cx.session_cookie(), "__Host-wrapt_session");
    assert_eq!(
        me_with_cookie(&h, "__Host-wrapt_session").await,
        StatusCode::OK
    );
    assert_eq!(
        me_with_cookie(&h, "wrapt_session").await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_ctx_carries_the_authenticated_principal_and_its_actor() {
    let group = Uuid::from_u128(0x67);
    let principal =
        Principal::new(UserId::new(), Role::Guest, PrincipalKind::Pat).with_groups([group]);
    let who = authenticated_principal(principal.clone(), "fp");
    let auth = StaticAuthenticator::new().with_token(TOKEN, who.clone());
    let (h, _) = app(auth);
    let res = send(
        &h.app,
        with_headers("/who", &[("authorization", &format!("Bearer {TOKEN}"))]),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["principal_user"], principal.user_id.to_string());
    assert_eq!(body["actor_user"], principal.user_id.to_string());
    assert_eq!(body["principal_kind"], "Pat");
    assert_eq!(body["principal_role"], "Guest");
    assert_eq!(
        body["groups"],
        json!([principal.user_id.to_string(), group.to_string()])
    );
}

fn unsafe_post(headers: &[(&str, &str)]) -> Request<Body> {
    let mut b = Request::builder().method("POST").uri("/write");
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    b.body(Body::from("{}")).unwrap()
}

#[tokio::test]
async fn csrf_follows_the_principal_kind_not_the_credential_channel() {
    // A Pat principal needs no token; a Session principal does: whichever way it arrived.
    let pat = authenticated(PrincipalKind::Pat);
    let session = authenticated(PrincipalKind::Session);
    let auth = StaticAuthenticator::new()
        .with_session("cookie-pat", pat.clone())
        .with_token("tok-pat", pat)
        .with_token("tok-session", session.clone())
        .with_session("cookie-session", session);
    let (h, writes) = app(auth);
    let bearer = |t: &str| format!("Bearer {t}");

    let res = send(
        &h.app,
        unsafe_post(&[("authorization", &bearer("tok-pat"))]),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK, "Pat principal, no token");
    let res = send(
        &h.app,
        unsafe_post(&[("cookie", "__Host-workplace_session=cookie-pat")]),
    )
    .await;
    assert_eq!(
        res.status(),
        StatusCode::OK,
        "Pat principal, even via a cookie"
    );
    assert_eq!(writes.0.load(Ordering::SeqCst), 2);

    let res = send(
        &h.app,
        unsafe_post(&[("authorization", &bearer("tok-session"))]),
    )
    .await;
    assert_eq!(
        res.status(),
        StatusCode::FORBIDDEN,
        "Session principal needs it"
    );
    let res = send(
        &h.app,
        unsafe_post(&[
            ("authorization", &bearer("tok-session")),
            ("x-csrf-token", "csrf-fictional-1"),
            ("origin", "https://wrapt.example"),
            ("content-type", "application/json"),
        ]),
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK, "and passes with it");
    assert_eq!(writes.0.load(Ordering::SeqCst), 3);
}

#[rstest]
#[case("Bearer abc")]
#[case("bearer abc")]
#[case("BEARER   abc  ")]
#[case("Bearer  abc")]
#[case("Basic dXNlcjpwYXNz")]
#[case("Bearer")]
#[case("Bearer   ")]
#[case("Bearer a b")]
#[case("abc")]
#[tokio::test]
async fn authorization_parsing_matches_the_shared_parser(#[case] value: &str) {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    send(&h.app, with_headers("/me", &[("authorization", value)])).await;
    assert_eq!(
        h.auth.last_credentials().unwrap().authorization,
        Some(Authorization::parse(value)),
        "{value:?}"
    );
}

#[tokio::test]
async fn two_authorization_headers_reach_the_authenticator_as_other() {
    let (auth, ..) = alice();
    let (h, _) = app(auth);
    let req = Request::builder()
        .uri("/me")
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::empty())
        .unwrap();
    send(&h.app, req).await;
    assert_eq!(
        h.auth.last_credentials().unwrap().authorization,
        Some(Authorization::Other)
    );
}

// --- CSRF delegation (KR10a D13) ---

/// A cookie-authenticated form post: no CSRF token, a same-origin `Origin`, a form body.
fn form_post(path: &str) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(path)
        .header("cookie", COOKIE)
        .header("origin", "https://wrapt.example")
        .header("content-type", "application/x-www-form-urlencoded")
        .header("content-length", "5")
        .body(Body::from("a=b&c"))
        .unwrap()
}

fn delegated(prefixes: &[&'static str]) -> Wrapt {
    let (auth, ..) = alice();
    let prefixes = prefixes.to_vec();
    let router = Router::new()
        .route("/auth", post(|| async { StatusCode::OK }))
        .route("/auth/logout", post(|| async { StatusCode::OK }))
        .route("/authx", post(|| async { StatusCode::OK }))
        .route("/api/v1/auth/x", post(|| async { StatusCode::OK }))
        .route("/write", post(|| async { StatusCode::OK }));
    support::wrapt_cx(
        router,
        &wrapt_http::RouteTable::new(),
        config(),
        auth,
        move |cx| cx.with_csrf_delegated(prefixes),
    )
}

#[rstest]
#[tokio::test]
async fn a_delegated_prefix_skips_only_the_csrf_check(
    #[values("/auth", "/auth/logout")] path: &str,
) {
    let h = delegated(&["/auth"]);
    let res = send(&h.app, form_post(path)).await;
    assert_eq!(res.status(), StatusCode::OK, "{path}");
    assert_eq!(h.auth.calls(), 1, "the request is still authenticated");
}

#[rstest]
#[tokio::test]
async fn paths_outside_a_delegated_prefix_keep_the_csrf_check(
    #[values("/authx", "/api/v1/auth/x", "/write")] path: &str,
) {
    let h = delegated(&["/auth"]);
    let res = send(&h.app, form_post(path)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "{path}");
    assert_eq!(body_json(res).await["code"], "forbidden");
}

#[rstest]
#[tokio::test]
async fn without_the_hook_nothing_changes(#[values("/auth", "/auth/logout")] path: &str) {
    let h = delegated(&[]);
    let res = send(&h.app, form_post(path)).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN, "{path}");
}

#[tokio::test]
async fn a_delegated_prefix_keeps_authentication_and_the_body_limit() {
    let h = delegated(&["/auth"]);
    // No credential: still anonymous (the route itself decides), the authenticator is not asked.
    let anonymous = Request::builder()
        .method("POST")
        .uri("/auth/logout")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&h.app, anonymous).await.status(), StatusCode::OK);
    assert_eq!(h.auth.calls(), 0);
    // An oversized declared body is refused before any handler.
    let big = Request::builder()
        .method("POST")
        .uri("/auth/logout")
        .header("cookie", COOKIE)
        .header("content-length", "99999999")
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        send(&h.app, big).await.status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );
}

// --- the old session cookie names (ADR-0113, one release) ---

#[tokio::test]
async fn the_old_secure_cookie_name_still_authenticates() {
    let h = cookie_app(None);
    assert_eq!(
        me_with_cookie(&h, "__Host-harness_session").await,
        StatusCode::OK
    );
}

#[tokio::test]
async fn the_old_dev_cookie_name_still_authenticates_over_http() {
    let h = cookie_app(Some("workplace_session"));
    assert_eq!(me_with_cookie(&h, "harness_session").await, StatusCode::OK);
    // The old secure name is not the dev origin's cookie.
    assert_eq!(
        me_with_cookie(&h, "__Host-harness_session").await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_new_cookie_wins_over_the_old_one() {
    let h = cookie_app(None);
    for header in [
        format!("__Host-workplace_session={SESSION}; __Host-harness_session=stale"),
        format!("__Host-harness_session=stale; __Host-workplace_session={SESSION}"),
    ] {
        let req = Request::builder()
            .uri("/me")
            .header("cookie", header)
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&h.app, req).await.status(), StatusCode::OK);
    }
}

// --- the Wrapt cookie name and the two older generations (ADR-0124, one release) ---

#[tokio::test]
async fn the_wrapt_secure_cookie_and_both_older_names_authenticate() {
    let h = cookie_app(None);
    assert_eq!(h.cx.session_cookie(), "__Host-wrapt_session");
    for name in [
        "__Host-wrapt_session",
        "__Host-workplace_session", // legacy (ADR-0124): removed in WR3
        "__Host-harness_session",
    ] {
        assert_eq!(me_with_cookie(&h, name).await, StatusCode::OK, "{name}");
    }
    assert_eq!(
        me_with_cookie(&h, "wrapt_session").await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_wrapt_dev_cookie_and_both_older_dev_names_authenticate_over_http() {
    let h = cookie_app(Some("wrapt_session"));
    for name in ["wrapt_session", "workplace_session", "harness_session"] {
        assert_eq!(me_with_cookie(&h, name).await, StatusCode::OK, "{name}");
    }
    assert_eq!(
        me_with_cookie(&h, "__Host-workplace_session").await,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn the_wrapt_cookie_wins_over_the_workplace_one() {
    let h = cookie_app(None);
    for header in [
        format!("__Host-wrapt_session={SESSION}; __Host-workplace_session=stale"),
        format!("__Host-workplace_session=stale; __Host-wrapt_session={SESSION}"),
    ] {
        let req = Request::builder()
            .uri("/me")
            .header("cookie", header)
            .body(Body::empty())
            .unwrap();
        assert_eq!(send(&h.app, req).await.status(), StatusCode::OK);
    }
}
