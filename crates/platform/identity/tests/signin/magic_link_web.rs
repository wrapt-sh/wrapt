//! Magic-link sign-in, HTTP level (OS6i, ADR-0120 section 3): the request and confirm posts, the
//! binding cookie, the uniform answers, scanner safety of the confirm page, availability, the
//! sign-in page and `GET /auth/options`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use sqlx::{query, query_scalar};
use support::magic::{
    BROWSER_A, BROWSER_B, COOKIE, Fake, binding, confirm, enable, magic_env, request_link,
    request_link_return, token_of,
};
use support::password::{ORIGIN, client};
use support::web::{Resp, attrs, cookie_header, get, send, shell};
use support::{
    Fixture, MAYA, TOM, ZOE, advance, authenticate, base_config, fixture_with, https_config,
    pending_user, seeds,
};
use wrapt_core::Clock as _;
use wrapt_core::principal::Role;
use wrapt_identity::{Authentication, SignupMode, UpdateSignupPolicy};

const TOM_EMAIL: &str = "tom@wrapt.example";

struct NoSignupMail;

impl wrapt_identity::SignupNotifier for NoSignupMail {
    fn notify<'a>(
        &'a self,
        _: &'a wrapt_identity::SignupNotice,
    ) -> futures_core::future::BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn json_of(r: &Resp) -> Value {
    serde_json::from_str(&r.body).unwrap_or_else(|_| panic!("not JSON: {r:?}"))
}

async fn count(f: &Fixture, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(f.test.admin()).await.unwrap()
}

/// Requests a link and returns its token and the binding cookie the browser was given.
async fn ask(
    f: &Fixture,
    router: &Router,
    fake: &Fake,
    email: &str,
    count_now: usize,
) -> (String, String) {
    let _ = f;
    let r = send(router, request_link(email, None, 3)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{r:?}");
    let cookie = cookie_header(&[r.set_cookie(COOKIE).expect("the binding cookie")]);
    let links = fake.links(count_now).await;
    assert_eq!(links.len(), count_now);
    (token_of(&links[count_now - 1].2), cookie)
}

/// A page without its per-response nonce.
fn plain(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some(i) = rest.find("nonce=\"") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 7..];
        rest = &tail[tail.find('"').unwrap() + 1..];
    }
    out.push_str(rest);
    out
}

// --- the request -----------------------------------------------------------------------------

#[tokio::test]
async fn the_request_answers_202_accepted_and_sets_the_binding_cookie() {
    let (_f, router, fake) = magic_env().await;
    let r = send(&router, request_link(TOM_EMAIL, None, 3)).await;
    assert_eq!(r.status, StatusCode::ACCEPTED);
    assert_eq!(json_of(&r), json!({"status": "accepted"}));
    let cookie = r.set_cookie(COOKIE).expect("the cookie");
    let attrs = attrs(&cookie);
    for want in ["HttpOnly", "SameSite=Lax", "Path=/", "Max-Age=1200"] {
        assert!(attrs.iter().any(|a| a == want), "{want}: {cookie}");
    }
    assert!(
        !attrs.iter().any(|a| a == "Secure"),
        "loopback is plain http"
    );
    let value = cookie.split(';').next().unwrap().split_once('=').unwrap().1;
    assert_eq!(value.len(), 43, "32 bytes in base64url");
    assert_eq!(fake.links(1).await.len(), 1);
    assert!(r.header("cache-control").contains("no-store"));
}

#[tokio::test]
async fn on_https_the_cookie_is_host_prefixed_and_secure() {
    let f = fixture_with(https_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let fake = Arc::new(Fake::default());
    f.identity.set_magic_link_notifier(fake.clone());
    enable(&f).await;
    let router = f.identity.router();
    let r = send(
        &router,
        support::magic::post(
            "/auth/magic-link/request",
            &json!({"email": TOM_EMAIL}),
            Some("https://wrapt.example"),
            None,
            3,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{r:?}");
    let cookie = r.set_cookie("__Host-wrapt_magic").expect("the cookie");
    let attrs = attrs(&cookie);
    for want in ["HttpOnly", "SameSite=Lax", "Path=/", "Secure"] {
        assert!(attrs.iter().any(|a| a == want), "{want}: {cookie}");
    }
    assert!(!attrs.iter().any(|a| a.starts_with("Domain")));
}

#[tokio::test]
async fn a_well_formed_existing_cookie_is_reused_and_a_malformed_one_is_replaced() {
    let (_f, router, fake) = magic_env().await;
    let r = send(
        &router,
        request_link(TOM_EMAIL, Some(&binding(BROWSER_A)), 3),
    )
    .await;
    let cookie = r.set_cookie(COOKIE).unwrap();
    assert!(
        cookie.starts_with(&format!("{COOKIE}={BROWSER_A};")),
        "{cookie}"
    );
    let r = send(&router, request_link(TOM_EMAIL, Some(&binding("junk")), 3)).await;
    let cookie = r.set_cookie(COOKIE).unwrap();
    assert!(!cookie.contains("junk"), "{cookie}");
    // Two requests from one browser both work with that browser's cookie (the first request
    // above and one more, both bound to BROWSER_A).
    send(
        &router,
        request_link(TOM_EMAIL, Some(&binding(BROWSER_A)), 3),
    )
    .await;
    let links = fake.links(3).await;
    for link in [&links[0], &links[2]] {
        let r = send(
            &router,
            confirm(&token_of(&link.2), Some(&binding(BROWSER_A)), 4),
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{r:?}");
    }
    // The link made under the replaced cookie is bound to the new value, not to BROWSER_A.
    let r = send(
        &router,
        confirm(&token_of(&links[1].2), Some(&binding(BROWSER_A)), 4),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
}

#[tokio::test]
async fn known_unknown_inactive_system_and_throttled_answers_are_identical() {
    let (f, router, fake) = magic_env().await;
    query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(ZOE.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let system: String = query_scalar("SELECT email FROM identity.\"user\" WHERE is_system")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let mut answers = Vec::new();
    for email in [
        TOM_EMAIL,
        "nobody@wrapt.example",
        "zoe@wrapt.example",
        system.as_str(),
    ] {
        answers.push(send(&router, request_link(email, Some(&binding(BROWSER_A)), 3)).await);
    }
    // A throttled address (the sixth for Tom) and a throttled client address.
    for _ in 0..5 {
        answers.push(
            send(
                &router,
                request_link(TOM_EMAIL, Some(&binding(BROWSER_A)), 3),
            )
            .await,
        );
    }
    for n in 0..21 {
        answers.push(
            send(
                &router,
                request_link(&format!("u{n}@wrapt.example"), Some(&binding(BROWSER_A)), 9),
            )
            .await,
        );
    }
    answers.push(
        send(
            &router,
            request_link(TOM_EMAIL, Some(&binding(BROWSER_A)), 9),
        )
        .await,
    );
    let first = &answers[0];
    for r in &answers {
        assert_eq!(r.status, first.status);
        assert_eq!(r.body, first.body, "to the byte");
        assert_eq!(r.header("content-type"), first.header("content-type"));
        assert_eq!(
            r.set_cookie(COOKIE).unwrap_or_default(),
            first.set_cookie(COOKIE).unwrap_or_default(),
            "the same cookie shape (here, the same value)"
        );
    }
    // Only five links went out for Tom: the sixth request for his address issued nothing.
    assert_eq!(fake.links(5).await.len(), 5);
    fake.nothing_more(5).await;
    assert!(!first.body.contains(TOM_EMAIL));
}

#[tokio::test]
async fn the_request_refuses_a_foreign_origin_and_a_bad_body() {
    let (_f, router, fake) = magic_env().await;
    for origin in [None, Some("https://evil.example")] {
        let r = send(
            &router,
            support::magic::post(
                "/auth/magic-link/request",
                &json!({"email": TOM_EMAIL}),
                origin,
                None,
                3,
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
        assert_eq!(json_of(&r), json!({"error": "forbidden"}));
    }
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/auth/magic-link/request")
        .header(http::header::CONTENT_TYPE, "application/json")
        .header(http::header::ORIGIN, ORIGIN)
        .body(Body::from("{not json"))
        .unwrap();
    req.extensions_mut().insert(client(3));
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(json_of(&r), json!({"error": "invalid_request"}));
    fake.nothing_more(0).await;
}

#[tokio::test]
async fn a_form_post_gets_the_same_page_for_every_address() {
    let (_f, router, _fake) = magic_env().await;
    let form = |email: &str| {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("email", email)
            .finish();
        let mut req = Request::builder()
            .method(Method::POST)
            .uri("/auth/magic-link/request")
            .header(
                http::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .header(http::header::ORIGIN, ORIGIN)
            .body(Body::from(body))
            .unwrap();
        req.extensions_mut().insert(client(3));
        req
    };
    let a = send(&router, form(TOM_EMAIL)).await;
    let b = send(&router, form("nobody@wrapt.example")).await;
    assert_eq!(a.status, StatusCode::ACCEPTED);
    assert_eq!((a.status, plain(&a.body)), (b.status, plain(&b.body)));
    assert!(!a.body.contains(TOM_EMAIL));
    assert!(a.set_cookie(COOKIE).is_some() && b.set_cookie(COOKIE).is_some());
}

#[tokio::test]
async fn an_unknown_address_creates_no_account_in_any_signup_mode() {
    // Password sign-in and a sign-up notifier are on, so every sign-up mode can be set.
    let f = fixture_with(support::password::password_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.identity.set_signup_notifier(Arc::new(NoSignupMail));
    let fake = Arc::new(Fake::default());
    f.identity.set_magic_link_notifier(fake.clone());
    enable(&f).await;
    let router = f.identity.router();
    for mode in [
        SignupMode::Invite,
        SignupMode::Domain,
        SignupMode::Approval,
        SignupMode::Closed,
    ] {
        f.identity
            .set_signup_policy(
                &support::admin_cx(&f, MAYA, 60),
                UpdateSignupPolicy {
                    mode: Some(mode),
                    domains: Some(vec!["wrapt.example".to_owned()]),
                    domain_role: Some(Role::Member),
                },
                None,
            )
            .await
            .unwrap();
        let users = count(&f, "SELECT count(*) FROM identity.\"user\"").await;
        let requests = count(&f, "SELECT count(*) FROM identity.signup_request").await;
        let r = send(&router, request_link("brand-new@wrapt.example", None, 5)).await;
        assert_eq!(r.status, StatusCode::ACCEPTED);
        assert_eq!(
            count(&f, "SELECT count(*) FROM identity.\"user\"").await,
            users
        );
        assert_eq!(
            count(&f, "SELECT count(*) FROM identity.signup_request").await,
            requests
        );
        advance(&f, 3_600);
    }
    fake.nothing_more(0).await;
}

// --- confirm ---------------------------------------------------------------------------------

#[tokio::test]
async fn confirm_signs_in_in_the_same_browser_and_sets_the_session_cookie() {
    let (f, router, fake) = magic_env().await;
    let (token, cookie) = ask(&f, &router, &fake, TOM_EMAIL, 1).await;
    let r = send(&router, confirm(&token, Some(&cookie), 4)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert_eq!(json_of(&r), json!({"redirect": "/"}));
    let session = cookie_header(&[r.set_cookie("wrapt_session").expect("a session cookie")]);
    let mut headers = http::HeaderMap::new();
    headers.insert(http::header::COOKIE, session.parse().unwrap());
    let Authentication::Session { principal, .. } =
        authenticate(&f.identity, &headers).await.unwrap()
    else {
        panic!("not a session");
    };
    assert_eq!(principal.user_id, TOM);
    // The second POST is the uniform failure.
    let again = send(&router, confirm(&token, Some(&cookie), 4)).await;
    assert_eq!(again.status, StatusCode::BAD_REQUEST);
    assert_eq!(json_of(&again), json!({"error": "invalid_or_expired"}));
}

#[tokio::test]
async fn the_return_path_of_the_request_is_used_and_a_pending_person_goes_to_welcome() {
    let (f, router, fake) = magic_env().await;
    let r = send(&router, request_link_return(TOM_EMAIL, "/tasks", None)).await;
    let cookie = cookie_header(&[r.set_cookie(COOKIE).unwrap()]);
    let token = token_of(&fake.links(1).await[0].2);
    let r = send(&router, confirm(&token, Some(&cookie), 4)).await;
    assert_eq!(json_of(&r), json!({"redirect": "/tasks"}));
    // A return in the confirm body is ignored.
    let r = send(&router, request_link(TOM_EMAIL, None, 6)).await;
    let cookie = cookie_header(&[r.set_cookie(COOKIE).unwrap()]);
    let token = token_of(&fake.links(2).await[1].2);
    let r = send(
        &router,
        support::magic::post(
            "/auth/magic-link/confirm",
            &json!({"token": token, "return": "/elsewhere"}),
            Some(ORIGIN),
            Some(&cookie),
            4,
        ),
    )
    .await;
    assert_eq!(json_of(&r), json!({"redirect": "/"}));
    // A person pending onboarding lands on /welcome whatever the return says.
    pending_user(&f, TOM).await;
    let r = send(&router, request_link_return(TOM_EMAIL, "/tasks", None)).await;
    let cookie = cookie_header(&[r.set_cookie(COOKIE).unwrap()]);
    let token = token_of(&fake.links(3).await[2].2);
    let r = send(&router, confirm(&token, Some(&cookie), 4)).await;
    assert_eq!(json_of(&r), json!({"redirect": "/welcome"}));
}

#[tokio::test]
async fn another_browser_gets_403_wrong_browser_and_the_link_is_not_consumed() {
    let (f, router, fake) = magic_env().await;
    let (token, cookie) = ask(&f, &router, &fake, TOM_EMAIL, 1).await;
    for other in [None, Some(binding(BROWSER_B))] {
        let r = send(&router, confirm(&token, other.as_deref(), 4)).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
        assert_eq!(json_of(&r), json!({"error": "wrong_browser"}));
        assert!(r.set_cookie("wrapt_session").is_none());
    }
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.magic_link WHERE used_at IS NULL"
        )
        .await,
        1
    );
    let ok = send(&router, confirm(&token, Some(&cookie), 4)).await;
    assert_eq!(ok.status, StatusCode::OK);
}

#[tokio::test]
async fn bad_tokens_and_bodies_get_the_uniform_failure_or_invalid_request() {
    let (_f, router, _fake) = magic_env().await;
    for token in ["", "wpm_x", "nonsense"] {
        let r = send(&router, confirm(token, Some(&binding(BROWSER_A)), 4)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
        assert_eq!(json_of(&r), json!({"error": "invalid_or_expired"}));
    }
    let r = send(
        &router,
        support::magic::post(
            "/auth/magic-link/confirm",
            &json!({"token": 5}),
            Some(ORIGIN),
            None,
            4,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(json_of(&r), json!({"error": "invalid_request"}));
    let r = send(
        &router,
        support::magic::post(
            "/auth/magic-link/confirm",
            &json!({"token": "x"}),
            None,
            None,
            4,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(json_of(&r), json!({"error": "forbidden"}));
}

#[tokio::test]
async fn a_locked_client_address_gets_429_with_retry_after() {
    let (_f, router, _fake) = magic_env().await;
    let token = format!("wpm_{}", "C".repeat(43));
    for _ in 0..20 {
        let r = send(&router, confirm(&token, Some(&binding(BROWSER_A)), 4)).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST);
    }
    let r = send(&router, confirm(&token, Some(&binding(BROWSER_A)), 4)).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS, "{r:?}");
    assert_eq!(json_of(&r), json!({"error": "try_again_later"}));
    assert!(r.header("retry-after").parse::<i64>().unwrap() >= 1);
}

#[tokio::test]
async fn an_expired_link_is_the_uniform_failure() {
    let (f, router, fake) = magic_env().await;
    let (token, cookie) = ask(&f, &router, &fake, TOM_EMAIL, 1).await;
    advance(&f, 15 * 60 + 1);
    let r = send(&router, confirm(&token, Some(&cookie), 4)).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(json_of(&r), json!({"error": "invalid_or_expired"}));
    let _ = f.clock.now();
}

// --- the confirm page ------------------------------------------------------------------------

#[tokio::test]
async fn get_and_head_of_the_confirm_page_never_touch_a_link() {
    let (f, router, fake) = magic_env().await;
    let (token, _cookie) = ask(&f, &router, &fake, TOM_EMAIL, 1).await;
    let mut pages = Vec::new();
    for uri in [
        "/auth/magic-link/confirm".to_owned(),
        format!("/auth/magic-link/confirm?token={token}"),
        format!("/auth/magic-link/confirm?token={token}&x=1"),
    ] {
        let r = send(&router, get(&uri, None)).await;
        assert_eq!(r.status, StatusCode::OK, "{r:?}");
        assert!(r.header("content-type").starts_with("text/html"));
        assert!(!r.body.contains(&token), "the page never echoes a token");
        pages.push(plain(&r.body));
        let head = send(
            &router,
            Request::builder()
                .method(Method::HEAD)
                .uri(&uri)
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(head.status, StatusCode::OK);
    }
    assert!(pages.windows(2).all(|w| w[0] == w[1]), "one static page");
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.magic_link WHERE used_at IS NULL"
        )
        .await,
        1
    );
    assert_eq!(count(&f, "SELECT count(*) FROM identity.session").await, 0);
}

#[tokio::test]
async fn with_the_spa_served_the_confirm_page_redirects_and_keeps_the_fragment() {
    let (f, router, _fake) = magic_env().await;
    f.identity.set_spa_shell(shell());
    let r = send(&router, get("/auth/magic-link/confirm", None)).await;
    assert_eq!(r.status, StatusCode::FOUND);
    assert_eq!(r.location(), "/login/magic");
}

// --- availability ----------------------------------------------------------------------------

#[tokio::test]
async fn with_no_notifier_every_route_is_404_and_options_say_false() {
    let f = fixture_with(base_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let router = f.identity.router();
    let page = send(&router, get("/auth/magic-link/confirm", None)).await;
    assert_eq!(page.status, StatusCode::NOT_FOUND);
    let r = send(&router, request_link(TOM_EMAIL, None, 3)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.set_cookie(COOKIE).is_none());
    let r = send(&router, confirm("wpm_x", None, 3)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let options = json_of(&send(&router, get("/auth/options", None)).await);
    assert_eq!(options["magic_link"], false);
}

#[tokio::test]
async fn with_a_notifier_but_the_row_off_the_routes_are_404_and_options_say_false() {
    let f = fixture_with(base_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    let router = f.identity.router();
    let r = send(&router, request_link(TOM_EMAIL, None, 3)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let options = json_of(&send(&router, get("/auth/options", None)).await);
    assert_eq!(options["magic_link"], false);
}

#[tokio::test]
async fn options_say_true_when_enabled_and_mail_is_on() {
    let (_f, router, _fake) = magic_env().await;
    let options = json_of(&send(&router, get("/auth/options", None)).await);
    assert_eq!(options["magic_link"], true);
    assert_eq!(options["mail"], true);
}

// --- the sign-in page ------------------------------------------------------------------------

#[tokio::test]
async fn the_server_page_shows_the_magic_link_form_when_it_is_the_only_method() {
    let (_f, router, _fake) = magic_env().await;
    let r = send(&router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("/auth/magic-link/request"), "{}", r.body);
    assert!(!r.body.contains("No sign-in method is enabled"));
}

#[tokio::test]
async fn the_server_page_lists_magic_link_and_one_provider_with_password_off() {
    let mut config = base_config();
    config.google.client_id = "google-client.example".to_owned();
    config.google.client_secret = wrapt_config::Secret::new("google-secret-sentinel");
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable(&f).await;
    let router = f.identity.router();
    let r = send(&router, get("/auth/login", None)).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "no redirect to the sole provider: {r:?}"
    );
    assert!(r.body.contains("Sign in with Google"), "{}", r.body);
    assert!(r.body.contains("/auth/magic-link/request"), "{}", r.body);
}

#[tokio::test]
async fn the_server_page_without_the_method_has_no_magic_link_form() {
    let f = fixture_with(support::password::password_config(), vec![]).await;
    let router = f.identity.router();
    let r = send(&router, get("/auth/login", None)).await;
    assert!(!r.body.contains("/auth/magic-link/request"), "{}", r.body);
}

// --- events never hold secrets ---------------------------------------------------------------

#[tokio::test]
async fn no_event_holds_an_address_a_token_or_a_cookie_value() {
    let (f, router, fake) = magic_env().await;
    let (token, cookie) = ask(&f, &router, &fake, TOM_EMAIL, 1).await;
    send(&router, confirm(&token, Some(&binding(BROWSER_B)), 4)).await;
    send(&router, confirm(&token, Some(&cookie), 4)).await;
    let dump = format!("{:?}", f.sink.take());
    let value = cookie.split_once('=').unwrap().1;
    for secret in [TOM_EMAIL, token.as_str(), value, BROWSER_B] {
        assert!(!dump.contains(secret), "{dump}");
    }
    let _ = (MAYA, TOM);
}

// --- the binding survives a sign-in (review finding) -------------------------------------------

/// A browser's cookie jar: it applies every `Set-Cookie` of a response, deleting on `Max-Age=0`.
#[derive(Default)]
struct Jar(std::collections::BTreeMap<String, String>);

impl Jar {
    fn apply(&mut self, r: &Resp) {
        for set in r.set_cookies() {
            let mut parts = set.split(';');
            let (name, value) = parts.next().unwrap().split_once('=').unwrap();
            let expired = parts.any(|a| a.trim().eq_ignore_ascii_case("max-age=0"));
            if expired || value.is_empty() {
                self.0.remove(name);
            } else {
                self.0.insert(name.to_owned(), value.to_owned());
            }
        }
    }

    fn header(&self) -> String {
        self.0
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join("; ")
    }
}

#[tokio::test]
async fn two_links_from_one_browser_both_sign_in_with_a_cookie_jar_that_applies_responses() {
    let (_f, router, fake) = magic_env().await;
    let mut jar = Jar::default();
    for _ in 0..2 {
        let header = jar.header();
        let cookie = (!header.is_empty()).then_some(header.as_str());
        let r = send(&router, request_link(TOM_EMAIL, cookie, 3)).await;
        assert_eq!(r.status, StatusCode::ACCEPTED);
        jar.apply(&r);
    }
    let links = fake.links(2).await;
    let (first, second) = (token_of(&links[0].2), token_of(&links[1].2));
    let r = send(&router, confirm(&first, Some(&jar.header()), 4)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    jar.apply(&r);
    assert!(jar.0.contains_key("wrapt_session"), "signed in");
    let r = send(&router, confirm(&second, Some(&jar.header()), 4)).await;
    assert_eq!(
        r.status,
        StatusCode::OK,
        "the second link still signs in: {r:?}"
    );
    assert!(r.set_cookie("wrapt_session").is_some());
}

// --- the step-up request and page (OS6g-5) ----------------------------------------------------

use support::magic::{session_of, step_up};
use wrapt_identity::SignInMethod;

const ZOE_EMAIL: &str = "zoe@wrapt.example";

#[tokio::test]
async fn the_step_up_refuses_an_anonymous_call_a_missing_csrf_and_a_foreign_origin() {
    let (f, router, fake) = magic_env().await;
    let (cookie, csrf) = session_of(&f, TOM, SignInMethod::Dev).await;
    let body = json!({});
    let anon = send(&router, step_up(None, None, Some(ORIGIN), &body, 3)).await;
    assert_eq!(anon.status, StatusCode::UNAUTHORIZED, "{anon:?}");
    // A stray Authorization header cannot stand in for the session.
    let mut req = step_up(None, None, Some(ORIGIN), &body, 3);
    req.headers_mut().insert(
        http::header::AUTHORIZATION,
        "Bearer wpt_example".parse().unwrap(),
    );
    assert_eq!(send(&router, req).await.status, StatusCode::UNAUTHORIZED);
    let no_csrf = send(
        &router,
        step_up(Some(&cookie), None, Some(ORIGIN), &body, 3),
    )
    .await;
    assert_eq!(no_csrf.status, StatusCode::FORBIDDEN, "{no_csrf:?}");
    let wrong = send(
        &router,
        step_up(Some(&cookie), Some("not-the-token"), Some(ORIGIN), &body, 3),
    )
    .await;
    assert_eq!(wrong.status, StatusCode::FORBIDDEN);
    let foreign = send(
        &router,
        step_up(
            Some(&cookie),
            Some(&csrf),
            Some("https://evil.example"),
            &body,
            3,
        ),
    )
    .await;
    assert_eq!(foreign.status, StatusCode::FORBIDDEN);
    let none = send(&router, step_up(Some(&cookie), Some(&csrf), None, &body, 3)).await;
    assert_eq!(none.status, StatusCode::FORBIDDEN);
    fake.nothing_more(0).await;
}

#[tokio::test]
async fn the_step_up_is_404_while_the_method_is_off() {
    let f = fixture_with(support::password::password_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let (cookie, csrf) = session_of(&f, TOM, SignInMethod::Dev).await;
    let router = f.identity.router();
    let r = send(
        &router,
        step_up(Some(&cookie), Some(&csrf), Some(ORIGIN), &json!({}), 3),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{r:?}");
}

#[tokio::test]
async fn the_step_up_mails_the_session_persons_own_address_and_ignores_the_body() {
    let (f, router, fake) = magic_env().await;
    let (cookie, csrf) = session_of(&f, TOM, SignInMethod::Dev).await;
    let r = send(
        &router,
        step_up(
            Some(&cookie),
            Some(&csrf),
            Some(ORIGIN),
            &json!({"email": ZOE_EMAIL, "return": "/settings"}),
            3,
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{r:?}");
    assert_eq!(json_of(&r), json!({"status": "accepted"}));
    let binding_cookie = r.set_cookie(COOKIE).expect("the binding cookie");
    assert!(!binding_cookie.is_empty());
    let links = fake.links(1).await;
    assert_eq!(links.len(), 1);
    assert_eq!(links[0].1, TOM_EMAIL, "mailed to the caller, not the body");
    fake.nothing_more(1).await;
    // The link is bound to the browser the call came from and returns to the asked path.
    let jar = cookie_header(&[binding_cookie]);
    let signed = send(&router, confirm(&token_of(&links[0].2), Some(&jar), 4)).await;
    assert_eq!(json_of(&signed), json!({"redirect": "/settings"}));
}

#[tokio::test]
async fn the_step_up_counts_one_throttle_key_per_address_and_a_throttled_call_answers_202() {
    let (f, router, fake) = magic_env().await;
    let (cookie, csrf) = session_of(&f, TOM, SignInMethod::Dev).await;
    let mut answers = Vec::new();
    for _ in 0..6 {
        answers.push(
            send(
                &router,
                step_up(Some(&cookie), Some(&csrf), Some(ORIGIN), &json!({}), 3),
            )
            .await,
        );
    }
    for r in &answers {
        assert_eq!(r.status, StatusCode::ACCEPTED, "{r:?}");
        assert_eq!(r.body, answers[0].body);
    }
    // The sixth call issued nothing, and the anonymous request shares the address's key.
    assert_eq!(fake.links(5).await.len(), 5);
    let anon = send(
        &router,
        request_link(TOM_EMAIL, Some(&binding(BROWSER_A)), 5),
    )
    .await;
    assert_eq!(anon.status, StatusCode::ACCEPTED);
    fake.nothing_more(5).await;
    let _ = f;
}

#[tokio::test]
async fn the_step_up_of_a_suspended_person_is_refused_with_their_session_and_sends_nothing() {
    let (f, router, fake) = magic_env().await;
    let (cookie, csrf) = session_of(&f, TOM, SignInMethod::Dev).await;
    query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let r = send(
        &router,
        step_up(Some(&cookie), Some(&csrf), Some(ORIGIN), &json!({}), 3),
    )
    .await;
    // A suspended person's session no longer resolves, so there is nobody to mail.
    assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{r:?}");
    fake.nothing_more(0).await;
}

#[tokio::test]
async fn the_step_up_page_offers_a_pending_session_the_button_and_others_the_address_form() {
    let (f, router, _fake) = magic_env().await;
    let (cookie, csrf) = session_of(&f, TOM, SignInMethod::Dev).await;
    // Not pending, and no session: the address form as before.
    let r = send(&router, get("/auth/login?step_up=1", Some(&cookie))).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("/auth/magic-link/request"), "{}", r.body);
    assert!(!r.body.contains("/auth/magic-link/step-up"), "{}", r.body);
    let r = send(&router, get("/auth/login?step_up=1", None)).await;
    assert!(r.body.contains("/auth/magic-link/request"), "{}", r.body);
    assert!(!r.body.contains("/auth/magic-link/step-up"), "{}", r.body);
    // Pending: a button form, the CSRF token and the return path, no address field.
    pending_user(&f, TOM).await;
    let r = send(
        &router,
        get("/auth/login?step_up=1&return=%2Fsettings", Some(&cookie)),
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.body.contains("/auth/magic-link/step-up"), "{}", r.body);
    assert!(r.body.contains(&csrf), "{}", r.body);
    assert!(r.body.contains("/settings"), "{}", r.body);
    assert!(!r.body.contains("name=\"email\""), "{}", r.body);
    assert!(!r.body.contains("/auth/magic-link/request"), "{}", r.body);
}

#[tokio::test]
async fn a_pending_session_signed_in_by_email_link_gets_the_button_not_the_google_redirect() {
    let mut config = base_config();
    config.google.client_id = "google-client.example".to_owned();
    config.google.client_secret = wrapt_config::Secret::new("google-secret-sentinel");
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.identity
        .set_magic_link_notifier(Arc::new(Fake::default()));
    enable(&f).await;
    let router = f.identity.router();
    let (by_link, csrf) = session_of(&f, TOM, SignInMethod::MagicLink).await;
    let (other, _) = session_of(&f, TOM, SignInMethod::Dev).await;
    pending_user(&f, TOM).await;
    let r = send(&router, get("/auth/login?step_up=1", Some(&by_link))).await;
    assert_eq!(r.status, StatusCode::OK, "no redirect to Google: {r:?}");
    assert!(r.body.contains("/auth/magic-link/step-up"), "{}", r.body);
    assert!(r.body.contains(&csrf), "{}", r.body);
    // Any other pending session keeps the existing order: Google first.
    let r = send(&router, get("/auth/login?step_up=1", Some(&other))).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert!(r.location().starts_with("/auth/google"), "{}", r.location());
}

#[tokio::test]
async fn the_step_up_answer_page_links_back_to_the_step_up_sign_in_and_keeps_the_return_path() {
    let (f, router, _fake) = magic_env().await;
    let (cookie, csrf) = session_of(&f, TOM, SignInMethod::Dev).await;
    pending_user(&f, TOM).await;
    let form = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("csrf", &csrf)
        .append_pair("return", "/settings")
        .finish();
    let mut req = Request::builder()
        .method(Method::POST)
        .uri("/auth/magic-link/step-up")
        .header(
            http::header::CONTENT_TYPE,
            "application/x-www-form-urlencoded",
        )
        .header(http::header::ORIGIN, ORIGIN)
        .header(http::header::COOKIE, &cookie)
        .body(Body::from(form))
        .unwrap();
    req.extensions_mut().insert(client(3));
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{r:?}");
    assert!(
        r.body
            .contains("href=\"/auth/login?step_up=1&amp;return=%2Fsettings\""),
        "{}",
        r.body
    );
}
