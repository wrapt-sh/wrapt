//! The invite-only sign-in match (ADR-0109 §3): `provision_google` with an invite hash. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Fixture, MAYA, TOM, admin_cx, advance, fixture, google, seeds};
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_core::time::Clock as _;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{
    CreateInvites, IdentityError, IdentityEvent, InviteDelivery, InviteState, Refusal, SeedUser,
    UserStatus, email_sha256_hex, invite_token_hash,
};

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn refusal(e: IdentityError) -> Refusal {
    assert_eq!(e.error_code(), ErrorCode::Forbidden);
    match e {
        IdentityError::SignInRefused(r) => r,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Invites `email` as `role`; returns the token.
async fn invite(f: &Fixture, email: &str, role: Role) -> String {
    let out = f
        .identity
        .create_invites(
            &admin_cx(f, MAYA, 60),
            CreateInvites {
                emails: vec![email.to_owned()],
                role,
                delivery: InviteDelivery::Link,
            },
        )
        .await
        .unwrap();
    out[0]
        .issued
        .as_ref()
        .expect("an invite was created")
        .token
        .clone()
}

fn hash(token: &str) -> [u8; 32] {
    invite_token_hash(token)
}

async fn onboarded_at_is_set(f: &Fixture, email: &str) -> bool {
    sqlx::query_scalar("SELECT onboarded_at IS NOT NULL FROM identity.\"user\" WHERE email = $1")
        .bind(email)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn user_exists(f: &Fixture, email: &str) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM identity.\"user\" WHERE email = $1)")
        .bind(email)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn no_invite_and_no_user_is_not_invited_and_is_audited_with_the_email_hash() {
    let f = seeded().await;
    let g = google("sub-ada", "ada@wrapt.example");
    let e = f.identity.provision_google(&g, None).await.unwrap_err();
    assert_eq!(refusal(e), Refusal::NotInvited);
    assert!(!user_exists(&f, "ada@wrapt.example").await);
    let events = f.sink.events();
    assert!(
        events.iter().any(
            |e| matches!(e, IdentityEvent::SignInRefused { email_sha256, reason }
            if *email_sha256 == email_sha256_hex("ada@wrapt.example") && reason == "not_invited")
        ),
        "{events:?}"
    );
    // A foreign domain without an invite is not invited either.
    let mut other = google("sub-x", "x@elsewhere.example");
    other.hd = None;
    assert_eq!(
        refusal(f.identity.provision_google(&other, None).await.unwrap_err()),
        Refusal::NotInvited
    );
}

#[tokio::test]
async fn invite_states_are_refused_in_the_documented_order() {
    let f = seeded().await;
    let g = google("sub-ada", "ada@wrapt.example");

    // Unknown: well-formed but nothing stored, and plain garbage.
    let unknown = format!("hrn_inv_{}", "A".repeat(43));
    for bad in [unknown.as_str(), "nonsense"] {
        assert_eq!(
            refusal(
                f.identity
                    .provision_google(&g, Some(&hash(bad)))
                    .await
                    .unwrap_err()
            ),
            Refusal::InviteInvalid
        );
    }

    // Expired.
    let expired = invite(&f, "ada@wrapt.example", Role::Member).await;
    advance(&f, 25 * 3600);
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&g, Some(&hash(&expired)))
                .await
                .unwrap_err()
        ),
        Refusal::InviteExpired
    );

    // Revoked (replaced by a resend): the old token answers revoked, the new one works.
    let first = invite(&f, "bea@wrapt.example", Role::Member).await;
    let list = f
        .identity
        .list_invites(
            &admin_cx(&f, MAYA, 60),
            wrapt_identity::InviteQuery {
                state: Some(InviteState::Pending),
                after: None,
                limit: 50,
            },
        )
        .await
        .unwrap();
    let id = list
        .invites
        .iter()
        .find(|i| i.email == "bea@wrapt.example")
        .unwrap()
        .id;
    let resent = f
        .identity
        .resend_invite(&admin_cx(&f, MAYA, 60), id, InviteDelivery::Link)
        .await
        .unwrap();
    let bea = google("sub-bea", "bea@wrapt.example");
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&bea, Some(&hash(&first)))
                .await
                .unwrap_err()
        ),
        Refusal::InviteRevoked
    );

    // Used: redeem the new token, then present it again from another account.
    f.identity
        .provision_google(&bea, Some(&hash(&resent.token)))
        .await
        .unwrap();
    let again = google("sub-other", "bea@wrapt.example");
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&again, Some(&hash(&resent.token)))
                .await
                .unwrap_err()
        ),
        Refusal::SubjectMismatch,
        "an existing user with another subject is refused as before"
    );
    let cee = google("sub-cee", "cee@wrapt.example");
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&cee, Some(&hash(&resent.token)))
                .await
                .unwrap_err()
        ),
        Refusal::InviteUsed
    );
}

#[tokio::test]
async fn an_unverified_email_is_refused_and_consumes_nothing() {
    let f = seeded().await;
    let token = invite(&f, "ada@wrapt.example", Role::Member).await;
    let mut g = google("sub-ada", "ada@wrapt.example");
    g.email_verified = false;
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&g, Some(&hash(&token)))
                .await
                .unwrap_err()
        ),
        Refusal::EmailNotVerified
    );
    assert!(!user_exists(&f, "ada@wrapt.example").await);
    assert_eq!(
        f.identity
            .preview_invite(&token)
            .await
            .unwrap()
            .unwrap()
            .state,
        InviteState::Pending
    );
}

#[tokio::test]
async fn the_wrong_account_names_the_invited_address_and_consumes_nothing() {
    let f = seeded().await;
    let token = invite(&f, "ada@wrapt.example", Role::Member).await;
    let other = google("sub-bob", "bob@wrapt.example");
    let e = f
        .identity
        .provision_google(&other, Some(&hash(&token)))
        .await
        .unwrap_err();
    assert_eq!(
        refusal(e),
        Refusal::WrongAccount {
            invited_email: "ada@wrapt.example".to_owned()
        }
    );
    assert!(!user_exists(&f, "bob@wrapt.example").await);
    assert!(!user_exists(&f, "ada@wrapt.example").await);
    assert_eq!(
        f.identity
            .preview_invite(&token)
            .await
            .unwrap()
            .unwrap()
            .state,
        InviteState::Pending
    );
    // The right account still redeems it.
    let ada = google("sub-ada", "Ada@Wrapt.Example");
    f.identity
        .provision_google(&ada, Some(&hash(&token)))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_member_needs_a_workspace_domain_and_a_guest_does_not() {
    let f = seeded().await;
    // A member invite is only creatable for a Workspace address, so bind it to one and sign in
    // with a Google account that has no hosted domain.
    let token = invite(&f, "ada@wrapt.example", Role::Member).await;
    let mut no_hd = google("sub-ada", "ada@wrapt.example");
    no_hd.hd = None;
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&no_hd, Some(&hash(&token)))
                .await
                .unwrap_err()
        ),
        Refusal::WrongAccount {
            invited_email: "ada@wrapt.example".to_owned()
        }
    );
    let mut foreign_hd = google("sub-ada", "ada@wrapt.example");
    foreign_hd.hd = Some("elsewhere.example".to_owned());
    assert!(matches!(
        refusal(
            f.identity
                .provision_google(&foreign_hd, Some(&hash(&token)))
                .await
                .unwrap_err()
        ),
        Refusal::WrongAccount { .. }
    ));

    // A guest signs in with any account whose verified email matches.
    let guest = invite(&f, "pal@elsewhere.example", Role::Guest).await;
    let mut pal = google("sub-pal", "pal@elsewhere.example");
    pal.hd = None;
    let user = f
        .identity
        .provision_google(&pal, Some(&hash(&guest)))
        .await
        .unwrap();
    assert_eq!(user.role, Role::Guest);
}

#[tokio::test]
async fn success_creates_the_user_with_the_invites_role_and_redeems_in_one_transaction() {
    let f = seeded().await;
    let token = invite(&f, "ada@wrapt.example", Role::Member).await;
    f.sink.take();
    let user = f
        .identity
        .provision_google(&google("sub-ada", "ada@wrapt.example"), Some(&hash(&token)))
        .await
        .unwrap();
    assert_eq!(user.role, Role::Member);
    assert_eq!(user.status, UserStatus::Active);
    assert_eq!(user.last_login_at, Some(f.clock.now()));
    assert!(!onboarded_at_is_set(&f, "ada@wrapt.example").await);
    let invited_by: Uuid =
        sqlx::query_scalar("SELECT invited_by FROM identity.\"user\" WHERE id = $1")
            .bind(user.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(invited_by, MAYA.as_uuid());
    let redeemed = f.identity.preview_invite(&token).await.unwrap().unwrap();
    assert_eq!(redeemed.state, InviteState::Redeemed);
    assert_eq!(redeemed.redeemed_user, Some(user.id));
    let events = f.sink.events();
    assert!(events.iter().any(
        |e| matches!(e, IdentityEvent::UserProvisioned { user_id, role }
        if *user_id == user.id && *role == Role::Member)
    ));
    assert!(events.iter().any(
        |e| matches!(e, IdentityEvent::InviteRedeemed { user_id, .. }
        if *user_id == user.id)
    ));
    // The person is gated until the checklist is done.
    let principal = f
        .identity
        .principal_for(user.id, wrapt_core::principal::PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert!(principal.onboarding_pending);

    // An admin invite is gated as well; a guest invite is created onboarded.
    let admin_token = invite(&f, "lead@wrapt.example", Role::Admin).await;
    let lead = f
        .identity
        .provision_google(
            &google("sub-lead", "lead@wrapt.example"),
            Some(&hash(&admin_token)),
        )
        .await
        .unwrap();
    assert_eq!(lead.role, Role::Admin);
    assert!(!onboarded_at_is_set(&f, "lead@wrapt.example").await);
    let guest_token = invite(&f, "pal@elsewhere.example", Role::Guest).await;
    let mut pal = google("sub-pal", "pal@elsewhere.example");
    pal.hd = None;
    f.identity
        .provision_google(&pal, Some(&hash(&guest_token)))
        .await
        .unwrap();
    assert!(onboarded_at_is_set(&f, "pal@elsewhere.example").await);
}

#[tokio::test]
async fn bootstrap_admins_are_created_onboarded_and_ignore_a_token() {
    let f = seeded().await;
    let user = f
        .identity
        .provision_google(&google("sub-boss", "boss@wrapt.example"), None)
        .await
        .unwrap();
    assert_eq!(user.role, Role::Admin);
    assert!(onboarded_at_is_set(&f, "boss@wrapt.example").await);
}

#[tokio::test]
async fn dev_seeded_users_are_created_onboarded_and_a_reseed_leaves_a_gated_seed_alone() {
    let f = seeded().await;
    for email in ["maya@wrapt.example", "tom@wrapt.example"] {
        assert!(onboarded_at_is_set(&f, email).await, "{email}");
    }
    support::pending_user(&f, TOM).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    assert!(!onboarded_at_is_set(&f, "tom@wrapt.example").await);
}

#[tokio::test]
async fn an_existing_user_with_a_token_proceeds_only_for_their_own_invite() {
    let f = seeded().await;
    let token = invite(&f, "ada@wrapt.example", Role::Member).await;
    // A user created between the invite and the click, with the invite's address.
    f.identity
        .seed_users(&[SeedUser {
            id: wrapt_core::id::UserId::new(),
            email: "ada@wrapt.example",
            handle: "@ada",
            display_name: "Ada Fictional",
            role: Role::Member,
        }])
        .await
        .unwrap();
    let ada = f
        .identity
        .provision_google(&google("sub-ada", "ada@wrapt.example"), Some(&hash(&token)))
        .await
        .unwrap();
    assert_eq!(ada.email, "ada@wrapt.example");
    // The token is ignored: the invite stays open for an admin to revoke.
    assert_eq!(
        f.identity
            .preview_invite(&token)
            .await
            .unwrap()
            .unwrap()
            .state,
        InviteState::Pending
    );
    // Any other existing account is a wrong account and consumes nothing.
    let tom = google("sub-tom", "tom@wrapt.example");
    assert_eq!(
        refusal(
            f.identity
                .provision_google(&tom, Some(&hash(&token)))
                .await
                .unwrap_err()
        ),
        Refusal::WrongAccount {
            invited_email: "ada@wrapt.example".to_owned()
        }
    );
    assert_eq!(
        f.identity
            .preview_invite(&token)
            .await
            .unwrap()
            .unwrap()
            .state,
        InviteState::Pending
    );
}

#[tokio::test]
async fn domain_validation_is_role_aware_and_runs_after_the_lookup() {
    let f = seeded().await;
    // A guest redeems, then signs in again as an ordinary login: no token, no `hd`.
    let token = invite(&f, "pal@elsewhere.example", Role::Guest).await;
    let mut pal = google("sub-pal", "pal@elsewhere.example");
    pal.hd = None;
    let first = f
        .identity
        .provision_google(&pal, Some(&hash(&token)))
        .await
        .unwrap();
    let second = f.identity.provision_google(&pal, None).await.unwrap();
    assert_eq!(first.id, second.id);

    // A member without a configured `hd` is refused with `wrong_domain`.
    let mut tom = google("sub-tom", "tom@wrapt.example");
    tom.hd = None;
    assert_eq!(
        refusal(f.identity.provision_google(&tom, None).await.unwrap_err()),
        Refusal::WrongDomain
    );
    tom.hd = Some("elsewhere.example".to_owned());
    assert_eq!(
        refusal(f.identity.provision_google(&tom, None).await.unwrap_err()),
        Refusal::WrongDomain
    );
}

#[tokio::test]
async fn a_pending_invite_for_the_verified_email_is_visible_to_the_refusal_path() {
    let f = seeded().await;
    let _token = invite(&f, "ada@wrapt.example", Role::Member).await;
    assert!(
        f.identity
            .has_pending_invite_for("ada@wrapt.example")
            .await
            .unwrap()
    );
    assert!(
        !f.identity
            .has_pending_invite_for("nobody@wrapt.example")
            .await
            .unwrap()
    );
    advance(&f, 25 * 3600);
    assert!(
        !f.identity
            .has_pending_invite_for("ada@wrapt.example")
            .await
            .unwrap(),
        "an expired invite is not pending"
    );
}

/// A stub of the shell's hook: answers `required`, or an error.
struct Requirement(Result<bool, ()>);

impl wrapt_identity::OnboardingRequirement for Requirement {
    fn any_required(&self) -> futures_core::future::BoxFuture<'_, Result<bool, IdentityError>> {
        let answer = self.0;
        Box::pin(async move { answer.map_err(|()| IdentityError::Internal("stub failure")) })
    }
}

#[tokio::test]
async fn with_no_required_step_an_invited_member_or_admin_is_created_onboarded() {
    let f = seeded().await;
    f.identity
        .set_onboarding_requirement(std::sync::Arc::new(Requirement(Ok(false))));
    let token = invite(&f, "ada@wrapt.example", Role::Member).await;
    let user = f
        .identity
        .provision_google(&google("sub-ada", "ada@wrapt.example"), Some(&hash(&token)))
        .await
        .unwrap();
    assert!(onboarded_at_is_set(&f, "ada@wrapt.example").await);
    // Not gated before any checklist call.
    let principal = f
        .identity
        .principal_for(user.id, wrapt_core::principal::PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert!(!principal.onboarding_pending);
    let admin_token = invite(&f, "lead@wrapt.example", Role::Admin).await;
    f.identity
        .provision_google(
            &google("sub-lead", "lead@wrapt.example"),
            Some(&hash(&admin_token)),
        )
        .await
        .unwrap();
    assert!(onboarded_at_is_set(&f, "lead@wrapt.example").await);
}

#[tokio::test]
async fn a_required_step_an_error_or_no_hook_leaves_the_invited_member_gated() {
    for (answer, email, sub) in [
        (Some(Ok(true)), "ada@wrapt.example", "sub-ada"),
        (Some(Err(())), "bea@wrapt.example", "sub-bea"),
        (None, "cee@wrapt.example", "sub-cee"),
    ] {
        let f = seeded().await;
        if let Some(answer) = answer {
            f.identity
                .set_onboarding_requirement(std::sync::Arc::new(Requirement(answer)));
        }
        let token = invite(&f, email, Role::Member).await;
        f.identity
            .provision_google(&google(sub, email), Some(&hash(&token)))
            .await
            .unwrap();
        assert!(!onboarded_at_is_set(&f, email).await, "{email}");
    }
}

#[tokio::test]
async fn has_people_is_false_with_only_the_system_user() {
    let f = fixture().await;
    assert!(!f.identity.has_people().await.unwrap());
    f.identity.seed_users(&seeds()).await.unwrap();
    assert!(f.identity.has_people().await.unwrap());
}
