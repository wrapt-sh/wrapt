//! `Identity::users_by_email` (CC2 plan D8). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::{MAYA, TOM, ZOE, admin_cx, fixture, seeds};
use wrapt_identity::UserStatus;

#[tokio::test]
async fn finds_active_users_keyed_by_the_lower_cased_email() {
    let f = fixture().await;
    f.identity.seed_users(&seeds()).await.unwrap();
    let found = f
        .identity
        .users_by_email(&[
            "Maya@Wrapt.Example".to_owned(),
            " tom@wrapt.example ".to_owned(),
            "nobody@wrapt.example".to_owned(),
            "maya@elsewhere.example".to_owned(),
        ])
        .await
        .unwrap();
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!(found["maya@wrapt.example"], MAYA);
    assert_eq!(found["tom@wrapt.example"], TOM);
}

#[tokio::test]
async fn inactive_and_system_users_and_blank_input_are_absent() {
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
    let system_email: String =
        sqlx::query_scalar(r#"SELECT email FROM identity."user" WHERE is_system LIMIT 1"#)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    let found = f
        .identity
        .users_by_email(&[
            "maya@wrapt.example".to_owned(),
            "tom@wrapt.example".to_owned(),
            "zoe@wrapt.example".to_owned(),
            system_email,
            String::new(),
            "   ".to_owned(),
        ])
        .await
        .unwrap();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found["maya@wrapt.example"], MAYA);
    assert!(f.identity.users_by_email(&[]).await.unwrap().is_empty());
}
