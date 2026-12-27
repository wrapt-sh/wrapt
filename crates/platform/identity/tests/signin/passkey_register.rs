//! Registering a passkey (OS6h plan T3, P3, P4, P5, P7, P11): the full ceremony with the virtual
//! authenticator, the options the server sends, the refusals and the audit event. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::Value;
use sqlx::{query, query_scalar};
use support::virtual_authenticator::{AuthenticatorRefusal, VirtualAuthenticator};
use support::{Fixture, MAYA, TOM, advance, cx_with, fixture_with, https_config, member_cx, seeds};
use url::Url;
use uuid::Uuid;
use wrapt_authz::AuthzError;
use wrapt_core::Ctx;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::passkey::PasskeyError;
use wrapt_identity::passkey::challenge::Purpose;
use wrapt_identity::{IdentityConfig, IdentityError, IdentityEvent};

const ORIGIN: &str = "https://wrapt.example";

fn enabled(mut c: IdentityConfig) -> IdentityConfig {
    c.passkey.enabled = true;
    c
}

async fn env() -> Fixture {
    let f = fixture_with(enabled(https_config()), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    support::passkey::enable_method(&f).await;
    f
}

fn tom(f: &Fixture) -> Ctx {
    member_cx(f, TOM)
}

fn failed(error: &IdentityError) -> Option<PasskeyError> {
    match error {
        IdentityError::Passkey(e) => Some(*e),
        _ => None,
    }
}

async fn count(f: &Fixture, user: Option<Uuid>) -> i64 {
    match user {
        Some(user) => query_scalar("SELECT count(*) FROM identity.passkey WHERE user_id = $1")
            .bind(user)
            .fetch_one(f.test.admin())
            .await
            .unwrap(),
        None => query_scalar("SELECT count(*) FROM identity.passkey")
            .fetch_one(f.test.admin())
            .await
            .unwrap(),
    }
}

async fn live_challenges(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.passkey_challenge")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

/// Runs the whole ceremony for `cx` and returns the passkey id.
async fn register(
    f: &Fixture,
    cx: &Ctx,
    va: &mut VirtualAuthenticator,
    name: Option<&str>,
) -> Uuid {
    let start = f
        .identity
        .passkeys()
        .start_registration(cx, None)
        .await
        .unwrap();
    let response = va.create(&start.options).unwrap();
    f.identity
        .passkeys()
        .finish_registration(cx, start.challenge_id, name, &response)
        .await
        .unwrap()
        .id
}

#[tokio::test]
async fn the_full_ceremony_stores_one_passkey_for_the_signed_in_person_and_audits_it() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let cx = tom(&f);
    let id = register(&f, &cx, &mut va, Some("  Work laptop ")).await;

    let (user, name, credential_id, credential, unused): (Uuid, String, Vec<u8>, Value, bool) =
        sqlx::query_as(
            "SELECT user_id, name, credential_id, credential, last_used_at IS NULL \
             FROM identity.passkey WHERE id = $1",
        )
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(user, TOM.as_uuid());
    assert_eq!(name, "Work laptop", "trimmed");
    assert_eq!(credential_id, va.last_credential_id());
    assert!(
        credential.is_object(),
        "the serialized credential is stored"
    );
    assert!(unused);
    assert_eq!(count(&f, None).await, 1);
    // The challenge was spent.
    assert_eq!(live_challenges(&f).await, 0);

    let events = f.sink.events();
    let added: Vec<_> = events
        .iter()
        .filter(|e| matches!(e, IdentityEvent::PasskeyAdded { .. }))
        .collect();
    assert_eq!(added.len(), 1, "{events:?}");
    assert_eq!(
        added[0],
        &IdentityEvent::PasskeyAdded {
            user_id: TOM,
            passkey_id: id,
            name_len: "Work laptop".len(),
        }
    );
    let text = format!("{events:?}");
    assert!(!text.contains("Work laptop"), "the name is not in an event");
}

#[tokio::test]
async fn the_options_ask_for_a_resident_key_and_user_verification_and_exclude_existing_credentials()
{
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let cx = tom(&f);

    let first = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap();
    let pk = &first.options.public_key;
    assert_eq!(pk.rp.id, "wrapt.example");
    assert_eq!(
        pk.user.id,
        TOM.as_uuid().as_bytes().to_vec(),
        "the handle is the person's id"
    );
    assert!(pk.exclude_credentials.is_none(), "nothing to exclude yet");
    let value = serde_json::to_value(&first.options).unwrap();
    let selection = &value["publicKey"]["authenticatorSelection"];
    assert_eq!(selection["residentKey"], "required");
    assert_eq!(selection["requireResidentKey"], true);
    assert_eq!(selection["userVerification"], "required");
    assert_eq!(value["publicKey"]["attestation"], "none");

    // Finish it, then start again: the first credential is excluded.
    let response = va.create(&first.options).unwrap();
    f.identity
        .passkeys()
        .finish_registration(&cx, first.challenge_id, None, &response)
        .await
        .unwrap();
    let second = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap();
    let excluded: Vec<Vec<u8>> = second
        .options
        .public_key
        .exclude_credentials
        .as_ref()
        .unwrap()
        .iter()
        .map(|e| e.id.clone())
        .collect();
    assert_eq!(excluded, vec![va.last_credential_id()]);
    // So the same authenticator is not enrolled twice: it refuses.
    assert_eq!(
        va.create(&second.options).unwrap_err(),
        AuthenticatorRefusal::Excluded
    );
    // Another person's options exclude nothing of Tom's.
    let maya = member_cx(&f, MAYA);
    let other = f
        .identity
        .passkeys()
        .start_registration(&maya, None)
        .await
        .unwrap();
    assert!(other.options.public_key.exclude_credentials.is_none());
}

#[tokio::test]
async fn a_pat_a_service_account_and_a_stale_session_are_refused_with_step_up_required() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let good = tom(&f);
    let start = f
        .identity
        .passkeys()
        .start_registration(&good, None)
        .await
        .unwrap();
    let response = va.create(&start.options).unwrap();

    let bad = [
        cx_with(&f, TOM, Role::Member, PrincipalKind::Pat, Some(60)),
        cx_with(
            &f,
            TOM,
            Role::Member,
            PrincipalKind::ServiceAccount,
            Some(60),
        ),
        cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(16 * 60)),
        cx_with(&f, TOM, Role::Member, PrincipalKind::Session, None),
    ];
    for cx in &bad {
        let e = f
            .identity
            .passkeys()
            .start_registration(cx, None)
            .await
            .unwrap_err();
        assert!(
            matches!(e, IdentityError::Authz(AuthzError::StepUpRequired)),
            "{e:?}"
        );
        let e = f
            .identity
            .passkeys()
            .finish_registration(cx, start.challenge_id, None, &response)
            .await
            .unwrap_err();
        assert!(
            matches!(e, IdentityError::Authz(AuthzError::StepUpRequired)),
            "{e:?}"
        );
    }
    // The refusals did not spend the challenge: the real session still finishes.
    f.identity
        .passkeys()
        .finish_registration(&good, start.challenge_id, None, &response)
        .await
        .unwrap();
    assert_eq!(count(&f, None).await, 1);
}

#[tokio::test]
async fn a_replayed_finish_and_an_expired_challenge_fail_uniformly() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let cx = tom(&f);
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
        .unwrap();
    let again = f
        .identity
        .passkeys()
        .finish_registration(&cx, start.challenge_id, None, &response)
        .await
        .unwrap_err();
    assert_eq!(failed(&again), Some(PasskeyError::Failed), "{again:?}");
    assert_eq!(count(&f, None).await, 1);

    // An expired challenge (the clock moved past 5 minutes) is the same failure.
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let start = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap();
    let response = va.create(&start.options).unwrap();
    advance(&f, 301);
    let cx = tom(&f); // a fresh sign-in at the new time
    let late = f
        .identity
        .passkeys()
        .finish_registration(&cx, start.challenge_id, None, &response)
        .await
        .unwrap_err();
    assert_eq!(failed(&late), Some(PasskeyError::Failed), "{late:?}");
    assert_eq!(count(&f, None).await, 1);

    // An unknown challenge id is the same again.
    let unknown = f
        .identity
        .passkeys()
        .finish_registration(&cx, Uuid::now_v7(), None, &response)
        .await
        .unwrap_err();
    assert_eq!(failed(&unknown), Some(PasskeyError::Failed));
}

#[tokio::test]
async fn another_persons_challenge_fails_and_stays_usable_for_its_owner() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let tom_cx = tom(&f);
    let maya_cx = member_cx(&f, MAYA);
    let start = f
        .identity
        .passkeys()
        .start_registration(&tom_cx, None)
        .await
        .unwrap();
    let response = va.create(&start.options).unwrap();
    let e = f
        .identity
        .passkeys()
        .finish_registration(&maya_cx, start.challenge_id, None, &response)
        .await
        .unwrap_err();
    assert_eq!(failed(&e), Some(PasskeyError::Failed), "{e:?}");
    assert_eq!(count(&f, None).await, 0);
    f.identity
        .passkeys()
        .finish_registration(&tom_cx, start.challenge_id, None, &response)
        .await
        .unwrap();
    assert_eq!(count(&f, Some(TOM.as_uuid())).await, 1);
    assert_eq!(count(&f, Some(MAYA.as_uuid())).await, 0);
}

#[tokio::test]
async fn a_challenge_of_another_purpose_is_not_a_registration_challenge() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let cx = tom(&f);
    let start = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap();
    let response = va.create(&start.options).unwrap();
    // The same row id presented as a step-up challenge finds nothing.
    let challenges = f.identity.passkey_challenges();
    let cx0 = wrapt_testkit::system_ctx(f.clock.clone());
    let mut tx = wrapt_db::Tx::begin(f.test.db(), wrapt_identity::SCHEMA, &cx0)
        .await
        .unwrap();
    assert!(
        challenges
            .consume(&mut tx, start.challenge_id, Purpose::StepUp, Some(TOM))
            .await
            .unwrap()
            .is_none()
    );
    tx.rollback().await.unwrap();
    f.identity
        .passkeys()
        .finish_registration(&cx, start.challenge_id, None, &response)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_response_signed_for_another_origin_is_origin_mismatch_not_the_uniform_failure() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let cx = tom(&f);
    let start = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap();
    let response = va
        .create_for_origin(&start.options, "https://wrapt.phish.example")
        .unwrap();
    let e = f
        .identity
        .passkeys()
        .finish_registration(&cx, start.challenge_id, None, &response)
        .await
        .unwrap_err();
    assert_eq!(failed(&e), Some(PasskeyError::OriginMismatch), "{e:?}");
    assert_ne!(PasskeyError::OriginMismatch, PasskeyError::Failed);
    assert_eq!(PasskeyError::OriginMismatch.code(), "origin_mismatch");
    assert_eq!(count(&f, None).await, 0);
    // The challenge was spent by being presented.
    assert_eq!(live_challenges(&f).await, 0);
    let retry = f
        .identity
        .passkeys()
        .finish_registration(
            &cx,
            start.challenge_id,
            None,
            &va.create(&start.options).unwrap(),
        )
        .await
        .unwrap_err();
    assert_eq!(failed(&retry), Some(PasskeyError::Failed));
}

#[tokio::test]
async fn a_credential_id_held_by_anyone_is_refused_uniformly_and_nothing_is_written() {
    let f = env().await;
    let cx = tom(&f);
    for holder in [MAYA, TOM] {
        let mut va = VirtualAuthenticator::new(ORIGIN);
        let start = f
            .identity
            .passkeys()
            .start_registration(&cx, None)
            .await
            .unwrap();
        let response = va.create(&start.options).unwrap();
        // The id is already someone's (another person, or this one).
        query(
            "INSERT INTO identity.passkey (id, user_id, name, credential_id, credential, created_at) \
             VALUES ($1, $2, 'Taken', $3, '{}'::jsonb, now())",
        )
        .bind(Uuid::now_v7())
        .bind(holder.as_uuid())
        .bind(va.last_credential_id())
        .execute(f.test.admin())
        .await
        .unwrap();
        let before = count(&f, None).await;
        f.sink.take();
        let e = f
            .identity
            .passkeys()
            .finish_registration(&cx, start.challenge_id, None, &response)
            .await
            .unwrap_err();
        assert_eq!(failed(&e), Some(PasskeyError::Failed), "{holder:?}: {e:?}");
        assert_eq!(count(&f, None).await, before);
        assert!(
            !f.sink
                .events()
                .iter()
                .any(|e| matches!(e, IdentityEvent::PasskeyAdded { .. }))
        );
    }
}

#[tokio::test]
async fn the_name_is_one_to_sixty_characters_and_defaults_to_a_label() {
    let f = env().await;
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let cx = tom(&f);

    // An invalid name is refused before the challenge is spent.
    let start = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap();
    let response = va.create(&start.options).unwrap();
    for bad in ["", "   ", &"x".repeat(61), "tab\there", "nul\u{0}"] {
        let e = f
            .identity
            .passkeys()
            .finish_registration(&cx, start.challenge_id, Some(bad), &response)
            .await
            .unwrap_err();
        assert_eq!(
            failed(&e),
            Some(PasskeyError::InvalidName),
            "{bad:?}: {e:?}"
        );
    }
    assert_eq!(live_challenges(&f).await, 1, "nothing was spent");
    let sixty = "é".repeat(60);
    let view = f
        .identity
        .passkeys()
        .finish_registration(&cx, start.challenge_id, Some(&sixty), &response)
        .await
        .unwrap();
    assert_eq!(view.name, sixty, "60 characters, not 60 bytes");

    // No name: a label by count.
    let mut another = VirtualAuthenticator::new(ORIGIN);
    let a = register(&f, &cx, &mut another, None).await;
    let names: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT id, name FROM identity.passkey ORDER BY created_at, id")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(names[1], (a, "Passkey 2".to_owned()));
}

#[tokio::test]
async fn at_most_ten_passkeys_per_person() {
    let f = env().await;
    let cx = tom(&f);
    for _ in 0..10 {
        let mut va = VirtualAuthenticator::new(ORIGIN);
        register(&f, &cx, &mut va, None).await;
    }
    assert_eq!(count(&f, Some(TOM.as_uuid())).await, 10);
    let e = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap_err();
    assert_eq!(failed(&e), Some(PasskeyError::LimitReached), "{e:?}");
    // Another person has their own ten.
    let mut va = VirtualAuthenticator::new(ORIGIN);
    register(&f, &member_cx(&f, MAYA), &mut va, None).await;
}

#[tokio::test]
async fn the_limit_holds_at_finish_too() {
    let f = env().await;
    let cx = tom(&f);
    for _ in 0..9 {
        let mut va = VirtualAuthenticator::new(ORIGIN);
        register(&f, &cx, &mut va, None).await;
    }
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let start = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap();
    let response = va.create(&start.options).unwrap();
    // A tenth lands from another ceremony while this one is open.
    query(
        "INSERT INTO identity.passkey (id, user_id, name, credential_id, credential, created_at) \
         VALUES ($1, $2, 'Tenth', '\\xaa'::bytea, '{}'::jsonb, now())",
    )
    .bind(Uuid::now_v7())
    .bind(TOM.as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    let e = f
        .identity
        .passkeys()
        .finish_registration(&cx, start.challenge_id, None, &response)
        .await
        .unwrap_err();
    assert_eq!(failed(&e), Some(PasskeyError::LimitReached), "{e:?}");
    assert_eq!(count(&f, Some(TOM.as_uuid())).await, 10);
}

#[tokio::test]
async fn the_method_off_answers_not_found_and_an_unusable_origin_is_unsupported() {
    // The release flag off (the default).
    let f = fixture_with(https_config(), vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let cx = tom(&f);
    let e = f
        .identity
        .passkeys()
        .start_registration(&cx, None)
        .await
        .unwrap_err();
    assert_eq!(failed(&e), Some(PasskeyError::Disabled));
    assert_eq!(
        wrapt_core::HasErrorCode::error_code(&e),
        wrapt_core::ErrorCode::NotFound
    );
    let mut va = VirtualAuthenticator::new(ORIGIN);
    let on = env().await;
    let start = on
        .identity
        .passkeys()
        .start_registration(&tom(&on), None)
        .await
        .unwrap();
    let response = va.create(&start.options).unwrap();
    let e = f
        .identity
        .passkeys()
        .finish_registration(&cx, start.challenge_id, None, &response)
        .await
        .unwrap_err();
    assert_eq!(failed(&e), Some(PasskeyError::Disabled));
    assert!(!f.identity.passkey_enabled().await.unwrap());
    assert!(on.identity.passkey_enabled().await.unwrap());

    // On, but the origin is an IP address: no browser can use it.
    let mut c = IdentityConfig::new(Url::parse("https://192.0.2.7").unwrap());
    c.workspace_domains = vec!["wrapt.example".to_owned()];
    let ip = fixture_with(enabled(c), vec![]).await;
    ip.identity.seed_users(&seeds()).await.unwrap();
    support::passkey::enable_method(&ip).await;
    let e = ip
        .identity
        .passkeys()
        .start_registration(&tom(&ip), None)
        .await
        .unwrap_err();
    assert_eq!(failed(&e), Some(PasskeyError::Unsupported), "{e:?}");
    assert!(ip.identity.passkey_relying_party().is_none());
}
