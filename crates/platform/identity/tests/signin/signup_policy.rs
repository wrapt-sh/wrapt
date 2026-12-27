//! The sign-up policy service (OS6d, ADR-0120 section 5): the default, authorization, `If-Match`,
//! validation, the mail-requirement rule and the audit event. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use futures_core::future::BoxFuture;
use support::generic::{multi, multi_with};
use support::password::password_config;
use support::{MAYA, TOM, admin_cx, base_config, cx_with, fixture_with, member_cx, seeds};
use wrapt_authz::AuthzError;
use wrapt_core::Version;
use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_db::DbError;
use wrapt_identity::{
    IdentityConfig, IdentityError, IdentityEvent, SignupMode, SignupNotice, SignupNotifier,
    UpdateSignupPolicy,
};

struct Quiet;

impl SignupNotifier for Quiet {
    fn notify<'a>(&'a self, _notice: &'a SignupNotice) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

fn mode(mode: SignupMode) -> UpdateSignupPolicy {
    UpdateSignupPolicy {
        mode: Some(mode),
        ..UpdateSignupPolicy::default()
    }
}

fn domains(list: &[&str]) -> UpdateSignupPolicy {
    UpdateSignupPolicy {
        domains: Some(list.iter().map(|d| (*d).to_owned()).collect()),
        ..UpdateSignupPolicy::default()
    }
}

async fn env(config: IdentityConfig) -> support::Fixture {
    let f = fixture_with(config, vec![]).await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn verification_unavailable(r: &Result<impl std::fmt::Debug, IdentityError>) -> bool {
    matches!(r, Err(IdentityError::Conflict("verification_unavailable")))
}

#[tokio::test]
async fn no_row_reads_as_invite_with_no_domains() {
    let f = env(base_config()).await;
    let p = f
        .identity
        .get_signup_policy(&admin_cx(&f, MAYA, 60))
        .await
        .unwrap();
    assert_eq!(p.mode, SignupMode::Invite);
    assert!(p.domains.is_empty());
    assert_eq!(p.domain_role, Role::Member);
    assert_eq!(p.revision, 1);
    assert_eq!(
        f.identity.current_signup_policy().await.unwrap().mode,
        SignupMode::Invite
    );
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM identity.signup_policy")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(rows, 0, "reading never writes");
}

#[tokio::test]
async fn a_member_learns_nothing_and_a_write_needs_a_fresh_sign_in() {
    let f = env(base_config()).await;
    let member = member_cx(&f, TOM);
    assert!(matches!(
        f.identity.get_signup_policy(&member).await,
        Err(IdentityError::NotFound)
    ));
    assert!(matches!(
        f.identity
            .set_signup_policy(&member, mode(SignupMode::Closed), None)
            .await,
        Err(IdentityError::NotFound)
    ));
    let stale = admin_cx(&f, MAYA, 3_600);
    let pat = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Pat, Some(60));
    assert!(f.identity.get_signup_policy(&stale).await.is_ok());
    for cx in [&stale, &pat] {
        assert!(matches!(
            f.identity
                .set_signup_policy(cx, mode(SignupMode::Closed), None)
                .await,
            Err(IdentityError::Authz(AuthzError::StepUpRequired))
        ));
    }
    assert_eq!(
        f.identity.current_signup_policy().await.unwrap().mode,
        SignupMode::Invite
    );
}

#[tokio::test]
async fn a_change_bumps_the_revision_and_a_stale_if_match_conflicts() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let first = f
        .identity
        .set_signup_policy(
            &admin,
            mode(SignupMode::Closed),
            Some(Version::try_from(1).unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(first.mode, SignupMode::Closed);
    assert_eq!(first.revision, 2);
    assert_eq!(first.updated_by, Some(MAYA));
    let e = f
        .identity
        .set_signup_policy(
            &admin,
            mode(SignupMode::Invite),
            Some(Version::try_from(1).unwrap()),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(e, IdentityError::Db(DbError::VersionConflict(_))),
        "{e:?}"
    );
    assert_eq!(
        f.identity.current_signup_policy().await.unwrap().mode,
        SignupMode::Closed
    );
    let second = f
        .identity
        .set_signup_policy(
            &admin,
            mode(SignupMode::Invite),
            Some(Version::try_from(2).unwrap()),
        )
        .await
        .unwrap();
    assert_eq!(second.revision, 3);
}

#[tokio::test]
async fn domains_are_normalised_and_checked_and_the_role_is_member_or_guest() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let p = f
        .identity
        .set_signup_policy(
            &admin,
            domains(&[" Mail.Example ", "mail.example", "corp.example."]),
            None,
        )
        .await
        .unwrap();
    assert_eq!(p.domains, ["mail.example", "corp.example"]);
    for bad in [
        "",
        "nodot",
        "a b.example",
        "-a.example",
        "a-.example",
        "a..example",
        "@mail.example",
        "mail.example/x",
        "user@mail.example",
    ] {
        assert!(
            matches!(
                f.identity
                    .set_signup_policy(&admin, domains(&[bad]), None)
                    .await,
                Err(IdentityError::Invalid(_))
            ),
            "{bad:?}"
        );
    }
    let many: Vec<String> = (0..51).map(|i| format!("d{i}.example")).collect();
    let refs: Vec<&str> = many.iter().map(String::as_str).collect();
    assert!(matches!(
        f.identity
            .set_signup_policy(&admin, domains(&refs), None)
            .await,
        Err(IdentityError::Invalid(_))
    ));
    let fifty = &refs[..50];
    assert_eq!(
        f.identity
            .set_signup_policy(&admin, domains(fifty), None)
            .await
            .unwrap()
            .domains
            .len(),
        50
    );
    for role in [Role::Admin] {
        let update = UpdateSignupPolicy {
            domain_role: Some(role),
            ..UpdateSignupPolicy::default()
        };
        assert!(matches!(
            f.identity.set_signup_policy(&admin, update, None).await,
            Err(IdentityError::Invalid(_))
        ));
    }
    let guest = UpdateSignupPolicy {
        domain_role: Some(Role::Guest),
        ..UpdateSignupPolicy::default()
    };
    assert_eq!(
        f.identity
            .set_signup_policy(&admin, guest, None)
            .await
            .unwrap()
            .domain_role,
        Role::Guest
    );
}

#[tokio::test]
async fn domain_and_approval_are_refused_without_a_verification_path() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    assert!(!f.identity.signup_verification_available().await.unwrap());
    for m in [SignupMode::Domain, SignupMode::Approval] {
        let r = f.identity.set_signup_policy(&admin, mode(m), None).await;
        assert!(verification_unavailable(&r), "{r:?}");
    }
    // A notifier alone is not enough: the person must be able to sign in afterwards.
    f.identity.set_signup_notifier(Arc::new(Quiet));
    let r = f
        .identity
        .set_signup_policy(&admin, mode(SignupMode::Domain), None)
        .await;
    assert!(verification_unavailable(&r), "{r:?}");
    // The modes that admit nobody on their own need nothing.
    for m in [SignupMode::Closed, SignupMode::Invite] {
        f.identity
            .set_signup_policy(&admin, mode(m), None)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn a_password_without_mail_is_not_a_path_but_mail_with_a_password_is() {
    let f = env(password_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    let r = f
        .identity
        .set_signup_policy(&admin, mode(SignupMode::Approval), None)
        .await;
    assert!(verification_unavailable(&r), "{r:?}");
    f.identity.set_signup_notifier(Arc::new(Quiet));
    assert!(f.identity.signup_verification_available().await.unwrap());
    for m in [SignupMode::Domain, SignupMode::Approval] {
        assert_eq!(
            f.identity
                .set_signup_policy(&admin, mode(m), None)
                .await
                .unwrap()
                .mode,
            m
        );
    }
}

#[tokio::test]
async fn a_trusted_enabled_provider_is_a_path_an_untrusted_one_is_not() {
    let m = multi(false).await;
    let admin = m.admin();
    let untrusted = m.provider("lax", &m.a, false).await;
    let r =
        m.f.identity
            .set_signup_policy(&admin, mode(SignupMode::Domain), None)
            .await;
    assert!(verification_unavailable(&r), "{r:?}");
    m.provider("acme", &m.b, true).await;
    let _ = untrusted;
    let p =
        m.f.identity
            .set_signup_policy(&admin, mode(SignupMode::Domain), None)
            .await
            .unwrap();
    assert_eq!(p.mode, SignupMode::Domain);
}

#[tokio::test]
async fn a_disabled_trusted_provider_is_not_a_path() {
    // Password sign-in is on so the provider can be turned off (the last way in stays).
    let m = multi_with(false, |c| c.password.enabled = true).await;
    let id = m.provider("acme", &m.a, true).await;
    m.f.identity
        .set_auth_provider_enabled(&m.admin(), id, false, None)
        .await
        .unwrap();
    let r =
        m.f.identity
            .set_signup_policy(&m.admin(), mode(SignupMode::Approval), None)
            .await;
    assert!(verification_unavailable(&r), "{r:?}");
}

#[tokio::test]
async fn a_change_records_the_event_in_the_transaction_and_a_no_op_records_nothing() {
    let f = env(base_config()).await;
    let admin = admin_cx(&f, MAYA, 60);
    f.identity
        .set_signup_policy(&admin, mode(SignupMode::Closed), None)
        .await
        .unwrap();
    let events = f.sink.take();
    assert!(
        events.iter().any(|e| matches!(
            e,
            IdentityEvent::SignupModeChanged {
                from: SignupMode::Invite,
                to: SignupMode::Closed,
                domain_count: 0,
                by,
                ..
            } if *by == MAYA
        )),
        "{events:?}"
    );
    let again = f
        .identity
        .set_signup_policy(&admin, mode(SignupMode::Closed), None)
        .await
        .unwrap();
    assert_eq!(again.revision, 2, "nothing changed, nothing written");
    assert!(f.sink.take().is_empty());

    // The event is in the writing transaction: a sink that fails aborts the change.
    let failing = support::with_sink(&f, f.test.db(), Arc::new(support::FailingSink));
    assert!(
        failing
            .set_signup_policy(&admin, mode(SignupMode::Invite), None)
            .await
            .is_err()
    );
    assert_eq!(
        f.identity.current_signup_policy().await.unwrap().mode,
        SignupMode::Closed
    );
}
