//! The Analytics plugin purge (PL7): `DELETE_ORDER` and `KEPT_TABLES` together name every data
//! table of the `analytics` schema, so a new table cannot be forgotten, and `DELETE_ORDER` is a
//! valid foreign-key order (children before parents). Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_testkit::TestDb;

#[tokio::test]
async fn the_purge_lists_name_every_data_table_of_the_schema() {
    let test = TestDb::new().await.unwrap();
    let mut tables: Vec<String> = sqlx::query_scalar(
        "SELECT table_name::text FROM information_schema.tables \
         WHERE table_schema = 'analytics' AND table_type = 'BASE TABLE' \
           AND table_name <> '_sqlx_migrations'",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let mut listed: Vec<String> = wrapt_analytics::DELETE_ORDER
        .iter()
        .chain(wrapt_analytics::KEPT_TABLES)
        .map(|t| (*t).to_owned())
        .collect();
    tables.sort();
    listed.sort();
    assert_eq!(listed, tables);
}

#[tokio::test]
async fn the_delete_order_puts_children_before_the_tables_they_reference() {
    let test = TestDb::new().await.unwrap();
    // (child, parent) pairs of the foreign keys between Analytics tables.
    let pairs: Vec<(String, String)> = sqlx::query_as(
        "SELECT c.relname::text, p.relname::text \
         FROM pg_constraint k \
         JOIN pg_class c ON c.oid = k.conrelid \
         JOIN pg_class p ON p.oid = k.confrelid \
         JOIN pg_namespace cn ON cn.oid = c.relnamespace \
         JOIN pg_namespace pn ON pn.oid = p.relnamespace \
         WHERE k.contype = 'f' AND cn.nspname = 'analytics' AND pn.nspname = 'analytics' \
           AND c.oid <> p.oid",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(!pairs.is_empty());
    let position = |table: &str| {
        wrapt_analytics::DELETE_ORDER
            .iter()
            .position(|t| *t == table)
    };
    for (child, parent) in pairs {
        let (Some(c), Some(p)) = (position(&child), position(&parent)) else {
            continue;
        };
        assert!(c < p, "{child} must be deleted before {parent}");
    }
}

/// Retention plan D7: the autovacuum and fillfactor profile of every approved `analytics` table.
#[tokio::test]
async fn analytics_tables_carry_their_autovacuum_profile() {
    let test = wrapt_testkit::TestDb::new().await.unwrap();
    let cases: &[(&str, &[&str])] = &[
        (
            "analytics.collector_seen",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "analytics.job_cursor",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "analytics.identity_state",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "analytics.reconcile_state",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "analytics.peak_rate",
            &[
                "autovacuum_analyze_scale_factor=0.5",
                "autovacuum_vacuum_scale_factor=0",
                "autovacuum_vacuum_threshold=50",
                "fillfactor=50",
            ],
        ),
        (
            "analytics.tool_request",
            &[
                "autovacuum_vacuum_scale_factor=0.01",
                "autovacuum_vacuum_threshold=100",
                "fillfactor=70",
            ],
        ),
        (
            "analytics.processed_event",
            &[
                "autovacuum_analyze_scale_factor=0.1",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
            ],
        ),
        (
            "analytics.person",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
        (
            "analytics.identity_link",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.05",
            ],
        ),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            sqlx::query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        assert_eq!(options, *expected, "{table}");
    }
}
