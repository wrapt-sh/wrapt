//! Sign-up through a provider (OS6d T2, ADR-0120 section 5): the mode decides what a person with
//! no user and no invite gets from `provision_identity`. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use futures_core::future::BoxFuture;
use http::StatusCode;
use support::generic::{Multi, multi, sign_in};
use support::{google, invite_hash_for};
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_identity::{
    Admission, Admit, IdentityError, IdentityEvent, IdentityOrigin, OnboardingRequirement, Refusal,
    SignupMode, UpdateSignupPolicy, VerifiedIdentity, admission,
};

const STRANGER: &str = "stranger@mail.example";
const OTHER: &str = "other@elsewhere.example";

fn who(sub: &str, email: &str) -> VerifiedIdentity {
    google(sub, email)
}

fn at(id: Uuid, trusted: bool) -> IdentityOrigin {
    IdentityOrigin::Oidc {
        provider_id: id,
        trusted,
    }
}

fn refusal(e: IdentityError) -> Refusal {
    match e {
        IdentityError::SignInRefused(r) => r,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A fixture with a trusted provider `acme` and an untrusted one `lax`, in `mode`.
async fn env(mode: SignupMode, domains: &[&str], role: Role) -> (Multi, Uuid, Uuid) {
    let m = multi(false).await;
    let trusted = m.provider("acme", &m.a, true).await;
    let lax = m.provider("lax", &m.b, false).await;
    set(&m, mode, domains, role).await;
    (m, trusted, lax)
}

async fn set(m: &Multi, mode: SignupMode, domains: &[&str], role: Role) {
    m.f.identity
        .set_signup_policy(
            &m.admin(),
            UpdateSignupPolicy {
                mode: Some(mode),
                domains: Some(domains.iter().map(|d| (*d).to_owned()).collect()),
                domain_role: Some(role),
            },
            None,
        )
        .await
        .unwrap();
    m.f.sink.take();
}

async fn requests(m: &Multi, status: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM identity.signup_request WHERE status = $1")
        .bind(status)
        .fetch_one(m.f.test.admin())
        .await
        .unwrap()
}

async fn reasons(m: &Multi) -> Vec<String> {
    m.f.sink
        .events()
        .into_iter()
        .filter_map(|e| match e {
            IdentityEvent::SignInRefused { reason, .. } => Some(reason),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn the_default_mode_keeps_every_existing_behaviour() {
    let m = multi(false).await;
    let p = m.provider("acme", &m.a, true).await;
    let e =
        m.f.identity
            .provision_identity(&at(p, true), &who("s1", STRANGER), None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::NotInvited);
    assert_eq!(m.users().await, 3);
    assert_eq!(requests(&m, "pending").await, 0);
    // The invite still redeems.
    let hash = invite_hash_for(&m.f, "invitee@wrapt.example").await;
    let user =
        m.f.identity
            .provision_identity(
                &at(p, true),
                &who("s2", "invitee@wrapt.example"),
                Some(&hash),
            )
            .await
            .unwrap();
    assert_eq!(user.role, Role::Member);
}

#[tokio::test]
async fn an_unverified_email_is_refused_before_any_mode_logic() {
    let (m, p, _) = env(SignupMode::Domain, &["mail.example"], Role::Member).await;
    let mut unverified = who("s1", STRANGER);
    unverified.email_verified = false;
    let e =
        m.f.identity
            .provision_identity(&at(p, true), &unverified, None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::EmailNotVerified);
    set(&m, SignupMode::Approval, &[], Role::Member).await;
    let e =
        m.f.identity
            .provision_identity(&at(p, true), &unverified, None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::EmailNotVerified);
    assert_eq!(m.users().await, 3);
    assert_eq!(requests(&m, "pending").await, 0);
}

#[tokio::test]
async fn an_untrusted_provider_never_admits_by_domain_nor_files_a_request() {
    let (m, _, lax) = env(SignupMode::Domain, &["mail.example"], Role::Member).await;
    let e =
        m.f.identity
            .provision_identity(&at(lax, false), &who("s1", STRANGER), None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::NotInvited);
    set(&m, SignupMode::Approval, &[], Role::Member).await;
    let e =
        m.f.identity
            .provision_identity(&at(lax, false), &who("s1", STRANGER), None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::NotInvited);
    assert_eq!(m.users().await, 3);
    assert_eq!(requests(&m, "pending").await, 0);
}

#[tokio::test]
async fn closed_refuses_every_origin_and_an_invite_still_redeems() {
    let (m, p, lax) = env(SignupMode::Closed, &[], Role::Member).await;
    for (origin, sub) in [(at(p, true), "s1"), (at(lax, false), "s2")] {
        let e =
            m.f.identity
                .provision_identity(&origin, &who(sub, STRANGER), None)
                .await
                .unwrap_err();
        assert_eq!(refusal(e), Refusal::SignupClosed);
    }
    assert_eq!(Refusal::SignupClosed.code(), "signup_closed");
    assert_eq!(Refusal::SignupPending.code(), "signup_pending");
    assert_eq!(m.users().await, 3);
    assert_eq!(reasons(&m).await, ["signup_closed", "signup_closed"]);
    let hash = invite_hash_for(&m.f, "invitee@wrapt.example").await;
    let user =
        m.f.identity
            .provision_identity(
                &at(p, true),
                &who("s3", "invitee@wrapt.example"),
                Some(&hash),
            )
            .await
            .unwrap();
    assert_eq!(user.email, "invitee@wrapt.example");
}

struct NotRequired;

impl OnboardingRequirement for NotRequired {
    fn any_required(&self) -> BoxFuture<'_, Result<bool, IdentityError>> {
        Box::pin(async { Ok(false) })
    }
}

async fn onboarded(m: &Multi, email: &str) -> bool {
    sqlx::query_scalar("SELECT onboarded_at IS NOT NULL FROM identity.\"user\" WHERE email = $1")
        .bind(email)
        .fetch_one(m.f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn domain_creates_the_user_as_the_domain_role_gated_and_a_second_sign_in_matches_the_link() {
    let (m, p, _) = env(SignupMode::Domain, &["mail.example"], Role::Member).await;
    let user =
        m.f.identity
            .provision_identity(&at(p, true), &who("s1", "Stranger@Mail.Example"), None)
            .await
            .unwrap();
    assert_eq!(user.email, STRANGER);
    assert_eq!(user.role, Role::Member);
    assert!(
        !onboarded(&m, STRANGER).await,
        "gated while a step is required"
    );
    let invited_by: Option<Uuid> =
        sqlx::query_scalar("SELECT invited_by FROM identity.\"user\" WHERE email = $1")
            .bind(STRANGER)
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert!(invited_by.is_none());
    assert!(m.f.sink.events().iter().any(|e| matches!(
        e,
        IdentityEvent::UserProvisioned {
            role: Role::Member,
            ..
        }
    )));
    let again =
        m.f.identity
            .provision_identity(&at(p, true), &who("s1", STRANGER), None)
            .await
            .unwrap();
    assert_eq!(again.id, user.id);
    assert_eq!(m.users().await, 4);
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM identity.user_identity WHERE provider_id = $1 AND user_id = $2",
    )
    .bind(p)
    .bind(user.id.as_uuid())
    .fetch_one(m.f.test.admin())
    .await
    .unwrap();
    assert_eq!(linked, 1);
}

#[tokio::test]
async fn domain_is_not_gated_when_no_step_is_required_and_a_guest_never_is() {
    let (m, p, _) = env(SignupMode::Domain, &["mail.example"], Role::Member).await;
    m.f.identity
        .set_onboarding_requirement(Arc::new(NotRequired));
    m.f.identity
        .provision_identity(&at(p, true), &who("s1", STRANGER), None)
        .await
        .unwrap();
    assert!(onboarded(&m, STRANGER).await);

    set(&m, SignupMode::Domain, &["mail.example"], Role::Guest).await;
    let guest =
        m.f.identity
            .provision_identity(&at(p, true), &who("s2", "guest@mail.example"), None)
            .await
            .unwrap();
    assert_eq!(guest.role, Role::Guest);
    assert!(onboarded(&m, "guest@mail.example").await);
}

#[tokio::test]
async fn domain_refuses_an_address_outside_the_list_and_a_subdomain() {
    let (m, p, _) = env(SignupMode::Domain, &["mail.example"], Role::Member).await;
    for (sub, email) in [
        ("s1", OTHER),
        ("s2", "x@sub.mail.example"),
        ("s3", "x@notmail.example"),
    ] {
        let e =
            m.f.identity
                .provision_identity(&at(p, true), &who(sub, email), None)
                .await
                .unwrap_err();
        assert_eq!(refusal(e), Refusal::NotInvited, "{email}");
    }
    assert_eq!(m.users().await, 3);
}

#[tokio::test]
async fn approval_files_one_idempotent_request_and_refuses_the_sign_in() {
    let (m, p, _) = env(SignupMode::Approval, &[], Role::Member).await;
    for _ in 0..3 {
        let e =
            m.f.identity
                .provision_identity(&at(p, true), &who("s1", "Stranger@Mail.Example"), None)
                .await
                .unwrap_err();
        assert_eq!(refusal(e), Refusal::SignupPending);
    }
    assert_eq!(m.users().await, 3, "no user exists before approval");
    assert_eq!(requests(&m, "pending").await, 1);
    type Stored = (Option<String>, Option<Vec<u8>>, String, Option<Vec<u8>>);
    let (email, hash, source, token): Stored =
        sqlx::query_as("SELECT email, email_hash, source, token_hash FROM identity.signup_request")
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert_eq!(email.as_deref(), Some(STRANGER));
    assert_eq!(source, "oidc");
    assert!(token.is_none());
    assert_eq!(hash.unwrap().len(), 32);
    let events = m.f.sink.events();
    let filed = events
        .iter()
        .filter(|e| matches!(e, IdentityEvent::SignupRequested { .. }))
        .count();
    assert_eq!(filed, 1, "only the first sign-in files: {events:?}");
    assert_eq!(
        reasons(&m).await,
        ["signup_pending", "signup_pending", "signup_pending"]
    );
    let dump = format!("{events:?}");
    assert!(!dump.contains("mail.example"), "no address in an event");
}

#[tokio::test]
async fn approval_caps_the_queue_at_one_hundred_and_refuses_nothing_filed() {
    let (m, p, _) = env(SignupMode::Approval, &[], Role::Member).await;
    sqlx::query(
        "INSERT INTO identity.signup_request (id, email_hash, email, source, status, requested_at, expires_at)
         SELECT gen_random_uuid(), sha256(convert_to('seed' || g || '@mail.example', 'UTF8')),
                'seed' || g || '@mail.example', 'oidc', 'pending', now(), now() + interval '30 days'
         FROM generate_series(1, 99) g",
    )
    .execute(m.f.test.admin())
    .await
    .unwrap();
    let e =
        m.f.identity
            .provision_identity(&at(p, true), &who("s1", STRANGER), None)
            .await
            .unwrap_err();
    assert_eq!(
        refusal(e),
        Refusal::SignupPending,
        "the hundredth is admitted"
    );
    assert_eq!(requests(&m, "pending").await, 100);
    // The queue is full: a new person is refused SignupClosed and nothing is filed.
    let e =
        m.f.identity
            .provision_identity(&at(p, true), &who("s2", "late@mail.example"), None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::SignupClosed);
    assert_eq!(requests(&m, "pending").await, 100);
    // The person already pending stays idempotent even when the queue is full.
    let e =
        m.f.identity
            .provision_identity(&at(p, true), &who("s1", STRANGER), None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::SignupPending);
    assert_eq!(requests(&m, "pending").await, 100);
}

#[tokio::test]
async fn the_admission_function_is_shared_idempotent_and_capped() {
    let (m, _, _) = env(SignupMode::Approval, &[], Role::Member).await;
    let cx = wrapt_testkit::system_ctx(m.f.clock.clone());
    let now = cx.now();
    let cx = &cx;
    let admit = |email: &'static str| {
        let m = &m;
        async move {
            let mut tx = wrapt_db::Tx::begin(m.f.test.db(), wrapt_identity::SCHEMA, cx)
                .await
                .unwrap();
            let out = admission(&mut tx, now, Admit::Oidc { email })
                .await
                .unwrap();
            tx.commit().await.unwrap();
            out
        }
    };
    let first = admit("a@mail.example").await;
    let Admission::Filed(id) = first else {
        panic!("{first:?}")
    };
    assert_eq!(admit("a@mail.example").await, Admission::Existing(id));
    assert!(matches!(admit("b@mail.example").await, Admission::Filed(_)));
    assert_eq!(requests(&m, "pending").await, 2);
}

#[tokio::test]
async fn bootstrap_admins_and_existing_people_are_unaffected_in_every_mode() {
    for mode in [SignupMode::Closed, SignupMode::Domain, SignupMode::Approval] {
        let (m, p, _) = env(mode, &["wrapt.example"], Role::Member).await;
        let boss =
            m.f.identity
                .provision_identity(&at(p, true), &who("sb", "boss@wrapt.example"), None)
                .await
                .unwrap();
        assert_eq!(boss.role, Role::Admin);
        let tom =
            m.f.identity
                .provision_identity(&at(p, true), &who("st", "tom@wrapt.example"), None)
                .await
                .unwrap();
        assert_eq!(tom.email, "tom@wrapt.example");
        assert_eq!(requests(&m, "pending").await, 0);
    }
}

#[tokio::test]
async fn the_refusal_pages_are_rendered_by_the_server_not_the_spa() {
    let m = multi(false).await;
    m.provider("acme", &m.a, true).await;
    m.provider("lax", &m.b, false).await;
    m.a.update(|s| s.email = STRANGER.to_owned());
    set(&m, SignupMode::Closed, &[], Role::Member).await;
    let r = sign_in(&m, "acme", &m.a).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{r:?}");
    assert!(r.body.contains("<h1>Sign-up is closed</h1>"), "{}", r.body);
    assert!(
        r.body
            .contains("This Wrapt accepts new people by invitation only.")
            && r.body.contains("Ask an admin for an invite."),
        "{}",
        r.body
    );
    assert_eq!(m.sessions().await, 0);

    set(&m, SignupMode::Approval, &[], Role::Member).await;
    let r = sign_in(&m, "acme", &m.a).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{r:?}");
    assert!(
        r.body
            .contains("<h1>Your request is waiting for approval</h1>")
            && r.body.contains(
                "An administrator reviews each request. Nothing more is needed from you."
            )
            && r.body
                .contains("Sign in again once you have been told it is approved.")
            && !r.body.contains("we email you"),
        "{}",
        r.body
    );
    assert_eq!(m.sessions().await, 0);
    assert_eq!(requests(&m, "pending").await, 1);
}
