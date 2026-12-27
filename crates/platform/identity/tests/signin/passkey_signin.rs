//! Signing in with a passkey (OS6h plan T4, P3, P5, P10, P11, P13): the discoverable ceremony with
//! the virtual authenticator, the one uniform failure, the counter against the current credential,
//! overlapping ceremonies, removal before finish, and the address throttle. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::net::IpAddr;

use serde_json::Value;
use sqlx::{query, query_scalar};
use support::passkey::{ORIGIN, enabled_config, env, refusal, register, stored_counter};
use support::virtual_authenticator::VirtualAuthenticator;
use support::{
    Fixture, MAYA, TOM, advance, authenticate, cookie_headers, fixture_with, https_config, seeds,
    sign_in,
};
use uuid::Uuid;
use webauthn_rs::prelude::PublicKeyCredential;
use wrapt_core::Clock as _;
use wrapt_identity::passkey::PasskeyError;
use wrapt_identity::password::SessionRequest;
use wrapt_identity::{Authentication, IdentityError, IdentityEvent, NewSession};

fn request(ip: Option<IpAddr>) -> SessionRequest<'static> {
    SessionRequest {
        presented: None,
        ip,
        user_agent: Some("test-agent"),
    }
}

/// Starts and finishes a sign-in with `va` for the browser's own origin.
async fn sign_in_with(
    f: &Fixture,
    va: &mut VirtualAuthenticator,
    ip: Option<IpAddr>,
) -> Result<(NewSession, wrapt_core::id::UserId), IdentityError> {
    let start = f
        .identity
        .passkeys()
        .start_authentication(ip)
        .await
        .unwrap();
    let response = va.get(&start.options).unwrap();
    f.identity
        .passkeys()
        .finish_authentication(start.challenge_id, &response, &request(ip))
        .await
}

fn failures(f: &Fixture) -> Vec<String> {
    f.sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            IdentityEvent::PasskeySignInFailed { reason, .. } => Some(reason),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_registered_passkey_signs_the_person_in() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let id = register(&f, TOM, &mut va).await;
    assert_eq!(stored_counter(&f, id).await, 0);
    f.sink.take();

    advance(&f, 10);
    let (session, user) = sign_in_with(&f, &mut va, None).await.unwrap();
    assert_eq!(user, TOM);
    assert_eq!(session.info.auth_time, Some(f.clock.now()));
    let method: String = query_scalar("SELECT sign_in_method FROM identity.session WHERE id = $1")
        .bind(session.info.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(method, "passkey");
    match authenticate(&f.identity, &cookie_headers(&session.set_cookie))
        .await
        .unwrap()
    {
        Authentication::Session { principal, .. } => assert_eq!(principal.user_id, TOM),
        other => panic!("not a session: {other:?}"),
    }
    // The counter and the last-used time moved with the assertion.
    assert_eq!(stored_counter(&f, id).await, 1);
    let used: Option<wrapt_core::time::Timestamp> =
        query_scalar("SELECT last_used_at FROM identity.passkey WHERE id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(used, Some(f.clock.now()));
    let live: i64 = query_scalar("SELECT count(*) FROM identity.passkey_challenge")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(live, 0, "the challenge was spent");
    assert!(
        f.sink
            .events()
            .contains(&IdentityEvent::PasskeySignInSucceeded {
                user_id: TOM,
                passkey_id: id
            }),
        "{:?}",
        f.sink.events()
    );
}

#[tokio::test]
async fn the_options_are_discoverable_and_carry_no_conditional_hint() {
    let f = env().await;
    let start = f
        .identity
        .passkeys()
        .start_authentication(None)
        .await
        .unwrap();
    let json: Value = serde_json::to_value(&start.options).unwrap();
    assert!(json.get("mediation").is_none(), "{json}");
    let allow = &json["publicKey"]["allowCredentials"];
    assert!(
        allow.is_null() || allow.as_array().is_some_and(Vec::is_empty),
        "{json}"
    );
    assert_eq!(json["publicKey"]["userVerification"], "required");
}

#[tokio::test]
async fn a_presented_session_is_rotated() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let old = sign_in(&f, TOM).await;
    let headers = cookie_headers(&old.set_cookie);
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
                presented: Some(&headers),
                ip: None,
                user_agent: None,
            },
        )
        .await
        .unwrap();
    let reason: String = query_scalar("SELECT revoked_reason FROM identity.session WHERE id = $1")
        .bind(old.info.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(reason, "rotated");
}

/// Every cause answers the very same refusal, with its own reason only in the audit row.
#[tokio::test]
async fn every_failure_is_the_same_refusal_with_its_reason_in_the_audit_row() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let id = register(&f, TOM, &mut va).await;
    let ip: IpAddr = "192.0.2.10".parse().unwrap();
    let mut seen: Vec<String> = Vec::new();
    let mut expect = |error: IdentityError| {
        assert_eq!(refusal(&error), Some(PasskeyError::Failed), "{error:?}");
        seen.push(format!("{error:?}"));
    };

    // A response signed for another origin.
    let start = f
        .identity
        .passkeys()
        .start_authentication(Some(ip))
        .await
        .unwrap();
    let response = va
        .get_for_origin(&start.options, "https://evil.example")
        .unwrap();
    expect(
        f.identity
            .passkeys()
            .finish_authentication(start.challenge_id, &response, &request(Some(ip)))
            .await
            .unwrap_err(),
    );
    // A replayed finish.
    let start = f
        .identity
        .passkeys()
        .start_authentication(Some(ip))
        .await
        .unwrap();
    let response = va.get(&start.options).unwrap();
    f.identity
        .passkeys()
        .finish_authentication(start.challenge_id, &response, &request(Some(ip)))
        .await
        .unwrap();
    expect(
        f.identity
            .passkeys()
            .finish_authentication(start.challenge_id, &response, &request(Some(ip)))
            .await
            .unwrap_err(),
    );
    // An expired challenge.
    let start = f
        .identity
        .passkeys()
        .start_authentication(Some(ip))
        .await
        .unwrap();
    let response = va.get(&start.options).unwrap();
    advance(&f, 301);
    expect(
        f.identity
            .passkeys()
            .finish_authentication(start.challenge_id, &response, &request(Some(ip)))
            .await
            .unwrap_err(),
    );
    // A challenge that never existed.
    let response = {
        let start = f
            .identity
            .passkeys()
            .start_authentication(Some(ip))
            .await
            .unwrap();
        va.get(&start.options).unwrap()
    };
    expect(
        f.identity
            .passkeys()
            .finish_authentication(Uuid::now_v7(), &response, &request(Some(ip)))
            .await
            .unwrap_err(),
    );
    // A response for another challenge than the one named.
    let one = f
        .identity
        .passkeys()
        .start_authentication(Some(ip))
        .await
        .unwrap();
    let two = f
        .identity
        .passkeys()
        .start_authentication(Some(ip))
        .await
        .unwrap();
    let response = va.get(&one.options).unwrap();
    expect(
        f.identity
            .passkeys()
            .finish_authentication(two.challenge_id, &response, &request(Some(ip)))
            .await
            .unwrap_err(),
    );
    // A bad signature.
    let start = f
        .identity
        .passkeys()
        .start_authentication(Some(ip))
        .await
        .unwrap();
    let response = va.get(&start.options).unwrap();
    let mut wire = serde_json::to_value(&response).unwrap();
    let signature = wire["response"]["signature"].as_str().unwrap().to_owned();
    let flipped: String = signature
        .chars()
        .enumerate()
        .map(|(i, c)| {
            if i == 20 {
                if c == 'A' { 'B' } else { 'A' }
            } else {
                c
            }
        })
        .collect();
    wire["response"]["signature"] = flipped.into();
    let tampered: PublicKeyCredential = serde_json::from_value(wire).unwrap();
    expect(
        f.identity
            .passkeys()
            .finish_authentication(start.challenge_id, &tampered, &request(Some(ip)))
            .await
            .unwrap_err(),
    );
    // A suspended person.
    query("UPDATE identity.\"user\" SET status = 'suspended' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity.evict_cached_user(TOM);
    let start = f
        .identity
        .passkeys()
        .start_authentication(Some(ip))
        .await
        .unwrap();
    let response = va.get(&start.options).unwrap();
    expect(
        f.identity
            .passkeys()
            .finish_authentication(start.challenge_id, &response, &request(Some(ip)))
            .await
            .unwrap_err(),
    );
    // An unknown credential (the row is gone).
    query("UPDATE identity.\"user\" SET status = 'active' WHERE id = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity.evict_cached_user(TOM);
    query("DELETE FROM identity.passkey WHERE id = $1")
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
    let start = f
        .identity
        .passkeys()
        .start_authentication(Some(ip))
        .await
        .unwrap();
    let response = va.get(&start.options).unwrap();
    expect(
        f.identity
            .passkeys()
            .finish_authentication(start.challenge_id, &response, &request(Some(ip)))
            .await
            .unwrap_err(),
    );

    // The same text every time: nothing in the answer tells the causes apart.
    seen.dedup();
    assert_eq!(seen.len(), 1, "{seen:?}");
    let reasons = failures(&f);
    for wanted in [
        "origin_mismatch",
        "challenge",
        "bad_response",
        "inactive",
        "unknown_credential",
    ] {
        assert!(
            reasons.iter().any(|r| r == wanted),
            "{wanted} in {reasons:?}"
        );
    }
    // The audit row names no credential, challenge or response, only a reason and the address hash.
    let text = format!("{:?}", f.sink.events());
    assert!(!text.contains("192.0.2.10"), "the address is hashed");
    for event in f.sink.events() {
        if let IdentityEvent::PasskeySignInFailed { ip_hash, .. } = event {
            assert!(ip_hash.is_some());
        }
    }
}

#[tokio::test]
async fn a_counter_at_or_below_the_stored_one_is_refused_as_possibly_cloned() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let id = register(&f, TOM, &mut va).await;
    let cred = va.last_credential_id();
    va.set_next_counter(&cred, 5);
    sign_in_with(&f, &mut va, None).await.unwrap();
    assert_eq!(stored_counter(&f, id).await, 5);
    f.sink.take();

    va.set_next_counter(&cred, 5);
    let error = sign_in_with(&f, &mut va, None).await.unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::Failed));
    va.set_next_counter(&cred, 3);
    let error = sign_in_with(&f, &mut va, None).await.unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::Failed));
    assert_eq!(
        failures(&f),
        vec!["credential_possibly_cloned", "credential_possibly_cloned"]
    );
    assert_eq!(
        stored_counter(&f, id).await,
        5,
        "the stored counter did not move"
    );
    // The next honest assertion still works.
    va.set_next_counter(&cred, 6);
    sign_in_with(&f, &mut va, None).await.unwrap();
    assert_eq!(stored_counter(&f, id).await, 6);
}

/// Two ceremonies start from counter 0; one finishes at 2, the other at 1: only the first is
/// accepted, whichever order the browser sends them in (the state holds no copy of the counter).
#[tokio::test]
async fn overlapping_ceremonies_accept_only_the_first_to_finish() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let id = register(&f, TOM, &mut va).await;
    let cred = va.last_credential_id();
    let passkeys = f.identity.passkeys();
    let first = passkeys.start_authentication(None).await.unwrap();
    let second = passkeys.start_authentication(None).await.unwrap();
    va.set_next_counter(&cred, 2);
    let at_two = va.get(&first.options).unwrap();
    va.set_next_counter(&cred, 1);
    let at_one = va.get(&second.options).unwrap();

    passkeys
        .finish_authentication(first.challenge_id, &at_two, &request(None))
        .await
        .unwrap();
    let error = passkeys
        .finish_authentication(second.challenge_id, &at_one, &request(None))
        .await
        .unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::Failed));
    assert_eq!(stored_counter(&f, id).await, 2);
    assert_eq!(failures(&f), vec!["credential_possibly_cloned"]);
}

#[tokio::test]
async fn a_passkey_removed_between_start_and_finish_fails_the_same_way() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let id = register(&f, TOM, &mut va).await;
    let passkeys = f.identity.passkeys();
    let start = passkeys.start_authentication(None).await.unwrap();
    let response = va.get(&start.options).unwrap();
    query("DELETE FROM identity.passkey WHERE id = $1")
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
    let error = passkeys
        .finish_authentication(start.challenge_id, &response, &request(None))
        .await
        .unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::Failed));
    let sessions: i64 = query_scalar("SELECT count(*) FROM identity.session")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(sessions, 0);
}

#[tokio::test]
async fn twenty_failures_lock_the_address_and_a_locked_address_is_refused_first() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, TOM, &mut va).await;
    let ip: IpAddr = "192.0.2.77".parse().unwrap();
    let other: IpAddr = "192.0.2.78".parse().unwrap();
    let passkeys = f.identity.passkeys();
    let response = {
        let start = passkeys.start_authentication(Some(ip)).await.unwrap();
        va.get(&start.options).unwrap()
    };
    for n in 1..=20 {
        let error = passkeys
            .finish_authentication(Uuid::now_v7(), &response, &request(Some(ip)))
            .await
            .unwrap_err();
        assert_eq!(refusal(&error), Some(PasskeyError::Failed), "failure {n}");
    }
    // Locked: even a valid ceremony from this address is refused before any work.
    let start = passkeys.start_authentication(Some(ip)).await.unwrap();
    let valid = va.get(&start.options).unwrap();
    let error = passkeys
        .finish_authentication(start.challenge_id, &valid, &request(Some(ip)))
        .await
        .unwrap_err();
    match refusal(&error) {
        Some(PasskeyError::Throttled { retry_after_secs }) => assert!(retry_after_secs >= 1),
        other => panic!("{other:?}"),
    }
    let live: i64 = query_scalar("SELECT count(*) FROM identity.passkey_challenge")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    // The first start's challenge and this one: the refused finish spent neither.
    assert_eq!(live, 2, "a refused address spends no challenge");
    // Another address is unaffected.
    let start = passkeys.start_authentication(Some(other)).await.unwrap();
    let valid = va.get(&start.options).unwrap();
    passkeys
        .finish_authentication(start.challenge_id, &valid, &request(Some(other)))
        .await
        .unwrap();
    // The lock ends with time.
    advance(&f, 3_600);
    let start = passkeys.start_authentication(Some(ip)).await.unwrap();
    let valid = va.get(&start.options).unwrap();
    passkeys
        .finish_authentication(start.challenge_id, &valid, &request(Some(ip)))
        .await
        .unwrap();
}

#[tokio::test]
async fn the_method_off_answers_disabled() {
    let f = fixture_with(https_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let error = f
        .identity
        .passkeys()
        .start_authentication(None)
        .await
        .unwrap_err();
    assert_eq!(refusal(&error), Some(PasskeyError::Disabled));
    let _ = (enabled_config(), MAYA);
}
