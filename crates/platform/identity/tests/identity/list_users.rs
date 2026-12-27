//! `Identity::list_users`: the admin's keyset-paged user list (plan KR10a D14). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{Fixture, MAYA, TOM, ZOE, admin_cx, advance, fixture, member_cx, seeds};
use wrapt_core::principal::SYSTEM_USER_ID;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_identity::{UserKey, UserStatus};

/// Seeds Maya, Tom and Zoe one second apart, so `created_at` orders them.
async fn seeded() -> Fixture {
    let f = fixture().await;
    for seed in seeds() {
        f.identity.seed_users(&[seed]).await.unwrap();
        advance(&f, 1);
    }
    f
}

#[tokio::test]
async fn lists_every_user_but_the_system_user_oldest_first() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let page = f.identity.list_users(&cx, None, 50).await.unwrap();
    let ids: Vec<_> = page.users.iter().map(|u| u.id).collect();
    assert_eq!(ids, [MAYA, TOM, ZOE]);
    assert!(
        page.users
            .iter()
            .all(|u| u.id.as_uuid() != SYSTEM_USER_ID.as_uuid())
    );
    assert_eq!(page.next, None);
}

#[tokio::test]
async fn inactive_users_are_listed_with_their_status() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    f.identity
        .set_status(&cx, TOM, UserStatus::Suspended)
        .await
        .unwrap();
    let page = f.identity.list_users(&cx, None, 50).await.unwrap();
    let tom = page.users.iter().find(|u| u.id == TOM).unwrap();
    assert_eq!(tom.status, UserStatus::Suspended);
}

#[tokio::test]
async fn the_cursor_continues_after_the_last_row_of_a_page() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let first = f.identity.list_users(&cx, None, 2).await.unwrap();
    assert_eq!(
        first.users.iter().map(|u| u.id).collect::<Vec<_>>(),
        [MAYA, TOM]
    );
    let next = first.next.expect("another page follows");
    assert_eq!(next.id, TOM);
    let second = f.identity.list_users(&cx, Some(next), 2).await.unwrap();
    assert_eq!(second.users.iter().map(|u| u.id).collect::<Vec<_>>(), [ZOE]);
    assert_eq!(second.next, None);
}

#[tokio::test]
async fn equal_creation_times_are_ordered_by_id() {
    let f = fixture().await;
    // Seeded in one call at one instant: the id breaks the tie.
    f.identity.seed_users(&seeds()).await.unwrap();
    let cx = admin_cx(&f, MAYA, 60);
    let first = f.identity.list_users(&cx, None, 1).await.unwrap();
    let second = f.identity.list_users(&cx, first.next, 1).await.unwrap();
    let third = f.identity.list_users(&cx, second.next, 1).await.unwrap();
    let ids: Vec<_> = [first, second, third]
        .iter()
        .flat_map(|p| p.users.iter().map(|u| u.id))
        .collect();
    assert_eq!(ids, [MAYA, TOM, ZOE]);
}

#[tokio::test]
async fn a_member_is_refused() {
    let f = seeded().await;
    let cx = member_cx(&f, TOM);
    let error = f.identity.list_users(&cx, None, 50).await.unwrap_err();
    assert_eq!(error.error_code(), ErrorCode::Forbidden);
}

#[tokio::test]
async fn a_limit_outside_one_to_two_hundred_is_invalid() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    for limit in [0, 201] {
        let error = f.identity.list_users(&cx, None, limit).await.unwrap_err();
        assert_eq!(error.error_code(), ErrorCode::ValidationFailed, "{limit}");
    }
    assert!(f.identity.list_users(&cx, None, 200).await.is_ok());
}

#[tokio::test]
async fn a_key_names_the_row_it_follows() {
    let f = seeded().await;
    let cx = admin_cx(&f, MAYA, 60);
    let page = f.identity.list_users(&cx, None, 1).await.unwrap();
    let key: UserKey = page.next.unwrap();
    assert_eq!(key.id, MAYA);
    assert_eq!(key.created_at, page.users[0].created_at);
}
