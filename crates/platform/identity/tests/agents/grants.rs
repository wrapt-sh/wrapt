//! Data-class grants through the admin functions (plan D7, D13). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use sqlx::{query, query_scalar};
use support::{
    FailingSink, Fixture, HoldSink, MAYA, TOM, ZOE, admin_cx, base_config, big_db, build, cx_with,
    fixture, seeds, with_sink,
};
use uuid::Uuid;
use wrapt_core::Clock;
use wrapt_core::principal::{DataClass, DataClassSet, PrincipalKind, Role, SYSTEM_USER_ID};
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{GrantKind, GrantTarget, IdentityEvent};
use wrapt_testkit::ctx_for;

const G1: Uuid = Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0001);

async fn seeded() -> Fixture {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    f.sink.take();
    f
}

fn secs(f: &Fixture, n: i64) -> Timestamp {
    Timestamp::from_jiff(
        f.clock
            .now()
            .as_jiff()
            .checked_add(jiff::SignedDuration::from_secs(n))
            .unwrap(),
    )
}

async fn grant_rows(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.\"grant\"")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn code<T: std::fmt::Debug>(r: Result<T, wrapt_identity::IdentityError>) -> ErrorCode {
    r.unwrap_err().error_code()
}

#[tokio::test]
async fn an_admin_grants_a_class_to_a_user() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let expires = secs(&f, 3600);
    let grant = f
        .identity
        .grant_data_class(
            &cx,
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "  quarterly review  ",
            Some(expires),
        )
        .await
        .unwrap();
    assert_eq!(grant.principal_kind, GrantKind::User);
    assert_eq!(grant.principal_id, TOM.as_uuid());
    assert_eq!(grant.data_class, DataClass::Revenue);
    assert_eq!(grant.reason, "quarterly review");
    assert_eq!(grant.granted_by, MAYA);
    assert_eq!(grant.granted_at, f.clock.now());
    assert_eq!(grant.expires_at, Some(expires));
    assert_eq!(grant.revoked_at, None);
    assert_eq!(
        f.sink.events(),
        [IdentityEvent::DataClassGranted {
            grant_id: grant.id,
            principal_kind: GrantKind::User,
            principal_id: TOM.as_uuid(),
            data_class: DataClass::Revenue,
            granted_by: MAYA,
            reason: "quarterly review".to_owned()
        }]
    );
    let tom = f
        .identity
        .principal_for(TOM, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert!(tom.data_classes.contains(DataClass::Revenue));
}

#[tokio::test]
async fn an_admin_grants_a_class_to_a_group() {
    let f = seeded().await;
    query("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, 'eng', 'Eng', 'local')")
        .bind(G1)
        .execute(f.test.admin())
        .await
        .unwrap();
    query("INSERT INTO identity.group_member VALUES ($1, $2)")
        .bind(G1)
        .bind(TOM.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let cx = admin_cx(&f, MAYA, 0);
    let grant = f
        .identity
        .grant_data_class(
            &cx,
            GrantTarget::Group(G1),
            DataClass::CrmPii,
            "support",
            None,
        )
        .await
        .unwrap();
    assert_eq!(grant.principal_kind, GrantKind::Group);
    let tom = f
        .identity
        .principal_for(TOM, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        tom.data_classes,
        DataClassSet::from_iter([DataClass::CrmPii])
    );
    // A group that does not exist.
    assert_eq!(
        code(
            f.identity
                .grant_data_class(
                    &cx,
                    GrantTarget::Group(Uuid::now_v7()),
                    DataClass::CrmPii,
                    "x",
                    None
                )
                .await
        ),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn grants_are_validated() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 0);
    let grant = |reason: String, expires: Option<Timestamp>, target: GrantTarget| {
        let identity = f.identity.clone();
        let cx = cx.clone();
        async move {
            identity
                .grant_data_class(&cx, target, DataClass::Secrets, &reason, expires)
                .await
        }
    };
    let tom = GrantTarget::User(TOM);
    for bad in [String::new(), "   ".to_owned(), "x".repeat(1001)] {
        assert_eq!(
            code(grant(bad, None, tom).await),
            ErrorCode::ValidationFailed
        );
    }
    for expiry in [secs(&f, -1), secs(&f, 0)] {
        assert_eq!(
            code(grant("ok".to_owned(), Some(expiry), tom).await),
            ErrorCode::ValidationFailed
        );
    }
    assert_eq!(
        code(
            grant(
                "ok".to_owned(),
                None,
                GrantTarget::User(wrapt_core::id::UserId::new())
            )
            .await
        ),
        ErrorCode::NotFound
    );
    assert_eq!(
        code(grant("ok".to_owned(), None, GrantTarget::User(SYSTEM_USER_ID)).await),
        ErrorCode::Conflict
    );
    assert_eq!(grant_rows(&f).await, 0);
    grant("x".repeat(1000), Some(secs(&f, 1)), tom)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_active_grant_of_the_same_class_is_a_conflict_until_it_is_revoked_or_lapses() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 0);
    let tom = GrantTarget::User(TOM);
    let first = f
        .identity
        .grant_data_class(&cx, tom, DataClass::Revenue, "a", Some(secs(&f, 100)))
        .await
        .unwrap();
    assert_eq!(
        code(
            f.identity
                .grant_data_class(&cx, tom, DataClass::Revenue, "b", None)
                .await
        ),
        ErrorCode::Conflict
    );
    // Another class is fine.
    f.identity
        .grant_data_class(&cx, tom, DataClass::CrmPii, "c", None)
        .await
        .unwrap();
    // After the first lapses, a new one is accepted.
    f.clock.advance(jiff::SignedDuration::from_secs(101));
    let cx = admin_cx(&f, MAYA, 0);
    let second = f
        .identity
        .grant_data_class(&cx, tom, DataClass::Revenue, "d", None)
        .await
        .unwrap();
    assert_ne!(first.id, second.id);
    // And after a revocation too.
    f.identity.revoke_grant(&cx, second.id).await.unwrap();
    f.identity
        .grant_data_class(&cx, tom, DataClass::Revenue, "e", None)
        .await
        .unwrap();
}

#[tokio::test]
async fn revoking_a_grant_removes_the_class_and_is_idempotent() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 0);
    let grant = f
        .identity
        .grant_data_class(&cx, GrantTarget::User(TOM), DataClass::Secrets, "why", None)
        .await
        .unwrap();
    f.sink.take();
    f.clock.advance(jiff::SignedDuration::from_secs(30));
    let cx = admin_cx(&f, ZOE, 0);
    f.identity.revoke_grant(&cx, grant.id).await.unwrap();
    assert_eq!(
        f.sink.take(),
        [IdentityEvent::DataClassRevoked {
            grant_id: grant.id,
            principal_kind: GrantKind::User,
            principal_id: TOM.as_uuid(),
            data_class: DataClass::Secrets,
            revoked_by: ZOE
        }]
    );
    let (revoked_at, revoked_by): (Timestamp, uuid::Uuid) =
        sqlx::query_as("SELECT revoked_at, revoked_by FROM identity.\"grant\" WHERE id = $1")
            .bind(grant.id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(revoked_at, f.clock.now());
    assert_eq!(revoked_by, ZOE.as_uuid());
    let tom = f
        .identity
        .principal_for(TOM, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert!(tom.data_classes.is_empty());

    // Again: nothing changes and nothing is recorded.
    f.clock.advance(jiff::SignedDuration::from_secs(30));
    let cx = admin_cx(&f, MAYA, 0);
    f.identity.revoke_grant(&cx, grant.id).await.unwrap();
    assert!(f.sink.events().is_empty());
    let again: Timestamp = query_scalar("SELECT revoked_at FROM identity.\"grant\" WHERE id = $1")
        .bind(grant.id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(again, revoked_at);

    assert_eq!(
        code(f.identity.revoke_grant(&cx, Uuid::now_v7()).await),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn grants_need_an_admin_with_a_recent_sign_in() {
    let f = seeded().await;
    let tom = GrantTarget::User(TOM);
    let try_grant = |cx| {
        let identity = f.identity.clone();
        async move {
            identity
                .grant_data_class(&cx, tom, DataClass::Revenue, "why", None)
                .await
        }
    };
    // Not an admin.
    let member = cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(0));
    assert_eq!(code(try_grant(member).await), ErrorCode::Forbidden);
    // A guest.
    let guest = cx_with(&f, TOM, Role::Guest, PrincipalKind::Session, Some(0));
    assert_eq!(code(try_grant(guest).await), ErrorCode::Forbidden);
    // An agent acting for an admin.
    let agent = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Agent, Some(0));
    assert_eq!(code(try_grant(agent).await), ErrorCode::Forbidden);
    // An admin without a recent sign-in, with an old one, with a PAT, and the system principal.
    assert_eq!(
        code(try_grant(cx_with(&f, MAYA, Role::Admin, PrincipalKind::Session, None)).await),
        ErrorCode::StepUpRequired
    );
    assert_eq!(
        code(try_grant(admin_cx(&f, MAYA, 15 * 60)).await),
        ErrorCode::StepUpRequired
    );
    assert_eq!(
        code(try_grant(cx_with(&f, MAYA, Role::Admin, PrincipalKind::Pat, Some(0))).await),
        ErrorCode::StepUpRequired
    );
    assert_eq!(
        code(try_grant(wrapt_testkit::system_ctx(f.clock.clone())).await),
        ErrorCode::StepUpRequired
    );
    assert_eq!(grant_rows(&f).await, 0);
    // 14:59 is recent enough.
    try_grant(admin_cx(&f, MAYA, 14 * 60 + 59)).await.unwrap();

    // The same rules guard revocation.
    let id: Uuid = query_scalar("SELECT id FROM identity.\"grant\"")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    for cx in [
        cx_with(&f, TOM, Role::Member, PrincipalKind::Session, Some(0)),
        admin_cx(&f, MAYA, 16 * 60),
    ] {
        assert!(f.identity.revoke_grant(&cx, id).await.is_err());
    }
    let revoked: i64 =
        query_scalar("SELECT count(*) FROM identity.\"grant\" WHERE revoked_at IS NOT NULL")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(revoked, 0);
}

#[tokio::test]
async fn a_failing_sink_aborts_the_write() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = test.db().clone();
    let mut f = build(test, db, base_config(), vec![]);
    f.identity.seed_users(&seeds()).await.unwrap();
    // Rebuild the handle over a failing sink.
    f.identity = wrapt_identity::Identity::new(
        wrapt_identity::IdentityDeps {
            db: f.test.db().clone(),
            clock: f.clock.clone(),
            sink: Arc::new(FailingSink),
            membership: vec![],
        },
        base_config(),
        &support::dev_env(),
    )
    .unwrap();
    let cx = ctx_for(
        wrapt_core::principal::Principal::new(MAYA, Role::Admin, PrincipalKind::Session)
            .with_auth_time(f.clock.now()),
        f.clock.clone(),
    );
    assert!(
        f.identity
            .grant_data_class(&cx, GrantTarget::User(TOM), DataClass::Revenue, "why", None)
            .await
            .is_err()
    );
    assert_eq!(grant_rows(&f).await, 0);
}

/// Two identical grants race: the first holds its transaction open after inserting, the second
/// starts meanwhile. Exactly one wins; the other is a conflict; one active row remains.
async fn identical_grants_race(target: GrantTarget, id: Uuid) {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = big_db(&test, 8);
    let f = build(test, db.clone(), base_config(), vec![]);
    f.identity.seed_users(&seeds()).await.unwrap();
    query("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, 'eng', 'Eng', 'local')")
        .bind(G1)
        .execute(f.test.admin())
        .await
        .unwrap();
    let hold = HoldSink::new();
    let first = with_sink(&f, &db, hold.clone());
    let a = {
        let cx = admin_cx(&f, MAYA, 0);
        tokio::spawn(async move {
            first
                .grant_data_class(&cx, target, DataClass::Revenue, "one", None)
                .await
        })
    };
    hold.wait_entered().await;
    let b = {
        let identity = f.identity.clone();
        let cx = admin_cx(&f, ZOE, 0);
        tokio::spawn(async move {
            identity
                .grant_data_class(&cx, target, DataClass::Revenue, "two", None)
                .await
        })
    };
    tokio::time::sleep(std::time::Duration::from_millis(400)).await;
    hold.release();
    let results = [a.await.unwrap(), b.await.unwrap()];
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    let failed = results.into_iter().find_map(Result::err).unwrap();
    assert_eq!(failed.error_code(), ErrorCode::Conflict);
    let active: i64 = query_scalar(
        "SELECT count(*) FROM identity.\"grant\" WHERE principal_id = $1 AND revoked_at IS NULL",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(active, 1);
}

#[tokio::test]
async fn concurrent_identical_grants_to_a_group_yield_one_grant() {
    identical_grants_race(GrantTarget::Group(G1), G1).await;
}

#[tokio::test]
async fn concurrent_identical_grants_to_a_user_yield_one_grant() {
    identical_grants_race(GrantTarget::User(TOM), TOM.as_uuid()).await;
}

/// Two admins grant to each other at once. A trigger gates both inserts until each transaction
/// has locked its grantee; then each insert's `granted_by` foreign key needs `FOR KEY SHARE` on
/// the row the other holds. A `FOR UPDATE` grantee lock makes that a cycle (deadlock, 40P01);
/// `FOR NO KEY UPDATE` does not conflict with it.
#[tokio::test]
async fn reciprocal_user_grants_do_not_deadlock() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let db = big_db(&test, 8);
    let f = build(test, db, base_config(), vec![]);
    f.identity.seed_users(&seeds()).await.unwrap();
    sqlx::raw_sql(
        r#"CREATE FUNCTION identity.test_gate() RETURNS trigger LANGUAGE plpgsql AS $$
           BEGIN PERFORM pg_advisory_xact_lock_shared(7001); RETURN NEW; END $$;
           CREATE TRIGGER test_gate BEFORE INSERT ON identity."grant"
               FOR EACH ROW EXECUTE FUNCTION identity.test_gate();"#,
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    let mut gate = f.test.admin().acquire().await.unwrap();
    query("SELECT pg_advisory_lock(7001)")
        .execute(&mut *gate)
        .await
        .unwrap();

    let mut tasks = Vec::new();
    for (actor, target) in [(MAYA, ZOE), (ZOE, MAYA)] {
        let identity = f.identity.clone();
        let cx = admin_cx(&f, actor, 0);
        tasks.push(tokio::spawn(async move {
            identity
                .grant_data_class(
                    &cx,
                    GrantTarget::User(target),
                    DataClass::Revenue,
                    "reciprocal",
                    None,
                )
                .await
        }));
    }
    // Both transactions are now waiting at the gate, each holding its grantee's row lock.
    loop {
        let waiting: i64 = query_scalar(
            "SELECT count(*) FROM pg_locks WHERE locktype = 'advisory' AND NOT granted \
             AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        if waiting == 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    query("SELECT pg_advisory_unlock(7001)")
        .execute(&mut *gate)
        .await
        .unwrap();
    for t in tasks {
        let r = t.await.unwrap();
        assert!(r.is_ok(), "{r:?}");
    }
    assert_eq!(grant_rows(&f).await, 2);
}

#[tokio::test]
async fn a_registered_plugin_class_is_granted_stored_and_resolved() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let class = wrapt_core::principal::register_plugin_data_class("idn-grants:pii").unwrap();
    let grant = f
        .identity
        .grant_data_class(&cx, GrantTarget::User(TOM), class, "demo plugin", None)
        .await
        .unwrap();
    assert_eq!(grant.data_class, class);
    let tom = f
        .identity
        .principal_for(TOM, PrincipalKind::Session)
        .await
        .unwrap()
        .unwrap();
    assert!(tom.data_classes.contains(class));
    assert!(!tom.data_classes.contains(DataClass::Revenue));
}
