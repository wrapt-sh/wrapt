//! The `/auth/*` router's shared behaviour (plan D11, task F): return-path validation, security
//! headers, escaping, the "not configured" page, and logout.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use support::password::{MAYA_EMAIL, PASSWORD, password_env, sign_in_form};
use support::web::{
    Resp, bare_env, cookie_header, get, google_env, google_env_with_ada, origin_env, post_form,
    query_param, send,
};
use support::{Fixture, authenticate, cookie_headers};
use wrapt_core::Clock;
use wrapt_identity::Authentication;

/// Already percent-encoded query values and what they decode to.
const HOSTILE_RAW: [&str; 11] = [
    "%2F%2Fevil.example",
    "//evil.example",
    "/%5Cevil.example",
    "/%5C/evil.example",
    "/%09/evil.example",
    "/%0d%0aSet-Cookie:x",
    "/%00",
    "https://evil.example",
    "javascript:alert(1)",
    "",
    "/%7Fx",
];

/// The same values decoded, for form bodies.
const HOSTILE_DECODED: [&str; 10] = [
    "//evil.example",
    "/\\evil.example",
    "/\\/evil.example",
    "/\t/evil.example",
    "/\r\nSet-Cookie:x",
    "/\u{0}",
    "https://evil.example",
    "javascript:alert(1)",
    "",
    "/\u{7f}x",
];

const GOOD_RAW: &str = "%2Ftasks%3Fview%3Dboard%23top";
const GOOD: &str = "/tasks?view=board#top";

#[tokio::test]
async fn login_redirect_validates_return_at_entry() {
    let env = google_env("http://localhost:5173").await;
    support::complete_setup_row(&env.f).await;
    for raw in HOSTILE_RAW {
        let r = send(&env.router, get(&format!("/auth/login?return={raw}"), None)).await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{raw}");
        assert_eq!(r.location(), "/auth/google?return=%2F", "{raw}");
    }
    let r = send(
        &env.router,
        get(&format!("/auth/login?return={GOOD_RAW}"), None),
    )
    .await;
    assert_eq!(
        r.location(),
        "/auth/google?return=%2Ftasks%3Fview%3Dboard%23top"
    );
    // No return at all.
    let r = send(&env.router, get("/auth/login", None)).await;
    assert_eq!(r.location(), "/auth/google?return=%2F");
}

#[tokio::test]
async fn google_stores_a_validated_return_and_the_callback_checks_it_again() {
    let env = google_env_with_ada("http://localhost:5173").await;
    for raw in HOSTILE_RAW {
        let r = send(
            &env.router,
            get(&format!("/auth/google?return={raw}"), None),
        )
        .await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{raw}");
        let stored: String = sqlx::query_scalar(
            "SELECT return_to FROM identity.oidc_login ORDER BY created_at DESC, expires_at DESC LIMIT 1",
        )
        .fetch_one(env.f.test.admin())
        .await
        .unwrap();
        assert_eq!(stored, "/", "{raw}");
    }
    sqlx::query("DELETE FROM identity.oidc_login")
        .execute(env.f.test.admin())
        .await
        .unwrap();
    let r = send(
        &env.router,
        get(&format!("/auth/google?return={GOOD_RAW}"), None),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let stored: String = sqlx::query_scalar("SELECT return_to FROM identity.oidc_login")
        .fetch_one(env.f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, GOOD);

    // A row whose stored value is hostile (written behind the router's back) still ends at `/`.
    for hostile in ["//evil.example", "https://evil.example", "/\\evil.example"] {
        sqlx::query("UPDATE identity.oidc_login SET return_to = $1")
            .bind(hostile)
            .execute(env.f.test.admin())
            .await
            .unwrap();
        let r = send(&env.router, get("/auth/google?return=%2F", None)).await;
        let state = query_param(r.location(), "state").unwrap();
        let cookie = cookie_header(&r.set_cookies());
        sqlx::query("UPDATE identity.oidc_login SET return_to = $1")
            .bind(hostile)
            .execute(env.f.test.admin())
            .await
            .unwrap();
        let authorize = url::Url::parse(r.location()).unwrap();
        let code = env.issuer.approve(&authorize);
        let uri = format!("/auth/callback?code={code}&state={state}");
        let cb = send(&env.router, get(&uri, Some(&cookie))).await;
        assert_eq!(cb.status, StatusCode::SEE_OTHER, "{hostile}: {cb:?}");
        assert_eq!(cb.location(), "/", "{hostile}");
    }
}

#[tokio::test]
async fn login_page_carries_a_validated_return_into_its_forms_and_links() {
    let (_f, router) = password_env().await;
    for decoded in HOSTILE_DECODED {
        let encoded: String = url::form_urlencoded::byte_serialize(decoded.as_bytes()).collect();
        let r = send(&router, get(&format!("/auth/login?return={encoded}"), None)).await;
        assert_eq!(r.status, StatusCode::OK, "{decoded:?}");
        assert!(
            r.body.contains("name=\"return\" value=\"/\""),
            "{decoded:?}: {}",
            r.body
        );
        assert!(!r.body.contains("evil.example") && !r.body.contains("javascript:"));
    }
    let r = send(
        &router,
        get(&format!("/auth/login?return={GOOD_RAW}"), None),
    )
    .await;
    assert!(
        r.body
            .contains("name=\"return\" value=\"/tasks?view=board#top\""),
        "{}",
        r.body
    );
}

fn assert_secure_headers(r: &Resp) {
    assert_eq!(r.header("cache-control"), "no-store");
    assert_eq!(r.header("referrer-policy"), "no-referrer");
    assert_eq!(r.header("x-content-type-options"), "nosniff");
}

fn nonce_of(r: &Resp) -> String {
    let csp = r.header("content-security-policy");
    let start = csp.find("'nonce-").expect("a nonce") + "'nonce-".len();
    let end = csp[start..].find('\'').unwrap();
    csp[start..start + end].to_owned()
}

#[tokio::test]
async fn every_response_has_the_security_headers_and_pages_a_fresh_nonce() {
    let (_f, router) = password_env().await;
    let a = send(&router, get("/auth/login", None)).await;
    let b = send(&router, get("/auth/login", None)).await;
    for r in [&a, &b] {
        assert_eq!(r.status, StatusCode::OK);
        assert_secure_headers(r);
        assert!(r.header("content-type").starts_with("text/html"));
        let nonce = nonce_of(r);
        assert!(nonce.len() >= 22);
        let csp = r.header("content-security-policy");
        assert_eq!(
            csp,
            format!(
                "default-src 'none'; style-src 'nonce-{nonce}'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
            )
        );
        assert!(r.body.contains(&format!("<style nonce=\"{nonce}\">")));
        assert!(!r.body.contains("<script"));
    }
    assert_ne!(nonce_of(&a), nonce_of(&b), "a fresh nonce per response");

    // Redirects, errors and the logout path carry the headers too.
    let env = google_env("http://localhost:5173").await;
    for uri in [
        "/auth/login",
        "/auth/google",
        "/auth/callback",
        "/auth/callback?state=x&code=y",
    ] {
        let r = send(&env.router, get(uri, None)).await;
        assert_secure_headers(&r);
    }
    let r = send(&env.router, post_form("/auth/logout", &[], &[])).await;
    assert_secure_headers(&r);
}

#[tokio::test]
async fn the_not_configured_page_names_the_variables_and_never_values() {
    let (_f, router) = bare_env().await;
    support::complete_setup_row(&_f).await;
    // The Google start route names Google's variables.
    let r = send(&router, get("/auth/google", None)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_secure_headers(&r);
    assert!(r.body.contains("WRAPT__IDENTITY__GOOGLE__CLIENT_ID"));
    assert!(r.body.contains("WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET"));
    // OS6b: the sign-in page with nothing enabled names no vendor.
    let r = send(&router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert_secure_headers(&r);
    assert!(r.body.contains("No sign-in method"), "{}", r.body);
    assert!(!r.body.contains("GOOGLE") && !r.body.contains("development sign-in"));
    // Only one of the two set is still "not configured", and the set value is never shown.
    let mut cfg = support::base_config();
    cfg.google.client_id = "only-the-id.example".to_owned();
    let f = support::fixture_with(cfg, vec![]).await;
    support::complete_setup_row(&f).await;
    let router = f.identity.router();
    let r = send(&router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE);
    assert!(!r.body.contains("only-the-id.example"));
}

/// A signed-in session and its CSRF token.
async fn signed_in(f: &Fixture) -> (String, String) {
    f.identity.seed_users(&support::seeds()).await.unwrap();
    let s = support::sign_in(f, support::TOM).await;
    (s.set_cookie, s.info.csrf_token)
}

const ORIGIN: &str = "http://localhost:5173";

#[tokio::test]
async fn logout_needs_the_csrf_token_and_the_origin() {
    let (f, router) = origin_env(ORIGIN).await;
    let (set_cookie, csrf) = signed_in(&f).await;
    let cookie = cookie_header(std::slice::from_ref(&set_cookie));
    let alive = || async {
        matches!(
            authenticate(&f.identity, &cookie_headers(&set_cookie))
                .await
                .unwrap(),
            Authentication::Session { .. }
        )
    };
    let with = |fields: &[(&str, &str)], extra: &[(&str, &str)]| {
        let mut headers = vec![("cookie", cookie.as_str())];
        headers.extend_from_slice(extra);
        post_form("/auth/logout", fields, &headers)
    };

    // Missing token, wrong token, foreign origin, no origin and no fetch metadata, wrong scheme.
    for (name, req) in [
        ("no token", with(&[], &[("origin", ORIGIN)])),
        (
            "wrong token",
            with(&[("csrf", "nope")], &[("origin", ORIGIN)]),
        ),
        (
            "wrong header token",
            with(&[], &[("origin", ORIGIN), ("x-csrf-token", "nope")]),
        ),
        (
            "foreign origin",
            with(
                &[("csrf", csrf.as_str())],
                &[("origin", "https://evil.example")],
            ),
        ),
        (
            "wrong scheme",
            with(
                &[("csrf", csrf.as_str())],
                &[("origin", "https://localhost:5173")],
            ),
        ),
        ("no origin", with(&[("csrf", csrf.as_str())], &[])),
        (
            "cross-site fetch",
            with(
                &[("csrf", csrf.as_str())],
                &[("sec-fetch-site", "cross-site")],
            ),
        ),
        (
            "null origin, cross-site fetch",
            with(
                &[("csrf", csrf.as_str())],
                &[("origin", "null"), ("sec-fetch-site", "cross-site")],
            ),
        ),
    ] {
        let r = send(&router, req).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{name}: {r:?}");
        assert!(r.set_cookies().is_empty(), "{name}");
        assert!(alive().await, "{name}: the session must survive");
    }

    // The form field and the header both work; Sec-Fetch-Site covers a missing Origin.
    let r = send(
        &router,
        with(&[("csrf", csrf.as_str())], &[("origin", ORIGIN)]),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/auth/login");
    let cleared = r.set_cookie("wrapt_session").unwrap();
    assert!(cleared.contains("Max-Age=0") && cleared.starts_with("wrapt_session=;"));
    assert!(!alive().await, "the session is revoked");

    // A browser's form post from a `no-referrer` page: `Origin: null`, same-origin fetch metadata.
    let (set_cookie3, csrf3) = signed_in(&f).await;
    let cookie3 = cookie_header(std::slice::from_ref(&set_cookie3));
    let req = post_form(
        "/auth/logout",
        &[("csrf", csrf3.as_str())],
        &[
            ("cookie", &cookie3),
            ("origin", "null"),
            ("sec-fetch-site", "same-origin"),
        ],
    );
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert!(matches!(
        authenticate(&f.identity, &cookie_headers(&set_cookie3))
            .await
            .unwrap(),
        Authentication::Anonymous
    ));

    let (set_cookie2, csrf2) = signed_in(&f).await;
    let cookie2 = cookie_header(std::slice::from_ref(&set_cookie2));
    let req = post_form(
        "/auth/logout",
        &[],
        &[
            ("cookie", &cookie2),
            ("x-csrf-token", &csrf2),
            ("sec-fetch-site", "same-origin"),
        ],
    );
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert!(matches!(
        authenticate(&f.identity, &cookie_headers(&set_cookie2))
            .await
            .unwrap(),
        Authentication::Anonymous
    ));
}

#[tokio::test]
async fn logout_without_a_session_clears_the_cookie_and_redirects() {
    let (_f, router) = origin_env(ORIGIN).await;
    let r = send(
        &router,
        post_form("/auth/logout", &[], &[("origin", ORIGIN)]),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/auth/login");
    assert!(r.set_cookie("wrapt_session").unwrap().contains("Max-Age=0"));
    // A stale cookie is the same.
    let r = send(
        &router,
        post_form(
            "/auth/logout",
            &[],
            &[
                ("origin", ORIGIN),
                (
                    "cookie",
                    "wrapt_session=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA",
                ),
            ],
        ),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(r.set_cookie("wrapt_session").unwrap().contains("Max-Age=0"));
}

#[tokio::test]
async fn unknown_paths_and_methods_are_refused() {
    let (_f, router) = origin_env(ORIGIN).await;
    let r = send(&router, get("/auth/nothing", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = send(&router, get("/auth/logout", None)).await;
    assert_eq!(r.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_secure_headers(&r);
}

/// A membership provider that fails with `error` while `failing` is set.
struct Flaky {
    failing: std::sync::atomic::AtomicBool,
    error: fn() -> wrapt_identity::IdentityError,
}

impl wrapt_identity::MembershipProvider for Flaky {
    fn sets_for(
        &self,
        _user: wrapt_core::id::UserId,
    ) -> futures_core::future::BoxFuture<'_, Result<Vec<uuid::Uuid>, wrapt_identity::IdentityError>>
    {
        Box::pin(async move {
            if self.failing.load(std::sync::atomic::Ordering::SeqCst) {
                Err((self.error)())
            } else {
                Ok(vec![])
            }
        })
    }
}

async fn session_revoked(f: &Fixture) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT revoked_at IS NOT NULL FROM identity.session")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn logout_does_not_skip_the_checks_or_revoke_when_the_session_cannot_be_resolved() {
    use std::sync::atomic::Ordering::SeqCst;
    type Make = fn() -> wrapt_identity::IdentityError;
    for (error, expected) in [
        (
            (|| wrapt_identity::IdentityError::ServiceUnavailable("membership is down")) as Make,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
        (
            (|| wrapt_identity::IdentityError::Internal("boom")) as Make,
            StatusCode::INTERNAL_SERVER_ERROR,
        ),
    ] {
        let provider = std::sync::Arc::new(Flaky {
            failing: false.into(),
            error,
        });
        let f = support::fixture_with(support::base_config(), vec![provider.clone()]).await;
        let router = f.identity.router();
        let (set_cookie, csrf) = signed_in(&f).await;
        let cookie = cookie_header(std::slice::from_ref(&set_cookie));

        // Past the credential cache, with the provider down: the request is neither trusted nor
        // anonymous. No token, a foreign origin, a stray Authorization header: all the same.
        support::advance(&f, 120);
        provider.failing.store(true, SeqCst);
        for extra in [
            vec![
                ("cookie", cookie.as_str()),
                ("origin", "https://evil.example"),
            ],
            vec![("cookie", cookie.as_str())],
            vec![
                ("cookie", cookie.as_str()),
                ("origin", ORIGIN),
                ("authorization", "Bearer nope"),
            ],
        ] {
            let r = send(&router, post_form("/auth/logout", &[], &extra)).await;
            assert_eq!(r.status, expected, "{r:?}");
            assert!(
                r.set_cookies().is_empty(),
                "the cookie is left alone: {r:?}"
            );
        }
        assert!(!session_revoked(&f).await, "the session must survive");

        // With the provider back, the missing token is a plain refusal and still revokes nothing.
        provider.failing.store(false, SeqCst);
        let r = send(
            &router,
            post_form(
                "/auth/logout",
                &[],
                &[("cookie", &cookie), ("origin", ORIGIN)],
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
        assert!(r.set_cookies().is_empty());
        assert!(!session_revoked(&f).await);

        // A stray Authorization header does not matter once the token and origin are right.
        let r = send(
            &router,
            post_form(
                "/auth/logout",
                &[("csrf", csrf.as_str())],
                &[
                    ("cookie", &cookie),
                    ("origin", ORIGIN),
                    ("authorization", "Bearer nope"),
                ],
            ),
        )
        .await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
        assert!(session_revoked(&f).await);
    }
}

// --- step-up through the login page (KR10a D23) ---------------------------------------------

#[tokio::test]
async fn login_with_step_up_goes_to_google_with_step_up_and_the_same_return() {
    let env = google_env("http://localhost:5173").await;
    support::complete_setup_row(&env.f).await;
    let r = send(
        &env.router,
        get(&format!("/auth/login?step_up=1&return={GOOD_RAW}"), None),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(
        r.location(),
        "/auth/google?step_up=1&return=%2Ftasks%3Fview%3Dboard%23top"
    );
    // Without a return, the root.
    let r = send(&env.router, get("/auth/login?step_up=1", None)).await;
    assert_eq!(r.location(), "/auth/google?step_up=1&return=%2F");
    // Any other value is no step-up.
    let r = send(&env.router, get("/auth/login?step_up=0", None)).await;
    assert_eq!(r.location(), "/auth/google?return=%2F");
}

#[tokio::test]
async fn login_with_step_up_re_resolves_a_hostile_return() {
    let env = google_env("http://localhost:5173").await;
    support::complete_setup_row(&env.f).await;
    for raw in HOSTILE_RAW {
        let r = send(
            &env.router,
            get(&format!("/auth/login?step_up=1&return={raw}"), None),
        )
        .await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{raw}");
        assert_eq!(r.location(), "/auth/google?step_up=1&return=%2F", "{raw}");
    }
}

#[tokio::test]
async fn the_step_up_redirect_asks_google_for_a_fresh_sign_in() {
    let env = google_env("http://localhost:5173").await;
    support::complete_setup_row(&env.f).await;
    let login = send(
        &env.router,
        get("/auth/login?step_up=1&return=%2Fadmin", None),
    )
    .await;
    let google = send(&env.router, get(login.location(), None)).await;
    assert_eq!(google.status, StatusCode::SEE_OTHER, "{google:?}");
    assert_eq!(
        query_param(google.location(), "max_age").as_deref(),
        Some("0")
    );
    assert_eq!(
        query_param(google.location(), "prompt").as_deref(),
        Some("login")
    );
}

#[tokio::test]
async fn with_only_the_password_step_up_renders_the_page_and_a_new_session_is_fresh() {
    let (f, router) = password_env().await;
    let page = send(&router, get("/auth/login?step_up=1&return=%2Fadmin", None)).await;
    assert_eq!(page.status, StatusCode::OK, "{page:?}");
    assert!(page.body.contains("action=\"/auth/password/sign-in\""));
    assert!(page.body.contains("name=\"return\" value=\"/admin\""));

    // Signing in again, a quarter of an hour later, starts a session whose `auth_time` is now.
    let first = send(&router, sign_in_form(MAYA_EMAIL, PASSWORD, 5)).await;
    assert_eq!(first.status, StatusCode::SEE_OTHER, "{first:?}");
    f.clock.advance(jiff::SignedDuration::from_secs(16 * 60));
    let stale = authenticate(
        &f.identity,
        &cookie_headers(&first.set_cookie("wrapt_session").unwrap()),
    )
    .await
    .unwrap();
    assert!(
        wrapt_authz::require_step_up(stale.principal().unwrap(), f.clock.now()).is_err(),
        "the old session is no longer fresh"
    );

    let again = send(&router, sign_in_form(MAYA_EMAIL, PASSWORD, 5)).await;
    let fresh = authenticate(
        &f.identity,
        &cookie_headers(&again.set_cookie("wrapt_session").unwrap()),
    )
    .await
    .unwrap();
    assert!(wrapt_authz::require_step_up(fresh.principal().unwrap(), f.clock.now()).is_ok());
}
