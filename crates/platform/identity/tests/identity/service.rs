//! Admin service functions: roles and statuses (plan D7, D13), plus `Identity::new` and its
//! startup line. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::io::Write;
use std::sync::{Arc, Mutex};

use futures_core::future::BoxFuture;
use sqlx::{query, query_as, query_scalar};
use support::{
    Fixture, MAYA, TOM, ZOE, admin_cx, another, base_config, big_db, build, cx_with, dev_env,
    fixture, seeds,
};
use tokio::sync::Barrier;
use uuid::Uuid;
use wrapt_config::Secret;
use wrapt_core::Clock;
use wrapt_core::id::UserId;
use wrapt_core::principal::{PrincipalKind, Role, SYSTEM_USER_ID};
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::Tx;
use wrapt_identity::{
    Identity, IdentityDeps, IdentityError, IdentityEvent, IdentityEventSink, UserStatus,
};

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

/// Maya is the only admin: Zoe becomes a member.
async fn only_maya_is_admin(f: &Fixture) {
    query("UPDATE identity.\"user\" SET role = 'member' WHERE id = $1")
        .bind(ZOE.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
}

fn code<T: std::fmt::Debug>(r: Result<T, IdentityError>) -> ErrorCode {
    r.unwrap_err().error_code()
}

fn at(f: &Fixture, secs: i64) -> Timestamp {
    Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(secs))
            .unwrap(),
    )
}

async fn session(f: &Fixture, user: UserId, revoked: bool) -> Uuid {
    let id = Uuid::now_v7();
    let now = f.clock.now();
    query(
        "INSERT INTO identity.session (id, id_hash, user_id, created_at, last_seen_at, \
         idle_expires_at, expires_at, csrf_secret, sign_in_method, revoked_at, revoked_reason) \
         VALUES ($1, $2, $3, $4, $4, $5, $5, '\\x00', 'google', $6, $7)",
    )
    .bind(id)
    .bind(id.as_bytes().to_vec())
    .bind(user.as_uuid())
    .bind(now)
    .bind(at(f, 3600))
    .bind(revoked.then_some(now))
    .bind(revoked.then_some("signed_out"))
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

async fn pat(f: &Fixture, user: UserId, revoked: bool) -> Uuid {
    let id = Uuid::now_v7();
    let now = f.clock.now();
    query(
        "INSERT INTO identity.pat (id, user_id, name, token_hash, scopes, created_at, expires_at, revoked_at) \
         VALUES ($1, $2, 'cli', $3, '{tasks:read}', $4, $5, $6)",
    )
    .bind(id)
    .bind(user.as_uuid())
    .bind(id.as_bytes().to_vec())
    .bind(now)
    .bind(at(f, 3600))
    .bind(revoked.then_some(now))
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

async fn revoked_sessions(
    f: &Fixture,
    user: UserId,
) -> Vec<(Uuid, Option<Timestamp>, Option<String>)> {
    query_as(
        "SELECT id, revoked_at, revoked_reason FROM identity.session WHERE user_id = $1 ORDER BY id",
    )
    .bind(user.as_uuid())
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn revoked_pats(f: &Fixture, user: UserId) -> Vec<(Uuid, Option<Timestamp>)> {
    query_as("SELECT id, revoked_at FROM identity.pat WHERE user_id = $1 ORDER BY id")
        .bind(user.as_uuid())
        .fetch_all(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn set_role_changes_the_role_and_records_who_did_it() {
    let f = seeded().await;
    f.clock.advance(jiff::SignedDuration::from_secs(120));
    let cx = admin_cx(&f, MAYA, 10);
    let tom = f.identity.set_role(&cx, TOM, Role::Admin).await.unwrap();
    assert_eq!(tom.role, Role::Admin);
    assert_eq!(
        f.sink.take(),
        [IdentityEvent::UserRoleChanged {
            user_id: TOM,
            from: Role::Member,
            to: Role::Admin,
            by: MAYA
        }]
    );
    let updated: Timestamp = query_scalar("SELECT updated_at FROM identity.\"user\" WHERE id = $1")
        .bind(TOM.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(updated, f.clock.now());
    // The new role shows in the principal.
    let p = f
        .identity
        .principal_for(TOM, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(p.role, Role::Admin);
    // Same role again: nothing happens.
    let again = f.identity.set_role(&cx, TOM, Role::Admin).await.unwrap();
    assert_eq!(again.role, Role::Admin);
    assert!(f.sink.events().is_empty());
}

#[tokio::test]
async fn set_role_requires_an_admin_and_a_recent_sign_in() {
    let f = seeded().await;
    let member = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(0));
    assert_eq!(
        code(f.identity.set_role(&member, TOM, Role::Admin).await),
        ErrorCode::Forbidden
    );
    assert_eq!(
        code(
            f.identity
                .set_role(&admin_cx(&f, MAYA, 15 * 60), TOM, Role::Guest)
                .await
        ),
        ErrorCode::StepUpRequired
    );
    let no_auth = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Session, None);
    assert_eq!(
        code(f.identity.set_role(&no_auth, TOM, Role::Guest).await),
        ErrorCode::StepUpRequired
    );
    let pat = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Pat, Some(0));
    assert_eq!(
        code(
            f.identity
                .set_status(&pat, TOM, UserStatus::Suspended)
                .await
        ),
        ErrorCode::StepUpRequired
    );
    assert_eq!(
        f.identity.user(TOM).await.unwrap().unwrap().role,
        Role::Member
    );
    assert!(f.sink.events().is_empty());
}

#[tokio::test]
async fn set_role_refuses_unknown_system_and_last_admin() {
    let f = seeded().await;
    only_maya_is_admin(&f).await;
    let cx = admin_cx(&f, MAYA, 0);
    assert_eq!(
        code(f.identity.set_role(&cx, UserId::new(), Role::Guest).await),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(f.identity.set_role(&cx, SYSTEM_USER_ID, Role::Member).await),
        ErrorCode::Conflict
    );
    // The system user does not count as a second admin.
    assert_eq!(
        code(f.identity.set_role(&cx, MAYA, Role::Member).await),
        ErrorCode::Conflict
    );
    assert_eq!(
        f.identity.user(MAYA).await.unwrap().unwrap().role,
        Role::Admin
    );
    // With a second active admin the first may step down, and then the second may not.
    f.identity.set_role(&cx, ZOE, Role::Admin).await.unwrap();
    f.identity.set_role(&cx, MAYA, Role::Member).await.unwrap();
    let cx = admin_cx(&f, ZOE, 0);
    assert_eq!(
        code(f.identity.set_role(&cx, ZOE, Role::Guest).await),
        ErrorCode::Conflict
    );
    // A suspended admin is not a second admin.
    query("UPDATE identity.\"user\" SET role = 'admin', status = 'suspended' WHERE id = $1")
        .bind(MAYA.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(
        code(f.identity.set_role(&cx, ZOE, Role::Member).await),
        ErrorCode::Conflict
    );
}

#[tokio::test]
async fn deactivating_revokes_sessions_and_tokens_in_one_transaction() {
    let f = seeded().await;
    f.clock.advance(jiff::SignedDuration::from_secs(60));
    let s1 = session(&f, TOM, false).await;
    let s2 = session(&f, TOM, false).await;
    let s_old = session(&f, TOM, true).await;
    let other = session(&f, ZOE, false).await;
    let p1 = pat(&f, TOM, false).await;
    let p_old = pat(&f, TOM, true).await;
    let other_pat = pat(&f, ZOE, false).await;
    f.clock.advance(jiff::SignedDuration::from_secs(60));
    let revoked_before = f.clock.now();

    let cx = admin_cx(&f, MAYA, 30);
    let user = f
        .identity
        .set_status(&cx, TOM, UserStatus::Deactivated)
        .await
        .unwrap();
    assert_eq!(user.status, UserStatus::Deactivated);

    let sessions = revoked_sessions(&f, TOM).await;
    assert_eq!(sessions.len(), 3);
    for (id, at, reason) in &sessions {
        assert!(at.is_some());
        if *id == s_old {
            assert_eq!(reason.as_deref(), Some("signed_out"));
            assert!(at.unwrap() < revoked_before);
        } else {
            assert!([s1, s2].contains(id));
            assert_eq!(reason.as_deref(), Some("user_deactivated"));
            assert_eq!(*at, Some(revoked_before));
        }
    }
    let pats = revoked_pats(&f, TOM).await;
    assert!(pats.iter().all(|(_, at)| at.is_some()));
    assert_eq!(
        pats.iter().find(|(id, _)| *id == p1).unwrap().1,
        Some(revoked_before)
    );
    assert!(
        pats.iter()
            .any(|(id, at)| *id == p_old && at.unwrap() < revoked_before)
    );
    // Another user's credentials are untouched.
    assert!(
        revoked_sessions(&f, ZOE)
            .await
            .iter()
            .all(|(id, at, _)| *id != other || at.is_none())
    );
    assert!(
        revoked_pats(&f, ZOE)
            .await
            .iter()
            .all(|(id, at)| *id != other_pat || at.is_none())
    );

    let events = f.sink.take();
    assert_eq!(
        events[0],
        IdentityEvent::UserStatusChanged {
            user_id: TOM,
            from: UserStatus::Active,
            to: UserStatus::Deactivated,
            by: MAYA
        }
    );
    let mut revoked: Vec<Uuid> = events
        .iter()
        .filter_map(|e| match e {
            IdentityEvent::SessionRevoked {
                user_id,
                session_id,
                reason,
                by,
            } => {
                assert_eq!((*user_id, reason.as_str()), (TOM, "user_deactivated"));
                assert_eq!(*by, MAYA);
                Some(*session_id)
            }
            _ => None,
        })
        .collect();
    revoked.sort();
    let mut expected = vec![s1, s2];
    expected.sort();
    assert_eq!(revoked, expected);
    assert!(events.contains(&IdentityEvent::PatRevoked {
        user_id: TOM,
        token_id: p1,
        reason: "user_deactivated".to_owned()
    }));
    assert_eq!(events.len(), 4);
    // No principal for a deactivated user.
    assert!(
        f.identity
            .principal_for(TOM, PrincipalKind::Session)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn suspending_revokes_with_its_own_reason_and_reactivating_restores_nothing() {
    let f = seeded().await;
    let s = session(&f, TOM, false).await;
    let cx = admin_cx(&f, MAYA, 0);
    f.identity
        .set_status(&cx, TOM, UserStatus::Suspended)
        .await
        .unwrap();
    let reason: Option<String> =
        query_scalar("SELECT revoked_reason FROM identity.session WHERE id = $1")
            .bind(s)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(reason.as_deref(), Some("user_suspended"));
    f.sink.take();
    // Active again: the user may sign in, but the old session stays revoked and nothing is
    // revoked by the change.
    let user = f
        .identity
        .set_status(&cx, TOM, UserStatus::Active)
        .await
        .unwrap();
    assert_eq!(user.status, UserStatus::Active);
    assert_eq!(f.sink.events().len(), 1);
    assert!(revoked_sessions(&f, TOM).await[0].1.is_some());
    // Same status again is a no-op.
    f.sink.take();
    f.identity
        .set_status(&cx, TOM, UserStatus::Active)
        .await
        .unwrap();
    assert!(f.sink.events().is_empty());
}

#[tokio::test]
async fn set_status_refuses_unknown_system_and_last_admin() {
    let f = seeded().await;
    only_maya_is_admin(&f).await;
    let cx = admin_cx(&f, MAYA, 0);
    assert_eq!(
        code(
            f.identity
                .set_status(&cx, UserId::new(), UserStatus::Suspended)
                .await
        ),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(
            f.identity
                .set_status(&cx, SYSTEM_USER_ID, UserStatus::Suspended)
                .await
        ),
        ErrorCode::Conflict
    );
    for status in [UserStatus::Suspended, UserStatus::Deactivated] {
        assert_eq!(
            code(f.identity.set_status(&cx, MAYA, status).await),
            ErrorCode::Conflict
        );
    }
    let s = session(&f, MAYA, false).await;
    assert!(
        revoked_sessions(&f, MAYA)
            .await
            .iter()
            .all(|(id, at, _)| *id != s || at.is_none())
    );
    assert_eq!(
        f.identity.user(MAYA).await.unwrap().unwrap().status,
        UserStatus::Active
    );
    // With another active admin it works.
    f.identity.set_role(&cx, ZOE, Role::Admin).await.unwrap();
    f.identity
        .set_status(&cx, MAYA, UserStatus::Deactivated)
        .await
        .unwrap();
}

#[tokio::test]
async fn set_status_needs_an_admin_with_a_recent_sign_in() {
    let f = seeded().await;
    let s = session(&f, TOM, false).await;
    let member = cx_with(&f, ZOE, Role::Member, PrincipalKind::Session, Some(0));
    assert_eq!(
        code(
            f.identity
                .set_status(&member, TOM, UserStatus::Suspended)
                .await
        ),
        ErrorCode::Forbidden
    );
    assert_eq!(
        code(
            f.identity
                .set_status(&admin_cx(&f, MAYA, 20 * 60), TOM, UserStatus::Suspended)
                .await
        ),
        ErrorCode::StepUpRequired
    );
    assert!(
        revoked_sessions(&f, TOM)
            .await
            .iter()
            .all(|(id, at, _)| *id != s || at.is_none())
    );
}

/// Fails on the first `PatRevoked`, to prove the whole change is one transaction.
struct FailOnPat;

impl IdentityEventSink for FailOnPat {
    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        event: IdentityEvent,
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        Box::pin(async move {
            if matches!(event, IdentityEvent::PatRevoked { .. }) {
                Err(IdentityError::Internal("the sink failed"))
            } else {
                Ok(())
            }
        })
    }
}

#[tokio::test]
async fn a_failing_event_rolls_the_whole_status_change_back() {
    let f = seeded().await;
    let s = session(&f, TOM, false).await;
    let p = pat(&f, TOM, false).await;
    let failing = Identity::new(
        IdentityDeps {
            db: f.test.db().clone(),
            clock: f.clock.clone(),
            sink: Arc::new(FailOnPat),
            membership: vec![],
        },
        base_config(),
        &dev_env(),
    )
    .unwrap();
    let cx = admin_cx(&f, MAYA, 0);
    assert!(
        failing
            .set_status(&cx, TOM, UserStatus::Deactivated)
            .await
            .is_err()
    );
    assert_eq!(
        f.identity.user(TOM).await.unwrap().unwrap().status,
        UserStatus::Active
    );
    assert!(
        revoked_sessions(&f, TOM)
            .await
            .iter()
            .all(|(id, at, _)| *id != s || at.is_none())
    );
    assert!(
        revoked_pats(&f, TOM)
            .await
            .iter()
            .all(|(id, at)| *id != p || at.is_none())
    );
}

#[tokio::test]
async fn two_admins_cannot_remove_each_other_at_once() {
    for _ in 0..3 {
        let test = wrapt_testkit::TestDb::new().await.unwrap();
        let db = big_db(&test, 6);
        let f = build(test, db, base_config(), vec![]);
        f.identity.seed_users(&seeds()).await.unwrap();
        let barrier = Arc::new(Barrier::new(2));
        let mut tasks = Vec::new();
        for (actor, target) in [(MAYA, ZOE), (ZOE, MAYA)] {
            let identity = f.identity.clone();
            let cx = admin_cx(&f, actor, 0);
            let barrier = barrier.clone();
            tasks.push(tokio::spawn(async move {
                barrier.wait().await;
                identity.set_role(&cx, target, Role::Member).await
            }));
        }
        let mut results = Vec::new();
        for t in tasks {
            results.push(t.await.unwrap());
        }
        let ok = results.iter().filter(|r| r.is_ok()).count();
        assert_eq!(ok, 1, "{results:?}");
        let admins: i64 = query_scalar(
            "SELECT count(*) FROM identity.\"user\" WHERE role = 'admin' AND NOT is_system",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        assert_eq!(admins, 1);
    }
}

#[tokio::test]
async fn new_runs_the_guard_and_validates() {
    let f = fixture().await;
    let build_with = |config, env: &wrapt_identity::RuntimeEnv| {
        Identity::new(
            IdentityDeps {
                db: f.test.db().clone(),
                clock: f.clock.clone(),
                sink: Arc::new(wrapt_identity::TracingSink),
                membership: vec![],
            },
            config,
            env,
        )
    };
    let env = |name: &str, addr: &str, in_container: bool| wrapt_identity::RuntimeEnv {
        env_name: name.to_owned(),
        listen_addrs: vec![addr.parse().unwrap()],
        in_container,
    };
    // The development environment keeps `http://localhost` on a local listener; anywhere else
    // an `http` origin is refused.
    build_with(
        base_config().clone_for_test(),
        &env("development", "127.0.0.1:80", false),
    )
    .unwrap();

    let mut insecure = base_config();
    assert!(matches!(
        build_with(
            insecure.clone_for_test(),
            &env("production", "0.0.0.0:80", false)
        ),
        Err(IdentityError::InsecureOrigin)
    ));
    insecure.public_origin = "https://wrapt.example/some/path".parse().unwrap();
    let e = build_with(insecure, &env("production", "0.0.0.0:80", false)).unwrap_err();
    assert!(matches!(e, IdentityError::Config(_)));
    assert!(e.to_string().contains("public_origin"));
    assert!(!e.to_string().contains("some/path"));
    assert_eq!(e.error_code(), ErrorCode::Internal);
}

trait CloneForTest {
    fn clone_for_test(&self) -> Self;
}

impl CloneForTest for wrapt_identity::IdentityConfig {
    fn clone_for_test(&self) -> Self {
        let mut c = Self::new(self.public_origin.clone());
        c.workspace_domains.clone_from(&self.workspace_domains);
        c.default_role = self.default_role;
        c.bootstrap_admins.clone_from(&self.bootstrap_admins);
        c.google.client_id.clone_from(&self.google.client_id);
        c.google.client_secret = Secret::new(self.google.client_secret.expose());
        c.google.issuer_url = self.google.issuer_url.clone();
        c.tickets.signing_key = self
            .tickets
            .signing_key
            .as_ref()
            .map(|key| Secret::new(key.expose()));
        c.tickets
            .previous_keys
            .clone_from(&self.tickets.previous_keys);
        c
    }
}

#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn capture<T>(f: impl FnOnce() -> T) -> (T, String) {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_writer(move || writer.clone())
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .finish();
    let out = tracing::subscriber::with_default(subscriber, f);
    let text = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
    (out, text)
}

#[tokio::test]
async fn startup_logs_one_line_naming_the_google_variables_when_disabled() {
    let f = fixture().await;
    let (_, log) = capture(|| another(&f, base_config()));
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("identity: Google sign-in"))
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(
        log.contains(
            "INFO wrapt_identity::tickets: identity: tickets use an ephemeral development key"
        ),
        "{log}"
    );
    assert!(!log.contains("BEGIN PRIVATE KEY"));
    let line = lines[0];
    assert!(line.contains("Google sign-in is disabled"), "{line}");
    assert!(
        line.contains("WRAPT__IDENTITY__GOOGLE__CLIENT_ID"),
        "{line}"
    );
    assert!(
        line.contains("WRAPT__IDENTITY__GOOGLE__CLIENT_SECRET"),
        "{line}"
    );
}

#[tokio::test]
async fn startup_logs_google_enabled_without_the_client_values() {
    let f = fixture().await;
    let mut config = base_config();
    config.google.client_id = "visible-client-id.example".to_owned();
    config.google.client_secret = Secret::new("very-secret-value");
    let (_, log) = capture(|| another(&f, config));
    let lines: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("identity: Google sign-in"))
        .collect();
    assert_eq!(lines.len(), 1, "{log}");
    assert!(lines[0].contains("Google sign-in is enabled"), "{log}");
    assert!(!log.contains("very-secret-value"));
    assert!(!log.contains("visible-client-id"));
    assert!(!log.contains("WRAPT__IDENTITY__GOOGLE"));
}

/// Holds inside the writing transaction (so while the identity mutex is held) until released.
struct HoldSink {
    entered: std::sync::atomic::AtomicBool,
    released: std::sync::atomic::AtomicBool,
}

impl IdentityEventSink for HoldSink {
    fn record<'a>(
        &'a self,
        _tx: &'a mut Tx,
        _event: IdentityEvent,
    ) -> BoxFuture<'a, Result<(), IdentityError>> {
        use std::sync::atomic::Ordering::SeqCst;
        Box::pin(async move {
            self.entered.store(true, SeqCst);
            while !self.released.load(SeqCst) {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn the_mutex_does_not_block_foreign_keys_to_the_system_user_but_blocks_other_holders() {
    use std::sync::atomic::Ordering::SeqCst;
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = big_db(&test, 8);
    let f = build(test, db.clone(), base_config(), vec![]);
    f.identity.seed_users(&seeds()).await.unwrap();
    let sink = Arc::new(HoldSink {
        entered: false.into(),
        released: false.into(),
    });
    let holder = Identity::new(
        IdentityDeps {
            db: db.clone(),
            clock: f.clock.clone(),
            sink: sink.clone(),
            membership: vec![],
        },
        base_config(),
        &dev_env(),
    )
    .unwrap();

    let a = {
        let identity = holder.clone();
        let cx = admin_cx(&f, MAYA, 0);
        tokio::spawn(async move { identity.set_role(&cx, TOM, Role::Guest).await })
    };
    while !sink.entered.load(SeqCst) {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }

    // A row that references the system user is written without waiting.
    let cx = wrapt_testkit::system_ctx(f.clock.clone());
    let mut tx = Tx::begin(&db, wrapt_identity::SCHEMA, &cx).await.unwrap();
    sqlx::raw_sql("SET LOCAL lock_timeout = '500ms'")
        .execute(&mut *tx)
        .await
        .unwrap();
    query(
        "INSERT INTO identity.\"grant\" (id, principal_kind, principal_id, data_class, reason, \
         granted_by, granted_at) VALUES ($1, 'user', $2, 'revenue', 'why', $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(ZOE.as_uuid())
    .bind(SYSTEM_USER_ID.as_uuid())
    .bind(f.clock.now())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    // A second holder of the mutex waits.
    let b = {
        let identity = holder.clone();
        let cx = admin_cx(&f, MAYA, 0);
        tokio::spawn(async move { identity.set_role(&cx, ZOE, Role::Member).await })
    };
    let mut waiting = 0_i64;
    for _ in 0..1000 {
        waiting = query_scalar(
            "SELECT count(*) FROM pg_stat_activity \
             WHERE datname = current_database() AND wait_event_type = 'Lock'",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        if waiting > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    assert_eq!(waiting, 1, "the second holder waits for the mutex");
    assert!(!b.is_finished());

    sink.released.store(true, SeqCst);
    a.await.unwrap().unwrap();
    b.await.unwrap().unwrap();
}

/// Task E: bootstrap, `me` and the caller's own sessions.
mod caller {
    use serde_json::json;
    use wrapt_core::principal::{DataClass, PrincipalKind, Role};
    use wrapt_core::{ErrorCode, HasErrorCode};
    use wrapt_identity::{Authentication, GrantTarget, SignInMethod, StartSession};

    use super::seeded;
    use super::support::{
        MAYA, TOM, ZOE, admin_cx, advance, authenticate, cookie_headers, cx_with, member_cx,
        sign_in,
    };

    #[tokio::test]
    async fn bootstrap_returns_the_user_role_classes_and_the_sessions_csrf_token() {
        let f = seeded().await;
        f.identity
            .grant_data_class(
                &admin_cx(&f, MAYA, 60),
                GrantTarget::User(TOM),
                DataClass::Revenue,
                "r",
                None,
            )
            .await
            .unwrap();
        let s = sign_in(&f, TOM).await;
        let auth = authenticate(&f.identity, &cookie_headers(&s.set_cookie))
            .await
            .unwrap();
        let Authentication::Session { principal, session } = auth else {
            panic!("session")
        };
        let cx = wrapt_testkit::ctx_for((*principal).clone(), f.clock.clone());
        let b = f.identity.bootstrap(&cx, &session).await.unwrap();
        assert_eq!(b.csrf_token, s.info.csrf_token);
        assert_eq!(
            serde_json::to_value(&b).unwrap(),
            json!({
                "user": {
                    "id": TOM.to_string(),
                    "email": "tom@wrapt.example",
                    "handle": "@tom",
                    "display_name": "Tom Becker",
                    "avatar_url": null,
                    "timezone": "UTC",
                },
                "role": "member",
                "data_classes": ["revenue"],
                "csrf_token": s.info.csrf_token,
                "onboarding": "done",
            })
        );
    }

    #[tokio::test]
    async fn me_returns_the_same_user_fields_without_the_token() {
        let f = seeded().await;
        let me = f.identity.me(&member_cx(&f, TOM)).await.unwrap();
        let v = serde_json::to_value(&me).unwrap();
        assert_eq!(v["user"]["handle"], "@tom");
        assert_eq!(v["role"], "member");
        assert_eq!(v["data_classes"], json!([]));
        assert!(v.get("csrf_token").is_none());
        // A user who does not exist (deleted behind the session) is not found.
        let e = f
            .identity
            .me(&member_cx(&f, wrapt_core::id::UserId::new()))
            .await
            .unwrap_err();
        assert_eq!(e.error_code(), ErrorCode::NotFound);
    }

    #[tokio::test]
    async fn me_reports_the_credentials_role_and_classes() {
        let f = seeded().await;
        let cx = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Session, Some(1));
        let me = f.identity.me(&cx).await.unwrap();
        assert_eq!(serde_json::to_value(&me).unwrap()["role"], "admin");
    }

    #[tokio::test]
    async fn list_mine_shows_own_live_sessions_and_marks_the_current_one() {
        let f = seeded().await;
        let a = sign_in(&f, TOM).await;
        advance(&f, 5);
        let h = cookie_headers(&a.set_cookie);
        let b = f
            .identity
            .start_session(StartSession {
                ip: Some("203.0.113.5".parse().unwrap()),
                user_agent: Some("Fictional Browser 1.0"),
                ..StartSession::new(TOM, SignInMethod::Google)
            })
            .await
            .unwrap();
        let _ = h;
        sign_in(&f, MAYA).await;
        let list = f
            .identity
            .sessions()
            .list_mine(&member_cx(&f, TOM), Some(&b.info))
            .await
            .unwrap();
        assert_eq!(list.len(), 2);
        let current: Vec<_> = list.iter().filter(|s| s.current).collect();
        assert_eq!(current.len(), 1);
        assert_eq!(current[0].id, b.info.id);
        assert_eq!(current[0].ip.as_deref(), Some("203.0.113.5"));
        assert_eq!(
            current[0].user_agent.as_deref(),
            Some("Fictional Browser 1.0")
        );
        assert_eq!(current[0].sign_in_method, SignInMethod::Google);
        assert!(list.iter().any(|s| s.id == a.info.id && !s.current));
        // Without a current session nothing is marked; the serialized form hides hashes.
        let none = f
            .identity
            .sessions()
            .list_mine(&member_cx(&f, TOM), None)
            .await
            .unwrap();
        assert!(none.iter().all(|s| !s.current));
        let json = serde_json::to_string(&none).unwrap();
        assert!(!json.contains("csrf") && !json.contains("hash"));
        // Expired and revoked sessions are not listed.
        f.identity
            .sessions()
            .revoke_mine(&member_cx(&f, TOM), a.info.id)
            .await
            .unwrap();
        assert_eq!(
            f.identity
                .sessions()
                .list_mine(&member_cx(&f, TOM), None)
                .await
                .unwrap()
                .len(),
            1
        );
        advance(&f, 31 * 86_400);
        assert!(
            f.identity
                .sessions()
                .list_mine(&member_cx(&f, TOM), None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn revoke_mine_is_idempotent_and_hides_other_users_sessions() {
        let f = seeded().await;
        let mine = sign_in(&f, TOM).await;
        let theirs = sign_in(&f, ZOE).await;
        let sessions = f.identity.sessions();
        f.sink.take();
        sessions
            .revoke_mine(&member_cx(&f, TOM), mine.info.id)
            .await
            .unwrap();
        assert_eq!(
            f.sink.take(),
            vec![wrapt_identity::IdentityEvent::SessionRevoked {
                user_id: TOM,
                session_id: mine.info.id,
                reason: "revoked".to_owned(),
                by: TOM
            }]
        );
        sessions
            .revoke_mine(&member_cx(&f, TOM), mine.info.id)
            .await
            .unwrap();
        assert!(f.sink.take().is_empty());
        for id in [theirs.info.id, uuid::Uuid::now_v7()] {
            let e = sessions
                .revoke_mine(&member_cx(&f, TOM), id)
                .await
                .unwrap_err();
            assert_eq!(e.error_code(), ErrorCode::NotFound);
        }
        // The other user's session is untouched.
        assert!(
            authenticate(&f.identity, &cookie_headers(&theirs.set_cookie))
                .await
                .unwrap()
                .principal()
                .is_some()
        );
    }
}
