//! `Identity::list_grants` and `Identity::revoke_person_grant`, the service side of Admin >
//! Grants. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{query, query_scalar};
use support::{Fixture, MAYA, TOM, ZOE, admin_cx, advance, cx_with, fixture, member_cx, seeds};
use uuid::Uuid;
use wrapt_core::Clock;
use wrapt_core::principal::{DataClass, PrincipalKind, Role};
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{GrantKind, GrantTarget, IdentityEvent};

const G1: Uuid = Uuid::from_u128(0x0192_bbbb_0000_7000_8000_0000_0000_0002);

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

fn code<T: std::fmt::Debug>(r: Result<T, wrapt_identity::IdentityError>) -> ErrorCode {
    r.unwrap_err().error_code()
}

async fn grant_rows(f: &Fixture) -> i64 {
    query_scalar("SELECT count(*) FROM identity.\"grant\"")
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn revoked_rows(f: &Fixture, id: Uuid) -> bool {
    query_scalar::<_, bool>("SELECT revoked_at IS NOT NULL FROM identity.\"grant\" WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn group(f: &Fixture) {
    query("INSERT INTO identity.\"group\" (id, slug, name, source) VALUES ($1, 'eng', 'Eng', 'local')")
        .bind(G1)
        .execute(f.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn list_grants_lists_active_grants_to_people_oldest_first() {
    let f = seeded().await;
    group(&f).await;
    let cx = admin_cx(&f, MAYA, 60);
    let a = f
        .identity
        .grant_data_class(&cx, GrantTarget::User(TOM), DataClass::Revenue, "one", None)
        .await
        .unwrap();
    advance(&f, 1);
    let revoked = f
        .identity
        .grant_data_class(&cx, GrantTarget::User(TOM), DataClass::CrmPii, "two", None)
        .await
        .unwrap();
    advance(&f, 1);
    let expiring = f
        .identity
        .grant_data_class(
            &cx,
            GrantTarget::User(ZOE),
            DataClass::Secrets,
            "three",
            Some(secs(&f, 60)),
        )
        .await
        .unwrap();
    advance(&f, 1);
    f.identity
        .grant_data_class(&cx, GrantTarget::Group(G1), DataClass::Revenue, "grp", None)
        .await
        .unwrap();
    advance(&f, 1);
    let b = f
        .identity
        .grant_data_class(
            &cx,
            GrantTarget::User(MAYA),
            DataClass::Revenue,
            "four",
            None,
        )
        .await
        .unwrap();
    f.identity.revoke_grant(&cx, revoked.id).await.unwrap();
    // The expiring grant is listed now ...
    let ids: Vec<_> = f
        .identity
        .list_grants(&cx)
        .await
        .unwrap()
        .into_iter()
        .map(|g| g.id)
        .collect();
    assert_eq!(ids, [a.id, expiring.id, b.id]);
    // ... and gone once the clock passes its expiry.
    advance(&f, 120);
    let cx = admin_cx(&f, MAYA, 60);
    let grants = f.identity.list_grants(&cx).await.unwrap();
    assert_eq!(
        grants.iter().map(|g| g.id).collect::<Vec<_>>(),
        [a.id, b.id]
    );
    assert!(grants.iter().all(|g| g.principal_kind == GrantKind::User));
}

#[tokio::test]
async fn list_grants_leaves_plugin_classes_out() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let plugin = wrapt_core::principal::register_plugin_data_class("demo:ledger").unwrap();
    f.identity
        .grant_data_class(&cx, GrantTarget::User(TOM), plugin, "plugin", None)
        .await
        .unwrap();
    let built_in = f
        .identity
        .grant_data_class(&cx, GrantTarget::User(TOM), DataClass::Revenue, "r", None)
        .await
        .unwrap();
    let grants = f.identity.list_grants(&cx).await.unwrap();
    assert_eq!(
        grants.iter().map(|g| g.id).collect::<Vec<_>>(),
        [built_in.id]
    );
}

#[tokio::test]
async fn list_grants_is_for_admins_and_needs_no_recent_sign_in() {
    let f = seeded().await;
    assert_eq!(
        code(f.identity.list_grants(&member_cx(&f, TOM)).await),
        ErrorCode::Forbidden
    );
    let guest = cx_with(&f, TOM, Role::Guest, PrincipalKind::Session, Some(0));
    assert_eq!(
        code(f.identity.list_grants(&guest).await),
        ErrorCode::Forbidden
    );
    let agent = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Agent, Some(0));
    assert_eq!(
        code(f.identity.list_grants(&agent).await),
        ErrorCode::Forbidden
    );
    // A session older than the step-up window still lists.
    let old = admin_cx(&f, MAYA, 3600);
    assert!(f.identity.list_grants(&old).await.unwrap().is_empty());
}

#[tokio::test]
async fn revoke_person_grant_returns_the_revoked_grant_and_a_second_call_changes_nothing() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let grant = f
        .identity
        .grant_data_class(&cx, GrantTarget::User(TOM), DataClass::Revenue, "r", None)
        .await
        .unwrap();
    f.sink.take();
    let first = f.identity.revoke_person_grant(&cx, grant.id).await.unwrap();
    assert_eq!(first.id, grant.id);
    assert_eq!(first.revoked_at, Some(f.clock.now()));
    assert_eq!(f.sink.take().len(), 1);
    advance(&f, 30);
    let cx = admin_cx(&f, MAYA, 60);
    let second = f.identity.revoke_person_grant(&cx, grant.id).await.unwrap();
    assert_eq!(second.revoked_at, first.revoked_at);
    assert!(f.sink.take().is_empty());
    assert_eq!(
        code(f.identity.revoke_person_grant(&cx, Uuid::now_v7()).await),
        ErrorCode::NotFound
    );
}

#[tokio::test]
async fn revoke_person_grant_refuses_a_group_and_a_plugin_class_grant_before_writing() {
    let f = seeded().await;
    group(&f).await;
    let cx = admin_cx(&f, MAYA, 60);
    let group_grant = f
        .identity
        .grant_data_class(&cx, GrantTarget::Group(G1), DataClass::Revenue, "g", None)
        .await
        .unwrap();
    let plugin = wrapt_core::principal::register_plugin_data_class("demo:ledger").unwrap();
    let plugin_grant = f
        .identity
        .grant_data_class(&cx, GrantTarget::User(TOM), plugin, "p", None)
        .await
        .unwrap();
    f.sink.take();
    for id in [group_grant.id, plugin_grant.id] {
        assert_eq!(
            code(f.identity.revoke_person_grant(&cx, id).await),
            ErrorCode::NotFound
        );
        assert!(!revoked_rows(&f, id).await);
    }
    assert!(f.sink.take().is_empty());
}

#[tokio::test]
async fn grant_data_class_records_the_reason_in_its_event() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let grant = f
        .identity
        .grant_data_class(
            &cx,
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "  monthly_review ",
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        f.sink.take(),
        [IdentityEvent::DataClassGranted {
            grant_id: grant.id,
            principal_kind: GrantKind::User,
            principal_id: TOM.as_uuid(),
            data_class: DataClass::Revenue,
            granted_by: MAYA,
            reason: "monthly_review".to_owned(),
        }]
    );
}

#[tokio::test]
async fn an_agent_or_a_member_can_neither_grant_nor_revoke_and_nothing_is_written() {
    let f = seeded().await;
    let admin = admin_cx(&f, MAYA, 60);
    let existing = f
        .identity
        .grant_data_class(
            &admin,
            GrantTarget::User(TOM),
            DataClass::Revenue,
            "r",
            None,
        )
        .await
        .unwrap();
    f.sink.take();
    let agent = cx_with(&f, MAYA, Role::Admin, PrincipalKind::Agent, Some(0));
    let member = member_cx(&f, TOM);
    for cx in [&agent, &member] {
        assert_eq!(
            code(
                f.identity
                    .grant_data_class(cx, GrantTarget::User(ZOE), DataClass::Revenue, "x", None)
                    .await
            ),
            ErrorCode::Forbidden
        );
        assert_eq!(
            code(f.identity.revoke_person_grant(cx, existing.id).await),
            ErrorCode::Forbidden
        );
    }
    assert_eq!(grant_rows(&f).await, 1);
    assert!(!revoked_rows(&f, existing.id).await);
    assert!(f.sink.take().is_empty());
}
