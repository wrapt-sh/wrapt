//! `Identity::users_by_handle` (ADR-0090 plan D18). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{MAYA, TOM, ZOE, admin_cx, fixture, seeds};
use wrapt_identity::UserStatus;

#[tokio::test]
async fn finds_active_users_by_handle_with_or_without_the_at_and_in_any_case() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let found = f
        .identity
        .users_by_handle(&["@maya", "tom", "@ZOE", "nobody", "@nobody"])
        .await
        .unwrap();
    assert_eq!(found.len(), 3, "{found:?}");
    assert_eq!(found["@maya"], MAYA);
    assert_eq!(found["tom"], TOM);
    assert_eq!(found["@ZOE"], ZOE);
}

#[tokio::test]
async fn the_same_user_under_several_spellings_is_keyed_by_each() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let found = f
        .identity
        .users_by_handle(&["@maya", "maya", "@MAYA"])
        .await
        .unwrap();
    assert_eq!(found.len(), 3);
    assert!(found.values().all(|id| *id == MAYA));
}

#[tokio::test]
async fn inactive_and_system_users_and_malformed_handles_are_ignored() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let cx = admin_cx(&f, MAYA, 60);
    f.identity
        .set_status(&cx, TOM, UserStatus::Suspended)
        .await
        .unwrap();
    f.identity
        .set_status(&cx, ZOE, UserStatus::Deactivated)
        .await
        .unwrap();
    let found = f
        .identity
        .users_by_handle(&[
            "@maya", "@tom", "@zoe", "@system", "system", "", "@", "a b", "%",
        ])
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found["@maya"], MAYA);
    assert!(f.identity.users_by_handle(&[]).await.unwrap().is_empty());
}
