//! What a caller who was let in earlier may still do (`Identity::current`): the credential must
//! live, the person must be active, and the limits of the credential stay. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Fixture, MAYA, TOM, admin_cx, authenticate, bearer, cookie_headers, fixture};
use support::{member_cx, seeds, sign_in};
use uuid::Uuid;
use wrapt_core::principal::Principal;
use wrapt_identity::{CreatePat, PluginAccountSpec, UserStatus};
use wrapt_testkit::system_ctx;

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f
}

/// The caller of a request with these headers, and the id of its credential.
async fn caller(f: &Fixture, headers: &http::HeaderMap) -> (Principal, Option<Uuid>) {
    let who = authenticate(&f.identity, headers).await.unwrap();
    (who.principal().unwrap().clone(), who.credential_id())
}

async fn token(f: &Fixture) -> (Principal, Option<Uuid>) {
    let made = f
        .identity
        .tokens()
        .create(
            &member_cx(f, TOM),
            CreatePat {
                name: "reads tasks".to_owned(),
                scopes: Some(vec!["tasks:read".parse().unwrap()]),
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    caller(f, &bearer(&made.token)).await
}

#[tokio::test]
async fn a_session_lasts_until_it_is_revoked() {
    let f = seeded().await;
    let session = sign_in(&f, TOM).await;
    let (held, id) = caller(&f, &cookie_headers(&session.set_cookie)).await;
    assert_eq!(
        f.identity.current(&held, id).await.unwrap().as_ref(),
        Some(&held)
    );
    f.identity
        .sessions()
        .revoke_mine(&member_cx(&f, TOM), session.info.id)
        .await
        .unwrap();
    assert_eq!(f.identity.current(&held, id).await.unwrap(), None);
}

#[tokio::test]
async fn a_token_keeps_its_limits_and_ends_when_it_is_revoked() {
    let f = seeded().await;
    let (held, id) = token(&f).await;
    let now = f.identity.current(&held, id).await.unwrap().unwrap();
    assert_eq!(now, held, "a fresh caller is not wider than the token");
    // Without the id of the token only the person is checked; the limits stay.
    assert_eq!(
        f.identity.current(&held, None).await.unwrap(),
        Some(held.clone())
    );
    f.identity
        .tokens()
        .revoke_mine(&member_cx(&f, TOM), id.unwrap())
        .await
        .unwrap();
    assert_eq!(f.identity.current(&held, id).await.unwrap(), None);
}

#[tokio::test]
async fn nobody_acts_for_a_person_who_was_suspended() {
    let f = seeded().await;
    let session = sign_in(&f, TOM).await;
    let (signed_in, session) = caller(&f, &cookie_headers(&session.set_cookie)).await;
    let (with_token, token) = token(&f).await;
    f.identity
        .set_status(&admin_cx(&f, MAYA, 0), TOM, UserStatus::Suspended)
        .await
        .unwrap();
    for (held, id) in [
        (&signed_in, session),
        (&signed_in, None),
        (&with_token, token),
        (&with_token, None),
    ] {
        assert_eq!(f.identity.current(held, id).await.unwrap(), None);
    }
}

#[tokio::test]
async fn the_token_of_a_service_plugin_is_read_again() {
    let f = seeded().await;
    let cx = system_ctx(f.clock.clone());
    let made = f
        .identity
        .plugin_accounts()
        .create(
            &cx,
            &PluginAccountSpec {
                plugin_id: "acme-scoring".to_owned(),
                scopes: vec!["tasks:read".parse().unwrap()],
                data_classes: vec![],
                projects: vec![],
            },
        )
        .await
        .unwrap();
    let (held, id) = caller(&f, &bearer(&made.token)).await;
    assert_eq!(
        f.identity.current(&held, id).await.unwrap(),
        Some(held.clone())
    );
    assert_eq!(
        f.identity.current(&held, None).await.unwrap(),
        None,
        "a service account is only as good as its token"
    );
    f.identity
        .plugin_accounts()
        .revoke(&cx, made.account_id)
        .await
        .unwrap();
    assert_eq!(f.identity.current(&held, id).await.unwrap(), None);
}

#[tokio::test]
async fn wrapt_itself_always_may() {
    let f = seeded().await;
    let system = Principal::system();
    assert_eq!(
        f.identity.current(&system, None).await.unwrap(),
        Some(system)
    );
}
