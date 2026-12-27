//! Setting and changing a password (OS6a, ADR-0120 section 3): the first password needs a recent
//! sign-in and is refused for a token; a change needs the current password, is throttled, and
//! revokes the person's other sessions and tokens but not the current session or service
//! accounts. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use sqlx::query_scalar;
use support::password::{
    MAYA_EMAIL, NEW_PASSWORD, PASSWORD, TOM_EMAIL, password_env, sign_in_cookie, sign_in_json,
    user_count,
};
use support::web::send;
use support::{MAYA, TOM, advance, authenticate, cx_with};
use uuid::Uuid;
use wrapt_authz::AuthzError;
use wrapt_core::principal::{PrincipalKind, Role, Scope};
use wrapt_identity::password::policy::PolicyViolation;
use wrapt_identity::password::{ChangePassword, PasswordError};
use wrapt_identity::{
    Authentication, CreatePat, CreateServiceAccount, IdentityError, IdentityEvent,
};

fn change<'a>(current: Option<&'a str>, new: &'a str) -> ChangePassword<'a> {
    ChangePassword { current, new }
}

async fn clear_credential(f: &support::Fixture, user: wrapt_core::id::UserId) {
    sqlx::query("DELETE FROM identity.credential WHERE user_id = $1")
        .bind(user.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_first_password_needs_a_recent_sign_in_and_never_a_token() {
    let (f, router) = password_env().await;
    clear_credential(&f, TOM).await;
    let passwords = f.identity.passwords();
    assert!(
        !passwords
            .status(&cx_with(
                &f,
                TOM,
                Role::Member,
                PrincipalKind::Session,
                Some(60)
            ))
            .await
            .unwrap()
            .set
    );

    // A stale session: step-up required.
    let stale = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(3_600));
    let err = passwords
        .change(&stale, None, &change(None, NEW_PASSWORD))
        .await
        .unwrap_err();
    assert!(
        matches!(err, IdentityError::Authz(AuthzError::StepUpRequired)),
        "{err:?}"
    );
    // A token, however fresh: refused.
    let pat = cx_with(&f, TOM, Role::Member, PrincipalKind::Pat, Some(60));
    let err = passwords
        .change(&pat, None, &change(None, NEW_PASSWORD))
        .await
        .unwrap_err();
    assert!(matches!(err, IdentityError::Forbidden(_)), "{err:?}");
    assert_eq!(
        user_count(&f, "identity.credential").await,
        1,
        "only Maya's"
    );

    // A fresh session sets it; the current password is not asked for.
    let fresh = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(60));
    f.sink.take();
    passwords
        .change(&fresh, None, &change(None, NEW_PASSWORD))
        .await
        .unwrap();
    let status = passwords.status(&fresh).await.unwrap();
    assert!(status.set);
    assert_eq!(status.changed_at, Some(wrapt_core::Clock::now(&*f.clock)));
    assert!(
        f.sink
            .events()
            .iter()
            .any(|e| matches!(e, IdentityEvent::PasswordChanged { user_id } if *user_id == TOM))
    );
    // Setting the first password revokes nothing.
    assert!(!f.sink.events().iter().any(|e| matches!(
        e,
        IdentityEvent::SessionRevoked { .. } | IdentityEvent::PatRevoked { .. }
    )));
    let r = send(&router, sign_in_json(TOM_EMAIL, NEW_PASSWORD, 7)).await;
    assert_eq!(r.status, StatusCode::OK);
    // The stored value is a hash, version 1.
    let (hash, version): (String, i64) =
        sqlx::query_as("SELECT hash, version FROM identity.credential WHERE user_id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(hash.starts_with("$argon2id$") && !hash.contains(NEW_PASSWORD));
    assert_eq!(version, 1);
}

#[tokio::test]
async fn the_policy_is_enforced_and_errors_never_echo_the_password() {
    let (f, _router) = password_env().await;
    let cx = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Session, Some(60));
    let passwords = f.identity.passwords();
    for (new, expected) in [
        ("short-one", PolicyViolation::TooShort),
        ("maya-is-the-best-1", PolicyViolation::ContainsEmail),
        (&"x".repeat(300), PolicyViolation::TooLong),
    ] {
        let err = passwords
            .change(&cx, None, &change(Some(PASSWORD), new))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, IdentityError::Password(PasswordError::Policy(v)) if *v == expected),
            "{err:?}"
        );
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains(new), "the password is not echoed");
        let (pointer, code) = match &err {
            IdentityError::Password(e) => e.field().unwrap(),
            _ => unreachable!(),
        };
        assert_eq!(pointer, "/new_password");
        assert_eq!(code, expected.code());
    }
    // Nothing changed.
    let still: i64 = query_scalar("SELECT version FROM identity.credential WHERE user_id = $1")
        .bind(MAYA.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(still, 1);
}

#[tokio::test]
async fn a_later_change_needs_the_current_password_and_is_throttled() {
    let (f, router) = password_env().await;
    let cx = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(60));
    let passwords = f.identity.passwords();
    let err = passwords
        .change(&cx, None, &change(None, NEW_PASSWORD))
        .await
        .unwrap_err();
    assert!(
        matches!(err, IdentityError::Password(PasswordError::CurrentRequired)),
        "{err:?}"
    );
    for _ in 0..5 {
        let err = passwords
            .change(&cx, None, &change(Some("wrong-current-12"), NEW_PASSWORD))
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                IdentityError::Password(PasswordError::CurrentIncorrect)
            ),
            "{err:?}"
        );
    }
    // The sixth attempt, with the right password, hits the lock (a stolen session cannot guess).
    let err = passwords
        .change(&cx, None, &change(Some(PASSWORD), NEW_PASSWORD))
        .await
        .unwrap_err();
    assert!(
        matches!(
            err,
            IdentityError::Password(PasswordError::Throttled { .. })
        ),
        "{err:?}"
    );
    // The same lock stops sign-in of that account.
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7))
            .await
            .status,
        StatusCode::TOO_MANY_REQUESTS
    );
    advance(&f, 61);
    passwords
        .change(&cx, None, &change(Some(PASSWORD), NEW_PASSWORD))
        .await
        .unwrap();
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, NEW_PASSWORD, 7))
            .await
            .status,
        StatusCode::OK
    );
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7))
            .await
            .status,
        StatusCode::UNAUTHORIZED,
        "the old password no longer works"
    );
    let version: i64 = query_scalar("SELECT version FROM identity.credential WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(version, 2);
}

#[tokio::test]
async fn a_change_revokes_other_sessions_and_tokens_but_not_the_current_session_or_service_accounts()
 {
    let (f, router) = password_env().await;
    let (_, current) = sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    let (_, other) = sign_in_cookie(&router, TOM_EMAIL, PASSWORD).await;
    // The second sign-in presented no cookie, so both sessions are live. Someone else's too.
    let (_, maya) = sign_in_cookie(&router, MAYA_EMAIL, PASSWORD).await;
    let headers = |pair: &str| {
        let mut h = http::HeaderMap::new();
        h.insert(http::header::COOKIE, pair.parse().unwrap());
        h
    };
    let Authentication::Session { principal, session } =
        authenticate(&f.identity, &headers(&current)).await.unwrap()
    else {
        panic!("not a session");
    };
    let cx = wrapt_testkit::ctx_for((*principal).clone(), f.clock.clone());
    let pat = f
        .identity
        .tokens()
        .create(
            &cx,
            CreatePat {
                name: "cli".to_owned(),
                scopes: None,
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    let account = f
        .identity
        .service_accounts()
        .create(
            &wrapt_testkit::system_ctx(f.clock.clone()),
            CreateServiceAccount {
                name: "ci".to_owned(),
                scopes: vec!["sandbox:admin".parse::<Scope>().unwrap()],
                expires_in_days: None,
            },
        )
        .await
        .unwrap();
    f.sink.take();

    f.identity
        .passwords()
        .change(&cx, Some(session.id), &change(Some(PASSWORD), NEW_PASSWORD))
        .await
        .unwrap();

    assert!(
        matches!(
            authenticate(&f.identity, &headers(&current)).await.unwrap(),
            Authentication::Session { .. }
        ),
        "the current session stays"
    );
    assert!(
        matches!(
            authenticate(&f.identity, &headers(&other)).await.unwrap(),
            Authentication::Anonymous
        ),
        "the other session is revoked"
    );
    assert!(
        matches!(
            authenticate(&f.identity, &headers(&maya)).await.unwrap(),
            Authentication::Session { .. }
        ),
        "another person's session is untouched"
    );
    let live_pats: i64 =
        query_scalar("SELECT count(*) FROM identity.pat WHERE user_id = $1 AND revoked_at IS NULL")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(live_pats, 0);
    let reason: String = query_scalar(
        "SELECT revoked_reason FROM identity.session WHERE user_id = $1 AND revoked_at IS NOT NULL",
    )
    .bind(TOM.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(reason, "password_changed");
    let live_sa: i64 = query_scalar(
        "SELECT count(*) FROM identity.service_account_token WHERE account_id = $1 AND revoked_at IS NULL",
    )
    .bind(account.id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        live_sa, 1,
        "service-account tokens are not personal and stay"
    );
    let events = f.sink.events();
    assert!(events.iter().any(|e| matches!(e, IdentityEvent::PatRevoked { token_id, reason, .. } if *token_id == pat.id && reason == "password_changed")));
    assert!(events.iter().any(|e| matches!(e, IdentityEvent::SessionRevoked { reason, .. } if reason == "password_changed")));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::PasswordChanged { user_id } if *user_id == TOM))
    );
    // No event carries a password, a hash or the clear address.
    let text = format!("{events:?}");
    for secret in [PASSWORD, NEW_PASSWORD, "$argon2", TOM_EMAIL] {
        assert!(!text.contains(secret), "{secret}");
    }
    let _ = Uuid::nil();
}
