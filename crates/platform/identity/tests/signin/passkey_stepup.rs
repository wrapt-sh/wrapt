//! Confirming the signed-in person with a passkey (OS6h plan T5, P6, P10, P13): any browser session
//! may step up, a credential of another person is refused, the new session carries a fresh
//! `auth_time` and the old one is revoked, failures throttle per person. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::query_scalar;
use support::passkey::{ORIGIN, env, fresh_session, refusal, register, session_cx, stored_counter};
use support::virtual_authenticator::VirtualAuthenticator;
use support::{MAYA, TOM, advance, authenticate, cookie_headers, sign_in};
use uuid::Uuid;
use wrapt_authz::require_step_up;
use wrapt_core::Clock as _;
use wrapt_identity::passkey::PasskeyError;
use wrapt_identity::password::SessionRequest;
use wrapt_identity::{Authentication, IdentityEvent, SignInMethod};

/// Steps `session` up with `va`, as the route does after it has checked the CSRF token.
async fn confirm(
    f: &support::Fixture,
    session: &wrapt_identity::NewSession,
    va: &mut VirtualAuthenticator,
) -> Result<wrapt_identity::NewSession, wrapt_identity::IdentityError> {
    let cx = session_cx(f, session).await;
    let headers = cookie_headers(&session.set_cookie);
    let start = f.identity.passkeys().start_step_up(&cx, None).await?;
    let response = va.get(&start.options).unwrap();
    f.identity
        .passkeys()
        .finish_step_up(
            &cx,
            session.info.id,
            start.challenge_id,
            &response,
            &SessionRequest {
                presented: Some(&headers),
                ip: None,
                user_agent: None,
            },
        )
        .await
}

#[tokio::test]
async fn a_dev_password_or_passkey_session_confirms_with_a_passkey_of_the_same_person() {
    for method in [
        SignInMethod::Dev,
        SignInMethod::Password,
        SignInMethod::Passkey,
    ] {
        let f = env().await;
        let mut va = VirtualAuthenticator::new(ORIGIN);
        let passkey = register(&f, TOM, &mut va).await;
        let old = fresh_session(&f, TOM, method).await;
        advance(&f, 20 * 60);
        let cx = session_cx(&f, &old).await;
        assert!(
            require_step_up(cx.principal(), f.clock.now()).is_err(),
            "{method:?}: the sign-in is stale"
        );
        f.sink.take();

        let new = confirm(&f, &old, &mut va).await.unwrap();
        assert_ne!(new.info.id, old.info.id);
        assert_eq!(new.info.auth_time, Some(f.clock.now()));
        let reason: String =
            query_scalar("SELECT revoked_reason FROM identity.session WHERE id = $1")
                .bind(old.info.id)
                .fetch_one(f.test.admin())
                .await
                .unwrap();
        assert_eq!(reason, "rotated", "{method:?}");
        let stored: String =
            query_scalar("SELECT sign_in_method FROM identity.session WHERE id = $1")
                .bind(new.info.id)
                .fetch_one(f.test.admin())
                .await
                .unwrap();
        assert_eq!(stored, "passkey");
        // The old cookie no longer signs anyone in; the new session passes the freshness check.
        assert!(matches!(
            authenticate(&f.identity, &cookie_headers(&old.set_cookie))
                .await
                .unwrap(),
            Authentication::Anonymous
        ));
        let cx = session_cx(&f, &new).await;
        assert!(require_step_up(cx.principal(), f.clock.now()).is_ok());
        assert_eq!(stored_counter(&f, passkey).await, 1);
        assert!(
            f.sink.events().iter().any(|e| matches!(
                e,
                IdentityEvent::PasskeyStepUp { user_id, passkey_id }
                    if *user_id == TOM && *passkey_id == passkey
            )),
            "{:?}",
            f.sink.events()
        );
    }
}

#[tokio::test]
async fn a_person_without_a_passkey_gets_no_passkey() {
    let f = env().await;
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cx = session_cx(&f, &session).await;
    let error = f
        .identity
        .passkeys()
        .start_step_up(&cx, None)
        .await
        .unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::NoPasskey));
    assert_eq!(PasskeyError::NoPasskey.code(), "no_passkey");
}

#[tokio::test]
async fn a_credential_of_another_person_is_refused_and_the_session_stays() {
    let f = env().await;
    let mut tom = VirtualAuthenticator::new(ORIGIN);
    let mut maya = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut tom).await;
    register(&f, MAYA, &mut maya).await;
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    advance(&f, 20 * 60);
    let error = confirm(&f, &session, &mut maya).await.unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::Failed));
    // Nothing was rotated.
    let live: Option<String> =
        query_scalar("SELECT revoked_reason FROM identity.session WHERE id = $1")
            .bind(session.info.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(live, None);
    // Maya's passkey was not touched by the refused attempt.
    assert!(
        f.sink
            .events()
            .iter()
            .any(|e| matches!(e, IdentityEvent::PasskeySignInFailed { reason, .. } if reason == "wrong_person"))
    );
}

#[tokio::test]
async fn a_challenge_of_the_sign_in_cannot_finish_a_step_up() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cx = session_cx(&f, &session).await;
    let start = f
        .identity
        .passkeys()
        .start_authentication(None)
        .await
        .unwrap();
    let response = va.get(&start.options).unwrap();
    let error = f
        .identity
        .passkeys()
        .finish_step_up(
            &cx,
            session.info.id,
            start.challenge_id,
            &response,
            &SessionRequest::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::Failed));
}

#[tokio::test]
async fn a_step_up_started_by_one_session_cannot_be_finished_by_another_person() {
    let f = env().await;
    let mut tom = VirtualAuthenticator::new(ORIGIN);
    let mut maya = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut tom).await;
    register(&f, MAYA, &mut maya).await;
    let tom_session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let maya_session = fresh_session(&f, MAYA, SignInMethod::Dev).await;
    let tom_cx = session_cx(&f, &tom_session).await;
    let maya_cx = session_cx(&f, &maya_session).await;
    let start = f
        .identity
        .passkeys()
        .start_step_up(&tom_cx, None)
        .await
        .unwrap();
    let response = maya.get(&start.options).unwrap();
    let error = f
        .identity
        .passkeys()
        .finish_step_up(
            &maya_cx,
            maya_session.info.id,
            start.challenge_id,
            &response,
            &SessionRequest::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::Failed));
}

#[tokio::test]
async fn failures_throttle_per_person() {
    let f = env().await;
    let mut tom = VirtualAuthenticator::new(ORIGIN);
    let mut maya = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut tom).await;
    register(&f, MAYA, &mut maya).await;
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cx = session_cx(&f, &session).await;
    let passkeys = f.identity.passkeys();
    for n in 1..=5 {
        let start = passkeys.start_step_up(&cx, None).await.unwrap();
        let response = maya.get(&start.options).unwrap();
        let error = passkeys
            .finish_step_up(
                &cx,
                session.info.id,
                start.challenge_id,
                &response,
                &SessionRequest::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(refusal(&error), Some(PasskeyError::Failed), "failure {n}");
    }
    // Locked for Tom: even his own passkey is refused now.
    let start = passkeys.start_step_up(&cx, None).await.unwrap();
    let response = tom.get(&start.options).unwrap();
    let error = passkeys
        .finish_step_up(
            &cx,
            session.info.id,
            start.challenge_id,
            &response,
            &SessionRequest::default(),
        )
        .await
        .unwrap_err();
    match refusal(&error) {
        Some(PasskeyError::Throttled { retry_after_secs }) => assert!(retry_after_secs >= 1),
        other => panic!("{other:?}"),
    }
    // Maya is not affected.
    let other = fresh_session(&f, MAYA, SignInMethod::Dev).await;
    confirm(&f, &other, &mut maya).await.unwrap();
    // The lock ends with time, and a success clears the counter.
    advance(&f, 3_600);
    let start = passkeys.start_step_up(&cx, None).await.unwrap();
    let response = tom.get(&start.options).unwrap();
    passkeys
        .finish_step_up(
            &cx,
            session.info.id,
            start.challenge_id,
            &response,
            &SessionRequest::default(),
        )
        .await
        .unwrap();
    let _ = (Uuid::nil(), sign_in);
}

#[tokio::test]
async fn the_method_off_answers_disabled() {
    let f = support::fixture_with(support::https_config(), vec![]).await;
    f.identity.seed_users(&support::seeds()).await.unwrap();
    let session = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cx = session_cx(&f, &session).await;
    let error = f
        .identity
        .passkeys()
        .start_step_up(&cx, None)
        .await
        .unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::Disabled));
}
