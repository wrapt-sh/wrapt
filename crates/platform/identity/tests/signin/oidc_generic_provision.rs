//! `provision_identity` (OS6b, ADR-0120 section 3): linking by `(provider, subject)`, the trust
//! rule for email matching and bootstrap admins, and the `hd` rule (Google preset only, and only
//! with a non-empty `workspace_domains`). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::generic::{Multi, multi};
use support::{google, invite_hash_for};
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_identity::{IdentityError, IdentityOrigin, Refusal, VerifiedIdentity};

fn who(sub: &str, email: &str) -> VerifiedIdentity {
    google(sub, email)
}

fn refusal(e: IdentityError) -> Refusal {
    match e {
        IdentityError::SignInRefused(r) => r,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn at(id: Uuid, trusted: bool) -> IdentityOrigin {
    IdentityOrigin::Oidc {
        provider_id: id,
        trusted,
    }
}

async fn linked(m: &Multi, provider: Uuid) -> Vec<(String, Uuid)> {
    sqlx::query_as(
        "SELECT subject, user_id FROM identity.user_identity WHERE provider_id = $1 ORDER BY subject",
    )
    .bind(provider)
    .fetch_all(m.f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn an_invited_person_is_created_and_linked_and_found_by_subject_afterwards() {
    let m = multi(false).await;
    let p = m.provider("acme", &m.a, false).await;
    let hash = invite_hash_for(&m.f, "newbie@wrapt.example").await;
    let user =
        m.f.identity
            .provision_identity(
                &at(p, false),
                &who("sub-new", "newbie@wrapt.example"),
                Some(&hash),
            )
            .await
            .unwrap();
    assert_eq!(user.email, "newbie@wrapt.example");
    assert_eq!(
        linked(&m, p).await,
        [("sub-new".to_owned(), user.id.as_uuid())]
    );
    let google_sub: Option<String> =
        sqlx::query_scalar("SELECT google_sub FROM identity.\"user\" WHERE id = $1")
            .bind(user.id.as_uuid())
            .fetch_one(m.f.test.admin())
            .await
            .unwrap();
    assert!(
        google_sub.is_none(),
        "a generic subject never fills google_sub"
    );

    // The email changes at the IdP: the subject still finds the person.
    let again =
        m.f.identity
            .provision_identity(
                &at(p, false),
                &who("sub-new", "renamed@wrapt.example"),
                None,
            )
            .await
            .unwrap();
    assert_eq!(again.id, user.id);
    assert_eq!(again.email, "newbie@wrapt.example");
    assert_eq!(linked(&m, p).await.len(), 1);
    let login: bool = sqlx::query_scalar(
        "SELECT last_login_at IS NOT NULL FROM identity.user_identity WHERE provider_id = $1",
    )
    .bind(p)
    .fetch_one(m.f.test.admin())
    .await
    .unwrap();
    assert!(login);
}

#[tokio::test]
async fn an_untrusted_provider_never_matches_an_existing_account_by_email() {
    let m = multi(false).await;
    let p = m.provider("acme", &m.a, false).await;
    m.member("ada@wrapt.example", Role::Member).await;
    let e =
        m.f.identity
            .provision_identity(&at(p, false), &who("sub-x", "ada@wrapt.example"), None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::NotLinked);
    assert!(linked(&m, p).await.is_empty());
    assert_eq!(Refusal::NotLinked.code(), "not_linked");
    assert!(!Refusal::NotLinked.is_invite_family());
}

#[tokio::test]
async fn a_trusted_provider_links_by_email_once_and_a_second_subject_is_refused() {
    let m = multi(false).await;
    let p = m.provider("acme", &m.a, true).await;
    let ada = m.member("ada@wrapt.example", Role::Member).await;
    let user =
        m.f.identity
            .provision_identity(&at(p, true), &who("sub-1", "Ada@Wrapt.Example"), None)
            .await
            .unwrap();
    assert_eq!(user.id, ada);
    assert_eq!(linked(&m, p).await, [("sub-1".to_owned(), ada.as_uuid())]);
    let e =
        m.f.identity
            .provision_identity(&at(p, true), &who("sub-2", "ada@wrapt.example"), None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::SubjectMismatch);
    assert_eq!(linked(&m, p).await.len(), 1);
}

#[tokio::test]
async fn a_subject_linked_to_one_user_never_moves_to_another() {
    let m = multi(false).await;
    let p = m.provider("acme", &m.a, true).await;
    let ada = m.member("ada@wrapt.example", Role::Member).await;
    let bob = m.member("bob@wrapt.example", Role::Member).await;
    m.f.identity
        .provision_identity(&at(p, true), &who("sub-ada", "ada@wrapt.example"), None)
        .await
        .unwrap();
    // The same subject arrives with Bob's address: it is still Ada, and Bob gets no link.
    let user =
        m.f.identity
            .provision_identity(&at(p, true), &who("sub-ada", "bob@wrapt.example"), None)
            .await
            .unwrap();
    assert_eq!(user.id, ada);
    assert_eq!(linked(&m, p).await, [("sub-ada".to_owned(), ada.as_uuid())]);
    assert_ne!(user.id, bob);
}

#[tokio::test]
async fn two_providers_may_issue_one_subject_for_different_people() {
    let m = multi(false).await;
    let a = m.provider("acme-a", &m.a, true).await;
    let b = m.provider("acme-b", &m.b, true).await;
    let ada = m.member("ada@wrapt.example", Role::Member).await;
    let bob = m.member("bob@wrapt.example", Role::Member).await;
    let one =
        m.f.identity
            .provision_identity(&at(a, true), &who("42", "ada@wrapt.example"), None)
            .await
            .unwrap();
    let two =
        m.f.identity
            .provision_identity(&at(b, true), &who("42", "bob@wrapt.example"), None)
            .await
            .unwrap();
    assert_eq!((one.id, two.id), (ada, bob));
}

#[tokio::test]
async fn email_verified_is_required_and_nothing_is_created_without_it() {
    let m = multi(false).await;
    let p = m.provider("acme", &m.a, true).await;
    let hash = invite_hash_for(&m.f, "newbie@wrapt.example").await;
    let mut unverified = who("sub-u", "newbie@wrapt.example");
    unverified.email_verified = false;
    let before = m.users().await;
    let e =
        m.f.identity
            .provision_identity(&at(p, true), &unverified, Some(&hash))
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::EmailNotVerified);
    assert_eq!(m.users().await, before);
    assert!(linked(&m, p).await.is_empty());
}

#[tokio::test]
async fn bootstrap_admins_come_only_through_a_trusted_provider() {
    let m = multi(false).await;
    let untrusted = m.provider("lax", &m.a, false).await;
    let trusted = m.provider("strict", &m.b, true).await;
    let before = m.users().await;

    // No account yet: an untrusted provider does not create an admin.
    let e =
        m.f.identity
            .provision_identity(
                &at(untrusted, false),
                &who("s-boss", "boss@wrapt.example"),
                None,
            )
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::NotInvited);
    assert_eq!(m.users().await, before);

    // An existing member with a bootstrap address is not promoted through an untrusted provider,
    // even once the subject is linked (a lax IdP must not mint admins).
    let boss = m.member("boss@wrapt.example", Role::Member).await;
    let e =
        m.f.identity
            .provision_identity(
                &at(untrusted, false),
                &who("s-boss", "boss@wrapt.example"),
                None,
            )
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::NotLinked);
    sqlx::query(
        "INSERT INTO identity.user_identity (provider_id, subject, user_id, created_at) VALUES ($1, 's-boss', $2, now())",
    )
    .bind(untrusted)
    .bind(boss.as_uuid())
    .execute(m.f.test.admin())
    .await
    .unwrap();
    let user =
        m.f.identity
            .provision_identity(
                &at(untrusted, false),
                &who("s-boss", "boss@wrapt.example"),
                None,
            )
            .await
            .unwrap();
    assert_eq!(user.role, Role::Member, "not promoted");

    // A trusted provider promotes, and creates a bootstrap admin with no account and no invite.
    let user =
        m.f.identity
            .provision_identity(
                &at(trusted, true),
                &who("t-boss", "boss@wrapt.example"),
                None,
            )
            .await
            .unwrap();
    assert_eq!((user.id, user.role), (boss, Role::Admin));
}

#[tokio::test]
async fn a_trusted_provider_creates_a_bootstrap_admin_with_no_account() {
    let m = multi(false).await;
    let trusted = m.provider("strict", &m.b, true).await;
    let user =
        m.f.identity
            .provision_identity(
                &at(trusted, true),
                &who("t-boss", "boss@wrapt.example"),
                None,
            )
            .await
            .unwrap();
    assert_eq!(user.role, Role::Admin);
    assert_eq!(linked(&m, trusted).await.len(), 1);
}

#[tokio::test]
async fn hd_is_a_google_rule_and_only_with_a_non_empty_domain_list() {
    let m = multi(false).await;
    let p = m.provider("acme", &m.a, true).await;
    let hash = invite_hash_for(&m.f, "newbie@wrapt.example").await;
    // A generic provider's token has no meaningful hd: another domain or none is not a refusal.
    let mut other = who("sub-h", "newbie@wrapt.example");
    other.hd = Some("elsewhere.example".to_owned());
    let user =
        m.f.identity
            .provision_identity(&at(p, true), &other, Some(&hash))
            .await
            .unwrap();
    assert_eq!(user.email, "newbie@wrapt.example");
    let mut none = who("sub-h", "newbie@wrapt.example");
    none.hd = None;
    m.f.identity
        .provision_identity(&at(p, true), &none, None)
        .await
        .unwrap();

    // Google with the list set: the foreign domain is refused, as it always was.
    let ada = m.member("ada@wrapt.example", Role::Member).await;
    let mut foreign = who("g-ada", "ada@wrapt.example");
    foreign.hd = Some("elsewhere.example".to_owned());
    let e =
        m.f.identity
            .provision_identity(&IdentityOrigin::Google { trusted: true }, &foreign, None)
            .await
            .unwrap_err();
    assert_eq!(refusal(e), Refusal::WrongDomain);
    let _ = ada;
}

#[tokio::test]
async fn an_empty_workspace_domain_list_means_no_restriction_for_google() {
    let mut config = support::base_config();
    config.workspace_domains = Vec::new();
    let f = support::fixture_with(config, vec![]).await;
    let mut foreign = who("g-new", "newbie@elsewhere.example");
    foreign.hd = Some("elsewhere.example".to_owned());
    let hash = invite_hash_for(&f, "newbie@elsewhere.example").await;
    let user = f
        .identity
        .provision_identity(
            &IdentityOrigin::Google { trusted: true },
            &foreign,
            Some(&hash),
        )
        .await
        .unwrap();
    assert_eq!(user.email, "newbie@elsewhere.example");
    // And through the old entry point, with no hd at all.
    let mut bare = who("g-boss", "boss@wrapt.example");
    bare.hd = None;
    let boss = f.identity.provision_google(&bare, None).await.unwrap();
    assert_eq!(boss.role, Role::Admin);
}

#[tokio::test]
async fn provision_google_is_the_google_origin() {
    let f = support::fixture().await;
    let hash = invite_hash_for(&f, "newbie@wrapt.example").await;
    let user = f
        .identity
        .provision_google(&who("g-1", "newbie@wrapt.example"), Some(&hash))
        .await
        .unwrap();
    let sub: Option<String> =
        sqlx::query_scalar("SELECT google_sub FROM identity.\"user\" WHERE id = $1")
            .bind(user.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(sub.as_deref(), Some("g-1"));
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.user_identity")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(n, 0, "Google keeps google_sub");
}

/// Two first sign-ins with one `(provider, subject)` and the verified emails of two different
/// existing users race to link. Whoever loses must not get a session for the other's user: both
/// results name the user the subject ends up linked to (or the loser is refused).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_first_sign_ins_of_one_subject_end_with_one_owner() {
    let m = multi(false).await;
    let p = m.provider("acme", &m.a, true).await;
    for round in 0..12 {
        let (ea, eb) = (
            format!("ada{round}@wrapt.example"),
            format!("bob{round}@wrapt.example"),
        );
        m.member(&ea, Role::Member).await;
        m.member(&eb, Role::Member).await;
        let sub = format!("sub-{round}");
        let spawn = |email: String| {
            let identity = m.f.identity.clone();
            let sub = sub.clone();
            tokio::spawn(async move {
                identity
                    .provision_identity(&at(p, true), &who(&sub, &email), None)
                    .await
            })
        };
        let (a, b) = (spawn(ea), spawn(eb));
        let (a, b) = (a.await.unwrap(), b.await.unwrap());
        let owner: Uuid =
            sqlx::query_scalar("SELECT user_id FROM identity.user_identity WHERE subject = $1")
                .bind(&sub)
                .fetch_one(m.f.test.admin())
                .await
                .unwrap();
        for result in [a, b] {
            match result {
                Ok(user) => assert_eq!(
                    user.id.as_uuid(),
                    owner,
                    "round {round}: a session user the subject is not linked to"
                ),
                Err(e) => assert_eq!(refusal(e), Refusal::SubjectMismatch),
            }
        }
    }
}
