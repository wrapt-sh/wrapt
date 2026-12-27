//! The provider test at the new address (OV4f plan D7): the authorization carries the
//! provider's callback at the target origin, and the exchange passes only with that redirect, the
//! provider's credentials and the PKCE verifier. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::TOM;
use support::generic::multi_with;
use url::Url;
use wrapt_identity::IdentityError;
use wrapt_identity::move_provider_test::MoveTestFailure;

const NEW: &str = "https://new.wrapt.example";

#[tokio::test]
async fn a_database_provider_passes_with_the_redirect_at_the_target_origin() {
    let m = multi_with(false, |_| {}).await;
    let acme = m.provider("acme", &m.a, true).await;
    let start =
        m.f.identity
            .move_test_authorize(&m.admin(), acme, NEW)
            .await
            .unwrap();
    assert_eq!(
        start.redirect_uri,
        "https://new.wrapt.example/auth/oidc/acme/callback"
    );
    let url = Url::parse(&start.authorize_url).unwrap();
    let q: std::collections::HashMap<_, _> = url.query_pairs().into_owned().collect();
    assert_eq!(q["redirect_uri"], start.redirect_uri);
    assert_eq!(q["state"], start.state);
    let code = m.a.approve(&url);
    m.f.identity
        .move_test_exchange(acme, NEW, &code, &start.verifier)
        .await
        .unwrap();
    // A code is single use.
    let again =
        m.f.identity
            .move_test_exchange(acme, NEW, &code, &start.verifier)
            .await;
    assert_eq!(again, Err(MoveTestFailure::Refused));
}

#[tokio::test]
async fn the_exchange_is_refused_for_another_redirect_or_a_wrong_verifier() {
    let m = multi_with(false, |_| {}).await;
    let acme = m.provider("acme", &m.a, true).await;
    let start =
        m.f.identity
            .move_test_authorize(&m.admin(), acme, NEW)
            .await
            .unwrap();
    let url = Url::parse(&start.authorize_url).unwrap();
    // The code was granted for the new address: the old one is refused by the issuer.
    let code = m.a.approve(&url);
    assert_eq!(
        m.f.identity
            .move_test_exchange(acme, "http://localhost:5173", &code, &start.verifier)
            .await,
        Err(MoveTestFailure::Refused)
    );
    let code = m.a.approve(&url);
    assert_eq!(
        m.f.identity
            .move_test_exchange(acme, NEW, &code, "not-the-verifier")
            .await,
        Err(MoveTestFailure::Refused)
    );
}

#[tokio::test]
async fn an_unreachable_issuer_is_unavailable_and_a_file_provider_is_left_to_the_target() {
    let m = multi_with(true, |_| {}).await;
    let list = m.f.identity.list_auth_providers(&m.admin()).await.unwrap();
    let google = list
        .iter()
        .find(|p| p.slug == "google")
        .unwrap()
        .id
        .unwrap();
    // Google's authorization is built here with the Google callback at the target.
    let start =
        m.f.identity
            .move_test_authorize(&m.admin(), google, NEW)
            .await
            .unwrap();
    assert_eq!(
        start.redirect_uri,
        "https://new.wrapt.example/auth/callback"
    );
    // ... but the code is exchanged by the target with its own credentials.
    let code = m.a.approve(&Url::parse(&start.authorize_url).unwrap());
    assert_eq!(
        m.f.identity
            .move_test_exchange(google, NEW, &code, &start.verifier)
            .await,
        Err(MoveTestFailure::NotExchangeableHere)
    );

    let acme = m.provider("acme", &m.b, true).await;
    let start =
        m.f.identity
            .move_test_authorize(&m.admin(), acme, NEW)
            .await
            .unwrap();
    let code = m.b.approve(&Url::parse(&start.authorize_url).unwrap());
    m.b.set_down(true);
    // Discovery is cached: take the cache out of play by moving to a provider revision.
    m.update(
        acme,
        wrapt_identity::UpdateAuthProvider {
            display_name: Some("Acme again".to_owned()),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(
        m.f.identity
            .move_test_exchange(acme, NEW, &code, &start.verifier)
            .await,
        Err(MoveTestFailure::Unavailable)
    );
}

#[tokio::test]
async fn only_an_admin_starts_a_test_and_an_origin_must_be_an_origin() {
    let m = multi_with(false, |_| {}).await;
    let acme = m.provider("acme", &m.a, true).await;
    let member = support::member_cx(&m.f, TOM);
    let r = m.f.identity.move_test_authorize(&member, acme, NEW).await;
    assert!(matches!(r, Err(IdentityError::NotFound)), "{r:?}");
    let r =
        m.f.identity
            .move_test_authorize(&m.admin(), acme, "https://new.wrapt.example/path")
            .await;
    assert!(matches!(r, Err(IdentityError::Invalid(_))), "{r:?}");
    let r =
        m.f.identity
            .move_test_authorize(&m.admin(), uuid::Uuid::now_v7(), NEW)
            .await;
    assert!(matches!(r, Err(IdentityError::NotFound)), "{r:?}");
}
