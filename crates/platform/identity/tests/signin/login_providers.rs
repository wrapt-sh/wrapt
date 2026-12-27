//! `/auth/login` over the provider registry (OS6b, ADR-0120 section 3): the single-provider
//! redirect, the chooser, the not-configured page and the step-up back to the provider of the
//! session; plus the Google read-through, which must work with an empty registry. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use support::generic::{Multi, begin, callback, multi, multi_with, sign_in};
use support::web::{get, query_param, send};
use support::{authenticate, cookie_headers};
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock as _;
use wrapt_identity::{Authentication, SignInMethod, StartSession, UpdateAuthProvider};

const ADA: &str = "ada@wrapt.example";

/// A session of `user` by `method`, fresh at the fixture clock.
async fn session_of(m: &Multi, method: SignInMethod, provider: Option<Uuid>) -> String {
    let user = m.member(ADA, Role::Member).await;
    let mut start = StartSession::new(user, method);
    start.auth_time = Some(m.f.clock.now());
    start.provider_id = provider;
    let s = m.f.identity.start_session(start).await.unwrap();
    s.set_cookie.split(';').next().unwrap().to_owned()
}

#[tokio::test]
async fn google_from_the_configuration_works_with_an_empty_registry_and_after_seeding() {
    let m = multi(true).await;
    m.member(ADA, Role::Member).await;
    let rows = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM identity.auth_provider")
            .fetch_one(m.f.test.admin())
            .await
            .unwrap()
    };
    for seeded in [false, true] {
        if seeded {
            m.f.identity.list_auth_providers(&m.admin()).await.unwrap();
            assert_eq!(rows().await, 2, "the registry is seeded");
        } else {
            assert_eq!(rows().await, 0, "the registry is empty");
        }
        let login = send(&m.router, get("/auth/login?return=%2Ftasks", None)).await;
        assert_eq!(login.status, StatusCode::SEE_OTHER, "{login:?}");
        assert_eq!(login.location(), "/auth/google?return=%2Ftasks");

        let b = begin(&m, "/auth/google?return=%2Ftasks").await;
        assert!(b.authorize.as_str().starts_with(&m.a.authorize_endpoint()));
        assert_eq!(
            query_param(b.authorize.as_str(), "redirect_uri").as_deref(),
            Some("http://localhost:5173/auth/callback"),
            "the Google redirect URI does not change"
        );
        assert_eq!(
            query_param(b.authorize.as_str(), "hd").as_deref(),
            Some("wrapt.example")
        );
        assert_eq!(
            query_param(b.authorize.as_str(), "scope").as_deref(),
            Some("openid email profile")
        );
        let code = m.a.approve(&b.authorize);
        let cb = callback(&m, "/auth/callback", &code, &b).await;
        assert_eq!(cb.status, StatusCode::SEE_OTHER, "{cb:?}");
        assert_eq!(cb.location(), "/tasks");
        let method: String = sqlx::query_scalar(
            "SELECT sign_in_method FROM identity.session ORDER BY created_at DESC LIMIT 1",
        )
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
        assert_eq!(method, "google");
    }
    let provider: Option<Uuid> = sqlx::query_scalar(
        "SELECT provider_id FROM identity.session ORDER BY created_at DESC LIMIT 1",
    )
    .fetch_one(m.f.test.admin())
    .await
    .unwrap();
    assert!(
        provider.is_none(),
        "a Google session carries no provider id"
    );
}

#[tokio::test]
async fn one_enabled_external_provider_and_nothing_else_redirects_to_it() {
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    let r = send(&m.router, get("/auth/login?return=%2Ftasks", None)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/auth/oidc/acme?return=%2Ftasks");
    let r = send(&m.router, get("/auth/login?step_up=1&return=%2F", None)).await;
    assert_eq!(r.location(), "/auth/oidc/acme?step_up=1&return=%2F");
}

#[tokio::test]
async fn several_providers_make_a_chooser_in_display_order_with_escaped_names() {
    let m = multi(true).await;
    let acme = m.provider("acme", &m.b, true).await;
    m.update(
        acme,
        UpdateAuthProvider {
            display_name: Some("<b>Acme</b> & Co".to_owned()),
            display_order: Some(5),
            ..UpdateAuthProvider::default()
        },
    )
    .await;
    let r = send(&m.router, get("/auth/login?return=%2Ftasks", None)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    assert!(!r.body.contains("<b>Acme"), "{}", r.body);
    assert!(
        r.body.contains("&lt;b&gt;Acme&lt;/b&gt; &amp; Co"),
        "{}",
        r.body
    );
    let acme_at = r
        .body
        .find("href=\"/auth/oidc/acme?return=%2Ftasks\"")
        .unwrap();
    let google_at = r
        .body
        .find("href=\"/auth/google?return=%2Ftasks\"")
        .unwrap();
    assert!(
        acme_at < google_at,
        "display_order 5 sorts before Google's 10"
    );

    // A disabled provider is not listed.
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), acme, false, None)
        .await
        .unwrap();
    let r = send(&m.router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "one left: redirect");
    assert_eq!(r.location(), "/auth/google?return=%2F");
}

#[tokio::test]
async fn a_provider_beside_the_password_is_a_chooser_too() {
    let m = multi_with(false, |c| c.password.enabled = true).await;
    m.provider("acme", &m.a, true).await;
    let r = send(&m.router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.body.contains("/auth/oidc/acme"));
    assert!(r.body.contains("/auth/password/sign-in"));
}

#[tokio::test]
async fn the_password_routes_follow_the_registry_row() {
    let m = multi(false).await;
    let r = send(&m.router, get("/auth/password/reset", None)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "the flag defaults to off");
    let list = m.f.identity.list_auth_providers(&m.admin()).await.unwrap();
    let password = list
        .iter()
        .find(|p| p.slug == "password")
        .unwrap()
        .id
        .unwrap();
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), password, true, None)
        .await
        .unwrap();
    let r = send(&m.router, get("/auth/password/reset", None)).await;
    assert_ne!(
        r.status,
        StatusCode::NOT_FOUND,
        "an explicit row beats the flag"
    );
    let login = send(&m.router, get("/auth/login", None)).await;
    assert_eq!(login.status, StatusCode::OK);
    assert!(login.body.contains("/auth/password/sign-in"));
}

#[tokio::test]
async fn with_nothing_enabled_the_page_says_so_and_names_no_vendor() {
    let m = multi(false).await;
    let r = send(&m.router, get("/auth/login", None)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{r:?}");
    assert!(r.body.contains("No sign-in method"), "{}", r.body);
    assert!(
        !r.body.contains("Google") && !r.body.contains("GOOGLE"),
        "{}",
        r.body
    );
}

#[tokio::test]
async fn a_step_up_returns_to_the_provider_of_the_session() {
    let m = multi(true).await;
    let acme = m.provider("acme", &m.b, true).await;

    let oidc = session_of(&m, SignInMethod::Oidc, Some(acme)).await;
    let r = send(
        &m.router,
        get("/auth/login?step_up=1&return=%2Fsettings", Some(&oidc)),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/auth/oidc/acme?step_up=1&return=%2Fsettings");
    let started = send(&m.router, get(r.location(), None)).await;
    assert_eq!(
        query_param(started.location(), "max_age").as_deref(),
        Some("0")
    );
    assert!(started.location().starts_with(&m.b.authorize_endpoint()));

    // A Google session still goes to Google.
    let m2 = multi(true).await;
    m2.provider("acme", &m2.b, true).await;
    let google = session_of(&m2, SignInMethod::Google, None).await;
    let r = send(
        &m2.router,
        get("/auth/login?step_up=1&return=%2F", Some(&google)),
    )
    .await;
    assert_eq!(r.location(), "/auth/google?step_up=1&return=%2F");
}

#[tokio::test]
async fn a_step_up_of_a_session_whose_provider_is_gone_falls_back_to_the_chooser() {
    let m = multi(true).await;
    let acme = m.provider("acme", &m.b, true).await;
    let oidc = session_of(&m, SignInMethod::Oidc, Some(acme)).await;
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), acme, false, None)
        .await
        .unwrap();
    let r = send(
        &m.router,
        get("/auth/login?step_up=1&return=%2F", Some(&oidc)),
    )
    .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/auth/google?step_up=1&return=%2F");
}

#[tokio::test]
async fn a_generic_sign_in_end_to_end_then_a_step_up_from_that_session() {
    let m = multi(false).await;
    let acme = m.provider("acme", &m.a, true).await;
    m.provider("other", &m.b, true).await;
    m.member(ADA, Role::Member).await;
    let r = sign_in(&m, "acme", &m.a).await;
    let cookie = r.set_cookie("wrapt_session").unwrap();
    let pair = cookie.split(';').next().unwrap().to_owned();
    let auth = authenticate(&m.f.identity, &cookie_headers(&cookie))
        .await
        .unwrap();
    assert!(matches!(auth, Authentication::Session { .. }));
    let r = send(
        &m.router,
        get("/auth/login?step_up=1&return=%2F", Some(&pair)),
    )
    .await;
    assert_eq!(r.location(), "/auth/oidc/acme?step_up=1&return=%2F");
    let _ = acme;
}
