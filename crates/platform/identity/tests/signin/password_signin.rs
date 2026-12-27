//! Password sign-in (OS6a, ADR-0120 section 3): the route, the uniform failure, the dummy
//! verification, the throttle, the flag, the Origin rule and the credential version protocol.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use serde_json::Value;
use sqlx::{query, query_scalar};
use support::password::{
    MAYA_EMAIL, NEW_PASSWORD, ORIGIN, PASSWORD, TOM_EMAIL, password_env, sign_in_form,
    sign_in_json, store_hash, user_count,
};
use support::web::{get, post_form, send};
use support::{TOM, advance, authenticate, cookie_headers, cx_with, fixture_with};
use wrapt_core::Clock as _;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::password::{ChangePassword, PasswordAttempt, SessionRequest, SignInFailure};
use wrapt_identity::{Authentication, IdentityEvent, SignInMethod};

const WRONG: &str = "not-the-right-one-1";

#[tokio::test]
async fn a_correct_password_signs_in_sets_the_cookie_and_records_the_method() {
    let (f, router) = password_env().await;
    let r = send(&router, sign_in_form(TOM_EMAIL, PASSWORD, 7)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{r:?}");
    assert_eq!(r.location(), "/tasks");
    let cookie = r.set_cookie("wrapt_session").expect("a session cookie");
    assert!(cookie.contains("HttpOnly"));
    assert!(
        r.set_cookies().len() >= 2,
        "the legacy cookie is cleared too"
    );
    let Authentication::Session { principal, session } =
        authenticate(&f.identity, &cookie_headers(&cookie))
            .await
            .unwrap()
    else {
        panic!("a session was expected");
    };
    assert_eq!(principal.user_id, TOM);
    assert_eq!(session.auth_time, Some(f.clock.now()));
    assert!(wrapt_authz::require_step_up(&principal, f.clock.now()).is_ok());
    let stored: String = query_scalar("SELECT sign_in_method FROM identity.session WHERE id = $1")
        .bind(session.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, SignInMethod::Password.as_str());
    // The cache-control and referrer headers of the router apply.
    assert_eq!(r.header("cache-control"), "no-store");
    // The email is matched case-insensitively and trimmed.
    let r = send(&router, sign_in_form("  Tom@Wrapt.Example ", PASSWORD, 7)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn the_json_route_answers_with_the_redirect() {
    let (_f, router) = password_env().await;
    let r = send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7)).await;
    assert_eq!(r.status, StatusCode::OK, "{r:?}");
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(body["redirect"], "/tasks");
    assert!(r.set_cookie("wrapt_session").is_some());
    let r = send(&router, sign_in_json(TOM_EMAIL, WRONG, 7)).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    let body: Value = serde_json::from_str(&r.body).unwrap();
    assert_eq!(body["error"], "invalid_credentials");
    assert!(r.set_cookies().is_empty());
}

#[tokio::test]
async fn a_hostile_return_value_is_replaced() {
    let (_f, router) = password_env().await;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs([
            ("email", TOM_EMAIL),
            ("password", PASSWORD),
            ("return", "//evil.example"),
        ])
        .finish();
    let mut req = post_form("/auth/password/sign-in", &[], &[("origin", ORIGIN)]);
    *req.body_mut() = axum::body::Body::from(body);
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/");
}

#[tokio::test]
async fn a_person_with_onboarding_pending_lands_on_the_welcome_page() {
    let (f, router) = password_env().await;
    query("UPDATE identity.\"user\" SET onboarded_at = NULL WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let r = send(&router, sign_in_form(TOM_EMAIL, PASSWORD, 7)).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert_eq!(r.location(), "/welcome");
}

#[tokio::test]
async fn wrong_password_and_unknown_email_look_the_same_and_both_cost_one_hash() {
    let (f, router) = password_env().await;
    let hasher = f.identity.password_hasher();
    let before = hasher.verifications();
    let wrong = send(&router, sign_in_json(TOM_EMAIL, WRONG, 7)).await;
    assert_eq!(hasher.verifications(), before + 1);
    let unknown = send(&router, sign_in_json("nobody@wrapt.example", WRONG, 7)).await;
    assert_eq!(
        hasher.verifications(),
        before + 2,
        "an unknown address still verifies a dummy hash"
    );
    assert_eq!(wrong.status, unknown.status);
    assert_eq!(wrong.body, unknown.body);
    assert_eq!(wrong.status, StatusCode::UNAUTHORIZED);
    // The same through the form.
    let wrong = send(&router, sign_in_form(TOM_EMAIL, WRONG, 7)).await;
    let unknown = send(&router, sign_in_form("nobody@wrapt.example", WRONG, 7)).await;
    assert_eq!(wrong.status, unknown.status);
    assert_eq!(without_nonce(&wrong.body), without_nonce(&unknown.body));
}

/// A page body with its per-response nonce removed.
fn without_nonce(body: &str) -> String {
    let mut out = String::new();
    let mut rest = body;
    while let Some(i) = rest.find("nonce=\"") {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 7..];
        rest = &tail[tail.find('"').map_or(0, |j| j + 1)..];
    }
    out.push_str(rest);
    out
}

#[tokio::test]
async fn a_suspended_deactivated_or_credential_less_person_fails_identically() {
    let (f, router) = password_env().await;
    let reference = send(&router, sign_in_json("nobody@wrapt.example", PASSWORD, 7)).await;
    let hasher = f.identity.password_hasher();
    for status in ["suspended", "deactivated"] {
        query("UPDATE identity.\"user\" SET status = $2 WHERE id = $1")
            .bind(TOM.as_uuid())
            .bind(status)
            .execute(f.test.admin())
            .await
            .unwrap();
        let before = hasher.verifications();
        let r = send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7)).await;
        assert_eq!(r.status, reference.status, "{status}");
        assert_eq!(r.body, reference.body, "{status}");
        assert!(r.set_cookies().is_empty());
        assert_eq!(hasher.verifications(), before + 1, "{status}");
    }
    // A person who never set a password.
    query("UPDATE identity.\"user\" SET status = 'active' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    query("DELETE FROM identity.credential WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let before = hasher.verifications();
    let r = send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7)).await;
    assert_eq!(r.status, reference.status);
    assert_eq!(r.body, reference.body);
    assert_eq!(hasher.verifications(), before + 1);
    assert_eq!(user_count(&f, "identity.session").await, 0);
}

#[tokio::test]
async fn five_wrong_passwords_throttle_and_the_sixth_correct_one_waits_for_the_lock() {
    let (f, router) = password_env().await;
    for _ in 0..5 {
        let r = send(&router, sign_in_json(TOM_EMAIL, WRONG, 7)).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    }
    let hasher = f.identity.password_hasher();
    let before = hasher.verifications();
    let locked = send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7)).await;
    assert_eq!(locked.status, StatusCode::TOO_MANY_REQUESTS, "{locked:?}");
    assert_eq!(locked.header("retry-after"), "60");
    assert!(locked.set_cookies().is_empty());
    assert_eq!(
        hasher.verifications(),
        before,
        "a locked key hashes nothing"
    );
    let body: Value = serde_json::from_str(&locked.body).unwrap();
    assert_eq!(body["error"], "try_again_later");
    // The same shape for an address that does not exist (the key is the address hash).
    for _ in 0..5 {
        send(&router, sign_in_json("ghost@wrapt.example", WRONG, 8)).await;
    }
    let ghost = send(&router, sign_in_json("ghost@wrapt.example", PASSWORD, 8)).await;
    assert_eq!(ghost.status, locked.status);
    assert_eq!(ghost.body, locked.body);
    // The lock is not permanent.
    advance(&f, 61);
    let ok = send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7)).await;
    assert_eq!(ok.status, StatusCode::OK, "{ok:?}");
    // A form request is told the same, as a page.
    for _ in 0..5 {
        send(&router, sign_in_form(MAYA_EMAIL, WRONG, 7)).await;
    }
    let page = send(&router, sign_in_form(MAYA_EMAIL, PASSWORD, 7)).await;
    assert_eq!(page.status, StatusCode::TOO_MANY_REQUESTS);
    assert!(page.body.contains("Try again later"));
    // Throttle events: engaged once, and every failure is recorded without clear data.
    let events = f.sink.events();
    assert!(events.iter().any(|e| matches!(
        e,
        IdentityEvent::ThrottleEngaged { failures: 5, scope } if scope == "account"
    )));
    let text = format!("{events:?}");
    assert!(!text.contains(TOM_EMAIL) && !text.contains(PASSWORD) && !text.contains(WRONG));
    assert!(!text.contains("192.0.2."), "no clear client address");
    assert!(events.iter().any(|e| matches!(
        e,
        IdentityEvent::SignInFailed { reason, ip_hash: Some(_), .. } if reason == "bad_password"
    )));
}

#[tokio::test]
async fn a_success_clears_the_account_counter() {
    let (_f, router) = password_env().await;
    for _ in 0..4 {
        send(&router, sign_in_json(TOM_EMAIL, WRONG, 7)).await;
    }
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7))
            .await
            .status,
        StatusCode::OK
    );
    // Four more failures would have locked the account if the first four had stayed counted.
    for _ in 0..4 {
        send(&router, sign_in_json(TOM_EMAIL, WRONG, 7)).await;
    }
    assert_eq!(
        send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7))
            .await
            .status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn the_address_throttle_is_independent_of_the_account_throttle() {
    let (_f, router) = password_env().await;
    // 20 failures from one address, each against a different email: no account reaches 5.
    for n in 0..20 {
        let email = format!("probe{n}@wrapt.example");
        let r = send(&router, sign_in_json(&email, WRONG, 50)).await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED, "{n}");
    }
    // Tom, correct, from that address: refused ...
    let r = send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 50)).await;
    assert_eq!(r.status, StatusCode::TOO_MANY_REQUESTS);
    // ... and from another address he signs in: his account was never locked.
    let r = send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 51)).await;
    assert_eq!(r.status, StatusCode::OK);
}

#[tokio::test]
async fn with_the_flag_off_every_password_route_is_not_found() {
    let f = fixture_with(support::base_config(), vec![]).await;
    f.identity.seed_users(&support::seeds()).await.unwrap();
    support::password::store_password(&f, TOM, PASSWORD).await;
    let router = f.identity.router();
    let r = send(&router, sign_in_json(TOM_EMAIL, PASSWORD, 7)).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert!(r.set_cookies().is_empty());
    let r = send(
        &router,
        support::password::step_up_json(PASSWORD, "wrapt_session=x", Some("x"), Some(ORIGIN)),
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // The writers refuse too.
    let cx = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(60));
    let err = f
        .identity
        .passwords()
        .change(
            &cx,
            None,
            &ChangePassword {
                current: Some(PASSWORD),
                new: NEW_PASSWORD,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(
        err,
        wrapt_identity::IdentityError::Password(wrapt_identity::password::PasswordError::Disabled)
    ));
    // The sign-in page shows no password form.
    let page = send(&router, get("/auth/login", None)).await;
    assert!(!page.body.contains("/auth/password/sign-in"));
}

#[tokio::test]
async fn the_page_shows_the_password_form_only_when_enabled() {
    let (_f, router) = password_env().await;
    let page = send(&router, get("/auth/login?return=%2Ftasks", None)).await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(page.body.contains("action=\"/auth/password/sign-in\""));
    assert!(page.body.contains("name=\"password\""));
    assert!(page.body.contains("name=\"return\" value=\"/tasks\""));
    assert!(page.headers.get("content-security-policy").is_some());
}

#[tokio::test]
async fn a_missing_foreign_or_null_origin_is_refused() {
    let (_f, router) = password_env().await;
    let fields = [("email", TOM_EMAIL), ("password", PASSWORD)];
    for (name, extra) in [
        ("foreign", vec![("origin", "https://evil.example")]),
        ("none", vec![]),
        ("cross-site", vec![("sec-fetch-site", "cross-site")]),
        ("null", vec![("origin", "null")]),
    ] {
        let r = send(
            &router,
            post_form("/auth/password/sign-in", &fields, &extra),
        )
        .await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "{name}");
        assert!(r.set_cookies().is_empty(), "{name}");
    }
    let r = send(
        &router,
        post_form(
            "/auth/password/sign-in",
            &fields,
            &[("origin", "null"), ("sec-fetch-site", "same-origin")],
        ),
    )
    .await;
    assert_eq!(
        r.status,
        StatusCode::SEE_OTHER,
        "same-origin fetch metadata decides: {r:?}"
    );
}

#[tokio::test]
async fn an_oversized_or_malformed_body_is_refused_without_a_session() {
    let (f, router) = password_env().await;
    let huge = "a".repeat(20_000);
    let r = send(&router, sign_in_json(TOM_EMAIL, &huge, 7)).await;
    assert!(
        r.status == StatusCode::PAYLOAD_TOO_LARGE || r.status.is_client_error(),
        "{r:?}"
    );
    let mut req = sign_in_json(TOM_EMAIL, PASSWORD, 7);
    *req.body_mut() = axum::body::Body::from("not json");
    let r = send(&router, req).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    assert_eq!(user_count(&f, "identity.session").await, 0);
}

#[tokio::test]
async fn a_change_between_verification_and_session_creation_refuses_the_session() {
    let (f, _router) = password_env().await;
    let passwords = f.identity.passwords();
    let attempt = PasswordAttempt {
        email: TOM_EMAIL,
        password: PASSWORD,
        ip: None,
    };
    let verified = passwords.verify(&attempt).await.unwrap();
    assert_eq!(verified.version(), 1);
    // The change lands now (a member's session with a recent sign-in, current password given).
    let cx = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(60));
    passwords
        .change(
            &cx,
            None,
            &ChangePassword {
                current: Some(PASSWORD),
                new: NEW_PASSWORD,
            },
        )
        .await
        .unwrap();
    let refused = passwords
        .start_session(&verified, &SessionRequest::default())
        .await;
    assert!(matches!(refused, Err(SignInFailure::Failed)), "{refused:?}");
    assert_eq!(user_count(&f, "identity.session").await, 0);
    // A new verification of the new password works and starts a session.
    let attempt = PasswordAttempt {
        email: TOM_EMAIL,
        password: NEW_PASSWORD,
        ip: None,
    };
    let verified = passwords.verify(&attempt).await.unwrap();
    assert_eq!(verified.version(), 2);
    passwords
        .start_session(&verified, &SessionRequest::default())
        .await
        .unwrap();
}

#[tokio::test]
async fn the_hash_upgrade_is_conditional_and_writes_nothing_after_a_change() {
    let (f, _router) = password_env().await;
    let weak = wrapt_identity::password::hash::Hasher::new(&wrapt_identity::PasswordConfig {
        memory_kib: 8,
        iterations: 1,
        parallelism: 1,
        ..wrapt_identity::PasswordConfig::default()
    });
    let old = weak.hash(PASSWORD).await.unwrap();
    store_hash(&f, TOM, &old).await;
    let passwords = f.identity.passwords();
    let attempt = PasswordAttempt {
        email: TOM_EMAIL,
        password: PASSWORD,
        ip: None,
    };
    let verified = passwords.verify(&attempt).await.unwrap();
    assert!(verified.needs_upgrade());
    // A change lands first: the upgrade must not write the old password's stronger hash over it.
    let cx = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(60));
    passwords
        .change(
            &cx,
            None,
            &ChangePassword {
                current: Some(PASSWORD),
                new: NEW_PASSWORD,
            },
        )
        .await
        .unwrap();
    let after_change: String =
        query_scalar("SELECT hash FROM identity.credential WHERE user_id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(!passwords.upgrade_hash(&verified, PASSWORD).await.unwrap());
    let unchanged: String = query_scalar("SELECT hash FROM identity.credential WHERE user_id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(after_change, unchanged);

    // Without a change the sign-in upgrades the hash and keeps the version.
    store_hash(&f, TOM, &old).await;
    let (_session, _user) = passwords
        .sign_in(
            &PasswordAttempt {
                email: TOM_EMAIL,
                password: PASSWORD,
                ip: None,
            },
            &SessionRequest::default(),
        )
        .await
        .unwrap();
    let (hash, version): (String, i64) =
        sqlx::query_as("SELECT hash, version FROM identity.credential WHERE user_id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(hash.contains("$m=19456,t=2,p=1$"), "{hash}");
    assert_eq!(version, 1);
}

#[tokio::test]
async fn two_overlapping_sign_ins_with_a_hash_upgrade_both_succeed_without_a_deadlock() {
    let (f, _router) = password_env().await;
    let weak = wrapt_identity::password::hash::Hasher::new(&wrapt_identity::PasswordConfig {
        memory_kib: 8,
        iterations: 1,
        parallelism: 1,
        ..wrapt_identity::PasswordConfig::default()
    });
    store_hash(&f, TOM, &weak.hash(PASSWORD).await.unwrap()).await;
    let passwords = f.identity.passwords();
    let attempt = PasswordAttempt {
        email: TOM_EMAIL,
        password: PASSWORD,
        ip: None,
    };
    // Hold the person's row so both sign-ins are inside their session transactions, past
    // whatever they locked first, when it is released: the interleaving that deadlocks a
    // credential-first order (a shared lock upgraded to an exclusive one).
    let mut hold = f.test.admin().begin().await.unwrap();
    query("SELECT 1 FROM identity.\"user\" WHERE id = $1 FOR NO KEY UPDATE")
        .bind(TOM.as_uuid())
        .execute(&mut *hold)
        .await
        .unwrap();
    let request = SessionRequest::default();
    let (a, b, ()) = tokio::join!(
        passwords.sign_in(&attempt, &request),
        passwords.sign_in(&attempt, &request),
        async {
            tokio::time::sleep(std::time::Duration::from_millis(700)).await;
            hold.commit().await.unwrap();
        }
    );
    assert!(a.is_ok(), "{a:?}");
    assert!(b.is_ok(), "{b:?}");
    let (hash, version): (String, i64) =
        sqlx::query_as("SELECT hash, version FROM identity.credential WHERE user_id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(hash.contains("$m=19456,t=2,p=1$"), "{hash}");
    assert_eq!(version, 1);
}
