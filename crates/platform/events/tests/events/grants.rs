//! The derived grants of `wrapt-events` (plan D4). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::query_scalar;
use wrapt_events::grants::{GrantKind, required_grants};
use wrapt_testkit::TestDb;

#[tokio::test]
async fn every_listed_grant_is_held_by_each_fixture_role() {
    let test = TestDb::new().await.unwrap();
    for role in ["harness_fx_widgets", "harness_fx_gadgets"] {
        for grant in required_grants() {
            for privilege in &grant.privileges {
                let sql = match grant.kind {
                    GrantKind::Schema => "SELECT has_schema_privilege($1::text::name, $2, $3)",
                    GrantKind::Table => "SELECT has_table_privilege($1::text::name, $2, $3)",
                };
                let has: bool = query_scalar(sql)
                    .bind(role)
                    .bind(&grant.name)
                    .bind(privilege)
                    .fetch_one(test.admin())
                    .await
                    .unwrap();
                assert!(has, "{role} lacks {privilege} on {}", grant.name);
            }
        }
    }
}

#[tokio::test]
async fn fixture_roles_have_nothing_beyond_the_grants_on_the_events_tables() {
    let test = TestDb::new().await.unwrap();
    for role in ["harness_fx_widgets", "harness_fx_gadgets"] {
        let held: Vec<String> = query_scalar(
            "SELECT c.relname || ':' || p FROM pg_class c \
             JOIN pg_namespace n ON n.oid = c.relnamespace, \
             unnest(ARRAY['SELECT','INSERT','UPDATE','DELETE','TRUNCATE']) p \
             WHERE n.nspname IN ('events', 'audit') AND c.relkind IN ('r', 'p') \
             AND has_table_privilege($1::text::name, c.oid, p) ORDER BY 1",
        )
        .bind(role)
        .fetch_all(test.admin())
        .await
        .unwrap();
        assert_eq!(held, ["entry:INSERT", "outbox:INSERT"], "{role}");
    }
}
