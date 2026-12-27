//! The first-run gate's fact (ADR-0109 §4): who is pending, what lifts it, and how it shows in
//! the principal, its fingerprint, `me` and the bootstrap payload. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{
    Fixture, MAYA, TOM, ZOE, authenticate, cookie_headers, fixture, google, member_cx, seeds,
    sign_in,
};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role, SYSTEM_USER_ID};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{Authentication, IdentityEvent, OnboardingMethod, OnboardingState};
use wrapt_testkit::ctx_for;

const GUEST: UserId = UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_0009));

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

/// Makes `user` gated again, the way an invite redemption leaves a member.
async fn gate(f: &Fixture, user: UserId) {
    sqlx::query("UPDATE identity.\"user\" SET onboarded_at = NULL WHERE id = $1")
        .bind(user.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity
        .principal_for(user, PrincipalKind::Session)
        .await
        .unwrap();
}

async fn pending(f: &Fixture, user: UserId) -> bool {
    f.identity
        .principal_for(user, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap()
        .onboarding_pending
}

#[tokio::test]
async fn seeded_and_just_in_time_users_are_not_gated() {
    let f = seeded().await;
    for user in [MAYA, TOM, ZOE] {
        assert!(!pending(&f, user).await);
    }
    // A bootstrap admin created at sign-in is never pending.
    let boss = f
        .identity
        .provision_google(&google("sub-boss", "boss@wrapt.example"), None)
        .await
        .unwrap();
    assert_eq!(boss.role, Role::Admin);
    assert!(!pending(&f, boss.id).await);
}

#[tokio::test]
async fn an_active_admin_or_member_without_onboarded_at_is_pending() {
    let f = seeded().await;
    gate(&f, TOM).await;
    gate(&f, MAYA).await;
    assert!(pending(&f, TOM).await);
    assert!(pending(&f, MAYA).await);
    assert!(!pending(&f, ZOE).await);
    // The batch form agrees, for every kind of credential.
    let map = f
        .identity
        .principals_for(&[TOM, MAYA, ZOE], PrincipalKind::Pat)
        .await
        .unwrap();
    assert!(map[&TOM].as_ref().unwrap().onboarding_pending);
    assert!(map[&MAYA].as_ref().unwrap().onboarding_pending);
    assert!(!map[&ZOE].as_ref().unwrap().onboarding_pending);
}

#[tokio::test]
async fn a_guest_is_never_pending_and_an_inactive_user_has_no_principal() {
    let f = seeded().await;
    f.identity
        .seed_users(&[wrapt_identity::SeedUser {
            id: GUEST,
            email: "pal@elsewhere.example",
            handle: "@pal",
            display_name: "Pal Guest",
            role: Role::Guest,
        }])
        .await
        .unwrap();
    sqlx::query("UPDATE identity.\"user\" SET onboarded_at = NULL WHERE id = $1")
        .bind(GUEST.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(!pending(&f, GUEST).await);
    gate(&f, TOM).await;
    f.identity
        .set_status(
            &support::admin_cx(&f, MAYA, 60),
            TOM,
            wrapt_identity::UserStatus::Suspended,
        )
        .await
        .unwrap();
    assert!(
        f.identity
            .principal_for(TOM, PrincipalKind::Session)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_fingerprint_changes_when_the_gate_lifts() {
    let f = seeded().await;
    gate(&f, TOM).await;
    let session = sign_in(&f, TOM).await;
    let headers = cookie_headers(&session.set_cookie);
    let before = authenticate(&f.identity, &headers).await.unwrap();
    assert!(before.principal().unwrap().onboarding_pending);
    let fp_before = before.access_fingerprint().unwrap();

    f.identity
        .mark_onboarded(&member_cx(&f, TOM))
        .await
        .unwrap();
    let after = authenticate(&f.identity, &headers).await.unwrap();
    assert!(!after.principal().unwrap().onboarding_pending);
    assert_ne!(after.access_fingerprint().unwrap(), fp_before);
}

#[tokio::test]
async fn mark_onboarded_lifts_the_callers_own_gate_once() {
    let f = seeded().await;
    gate(&f, TOM).await;
    gate(&f, ZOE).await;
    assert!(
        f.identity
            .mark_onboarded(&member_cx(&f, TOM))
            .await
            .unwrap()
    );
    assert_eq!(
        f.sink.take(),
        vec![IdentityEvent::UserOnboarded {
            user_id: TOM,
            method: OnboardingMethod::Completed,
        }]
    );
    assert!(!pending(&f, TOM).await);
    // Idempotent: nothing more is recorded.
    assert!(
        !f.identity
            .mark_onboarded(&member_cx(&f, TOM))
            .await
            .unwrap()
    );
    assert!(f.sink.events().is_empty());
    // Only the caller's own user changes.
    assert!(pending(&f, ZOE).await);
    let at: Option<wrapt_core::time::Timestamp> =
        sqlx::query_scalar("SELECT onboarded_at FROM identity.\"user\" WHERE id = $1")
            .bind(TOM.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(at.is_some());
}

#[tokio::test]
async fn mark_onboarded_refuses_the_system_user_and_unknown_users() {
    let f = seeded().await;
    let system = ctx_for(
        wrapt_core::principal::Principal::new(SYSTEM_USER_ID, Role::Admin, PrincipalKind::Session),
        f.clock.clone(),
    );
    let e = f.identity.mark_onboarded(&system).await.unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::Conflict);
    let nobody = UserId::from_uuid(Uuid::from_u128(0x0192_aaaa_0000_7000_8000_0000_0000_00ff));
    let e = f
        .identity
        .mark_onboarded(&member_cx(&f, nobody))
        .await
        .unwrap_err();
    assert_eq!(e.error_code(), ErrorCode::NotFound);
}

#[tokio::test]
async fn me_and_bootstrap_carry_the_onboarding_state() {
    let f = seeded().await;
    gate(&f, TOM).await;
    let session = sign_in(&f, TOM).await;
    let headers = cookie_headers(&session.set_cookie);
    let Authentication::Session { principal, session } =
        authenticate(&f.identity, &headers).await.unwrap()
    else {
        panic!("a session");
    };
    let cx = ctx_for((*principal).clone(), f.clock.clone());
    assert_eq!(
        f.identity.me(&cx).await.unwrap().onboarding,
        OnboardingState::Pending
    );
    assert_eq!(
        f.identity
            .bootstrap(&cx, &session)
            .await
            .unwrap()
            .onboarding,
        OnboardingState::Pending
    );
    f.identity.mark_onboarded(&cx).await.unwrap();
    let done = authenticate(&f.identity, &headers).await.unwrap();
    let cx = ctx_for(done.principal().unwrap().clone(), f.clock.clone());
    assert_eq!(
        f.identity.me(&cx).await.unwrap().onboarding,
        OnboardingState::Done
    );

    // Guests are "not required"; the wire names are fixed.
    let guest = wrapt_core::principal::Principal::new(GUEST, Role::Guest, PrincipalKind::Session);
    assert_eq!(OnboardingState::of(&guest), OnboardingState::NotRequired);
    assert_eq!(
        [
            OnboardingState::Pending,
            OnboardingState::Done,
            OnboardingState::NotRequired
        ]
        .map(OnboardingState::as_str),
        ["pending", "done", "not_required"]
    );
    assert_eq!(
        serde_json::to_value(OnboardingState::NotRequired).unwrap(),
        serde_json::json!("not_required")
    );
}
