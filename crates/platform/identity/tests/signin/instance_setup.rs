//! Instance setup (OS6c, ADR-0120 sections 1, 2 and 4): the setup state and its backfill, the setup
//! token and its exchange, the first admin and the one guard around it (D12), completing setup, and
//! the operator's `admin` CLI service (D5, D13). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use http::HeaderMap;
use sha2::{Digest, Sha256};
use sqlx::{query, query_scalar};
use support::password::{PASSWORD, store_password};
use support::{Fixture, MAYA, TOM, ZOE, admin_cx, advance, fixture, fixture_with, google, seeds};
use wrapt_authz::AuthzError;
use wrapt_core::principal::Role;
use wrapt_identity::password::SessionRequest;
use wrapt_identity::password::policy::PolicyViolation;
use wrapt_identity::{
    IdentityError, IdentityEvent, InstancePreset, NewCliAdmin, NewFirstAdmin, SetupError,
    SetupProof, SetupState,
};

const EMAIL: &str = "ada@wrapt.example";

fn token_of(link: &str) -> String {
    let (path, fragment) = link.split_once('#').expect("a fragment");
    assert_eq!(path, "http://localhost:5173/setup", "{link}");
    let token = fragment.strip_prefix("token=").expect("token=");
    assert!(token.starts_with("wsetup_"), "{token}");
    assert_eq!(token.len(), "wsetup_".len() + 43, "32 bytes in base64url");
    token.to_owned()
}

fn first_admin(email: &str) -> NewFirstAdmin<'_> {
    NewFirstAdmin {
        email,
        display_name: Some("Ada Quill"),
        password: Some(PASSWORD),
        preset: None,
    }
}

fn cli_admin(email: &str) -> NewCliAdmin<'_> {
    NewCliAdmin {
        email,
        display_name: None,
        force_additional: false,
        complete_setup: false,
        enable_password: false,
    }
}

async fn count(f: &Fixture, sql: &'static str) -> i64 {
    query_scalar(sql).fetch_one(f.test.admin()).await.unwrap()
}

async fn real_admins(f: &Fixture) -> i64 {
    count(
        f,
        "SELECT count(*) FROM identity.\"user\" WHERE role = 'admin' AND status = 'active' AND NOT is_system",
    )
    .await
}

async fn live_tokens(f: &Fixture) -> i64 {
    count(
        f,
        "SELECT count(*) FROM identity.setup_token WHERE used_at IS NULL",
    )
    .await
}

/// A token, exchanged, and the session secret it opened.
async fn open_session(f: &Fixture) -> String {
    let issued = f.identity.instance().issue_token(false).await.unwrap();
    f.identity
        .instance()
        .exchange(&token_of(&issued.link))
        .await
        .unwrap()
        .secret
}

fn request() -> SessionRequest<'static> {
    SessionRequest::default()
}

async fn password_row_enabled(f: &Fixture) -> Option<bool> {
    query_scalar("SELECT enabled FROM identity.auth_provider WHERE kind = 'password'")
        .fetch_optional(f.test.admin())
        .await
        .unwrap()
        .flatten()
}

// --- A1: the state and its backfill ---------------------------------------------------------------

#[tokio::test]
async fn a_fresh_database_is_pending_although_the_system_admin_exists() {
    let f = fixture().await;
    // The migration ran with only the system user, which has the admin role.
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.\"user\" WHERE role = 'admin' AND is_system"
        )
        .await,
        1
    );
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Pending
    );
    assert!(!f.identity.instance().has_admin().await.unwrap());
}

const MIGRATION: &str = include_str!("../../migrations/20261123120100_instance_setup.sql");

/// The backfill statement of the migration: everything from its `-- backfill` marker on.
fn backfill_sql() -> &'static str {
    let at = MIGRATION.find("-- backfill").expect("the backfill marker");
    &MIGRATION[at..]
}

async fn rerun_backfill(f: &Fixture) -> SetupState {
    query("DELETE FROM identity.instance")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::raw_sql(backfill_sql())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity.instance().state().await.unwrap()
}

async fn insert_user(f: &Fixture, role: &str, status: &str) {
    query(
        "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
         VALUES (gen_random_uuid(), 'old@wrapt.example', '@old', 'Old User', $1, $2, now(), now())",
    )
    .bind(role)
    .bind(status)
    .execute(f.test.admin())
    .await
    .unwrap();
}

#[tokio::test]
async fn the_backfill_completes_an_instance_with_an_active_admin() {
    let f = fixture().await;
    insert_user(&f, "admin", "active").await;
    assert_eq!(rerun_backfill(&f).await, SetupState::Complete);
}

#[tokio::test]
async fn the_backfill_leaves_a_suspended_admin_or_a_member_pending() {
    let f = fixture().await;
    insert_user(&f, "admin", "suspended").await;
    assert_eq!(rerun_backfill(&f).await, SetupState::Pending);
    query("DELETE FROM identity.\"user\" WHERE email = 'old@wrapt.example'")
        .execute(f.test.admin())
        .await
        .unwrap();
    insert_user(&f, "member", "active").await;
    assert_eq!(rerun_backfill(&f).await, SetupState::Pending);
}

#[tokio::test]
async fn a_missing_instance_row_reads_as_complete() {
    let f = fixture().await;
    query("DELETE FROM identity.instance")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Complete
    );
    assert!(matches!(
        f.identity.instance().issue_token(false).await,
        Err(SetupError::Complete)
    ));
}

// --- A2: tokens -------------------------------------------------------------------------------------

#[tokio::test]
async fn a_token_is_stored_only_as_its_hash() {
    let f = fixture().await;
    let issued = f.identity.instance().issue_token(false).await.unwrap();
    let token = token_of(&issued.link);
    let stored: Vec<u8> = query_scalar("SELECT token_hash FROM identity.setup_token")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, Sha256::digest(token.as_bytes()).to_vec());
    // The clear token is in no column of any row.
    let hits: i64 = query_scalar(
        "SELECT count(*) FROM identity.setup_token t WHERE t::text LIKE '%' || $1 || '%'",
    )
    .bind(&token)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(hits, 0);
    assert!(
        !format!("{issued:?}").contains(&token),
        "Debug omits the link"
    );
    // The configured lifetime is a day.
    let expires: i64 = query_scalar(
        "SELECT extract(epoch FROM expires_at - created_at)::bigint FROM identity.setup_token",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(expires, 24 * 3600);
    // Issuing is recorded without the token or the link.
    let events = f.sink.events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::SetupTokenIssued { .. }))
    );
    assert!(!format!("{events:?}").contains(&token));
}

#[tokio::test]
async fn rotate_burns_the_earlier_tokens_and_at_most_five_stay_live() {
    let f = fixture().await;
    let first = token_of(&f.identity.instance().issue_token(false).await.unwrap().link);
    f.identity.instance().issue_token(true).await.unwrap();
    assert!(matches!(
        f.identity.instance().exchange(&first).await,
        Err(SetupError::Invalid)
    ));
    assert_eq!(live_tokens(&f).await, 1);
    for _ in 0..7 {
        f.identity.instance().issue_token(false).await.unwrap();
    }
    assert_eq!(live_tokens(&f).await, 5);
}

#[tokio::test]
async fn tokens_are_refused_when_complete_or_when_an_admin_exists() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap(); // Maya, an admin: seeding completes setup (D11)
    assert!(matches!(
        f.identity.instance().issue_token(false).await,
        Err(SetupError::Complete)
    ));
    // Pending with an admin: put the row back to pending.
    query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(matches!(
        f.identity.instance().issue_token(true).await,
        Err(SetupError::AdminExists)
    ));
    assert!(
        f.identity
            .instance()
            .ensure_token_at_start()
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn ensure_token_at_start_issues_only_when_none_is_live() {
    let f = fixture().await;
    let first = f.identity.instance().ensure_token_at_start().await.unwrap();
    token_of(&first.expect("a link").link);
    assert!(
        f.identity
            .instance()
            .ensure_token_at_start()
            .await
            .unwrap()
            .is_none()
    );
    // A day later the token has expired: a new one is made.
    advance(&f, 24 * 3600 + 1);
    assert!(
        f.identity
            .instance()
            .ensure_token_at_start()
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn the_exchange_accepts_a_good_token_and_gives_one_failure_for_every_other() {
    let f = fixture().await;
    let token = token_of(&f.identity.instance().issue_token(false).await.unwrap().link);
    let session = f.identity.instance().exchange(&token).await.unwrap();
    assert!(!session.secret.is_empty());
    assert!(!format!("{session:?}").contains(&session.secret));
    for bad in [
        "",
        "wsetup_",
        "wsetup_short",
        "not-a-token",
        &format!("wsetup_{}", "A".repeat(43)),
        &format!("{token}x"),
    ] {
        assert!(
            matches!(
                f.identity.instance().exchange(bad).await,
                Err(SetupError::Invalid)
            ),
            "{bad}"
        );
    }
    // Only the hash of the session is stored.
    let stored: Vec<u8> = query_scalar("SELECT session_hash FROM identity.setup_token")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(stored, Sha256::digest(session.secret.as_bytes()).to_vec());
}

#[tokio::test]
async fn an_expired_or_used_token_is_refused() {
    let f = fixture().await;
    let token = token_of(&f.identity.instance().issue_token(false).await.unwrap().link);
    advance(&f, 24 * 3600 + 1);
    assert!(matches!(
        f.identity.instance().exchange(&token).await,
        Err(SetupError::Invalid)
    ));
    let token = token_of(&f.identity.instance().issue_token(false).await.unwrap().link);
    query("UPDATE identity.setup_token SET used_at = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(matches!(
        f.identity.instance().exchange(&token).await,
        Err(SetupError::Invalid)
    ));
}

#[tokio::test]
async fn a_second_exchange_replaces_the_first_session() {
    let f = fixture().await;
    let token = token_of(&f.identity.instance().issue_token(false).await.unwrap().link);
    let one = f.identity.instance().exchange(&token).await.unwrap();
    let two = f.identity.instance().exchange(&token).await.unwrap();
    assert_ne!(one.secret, two.secret);
    assert!(matches!(
        f.identity
            .instance()
            .create_first_admin(
                SetupProof::Session(&one.secret),
                first_admin(EMAIL),
                &request()
            )
            .await,
        Err(SetupError::Invalid)
    ));
    f.identity
        .instance()
        .create_first_admin(
            SetupProof::Session(&two.secret),
            first_admin(EMAIL),
            &request(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn the_setup_session_lasts_an_hour_and_never_longer_than_the_token() {
    let f = fixture().await;
    let secret = open_session(&f).await;
    advance(&f, 3600 + 1);
    assert!(matches!(
        f.identity
            .instance()
            .create_first_admin(SetupProof::Session(&secret), first_admin(EMAIL), &request())
            .await,
        Err(SetupError::Invalid)
    ));
    assert_eq!(real_admins(&f).await, 0);
}

// --- A3: the first admin and the guard (D12) --------------------------------------------------------

#[tokio::test]
async fn the_first_admin_is_created_in_one_transaction() {
    let f = fixture().await;
    let secret = open_session(&f).await;
    let created = f
        .identity
        .instance()
        .create_first_admin(
            SetupProof::Session(&secret),
            NewFirstAdmin {
                preset: Some(InstancePreset::Company),
                ..first_admin(EMAIL)
            },
            &request(),
        )
        .await
        .unwrap();
    let user = f.identity.user(created.user_id).await.unwrap().unwrap();
    assert_eq!(user.role, Role::Admin);
    assert_eq!(user.email, EMAIL);
    assert_eq!(user.display_name, "Ada Quill");
    assert!(user.handle.starts_with("@ada"), "{}", user.handle);
    assert!(
        query_scalar::<_, bool>(
            "SELECT onboarded_at IS NOT NULL FROM identity.\"user\" WHERE email = $1"
        )
        .bind(EMAIL)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
    );
    assert_eq!(
        count(
            &f,
            "SELECT count(*) FROM identity.credential WHERE kind = 'password'"
        )
        .await,
        1
    );
    assert_eq!(password_row_enabled(&f).await, Some(true));
    assert_eq!(live_tokens(&f).await, 0, "every token is burned");
    assert!(
        created.session.is_some(),
        "a password admin is signed in at once"
    );
    // The instance stays pending until setup is completed; the preset is recorded.
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Pending
    );
    assert_eq!(
        f.identity.instance().preset().await.unwrap(),
        Some(InstancePreset::Company)
    );
    let events = f.sink.events();
    assert!(events.iter().any(|e| matches!(
        e,
        IdentityEvent::UserProvisioned {
            role: Role::Admin,
            ..
        }
    )));
    let dump = format!("{events:?}");
    assert!(!dump.contains(EMAIL) && !dump.contains(PASSWORD));
    // The password signs in.
    f.identity
        .passwords()
        .sign_in(
            &wrapt_identity::password::PasswordAttempt {
                email: EMAIL,
                password: PASSWORD,
                ip: None,
            },
            &request(),
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_second_call_with_the_same_session_is_refused() {
    let f = fixture().await;
    let secret = open_session(&f).await;
    f.identity
        .instance()
        .create_first_admin(SetupProof::Session(&secret), first_admin(EMAIL), &request())
        .await
        .unwrap();
    assert!(matches!(
        f.identity
            .instance()
            .create_first_admin(
                SetupProof::Session(&secret),
                first_admin("bob@wrapt.example"),
                &request()
            )
            .await,
        Err(SetupError::Invalid)
    ));
    assert_eq!(real_admins(&f).await, 1);
}

#[tokio::test]
async fn a_wrong_session_creates_nothing() {
    let f = fixture().await;
    open_session(&f).await;
    for secret in ["", "nope", &"A".repeat(43)] {
        assert!(matches!(
            f.identity
                .instance()
                .create_first_admin(SetupProof::Session(secret), first_admin(EMAIL), &request())
                .await,
            Err(SetupError::Invalid)
        ));
    }
    assert_eq!(real_admins(&f).await, 0);
    assert_eq!(live_tokens(&f).await, 1);
}

#[tokio::test]
async fn a_policy_violation_creates_nothing_and_keeps_the_token_usable() {
    let f = fixture().await;
    let secret = open_session(&f).await;
    let weak = NewFirstAdmin {
        password: Some("unbelievable"),
        ..first_admin(EMAIL)
    };
    assert!(matches!(
        f.identity
            .instance()
            .create_first_admin(SetupProof::Session(&secret), weak, &request())
            .await,
        Err(SetupError::Policy(PolicyViolation::Common))
    ));
    let short = NewFirstAdmin {
        password: Some("short"),
        ..first_admin(EMAIL)
    };
    assert!(matches!(
        f.identity
            .instance()
            .create_first_admin(SetupProof::Session(&secret), short, &request())
            .await,
        Err(SetupError::Policy(PolicyViolation::TooShort))
    ));
    assert_eq!(real_admins(&f).await, 0);
    assert_eq!(live_tokens(&f).await, 1);
    f.identity
        .instance()
        .create_first_admin(SetupProof::Session(&secret), first_admin(EMAIL), &request())
        .await
        .unwrap();
}

#[tokio::test]
async fn an_invalid_or_taken_or_system_email_is_refused() {
    let f = fixture().await;
    let secret = open_session(&f).await;
    for email in ["", "no-at-sign", "a b@wrapt.example", "ada@nodot"] {
        let r = f
            .identity
            .instance()
            .create_first_admin(SetupProof::Session(&secret), first_admin(email), &request())
            .await;
        assert!(
            matches!(r, Err(SetupError::Validation(_))),
            "{email}: {r:?}"
        );
    }
    let system_email: String = query_scalar("SELECT email FROM identity.\"user\" WHERE is_system")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    let r = f
        .identity
        .instance()
        .create_first_admin(
            SetupProof::Session(&secret),
            first_admin(&system_email),
            &request(),
        )
        .await;
    assert!(matches!(r, Err(SetupError::Validation(_))), "{r:?}");
    assert_eq!(real_admins(&f).await, 0);
    assert_eq!(live_tokens(&f).await, 1);
}

#[tokio::test]
async fn a_provider_choice_needs_a_trusted_enabled_provider_and_makes_no_credential() {
    let f = fixture().await;
    let secret = open_session(&f).await;
    let choice = NewFirstAdmin {
        password: None,
        ..first_admin(EMAIL)
    };
    let r = f
        .identity
        .instance()
        .create_first_admin(SetupProof::Session(&secret), choice, &request())
        .await;
    assert!(
        matches!(r, Err(SetupError::Validation("no_trusted_provider"))),
        "{r:?}"
    );
    assert_eq!(real_admins(&f).await, 0);

    // A Google configuration is an enabled, trusted provider.
    let issuer = support::fake_issuer::FakeIssuer::start().await;
    let f = fixture_with(
        support::web::google_config("http://localhost:5173", &issuer),
        vec![],
    )
    .await;
    let secret = open_session(&f).await;
    let created = f
        .identity
        .instance()
        .create_first_admin(
            SetupProof::Session(&secret),
            NewFirstAdmin {
                password: None,
                ..first_admin(EMAIL)
            },
            &request(),
        )
        .await
        .unwrap();
    assert!(
        created.session.is_none(),
        "a provider choice starts no session"
    );
    assert_eq!(
        count(&f, "SELECT count(*) FROM identity.credential").await,
        0
    );
    assert_eq!(real_admins(&f).await, 1);
    assert_eq!(live_tokens(&f).await, 0);
}

#[tokio::test]
async fn concurrent_redemptions_create_one_admin() {
    let f = fixture().await;
    let secret = open_session(&f).await;
    let (a, b) = (f.identity.clone(), f.identity.clone());
    let (ia, ib) = (a.instance(), b.instance());
    let (r1, r2) = (request(), request());
    let (one, two) = tokio::join!(
        ia.create_first_admin(SetupProof::Session(&secret), first_admin(EMAIL), &r1),
        ib.create_first_admin(
            SetupProof::Session(&secret),
            first_admin("bob@wrapt.example"),
            &r2
        ),
    );
    assert_eq!(
        usize::from(one.is_ok()) + usize::from(two.is_ok()),
        1,
        "{one:?} {two:?}"
    );
    assert_eq!(real_admins(&f).await, 1);
}

#[tokio::test]
async fn concurrent_cli_creations_create_one_admin() {
    let f = fixture().await;
    let (a, b) = (f.identity.clone(), f.identity.clone());
    let (ia, ib) = (a.instance(), b.instance());
    let (one, two) = tokio::join!(
        ia.admin_cli_create(cli_admin(EMAIL)),
        ib.admin_cli_create(cli_admin("bob@wrapt.example")),
    );
    assert_eq!(
        usize::from(one.is_ok()) + usize::from(two.is_ok()),
        1,
        "{one:?} {two:?}"
    );
    let failed = if one.is_err() { one.err() } else { two.err() };
    assert!(
        matches!(failed, Some(SetupError::AdminExists)),
        "{failed:?}"
    );
    assert_eq!(real_admins(&f).await, 1);
}

#[tokio::test]
async fn a_redemption_racing_a_cli_create_creates_one_admin() {
    let f = fixture().await;
    let secret = open_session(&f).await;
    let (a, b) = (f.identity.clone(), f.identity.clone());
    let (ia, ib) = (a.instance(), b.instance());
    let r1 = request();
    let (one, two) = tokio::join!(
        ia.create_first_admin(SetupProof::Session(&secret), first_admin(EMAIL), &r1),
        ib.admin_cli_create(cli_admin("bob@wrapt.example")),
    );
    assert_eq!(
        usize::from(one.is_ok()) + usize::from(two.is_ok()),
        1,
        "{one:?} {two:?}"
    );
    assert_eq!(real_admins(&f).await, 1);
    assert_eq!(live_tokens(&f).await, 0);
}

#[tokio::test]
async fn a_bootstrap_admin_burns_the_tokens_and_refuses_the_setup_session() {
    let mut config = support::base_config();
    config.bootstrap_admins = vec!["boss@wrapt.example".to_owned()];
    let f = fixture_with(config, vec![]).await;
    let secret = open_session(&f).await;
    f.identity
        .provision_google(&google("sub-boss", "boss@wrapt.example"), None)
        .await
        .unwrap();
    assert_eq!(real_admins(&f).await, 1);
    assert_eq!(
        live_tokens(&f).await,
        0,
        "the bootstrap creation burned them"
    );
    assert!(matches!(
        f.identity
            .instance()
            .create_first_admin(SetupProof::Session(&secret), first_admin(EMAIL), &request())
            .await,
        Err(SetupError::Invalid)
    ));
    assert_eq!(real_admins(&f).await, 1);
}

// --- A4: completing ---------------------------------------------------------------------------------

#[tokio::test]
async fn complete_setup_checks_the_caller_burns_tokens_and_records_the_actor() {
    let f = fixture().await;
    // An admin and a member exist; setup is pending (seeding is bypassed with direct inserts).
    for (id, role) in [(MAYA, "admin"), (TOM, "member")] {
        query(
            "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
             VALUES ($1, $2, $3, 'Someone', $4, 'active', now(), now())",
        )
        .bind(id.as_uuid())
        .bind(format!("{role}@wrapt.example"))
        .bind(format!("@{role}"))
        .bind(role)
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    f.identity.instance().issue_token(false).await.unwrap_err(); // an admin exists
    query("INSERT INTO identity.setup_token (id, token_hash, created_at, expires_at) VALUES (gen_random_uuid(), '\\x00'::bytea, now(), now() + interval '1 day')")
        .execute(f.test.admin())
        .await
        .unwrap();

    // A member gets not_found; a stale admin session needs a step-up; a token never passes.
    let member = support::member_cx(&f, TOM);
    assert!(matches!(
        f.identity.instance().complete_setup(&member).await,
        Err(IdentityError::NotFound)
    ));
    let stale = admin_cx(&f, MAYA, 3 * 3600);
    assert!(matches!(
        f.identity.instance().complete_setup(&stale).await,
        Err(IdentityError::Authz(AuthzError::StepUpRequired))
    ));
    let pat = support::cx_with(
        &f,
        MAYA,
        Role::Admin,
        wrapt_core::principal::PrincipalKind::Pat,
        None,
    );
    assert!(matches!(
        f.identity.instance().complete_setup(&pat).await,
        Err(IdentityError::Authz(AuthzError::StepUpRequired))
    ));
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Pending
    );

    f.identity
        .instance()
        .complete_setup(&admin_cx(&f, MAYA, 60))
        .await
        .unwrap();
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Complete
    );
    let by: Option<uuid::Uuid> = query_scalar("SELECT setup_completed_by FROM identity.instance")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(by, Some(MAYA.as_uuid()));
    assert_eq!(live_tokens(&f).await, 0);
    assert!(f.sink.events().iter().any(|e| matches!(
        e,
        IdentityEvent::InstanceSetupCompleted { by: Some(u), .. } if *u == MAYA
    )));
    // Completed once: the second call looks like nothing is there.
    assert!(matches!(
        f.identity
            .instance()
            .complete_setup(&admin_cx(&f, MAYA, 60))
            .await,
        Err(IdentityError::NotFound)
    ));
}

#[tokio::test]
async fn seeding_an_admin_completes_a_pending_instance() {
    let f = fixture().await;
    f.identity.instance().issue_token(false).await.unwrap();
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Pending
    );
    f.identity.seed_users(&seeds()).await.unwrap();
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Complete
    );
    assert_eq!(live_tokens(&f).await, 0);
}

#[tokio::test]
async fn seeding_only_a_member_leaves_the_instance_pending() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()[1..2]).await.unwrap();
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Pending
    );
}

// --- A5: the CLI service ----------------------------------------------------------------------------

#[tokio::test]
async fn cli_create_makes_an_admin_with_a_one_day_link_and_turns_password_on() {
    let f = fixture().await;
    assert!(!f.identity.password_enabled().await.unwrap());
    let created = f
        .identity
        .instance()
        .admin_cli_create(cli_admin(EMAIL))
        .await
        .unwrap();
    assert!(created.password_enabled, "D5: pending and no admin");
    assert!(!created.setup_completed);
    assert!(f.identity.password_enabled().await.unwrap());
    assert_eq!(real_admins(&f).await, 1);
    let ttl: i64 = query_scalar(
        "SELECT extract(epoch FROM expires_at - created_at)::bigint FROM identity.password_reset",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(ttl, 24 * 3600);
    assert!(
        created
            .reset
            .link
            .contains("/auth/password/reset#token=wpr_")
    );
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Pending
    );
    assert_eq!(live_tokens(&f).await, 0);
    // The events carry the actor-less facts only: no link, token or address.
    let events = f.sink.events();
    assert!(events.iter().any(|e| matches!(
        e,
        IdentityEvent::AdminCliAdminCreated { user_id, .. } if *user_id == created.user_id
    )));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::AdminCliPasswordEnabled { .. }))
    );
    let dump = format!("{events:?}");
    let token = created.reset.link.split("token=").nth(1).unwrap();
    assert!(!dump.contains(token) && !dump.contains(EMAIL) && !dump.contains("/auth/password"));
    assert!(!format!("{:?}", created.reset).contains(token));
}

#[tokio::test]
async fn cli_create_refuses_a_second_admin_without_the_flag_and_needs_password_with_it() {
    let f = fixture().await;
    f.identity
        .instance()
        .admin_cli_create(cli_admin(EMAIL))
        .await
        .unwrap();
    assert!(matches!(
        f.identity
            .instance()
            .admin_cli_create(cli_admin("bob@wrapt.example"))
            .await,
        Err(SetupError::AdminExists)
    ));
    let extra = NewCliAdmin {
        force_additional: true,
        ..cli_admin("bob@wrapt.example")
    };
    f.identity.instance().admin_cli_create(extra).await.unwrap();
    assert_eq!(real_admins(&f).await, 2);

    // With password sign-in off, --force-additional refuses (D13) unless --enable-password.
    query("UPDATE identity.auth_provider SET enabled = false WHERE kind = 'password'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let third = NewCliAdmin {
        force_additional: true,
        ..cli_admin("cy@wrapt.example")
    };
    assert!(matches!(
        f.identity.instance().admin_cli_create(third).await,
        Err(SetupError::PasswordOff)
    ));
    assert_eq!(real_admins(&f).await, 2);
    f.sink.take();
    let third = NewCliAdmin {
        force_additional: true,
        enable_password: true,
        ..cli_admin("cy@wrapt.example")
    };
    f.identity.instance().admin_cli_create(third).await.unwrap();
    assert_eq!(password_row_enabled(&f).await, Some(true));
    assert!(
        f.sink
            .events()
            .iter()
            .any(|e| matches!(e, IdentityEvent::AdminCliPasswordEnabled { .. }))
    );
}

#[tokio::test]
async fn cli_create_with_complete_setup_completes_in_the_same_transaction() {
    let f = fixture().await;
    f.identity.instance().issue_token(false).await.unwrap();
    let created = f
        .identity
        .instance()
        .admin_cli_create(NewCliAdmin {
            complete_setup: true,
            ..cli_admin(EMAIL)
        })
        .await
        .unwrap();
    assert!(created.setup_completed);
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Complete
    );
    let by: Option<uuid::Uuid> = query_scalar("SELECT setup_completed_by FROM identity.instance")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(by, Some(created.user_id.as_uuid()));
    assert_eq!(live_tokens(&f).await, 0);
}

#[tokio::test]
async fn cli_reset_password_issues_a_link_and_refuses_unknown_and_system_people() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    // Password sign-in is off on this instance: refused unless --enable-password.
    assert!(matches!(
        f.identity
            .instance()
            .admin_cli_reset_password("maya@wrapt.example", false)
            .await,
        Err(SetupError::PasswordOff)
    ));
    assert!(matches!(
        f.identity
            .instance()
            .admin_cli_reset_password("nobody@wrapt.example", true)
            .await,
        Err(SetupError::NotFound)
    ));
    let system_email: String = query_scalar("SELECT email FROM identity.\"user\" WHERE is_system")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(matches!(
        f.identity
            .instance()
            .admin_cli_reset_password(&system_email, true)
            .await,
        Err(SetupError::NotFound)
    ));
    assert!(
        !f.identity.password_enabled().await.unwrap(),
        "unknown people enable nothing"
    );
    f.sink.take();
    let issued = f
        .identity
        .instance()
        .admin_cli_reset_password("maya@wrapt.example", true)
        .await
        .unwrap();
    assert!(f.identity.password_enabled().await.unwrap());
    let events = f.sink.events();
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::AdminCliPasswordEnabled { .. }))
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, IdentityEvent::AdminCliPasswordResetIssued { .. }))
    );
    let dump = format!("{events:?}");
    let token = issued.link.split("token=").nth(1).unwrap();
    assert!(!dump.contains(token) && !dump.contains("maya@wrapt.example"));
}

#[tokio::test]
async fn the_recovery_flow_works_where_password_sign_in_was_off() {
    // An OIDC-only operator: Maya has no password and password sign-in is off.
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    store_password(&f, TOM, PASSWORD).await; // someone else's password is irrelevant
    let router = f.identity.router();
    let issued = f
        .identity
        .instance()
        .admin_cli_reset_password("maya@wrapt.example", true)
        .await
        .unwrap();
    let token = issued.link.split("token=").nth(1).unwrap().to_owned();
    // The reset page is there, the reset sets a password, and the password signs in.
    let page = support::web::send(&router, support::web::get("/auth/password/reset", None)).await;
    assert_eq!(page.status, http::StatusCode::OK);
    let done = support::web::send(
        &router,
        support::web::post_json(
            "/auth/password/reset",
            &serde_json::json!({"token": token, "password": "velvet-harbor-58-quartz"}).to_string(), // gitleaks:allow
            "http://localhost:5173",
            None,
        ),
    )
    .await;
    assert_eq!(done.status, http::StatusCode::OK, "{done:?}");
    let (session, _) = f
        .identity
        .passwords()
        .sign_in(
            &wrapt_identity::password::PasswordAttempt {
                email: "maya@wrapt.example",
                password: "velvet-harbor-58-quartz", // gitleaks:allow
                ip: None,
            },
            &SessionRequest {
                presented: Some(&HeaderMap::new()),
                ..SessionRequest::default()
            },
        )
        .await
        .unwrap();
    assert!(!session.set_cookie.is_empty());
}

#[tokio::test]
async fn a_preset_is_stored_only_while_pending_and_by_an_admin_with_a_step_up() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    // Complete: no longer settable.
    assert!(matches!(
        f.identity
            .instance()
            .set_preset(&admin_cx(&f, MAYA, 60), InstancePreset::Personal)
            .await,
        Err(IdentityError::NotFound)
    ));
    query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(matches!(
        f.identity
            .instance()
            .set_preset(&admin_cx(&f, MAYA, 3 * 3600), InstancePreset::Personal)
            .await,
        Err(IdentityError::Authz(AuthzError::StepUpRequired))
    ));
    f.identity
        .instance()
        .set_preset(&admin_cx(&f, MAYA, 60), InstancePreset::Personal)
        .await
        .unwrap();
    assert_eq!(
        f.identity.instance().preset().await.unwrap(),
        Some(InstancePreset::Personal)
    );
}

#[tokio::test]
async fn the_preset_column_accepts_local_and_refuses_an_unknown_value() {
    let f = fixture().await;
    for ok in ["personal", "company", "local"] {
        query("UPDATE identity.instance SET preset = $1")
            .bind(ok)
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    assert_eq!(
        f.identity.instance().preset().await.unwrap(),
        Some(InstancePreset::Local)
    );
    assert!(
        query("UPDATE identity.instance SET preset = 'enterprise'")
            .execute(f.test.admin())
            .await
            .is_err()
    );
    // The validate migration ran: the constraint is validated.
    let validated: bool = query_scalar(
        "SELECT convalidated FROM pg_constraint WHERE conname = 'instance_preset_check' \
         AND conrelid = 'identity.instance'::regclass",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert!(validated);
    assert_eq!(InstancePreset::parse("local"), Some(InstancePreset::Local));
    assert_eq!(InstancePreset::Local.as_str(), "local");
}

#[tokio::test]
async fn the_preset_is_marked_applied_once_and_a_second_mark_changes_nothing() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    let instance = f.identity.instance();
    assert_eq!(instance.preset_applied_at().await.unwrap(), None);
    instance
        .mark_preset_applied(&admin_cx(&f, MAYA, 60))
        .await
        .unwrap();
    let first = instance.preset_applied_at().await.unwrap();
    assert!(first.is_some());
    instance
        .mark_preset_applied(&admin_cx(&f, MAYA, 60))
        .await
        .unwrap();
    assert_eq!(instance.preset_applied_at().await.unwrap(), first);
}

/// `Some(true)` for the fixed marker below, `Some(false)` for another one, `None` for no marker.
async fn marker(f: &Fixture) -> Option<bool> {
    query_scalar::<_, Option<bool>>(
        "SELECT preset_applied_at = '2026-01-02T03:04:05Z'::timestamptz FROM identity.instance",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn set_preset_state(f: &Fixture, preset: Option<&str>, at: Option<&str>) {
    query("UPDATE identity.instance SET preset = $1, preset_applied_at = $2::timestamptz")
        .bind(preset)
        .bind(at)
        .execute(f.test.admin())
        .await
        .unwrap();
}

/// The migration's backfill, run on the singleton row in each state: an existing instance with a
/// preset counts as applied; one without a preset, or already marked, is left alone. (The
/// statement is taken from the migration file itself; the harness applies migrations on an empty
/// database, so the statement is run by hand on prepared rows.)
#[tokio::test]
async fn the_migration_backfills_preset_applied_for_an_instance_that_already_has_a_preset() {
    let f = fixture().await;
    let migration = include_str!("../../migrations/20261130100000_instance_preset_local.sql");
    let backfill = migration
        .lines()
        .find(|l| l.starts_with("UPDATE identity.instance SET preset_applied_at"))
        .expect("the migration has the backfill");
    set_preset_state(&f, Some("personal"), None).await;
    query(backfill).execute(f.test.admin()).await.unwrap();
    assert_eq!(
        marker(&f).await,
        Some(false),
        "a preset without a marker is now marked"
    );

    set_preset_state(&f, None, None).await;
    query(backfill).execute(f.test.admin()).await.unwrap();
    assert!(marker(&f).await.is_none(), "no preset");

    set_preset_state(&f, Some("company"), Some("2026-01-02T03:04:05Z")).await;
    query(backfill).execute(f.test.admin()).await.unwrap();
    assert_eq!(marker(&f).await, Some(true), "an existing marker is kept");
}

// --- OS6g-3 S2: who completed setup -------------------------------------------------------------------

#[tokio::test]
async fn completed_by_names_the_admin_who_completed_setup() {
    let f = fixture().await;
    for (id, name) in [(MAYA, "Maya Lind")] {
        query(
            "INSERT INTO identity.\"user\" (id, email, handle, display_name, role, status, created_at, updated_at) \
             VALUES ($1, 'maya@wrapt.example', '@maya', $2, 'admin', 'active', now(), now())",
        )
        .bind(id.as_uuid())
        .bind(name)
        .execute(f.test.admin())
        .await
        .unwrap();
    }
    assert_eq!(f.identity.instance().completed_by().await.unwrap(), None);
    f.identity
        .instance()
        .complete_setup(&admin_cx(&f, MAYA, 60))
        .await
        .unwrap();
    let by = f.identity.instance().completed_by().await.unwrap().unwrap();
    assert_eq!(by.user_id, MAYA);
    assert_eq!(by.display_name, "Maya Lind");
    assert!(
        f.identity
            .instance()
            .completed_at()
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn completed_by_names_the_admin_created_with_complete_setup() {
    let f = fixture().await;
    let created = f
        .identity
        .instance()
        .admin_cli_create(NewCliAdmin {
            complete_setup: true,
            display_name: Some("Ada Quill"),
            ..cli_admin(EMAIL)
        })
        .await
        .unwrap();
    assert!(created.setup_completed);
    let by = f.identity.instance().completed_by().await.unwrap().unwrap();
    assert_eq!(by.user_id, created.user_id);
    assert_eq!(by.display_name, "Ada Quill");
}

#[tokio::test]
async fn a_null_completer_reads_unknown_and_keeps_the_date() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap(); // completes setup with no recorded person
    assert_eq!(
        f.identity.instance().state().await.unwrap(),
        SetupState::Complete
    );
    assert_eq!(f.identity.instance().completed_by().await.unwrap(), None);
    assert!(
        f.identity
            .instance()
            .completed_at()
            .await
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn a_person_erased_through_privacy_erase_reads_unknown_and_the_date_stays() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    query("UPDATE identity.instance SET setup_completed_by = $1")
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let before = f.identity.instance().completed_by().await.unwrap().unwrap();
    assert_eq!(before.user_id, TOM);
    let at = f.identity.instance().completed_at().await.unwrap();
    assert!(at.is_some());
    f.identity
        .privacy_erase(&[TOM.as_uuid()], &[], &[], &|_: &str| None)
        .await
        .unwrap();
    // The user row is kept (renamed), so only the erasure itself can clear the column.
    assert_eq!(f.identity.instance().completed_by().await.unwrap(), None);
    assert_eq!(f.identity.instance().completed_at().await.unwrap(), at);
    let by: Option<uuid::Uuid> = query_scalar("SELECT setup_completed_by FROM identity.instance")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(by, None);
    // Erasing someone else leaves a recorded completer alone.
    query("UPDATE identity.instance SET setup_completed_by = $1")
        .bind(MAYA.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity
        .privacy_erase(&[ZOE.as_uuid()], &[], &[], &|_: &str| None)
        .await
        .unwrap();
    assert_eq!(
        f.identity
            .instance()
            .completed_by()
            .await
            .unwrap()
            .unwrap()
            .user_id,
        MAYA
    );
}

// --- OV1b A2: a proven-local caller needs no setup session ----------------------------------------

#[tokio::test]
async fn a_local_proof_creates_the_first_admin_without_a_session_and_burns_every_token() {
    let f = fixture().await;
    f.identity.instance().issue_token(false).await.unwrap();
    assert_eq!(live_tokens(&f).await, 1);
    let created = f
        .identity
        .instance()
        .create_first_admin(
            SetupProof::Local,
            NewFirstAdmin {
                preset: Some(InstancePreset::Personal),
                ..first_admin(EMAIL)
            },
            &request(),
        )
        .await
        .unwrap();
    assert!(created.session.is_some());
    assert_eq!(real_admins(&f).await, 1);
    assert_eq!(live_tokens(&f).await, 0, "every token is burned");
    assert_eq!(
        f.identity.instance().preset().await.unwrap(),
        Some(InstancePreset::Personal)
    );
}

#[tokio::test]
async fn a_local_proof_still_rechecks_that_no_admin_exists() {
    let f = fixture().await;
    f.identity
        .instance()
        .create_first_admin(SetupProof::Local, first_admin(EMAIL), &request())
        .await
        .unwrap();
    assert!(matches!(
        f.identity
            .instance()
            .create_first_admin(
                SetupProof::Local,
                first_admin("bob@wrapt.example"),
                &request()
            )
            .await,
        Err(SetupError::Invalid)
    ));
    assert_eq!(real_admins(&f).await, 1);
}

#[tokio::test]
async fn claim_for_move_burns_every_live_token_only_while_the_server_is_fresh() {
    let f = fixture().await;
    let setup = f.identity.instance();
    setup.issue_token(false).await.unwrap();
    setup.issue_token(false).await.unwrap();
    let ids: Vec<_> = setup.live_token_hashes().await.unwrap();
    assert_eq!(ids.len(), 2);
    // An unknown id claims nothing.
    assert!(!setup.claim_for_move(uuid::Uuid::now_v7()).await.unwrap());
    assert_eq!(live_tokens(&f).await, 2);
    // A live token claims, and every setup token (with its session) is burned.
    assert!(setup.claim_for_move(ids[0].0).await.unwrap());
    assert_eq!(live_tokens(&f).await, 0);
    // The token is used now: a second claim is refused.
    assert!(!setup.claim_for_move(ids[0].0).await.unwrap());
}

#[tokio::test]
async fn claim_for_move_refuses_an_expired_token_a_completed_setup_and_an_admin() {
    let f = fixture().await;
    let setup = f.identity.instance();
    setup.issue_token(false).await.unwrap();
    let id = setup.live_token_hashes().await.unwrap()[0].0;
    advance(&f, 24 * 3600 + 1);
    assert!(!setup.claim_for_move(id).await.unwrap(), "expired");
    setup.issue_token(true).await.unwrap();
    let id = setup.live_token_hashes().await.unwrap()[0].0;
    query("UPDATE identity.instance SET setup_completed_at = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(!setup.claim_for_move(id).await.unwrap(), "setup complete");
    assert_eq!(live_tokens(&f).await, 1, "a refused claim burns nothing");
    // Pending again, but with an administrator.
    query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    f.identity.seed_users(&seeds()).await.unwrap();
    query("UPDATE identity.instance SET setup_completed_at = NULL")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert!(!setup.claim_for_move(id).await.unwrap(), "an admin exists");
}
