//! Helpers for the passkey sign-in, step-up and route tests (OS6h): an enabled configuration, a
//! fixture with seeded people, a registered virtual authenticator and sessions with a fresh
//! sign-in.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use sqlx::query_scalar;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::time::Clock;
use wrapt_core::{Actor, Ctx};
use wrapt_identity::{
    Authentication, IdentityConfig, IdentityError, NewSession, SignInMethod, StartSession,
};

use super::virtual_authenticator::VirtualAuthenticator;
use super::{Fixture, authenticate, cookie_headers, fixture_with, https_config, member_cx, seeds};
use wrapt_identity::passkey::PasskeyError;

pub const ORIGIN: &str = "https://wrapt.example";

pub fn enabled_config() -> IdentityConfig {
    let mut c = https_config();
    c.passkey.enabled = true;
    c
}

/// Enables the passkey method as an admin would (the provider row, `enabled = true`), straight in
/// the table: the release flag alone no longer turns the method on (OS6h P8).
pub async fn enable_method(f: &Fixture) {
    sqlx::query(
        "INSERT INTO identity.auth_provider \
             (id, slug, kind, display_name, enabled, display_order, created_at, updated_at) \
         VALUES ($1, 'passkey', 'passkey', 'Passkeys', true, 100, now(), now()) \
         ON CONFLICT DO NOTHING",
    )
    .bind(Uuid::now_v7())
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE identity.auth_provider SET enabled = true WHERE kind = 'passkey'")
        .execute(f.test.admin())
        .await
        .unwrap();
}

/// A fixture with the passkey method on (flag and registry row) and the three seeded people.
pub async fn env() -> Fixture {
    let f = fixture_with(enabled_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    enable_method(&f).await;
    f
}

/// Registers a passkey of `va` for `user` and returns its id.
pub async fn register(f: &Fixture, user: UserId, va: &mut VirtualAuthenticator) -> Uuid {
    let cx = member_cx(f, user);
    let start = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap();
    let response = va.create(&start.options).unwrap();
    f.identity
        .passkeys()
        .finish_registration(&cx, start.challenge_id, None, &response)
        .await
        .unwrap()
        .id
}

/// A session of `user` whose sign-in is now.
pub async fn fresh_session(f: &Fixture, user: UserId, method: SignInMethod) -> NewSession {
    let mut start = StartSession::new(user, method);
    start.auth_time = Some(f.clock.now());
    f.identity.start_session(start).await.unwrap()
}

/// The request context of a started session, as the HTTP layer builds it.
pub async fn session_cx(f: &Fixture, session: &NewSession) -> Ctx {
    let headers = cookie_headers(&session.set_cookie);
    match authenticate(&f.identity, &headers).await.unwrap() {
        Authentication::Session { principal, .. } => {
            let clock: std::sync::Arc<dyn Clock> = f.clock.clone();
            Ctx::builder(
                Actor::User {
                    user_id: principal.user_id,
                },
                principal,
                clock,
            )
            .build()
            .unwrap()
        }
        other => panic!("not a session: {other:?}"),
    }
}

/// The error as a passkey refusal, if it is one.
pub fn refusal(error: &IdentityError) -> Option<PasskeyError> {
    match error {
        IdentityError::Passkey(e) => Some(*e),
        _ => None,
    }
}

/// The signature counter inside a stored credential (found by key name, whatever the nesting).
pub async fn stored_counter(f: &Fixture, passkey: Uuid) -> u64 {
    let credential: Value = query_scalar("SELECT credential FROM identity.passkey WHERE id = $1")
        .bind(passkey)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    fn find(v: &Value) -> Option<u64> {
        match v {
            Value::Object(m) => m
                .get("counter")
                .and_then(Value::as_u64)
                .or_else(|| m.values().find_map(find)),
            Value::Array(a) => a.iter().find_map(find),
            _ => None,
        }
    }
    find(&credential).expect("a counter in the stored credential")
}
