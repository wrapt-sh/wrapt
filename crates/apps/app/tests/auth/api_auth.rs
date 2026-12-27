//! `/auth/*` and the API through the assembled HTTP app (plan D13): the standard stack around
//! identity's own router, with CSRF delegated to it. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use support::{
    MAYA, TOM, app_with, authenticate, body_json, body_text, get, get_with, header_of, http_app,
    raw, send, serve_tcp, sign_in, widgets, widgets_http,
};

fn logout(cookie: &str, csrf: &str) -> Request<Body> {
    let form = format!("csrf={csrf}");
    Request::builder()
        .method("POST")
        .uri("/auth/logout")
        .header(header::COOKIE, cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::CONTENT_LENGTH, form.len())
        .body(Body::from(form))
        .unwrap()
}

#[tokio::test]
async fn the_login_page_offers_the_password_form() {
    let t = app_with(vec![]).await;
    // A fresh instance sends the sign-in page to /setup (OV1b D2): load the fixture people first.
    support::load_fixture_people(&t).await;
    let app = http_app(&t);
    let res = send(&app, get("/auth/login"), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let page = body_text(res).await;
    assert!(page.contains("/auth/password/sign-in"), "{page}");
}

#[tokio::test]
async fn a_fixture_password_sign_in_sets_the_session_cookie_and_bootstrap_shows_maya() {
    let t = app_with(vec![]).await;
    support::load_fixture_people(&t).await;
    let app = http_app(&t);
    let maya = &wrapt_identity::FIXTURE_PEOPLE[0];
    assert_eq!(maya.id, MAYA);
    let res = send(
        &app,
        support::password_sign_in(&maya.email, &maya.password),
        None,
    )
    .await;
    assert_eq!(res.status(), StatusCode::OK);
    let cookie = header_of(&res, "set-cookie").to_owned();
    assert!(cookie.starts_with("wrapt_session="), "{cookie}");
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(res.headers().contains_key("x-request-id"));

    let pair = cookie.split(';').next().unwrap();
    let res = send(&app, get_with("/api/v1/bootstrap", pair), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(body["user"]["email"], maya.email, "{body}");
    assert_eq!(body["user"]["display_name"], maya.display_name, "{body}");

    // A wrong password signs nobody in.
    let res = send(
        &app,
        support::password_sign_in(&maya.email, "not-the-password-0"),
        None,
    )
    .await;
    assert_ne!(res.status(), StatusCode::OK);
    assert!(res.headers().get("set-cookie").is_none());
}

#[test]
fn the_support_constants_are_the_fixture_people() {
    assert_eq!(MAYA, wrapt_identity::FIXTURE_PEOPLE[0].id);
    assert_eq!(TOM, wrapt_identity::FIXTURE_PEOPLE[1].id);
}

#[tokio::test]
async fn logout_with_the_cookie_and_the_form_token_succeeds() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let cookie = sign_in(&app, MAYA).await;
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();

    let res = send(&app, logout(&cookie, &csrf), None).await;
    assert_eq!(res.status(), StatusCode::SEE_OTHER);
    assert_eq!(header_of(&res, "location"), "/auth/login");

    // The session is gone: the cookie no longer authenticates.
    assert!(support::try_authenticate(&t, &cookie).await.is_err());
}

#[tokio::test]
async fn logout_with_a_wrong_form_token_is_refused_by_identity() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let cookie = sign_in(&app, MAYA).await;
    let res = send(&app, logout(&cookie, "not-the-token"), None).await;
    // Identity's own check answers (an HTML page), not the stack's CSRF problem.
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert!(header_of(&res, "content-type").starts_with("text/html"));
}

#[tokio::test]
async fn an_api_unsafe_cookie_request_without_a_csrf_token_is_403() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let cookie = sign_in(&app, MAYA).await;
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/widgets")
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/json")
        .header(header::CONTENT_LENGTH, 2)
        .body(Body::from("{}"))
        .unwrap();
    let res = send(&app, req, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
    assert_eq!(body_json(res).await["code"], "forbidden");

    // The same form post to a path that merely starts like /auth is not delegated either.
    let form = Request::builder()
        .method("POST")
        .uri("/authx/logout")
        .header(header::COOKIE, &cookie)
        .header(header::ORIGIN, support::APP_ORIGIN)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header(header::CONTENT_LENGTH, 1)
        .body(Body::from("a"))
        .unwrap();
    let res = send(&app, form, None).await;
    assert_eq!(res.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_eleventh_anonymous_auth_request_from_one_ip_is_rate_limited() {
    let t = app_with(vec![]).await;
    // A fresh instance sends the sign-in page to /setup (OV1b D2): load the fixture people first.
    support::load_fixture_people(&t).await;
    let app = http_app(&t);
    for n in 1..=10 {
        let res = send(&app, get("/auth/login"), Some("192.0.2.10")).await;
        assert_eq!(res.status(), StatusCode::OK, "request {n}");
    }
    let res = send(&app, get("/auth/login"), Some("192.0.2.10")).await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(header_of(&res, "retry-after").parse::<u64>().unwrap() >= 1);
    assert_eq!(body_json(res).await["code"], "rate_limited");

    // Another address has its own bucket.
    let res = send(&app, get("/auth/login"), Some("192.0.2.11")).await;
    assert_eq!(res.status(), StatusCode::OK);
}

#[tokio::test]
async fn a_signed_in_auth_request_counts_in_the_session_bucket() {
    let t = app_with(vec![]).await;
    let app = http_app(&t);
    let cookie = sign_in(&app, TOM).await;
    // Exhaust the anonymous bucket of this address.
    for _ in 0..10 {
        send(&app, get("/auth/login"), Some("192.0.2.20")).await;
    }
    let res = send(&app, get("/auth/login"), Some("192.0.2.20")).await;
    assert_eq!(res.status(), StatusCode::TOO_MANY_REQUESTS);

    // The signed-in request from the same address is not in that bucket.
    let res = send(&app, get_with("/auth/login", &cookie), Some("192.0.2.20")).await;
    assert_eq!(res.status(), StatusCode::OK);
    assert!(
        header_of(&res, "ratelimit-policy").starts_with("\"session\""),
        "{}",
        header_of(&res, "ratelimit-policy")
    );
}

#[tokio::test]
async fn identitys_csp_and_no_store_survive_the_stack() {
    let t = app_with(vec![]).await;
    // A fresh instance sends the sign-in page to /setup (OV1b D2): load the fixture people first.
    support::load_fixture_people(&t).await;
    let app = http_app(&t);
    let res = send(&app, get("/auth/login"), None).await;
    assert_eq!(header_of(&res, "cache-control"), "no-store");
    let csp = header_of(&res, "content-security-policy");
    assert!(csp.contains("style-src 'nonce-"), "{csp}");
    assert_eq!(header_of(&res, "referrer-policy"), "no-referrer");
}

#[tokio::test]
async fn the_widgets_action_path_reaches_its_handler_and_the_internal_path_is_hidden() {
    let t = support::app_with(vec![widgets(), widgets_http()]).await;
    let app = http_app(&t);
    let (addr, token, handle) = serve_tcp(app).await;

    // Anonymous: the handler's `Ctx` extractor answers 401, which no unrouted path would.
    let res = raw(addr, "POST", "/api/v1/widgets/WG-1:archive", &[], "").await;
    assert_eq!(res.status, 401, "{}", res.body);
    assert_eq!(res.json()["code"], "unauthenticated");

    // The internal path is not reachable from outside.
    let res = raw(
        addr,
        "POST",
        "/api/v1/widgets/WG-1/__wrapt_action__/archive",
        &[],
        "",
    )
    .await;
    assert_eq!(res.status, 404, "{}", res.body);
    assert_eq!(res.json()["code"], "not_found");

    // The served app has real client addresses and the standard headers.
    let res = raw(addr, "GET", "/api/health", &[], "").await;
    assert_eq!(res.status, 200);
    assert!(res.header("x-request-id").is_some());

    token.cancel();
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_signed_in_session_creates_and_archives_a_widget_over_tcp() {
    let t = support::app_with(vec![widgets(), widgets_http()]).await;
    support::create_fixture_sequences(&t.test).await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    let app = http_app(&t);
    let (addr, token, handle) = serve_tcp(app).await;

    support::load_fixture_people(&t).await;
    let maya = &wrapt_identity::FIXTURE_PEOPLE[0];
    let body = serde_json::json!({"email": maya.email, "password": maya.password}).to_string();
    let res = raw(
        addr,
        "POST",
        "/auth/password/sign-in",
        &[
            ("Origin", support::APP_ORIGIN),
            ("Content-Type", "application/json"),
        ],
        &body,
    )
    .await;
    assert_eq!(res.status, 200, "{}", res.body);
    let cookie = res
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .map(|(_, v)| v.split(';').next().unwrap().to_owned())
        .unwrap();
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    let unsafe_headers = [
        ("Cookie", cookie.as_str()),
        ("Origin", support::APP_ORIGIN),
        ("X-CSRF-Token", csrf.as_str()),
        ("Content-Type", "application/json"),
    ];

    let res = raw(
        addr,
        "POST",
        "/api/v1/widgets",
        &unsafe_headers,
        r#"{"title":"Brass hinge"}"#,
    )
    .await;
    assert_eq!(res.status, 201, "{}", res.body);
    let key = res.json()["key"].as_str().unwrap().to_owned();

    // The `{key}:archive` action path reaches the handler (a public path, rewritten internally).
    let res = raw(
        addr,
        "POST",
        &format!("/api/v1/widgets/{key}:archive"),
        &unsafe_headers,
        "",
    )
    .await;
    assert_eq!(res.status, 200, "{}", res.body);
    assert_eq!(res.json()["key"], key.as_str());

    token.cancel();
    handle.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_duplicate_route_between_registrations_is_a_build_error() {
    let t = support::app_with(vec![widgets(), widgets_http(), widgets_http()]).await;
    let error = wrapt_app::http::app(&t.app, wrapt_app::http::HttpOptions::default())
        .unwrap_err()
        .to_string();
    assert!(error.contains("duplicate"), "{error}");
}
