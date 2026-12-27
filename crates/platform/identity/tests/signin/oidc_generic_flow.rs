//! The generic OIDC sign-in through the registry (OS6b, ADR-0120 section 3): two local issuers,
//! the start and callback routes of a database provider, state and cache isolation between
//! providers, and the Google routes staying as they were. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use support::fake_issuer::{AuthTime, CLIENT_ID, Key};
use support::generic::{Begun, Multi, begin, callback, multi, multi_with, sign_in, urlencode};
use support::web::{get, send};
use support::{authenticate, cookie_headers};
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_identity::{Authentication, UpdateAuthProvider};

const ADA: &str = "ada@wrapt.example";

async fn session_row(m: &Multi) -> (String, Option<Uuid>) {
    sqlx::query_as("SELECT sign_in_method, provider_id FROM identity.session")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap()
}

fn param(b: &Begun, name: &str) -> Option<String> {
    b.authorize
        .query_pairs()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.into_owned())
}

#[tokio::test]
async fn a_database_provider_signs_a_person_in_with_an_oidc_session() {
    let m = multi(false).await;
    let id = m.provider("acme", &m.a, true).await;
    m.member(ADA, Role::Member).await;

    let b = begin(&m, "/auth/oidc/acme?return=%2Ftasks").await;
    assert!(
        b.authorize
            .as_str()
            .starts_with(&format!("{}/authorize", m.a.issuer()))
    );
    assert_eq!(param(&b, "client_id").as_deref(), Some(CLIENT_ID));
    assert_eq!(param(&b, "response_type").as_deref(), Some("code"));
    assert_eq!(param(&b, "code_challenge_method").as_deref(), Some("S256"));
    assert!(param(&b, "code_challenge").is_some() && param(&b, "nonce").is_some());
    assert_eq!(
        param(&b, "redirect_uri").as_deref(),
        Some("http://localhost:5173/auth/oidc/acme/callback")
    );
    assert_eq!(
        param(&b, "scope").as_deref(),
        Some("openid email profile"),
        "the scopes come from the row"
    );
    assert!(
        param(&b, "hd").is_none(),
        "hd is for the Google preset only"
    );
    assert!(param(&b, "max_age").is_none() && param(&b, "prompt").is_none());
    let started: Option<Uuid> = sqlx::query_scalar("SELECT provider_id FROM identity.oidc_login")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        started,
        Some(id),
        "the login records which provider began it"
    );

    let code = m.a.approve(&b.authorize);
    let cb = callback(&m, "/auth/oidc/acme/callback", &code, &b).await;
    assert_eq!(cb.status, StatusCode::SEE_OTHER, "{cb:?}");
    assert_eq!(cb.location(), "/tasks");
    let session = cb.set_cookie("wrapt_session").expect("a session cookie");
    assert!(
        cb.set_cookie("wrapt_oidc")
            .is_some_and(|c| c.starts_with("wrapt_oidc=;"))
    );
    assert_eq!(session_row(&m).await, ("oidc".to_owned(), Some(id)));
    let auth = authenticate(&m.f.identity, &cookie_headers(&session))
        .await
        .unwrap();
    assert!(matches!(auth, Authentication::Session { .. }));
}

#[tokio::test]
async fn scopes_and_step_up_follow_the_provider_row() {
    let m = multi(false).await;
    let id = m.provider("acme", &m.a, true).await;
    m.update(
        id,
        UpdateAuthProvider {
            scopes: Some(vec!["openid".to_owned(), "email".to_owned()]),
            ..UpdateAuthProvider::default()
        },
    )
    .await;
    let b = begin(&m, "/auth/oidc/acme?step_up=1").await;
    assert_eq!(param(&b, "scope").as_deref(), Some("openid email"));
    assert_eq!(param(&b, "max_age").as_deref(), Some("0"));
    assert_eq!(param(&b, "prompt").as_deref(), Some("login"));
}

#[tokio::test]
async fn an_unverified_email_is_refused_and_creates_nobody() {
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    m.a.update(|s| {
        s.email = "boss@wrapt.example".to_owned();
        s.email_verified = false;
    });
    let before = m.users().await;
    let r = sign_in(&m, "acme", &m.a).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(m.users().await, before);
    assert_eq!(m.sessions().await, 0);
}

#[tokio::test]
async fn a_disabled_or_unknown_or_password_provider_is_not_found() {
    // Password sign-in is on so the provider can be turned off (the last way in stays).
    let m = multi_with(false, |c| c.password.enabled = true).await;
    let id = m.provider("acme", &m.a, true).await;
    m.member(ADA, Role::Member).await;
    let b = begin(&m, "/auth/oidc/acme").await;
    let code = m.a.approve(&b.authorize);
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), id, false, None)
        .await
        .unwrap();
    for uri in [
        "/auth/oidc/acme",
        "/auth/oidc/nobody",
        "/auth/oidc/password",
        "/auth/oidc/google",
    ] {
        let r = send(&m.router, get(uri, None)).await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{uri}");
    }
    let uri = format!(
        "/auth/oidc/acme/callback?code={}&state={}",
        urlencode(&code),
        urlencode(&b.state)
    );
    let r = send(&m.router, get(&uri, Some(&b.cookie))).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let r = send(
        &m.router,
        get("/auth/oidc/nobody/callback?code=x&state=y", None),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(m.sessions().await, 0);
}

#[tokio::test]
async fn a_state_of_one_provider_is_refused_at_another_providers_callback() {
    let m = multi(true).await;
    m.provider("acme-a", &m.a, true).await;
    m.provider("acme-b", &m.b, true).await;
    m.member(ADA, Role::Member).await;

    let began = begin(&m, "/auth/oidc/acme-a").await;
    let code = m.a.approve(&began.authorize);
    let r = callback(&m, "/auth/oidc/acme-b/callback", &code, &began).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(m.sessions().await, 0);

    // The refused state is spent: even the right callback cannot use it afterwards.
    let r = callback(&m, "/auth/oidc/acme-a/callback", &code, &began).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // Google's callback refuses a generic provider's state, and the other way round.
    let began = begin(&m, "/auth/oidc/acme-a").await;
    let code = m.a.approve(&began.authorize);
    let r = callback(&m, "/auth/callback", &code, &began).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    let began = begin(&m, "/auth/google").await;
    let code = m.a.approve(&began.authorize);
    let r = callback(&m, "/auth/oidc/acme-a/callback", &code, &began).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{r:?}");
    assert_eq!(m.sessions().await, 0);
}

#[tokio::test]
async fn each_provider_keeps_its_own_discovery_and_a_changed_client_id_discovers_again() {
    let m = multi(false).await;
    let a = m.provider("acme-a", &m.a, true).await;
    m.provider("acme-b", &m.b, true).await;
    m.member(ADA, Role::Member).await;

    let r = sign_in(&m, "acme-a", &m.a).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!((m.a.discovery_hits(), m.b.discovery_hits()), (1, 0));
    let r = sign_in(&m, "acme-b", &m.b).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!((m.a.discovery_hits(), m.b.discovery_hits()), (1, 1));
    sign_in(&m, "acme-a", &m.a).await;
    assert_eq!(
        (m.a.discovery_hits(), m.b.discovery_hits()),
        (1, 1),
        "both are cached"
    );

    m.update(
        a,
        UpdateAuthProvider {
            client_id: Some("another-client.example".to_owned()),
            ..UpdateAuthProvider::default()
        },
    )
    .await;
    let b = begin(&m, "/auth/oidc/acme-a").await;
    assert_eq!(m.a.discovery_hits(), 2, "a new revision discovers again");
    assert_eq!(m.b.discovery_hits(), 1);
    assert_eq!(
        b.authorize
            .query_pairs()
            .find(|(k, _)| k == "client_id")
            .unwrap()
            .1,
        "another-client.example"
    );
}

#[tokio::test]
async fn an_issuer_that_is_down_is_unavailable_and_another_provider_still_works() {
    let m = multi(false).await;
    m.provider("acme-a", &m.a, true).await;
    m.provider("acme-b", &m.b, true).await;
    m.a.set_down(true);
    let r = send(&m.router, get("/auth/oidc/acme-a", None)).await;
    assert_eq!(r.status, StatusCode::SERVICE_UNAVAILABLE, "{r:?}");
    assert!(!r.body.contains(&m.a.issuer()), "the issuer is not shown");
    let r = send(&m.router, get("/auth/oidc/acme-b", None)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn a_rotated_key_is_refetched_once_per_provider() {
    let m = multi(false).await;
    m.provider("acme-a", &m.a, true).await;
    m.provider("acme-b", &m.b, true).await;
    m.member(ADA, Role::Member).await;
    sign_in(&m, "acme-a", &m.a).await;
    sign_in(&m, "acme-b", &m.b).await;
    assert_eq!((m.a.jwks_hits(), m.b.jwks_hits()), (1, 1));

    m.a.set_jwks(vec![Key::Other]);
    m.a.update(|s| s.sign_with = Key::Other);
    let r = sign_in(&m, "acme-a", &m.a).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!((m.a.jwks_hits(), m.b.jwks_hits()), (2, 1));
    m.a.update(|s| s.kid = Some("ghost".into()));
    let r = sign_in(&m, "acme-a", &m.a).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    assert_eq!(m.a.jwks_hits(), 3, "one refetch only");
}

#[tokio::test]
async fn a_fresh_auth_time_passes_step_up_for_a_generic_provider() {
    use wrapt_core::time::Clock as _;
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    m.member(ADA, Role::Member).await;
    let now = m.f.clock.now().as_jiff().as_second();
    m.a.update(|s| s.auth_time = AuthTime::At(now));
    let b = begin(&m, "/auth/oidc/acme?step_up=1").await;
    let code = m.a.approve(&b.authorize);
    let r = callback(&m, "/auth/oidc/acme/callback", &code, &b).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    let session = r.set_cookie("wrapt_session").unwrap();
    let Authentication::Session { principal, .. } =
        authenticate(&m.f.identity, &cookie_headers(&session))
            .await
            .unwrap()
    else {
        panic!("a session");
    };
    assert!(wrapt_authz::require_step_up(&principal, m.f.clock.now()).is_ok());
}

/// The Google row's `trusted_for_email` switched off by an admin (the virtual row is stored first).
async fn distrust_google(m: &Multi) {
    let admin = m.admin();
    let google =
        m.f.identity
            .list_auth_providers(&admin)
            .await
            .unwrap()
            .into_iter()
            .find(|p| p.slug == "google")
            .unwrap();
    let id = match google.id {
        Some(id) => id,
        None => {
            m.f.identity
                .effective_providers()
                .await
                .unwrap()
                .into_iter()
                .find(|p| p.slug == "google")
                .and_then(|p| p.id)
                .expect("the google row is stored")
        }
    };
    m.update(
        id,
        UpdateAuthProvider {
            trusted_for_email: Some(false),
            ..UpdateAuthProvider::default()
        },
    )
    .await;
}

async fn google_sign_in(m: &Multi) -> support::web::Resp {
    let b = begin(m, "/auth/google").await;
    let code = m.a.approve(&b.authorize);
    callback(m, "/auth/callback", &code, &b).await
}

#[tokio::test]
async fn an_untrusted_google_never_matches_an_account_by_email() {
    let m = multi(true).await;
    m.member(ADA, Role::Member).await;
    distrust_google(&m).await;
    let r = google_sign_in(&m).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert_eq!(m.sessions().await, 0);
    let sub: Option<String> =
        sqlx::query_scalar("SELECT google_sub FROM identity.\"user\" WHERE email = $1")
            .bind(ADA)
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert!(sub.is_none(), "nothing was linked");
}

#[tokio::test]
async fn an_untrusted_google_mints_no_bootstrap_admin() {
    let m = multi(true).await;
    distrust_google(&m).await;
    m.a.update(|s| s.email = "boss@wrapt.example".to_owned());
    let before = m.users().await;
    let r = google_sign_in(&m).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/login/refused?reason=not_invited");
    assert_eq!(m.users().await, before);
    assert_eq!(m.sessions().await, 0);
}

#[tokio::test]
async fn an_untrusted_google_still_signs_in_a_person_linked_by_subject() {
    let m = multi(true).await;
    m.member(ADA, Role::Member).await;
    let r = google_sign_in(&m).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    distrust_google(&m).await;
    let r = google_sign_in(&m).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
}
