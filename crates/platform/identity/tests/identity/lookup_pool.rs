//! The lookups answer from their own pool (ADR-0003, PJ8i): requests and jobs that hold every
//! connection of the main pool, each waiting for a name or a principal, must still get an answer.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::time::Duration;

use wrapt_core::principal::{PrincipalKind, Role};
use wrapt_identity::FIXTURE_PEOPLE;

#[tokio::test]
async fn lookups_answer_while_the_main_pool_is_exhausted() {
    let f = support::fixture().await;
    f.identity
        .load_fixture_people(&FIXTURE_PEOPLE)
        .await
        .unwrap();
    let maya = &FIXTURE_PEOPLE[0];
    let cx = support::cx_with(&f, maya.id, Role::Admin, PrincipalKind::Session, None);
    let db = f.test.db();
    let lookup = wrapt_db::Db::from_pool(
        wrapt_db::Db::pool_options(1, Duration::from_secs(2))
            .connect_with(f.test.connect_options())
            .await
            .unwrap(),
        db.statement_timeout(),
    );
    assert!(f.identity.set_lookup_db(lookup.clone()));
    assert!(!f.identity.set_lookup_db(lookup), "the first call wins");

    let mut held = Vec::new();
    for _ in 0..db.pool().options().get_max_connections() {
        held.push(db.pool().acquire().await.unwrap());
    }
    // One connection is enough, so no lookup holds one while it asks for another.
    let answers = async {
        let id = &f.identity;
        assert_eq!(id.user(maya.id).await.unwrap().unwrap().email, maya.email);
        assert!(id.user_by_email(&maya.email).await.unwrap().is_some());
        assert_eq!(id.users_by_handle(&[&maya.handle]).await.unwrap().len(), 1);
        assert_eq!(
            id.users_by_email(std::slice::from_ref(&maya.email))
                .await
                .unwrap()
                .len(),
            1
        );
        assert_eq!(id.display_names(&cx, &[maya.id]).await.unwrap().len(), 1);
        let principals = id
            .principals_for(&[maya.id], PrincipalKind::Session)
            .await
            .unwrap();
        assert!(principals[&maya.id].is_some());
    };
    tokio::time::timeout(Duration::from_secs(5), answers)
        .await
        .expect("the lookups do not wait for the main pool");
}
