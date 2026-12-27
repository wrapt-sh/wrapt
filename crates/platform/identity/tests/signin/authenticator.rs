//! `impl Authenticator for Identity` (plan D15): a field-for-field adapter over
//! `Identity::resolve`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Fixture, MAYA, TOM, fixture, member_cx, seeds, sign_in};
use wrapt_core::auth::{AuthError, Authenticated, Authenticator, Authorization, Credentials};
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::{CreatePat, Identity, Listener};

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f
}

fn creds(
    listener: Listener,
    session: Option<&str>,
    authorization: Option<Authorization>,
) -> Credentials {
    Credentials {
        listener,
        session: session.map(str::to_owned),
        authorization,
        client_ip: Some("192.0.2.7".parse().unwrap()),
        sandbox: None,
    }
}

/// The cookie value of a `Set-Cookie` header.
fn cookie_value(set_cookie: &str) -> &str {
    support::cookie_pair(set_cookie).split_once('=').unwrap().1
}

async fn run(identity: &Identity, credentials: &Credentials) -> Result<Authenticated, AuthError> {
    Authenticator::authenticate(identity, credentials).await
}

async fn pat(f: &Fixture, user: wrapt_core::id::UserId) -> String {
    f.identity
        .tokens()
        .create(
            &member_cx(f, user),
            CreatePat {
                name: "t".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

#[tokio::test]
async fn a_session_authenticates_with_its_principal_id_csrf_and_fingerprint() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let c = creds(Listener::Public, Some(cookie_value(&s.set_cookie)), None);
    let a = run(&f.identity, &c).await.unwrap();
    assert_eq!(a.principal.user_id, TOM);
    assert_eq!(a.principal.role, Role::Member);
    assert_eq!(a.principal.kind, PrincipalKind::Session);
    assert_eq!(a.credential_id, s.info.id);
    assert_eq!(a.csrf_token.as_deref(), Some(s.info.csrf_token.as_str()));
    assert_eq!(a.subject(), TOM.as_uuid());
    assert_eq!(a.actor().user_id(), TOM);
    // The fingerprint is the one of the resolver.
    let direct = f.identity.resolve(&c).await.unwrap();
    assert_eq!(
        Some(a.access_fingerprint.clone()),
        direct.access_fingerprint()
    );
    assert!(!a.access_fingerprint.is_empty());
}

#[tokio::test]
async fn a_pat_authenticates_without_a_csrf_token() {
    let f = seeded().await;
    let token = pat(&f, MAYA).await;
    let c = creds(Listener::Public, None, Some(Authorization::Bearer(token)));
    let a = run(&f.identity, &c).await.unwrap();
    assert_eq!(a.principal.user_id, MAYA);
    assert_eq!(a.principal.kind, PrincipalKind::Pat);
    assert_eq!(a.csrf_token, None);
    assert_ne!(a.credential_id, MAYA.as_uuid());
}

#[tokio::test]
async fn no_credentials_is_unauthenticated() {
    let f = seeded().await;
    let c = creds(Listener::Public, None, None);
    assert_eq!(run(&f.identity, &c).await, Err(AuthError::Unauthenticated));
}

#[tokio::test]
async fn bad_credentials_are_unauthenticated() {
    let f = seeded().await;
    for authorization in [
        Authorization::Bearer("hrn_pat_nonsense".to_owned()),
        Authorization::Bearer("hrn_agt_anything".to_owned()),
        Authorization::Other,
    ] {
        let c = creds(Listener::Public, None, Some(authorization.clone()));
        assert_eq!(
            run(&f.identity, &c).await,
            Err(AuthError::Unauthenticated),
            "{authorization:?}"
        );
    }
    // A cookie that does not resolve falls through to the (absent) header: anonymous.
    let c = creds(Listener::Public, Some("short"), None);
    assert_eq!(run(&f.identity, &c).await, Err(AuthError::Unauthenticated));
}

#[tokio::test]
async fn human_credentials_on_the_sandbox_listener_are_unauthenticated() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let token = pat(&f, TOM).await;
    for c in [
        creds(Listener::Sandbox, Some(cookie_value(&s.set_cookie)), None),
        creds(Listener::Sandbox, None, Some(Authorization::Bearer(token))),
        creds(Listener::Sandbox, None, None),
    ] {
        assert_eq!(run(&f.identity, &c).await, Err(AuthError::Unauthenticated));
    }
}

#[tokio::test]
async fn a_database_failure_is_unavailable() {
    let f = seeded().await;
    let s = sign_in(&f, TOM).await;
    let token = pat(&f, TOM).await;
    f.test.db().pool().close().await;
    for c in [
        creds(Listener::Public, Some(cookie_value(&s.set_cookie)), None),
        creds(Listener::Public, None, Some(Authorization::Bearer(token))),
    ] {
        assert_eq!(run(&f.identity, &c).await, Err(AuthError::Unavailable));
    }
}

#[tokio::test]
async fn the_identity_handle_is_a_shareable_authenticator() {
    fn assert_auth<T: Authenticator>() {}
    assert_auth::<Identity>();
    let f = seeded().await;
    let as_dyn: std::sync::Arc<dyn Authenticator> = std::sync::Arc::new(f.identity.clone());
    let c = creds(Listener::Public, None, None);
    assert_eq!(
        as_dyn.authenticate(&c).await,
        Err(AuthError::Unauthenticated)
    );
}
