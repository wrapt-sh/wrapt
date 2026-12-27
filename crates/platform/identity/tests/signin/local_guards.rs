//! The guards of local mode (OV1b plan D8, task A4): while the local owner is the only person,
//! every path that would admit a second person refuses, so local mode never ends with an owner
//! who has no credential. Covers sign-in-time provisioning (a configured bootstrap admin, an
//! invite redemption by provider and by password, a domain sign-up), reactivating a user and
//! `admin create`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::StatusCode;
use serde_json::json;
use sqlx::query_scalar;
use support::generic::{Multi, multi_with};
use support::password::ORIGIN;
use support::web::{post_json, send};
use support::{TOM, admin_cx, google, invite_hash_for};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::Role;
use wrapt_identity::password::SessionRequest;
use wrapt_identity::{
    CreateInvites, IdentityConfig, IdentityError, IdentityOrigin, InviteDelivery, NewCliAdmin,
    PasswordConfig, Refusal, SetupError, UserStatus, VerifiedIdentity,
};

const GOOD: &str = "velvet-harbor-58-quartz";

fn who(sub: &str, email: &str) -> VerifiedIdentity {
    google(sub, email)
}

fn at(id: Uuid, trusted: bool) -> IdentityOrigin {
    IdentityOrigin::Oidc {
        provider_id: id,
        trusted,
    }
}

fn password_on(c: &mut IdentityConfig) {
    c.password = PasswordConfig {
        enabled: true,
        ..PasswordConfig::default()
    };
}

/// Local mode: the seeded people are deactivated and the owner is made as the setup page makes it.
async fn enter_local_mode(m: &Multi) -> UserId {
    sqlx::query("UPDATE identity.\"user\" SET status = 'deactivated' WHERE NOT is_system")
        .execute(m.f.test.admin())
        .await
        .unwrap();
    // The seeds completed setup; the owner is made on a pending instance, as the setup page does.
    sqlx::query(
        "UPDATE identity.instance SET setup_completed_at = NULL, setup_completed_by = NULL",
    )
    .execute(m.f.test.admin())
    .await
    .unwrap();
    let made =
        m.f.identity
            .instance()
            .create_local_owner(&SessionRequest {
                presented: None,
                ip: None,
                user_agent: None,
            })
            .await
            .unwrap();
    assert_eq!(
        m.f.identity.instance().local_mode().await.unwrap(),
        Some(made.user_id)
    );
    made.user_id
}

async fn people(m: &Multi) -> i64 {
    query_scalar("SELECT count(*) FROM identity.\"user\" WHERE NOT is_system")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap()
}

fn signup_closed(e: &IdentityError) {
    assert!(
        matches!(e, IdentityError::SignInRefused(Refusal::SignupClosed)),
        "{e:?}"
    );
}

#[tokio::test]
async fn a_configured_bootstrap_admin_is_not_provisioned_in_local_mode() {
    let m = multi_with(false, |_| {}).await;
    let provider = m.provider("acme", &m.a, true).await;
    enter_local_mode(&m).await;
    let before = people(&m).await;
    // `boss@wrapt.example` is in `bootstrap_admins` of the fixture and the provider is trusted.
    let e =
        m.f.identity
            .provision_identity(
                &at(provider, true),
                &who("sub-boss", "boss@wrapt.example"),
                None,
            )
            .await
            .unwrap_err();
    signup_closed(&e);
    assert_eq!(people(&m).await, before, "no user was created");
    assert!(
        m.f.identity
            .instance()
            .local_mode()
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn an_invite_redeemed_by_a_provider_is_refused_in_local_mode() {
    let m = multi_with(false, |_| {}).await;
    let provider = m.provider("acme", &m.a, false).await;
    // An invite from before local mode (no path creates one in local mode).
    let hash = invite_hash_for(&m.f, "newbie@wrapt.example").await;
    enter_local_mode(&m).await;
    let before = people(&m).await;
    let e =
        m.f.identity
            .provision_identity(
                &at(provider, false),
                &who("sub-new", "newbie@wrapt.example"),
                Some(&hash),
            )
            .await
            .unwrap_err();
    signup_closed(&e);
    assert_eq!(people(&m).await, before);
    let open: i64 = query_scalar(
        "SELECT count(*) FROM identity.invite WHERE redeemed_at IS NULL AND revoked_at IS NULL",
    )
    .fetch_one(m.f.test.admin())
    .await
    .unwrap();
    assert_eq!(open, 1, "the invite was not consumed");
}

#[tokio::test]
async fn an_invite_redeemed_by_password_is_refused_in_local_mode() {
    let m = multi_with(false, |c| {
        password_on(c);
        c.workspace_domains = Vec::new();
    })
    .await;
    let out =
        m.f.identity
            .create_invites(
                &m.admin(),
                CreateInvites {
                    emails: vec!["ada@elsewhere.example".to_owned()],
                    role: Role::Member,
                    delivery: InviteDelivery::Link,
                },
            )
            .await
            .unwrap();
    let token = out[0].issued.as_ref().unwrap().token.clone();
    enter_local_mode(&m).await;
    let before = people(&m).await;
    let r = send(
        &m.router,
        post_json(
            "/auth/invite/password",
            &json!({"token": token, "display_name": "Ada Fictional", "password": GOOD}).to_string(),
            ORIGIN,
            None,
        ),
    )
    .await;
    assert_ne!(r.status, StatusCode::OK, "{r:?}");
    assert!(r.set_cookies().is_empty(), "{r:?}");
    assert_eq!(people(&m).await, before);
    let credentials: i64 = query_scalar("SELECT count(*) FROM identity.credential")
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    assert_eq!(credentials, 0);
}

#[tokio::test]
async fn a_domain_sign_up_is_refused_in_local_mode() {
    let m = multi_with(false, |_| {}).await;
    let provider = m.provider("acme", &m.a, true).await;
    enter_local_mode(&m).await;
    // A mode no endpoint can set in local mode, written the way an older build left it.
    sqlx::query(
        "INSERT INTO identity.signup_policy (updated_at) VALUES (now()) ON CONFLICT DO NOTHING",
    )
    .execute(m.f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE identity.signup_policy SET mode = 'domain', domains = ARRAY['wrapt.example']",
    )
    .execute(m.f.test.admin())
    .await
    .unwrap();
    let before = people(&m).await;
    let e =
        m.f.identity
            .provision_identity(
                &at(provider, true),
                &who("sub-x", "new@wrapt.example"),
                None,
            )
            .await
            .unwrap_err();
    signup_closed(&e);
    assert_eq!(people(&m).await, before);
}

#[tokio::test]
async fn reactivating_a_person_is_refused_in_local_mode() {
    let m = multi_with(false, |_| {}).await;
    let owner = enter_local_mode(&m).await;
    // A person deactivated before local mode (the seeds).
    let e =
        m.f.identity
            .set_status(&admin_cx(&m.f, owner, 60), TOM, UserStatus::Active)
            .await
            .unwrap_err();
    assert!(matches!(e, IdentityError::AccountRequired), "{e:?}");
    let status: String = query_scalar("SELECT status FROM identity.\"user\" WHERE id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(m.f.test.admin())
        .await
        .unwrap();
    assert_eq!(status, "deactivated");
    // Deactivating (or leaving the owner as it is) stays allowed.
    m.f.identity
        .set_status(&admin_cx(&m.f, owner, 60), owner, UserStatus::Active)
        .await
        .unwrap();
}

#[tokio::test]
async fn admin_create_is_refused_in_local_mode() {
    let m = multi_with(false, |_| {}).await;
    enter_local_mode(&m).await;
    let before = people(&m).await;
    for force in [false, true] {
        let e =
            m.f.identity
                .instance()
                .admin_cli_create(NewCliAdmin {
                    email: "ops@wrapt.example",
                    display_name: None,
                    force_additional: force,
                    complete_setup: false,
                    enable_password: true,
                })
                .await
                .unwrap_err();
        assert!(
            matches!(e, SetupError::Error(IdentityError::AccountRequired)),
            "force={force}: {e:?}"
        );
    }
    assert_eq!(people(&m).await, before);
}
