//! Disabling the passkey method ends every passkey session (OS6h plan P9, rollback safety): the
//! release before this one cannot decode the sign-in method `passkey`, so after the documented
//! rollback no session or desktop login of that method may remain. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{AssertSqlSafe, query, query_scalar};
use support::passkey::{ORIGIN, env, fresh_session, register, session_cx};
use support::virtual_authenticator::VirtualAuthenticator;
use support::{MAYA, TOM, admin_cx, authenticate, cookie_headers};
use uuid::Uuid;
use wrapt_identity::password::SessionRequest;
use wrapt_identity::{Authentication, NewSession, SignInMethod};

/// The session-list decoder of the release before this one (`SignInMethod::from_stored` at the
/// branch point, `sessions.rs` mapping an unknown name to an internal error): no `passkey`. Frozen
/// here on purpose.
fn previous_from_stored(name: &str) -> Result<&'static str, String> {
    match name {
        "google" => Ok("google"),
        "dev" => Ok("dev"),
        "password" => Ok("password"),
        "oidc" => Ok("oidc"),
        other => Err(format!("unknown sign-in method in the database: {other}")),
    }
}

async fn previous_session_list(f: &support::Fixture) -> Result<Vec<&'static str>, String> {
    let methods: Vec<String> = query_scalar("SELECT sign_in_method FROM identity.session")
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    methods.iter().map(|m| previous_from_stored(m)).collect()
}

async fn count(f: &support::Fixture, sql: &str) -> i64 {
    query_scalar(AssertSqlSafe(sql.to_owned()))
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn desktop_login(f: &support::Fixture, session: Uuid, method: &str) {
    query(
        "INSERT INTO identity.desktop_login \
             (code_hash, user_id, session_id, code_challenge, binding_hash, redirect_uri, purpose, \
              return_path, sign_in_method, created_at, expires_at) \
         SELECT sha256($1::bytea), user_id, id, 'c', 'b', 'http://127.0.0.1:1/cb', 'sign_in', '/', \
                $3, now(), now() + interval '1 minute' \
         FROM identity.session WHERE id = $2",
    )
    .bind(Uuid::now_v7().as_bytes().to_vec())
    .bind(session)
    .bind(method)
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn cli_login(f: &support::Fixture, session: Uuid) {
    query(
        "INSERT INTO identity.cli_login \
             (code_hash, user_id, session_id, code_challenge, redirect_uri, created_at, expires_at) \
         SELECT sha256($1::bytea), user_id, id, 'c', 'http://127.0.0.1:1/cb', now(), \
                now() + interval '1 minute' \
         FROM identity.session WHERE id = $2",
    )
    .bind(Uuid::now_v7().as_bytes().to_vec())
    .bind(session)
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn passkey_session(f: &support::Fixture, va: &mut VirtualAuthenticator) -> NewSession {
    let start = f
        .identity
        .passkeys()
        .start_authentication(None)
        .await
        .unwrap();
    let response = va.get(&start.options).unwrap();
    f.identity
        .passkeys()
        .finish_authentication(
            start.challenge_id,
            &response,
            &SessionRequest {
                presented: None,
                ip: None,
                user_agent: None,
            },
        )
        .await
        .unwrap()
        .0
}

#[tokio::test]
async fn disabling_ends_every_passkey_session_and_what_references_it() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;

    // A passkey sign-in, with a desktop login (method passkey) and a CLI login behind it.
    let signed_in = passkey_session(&f, &mut va).await;
    desktop_login(&f, signed_in.info.id, "passkey").await;
    cli_login(&f, signed_in.info.id).await;
    // A step-up made a passkey session out of a dev one.
    let dev = fresh_session(&f, TOM, SignInMethod::Dev).await;
    let cx = session_cx(&f, &dev).await;
    let start = f
        .identity
        .passkeys()
        .start_step_up(&cx, None)
        .await
        .unwrap();
    let response = va.get(&start.options).unwrap();
    let headers = cookie_headers(&dev.set_cookie);
    let stepped = f
        .identity
        .passkeys()
        .finish_step_up(
            &cx,
            dev.info.id,
            start.challenge_id,
            &response,
            &SessionRequest {
                presented: Some(&headers),
                ip: None,
                user_agent: None,
            },
        )
        .await
        .unwrap();
    // Sessions that must survive: a dev one and a password one, with a dev desktop login.
    let keep = fresh_session(&f, TOM, SignInMethod::Dev).await;
    desktop_login(&f, keep.info.id, "dev").await;
    let pw = fresh_session(&f, TOM, SignInMethod::Password).await;

    assert!(
        previous_session_list(&f).await.is_err(),
        "the premise: a passkey session breaks the previous decoder"
    );

    let provider: Uuid =
        query_scalar("SELECT id FROM identity.auth_provider WHERE kind = 'passkey'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    // Passkeys are a way in, so turning them off needs another one (OS6g-2's instance guard).
    support::magic::keep_a_way_in(&f).await;
    f.identity
        .set_auth_provider_enabled(&admin_cx(&f, MAYA, 60), provider, false, None)
        .await
        .unwrap();

    for table in ["session", "desktop_login"] {
        assert_eq!(
            count(
                &f,
                &format!("SELECT count(*) FROM identity.{table} WHERE sign_in_method = 'passkey'")
            )
            .await,
            0,
            "{table}"
        );
    }
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.cli_login").await,
        0
    );
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.desktop_login").await,
        1,
        "the dev desktop login stays"
    );
    let left = previous_session_list(&f).await.unwrap();
    assert!(
        left.contains(&"dev") && left.contains(&"password"),
        "{left:?}"
    );
    for kept in [&keep, &pw] {
        assert!(matches!(
            authenticate(&f.identity, &cookie_headers(&kept.set_cookie)).await,
            Ok(Authentication::Session { .. })
        ));
    }
    // The people who were signed in with a passkey are signed out, caches included.
    for gone in [&signed_in, &stepped] {
        assert!(!matches!(
            authenticate(&f.identity, &cookie_headers(&gone.set_cookie)).await,
            Ok(Authentication::Session { .. })
        ));
    }
}
