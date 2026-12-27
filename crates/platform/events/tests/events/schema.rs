//! The events and audit schemas (ADR-0006, plan D3): tables, partitioning, CHECK constraints,
//! uniqueness, storage options and the append-only privileges. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{AssertSqlSafe, query_scalar};
use support::{
    E1, E2, GADGETS, WIDGETS, audit_row, code, ok, outbox_row, role_denied, role_ok, run,
};
use wrapt_events::{AUDIT_SCHEMA, SCHEMA};
use wrapt_testkit::TestDb;

const EVENTS_TABLES: [&str; 8] = [
    "consumer_gap",
    "activity_purged",
    "outbox",
    "outbox_default",
    "consumer",
    "dead_letter",
    "processed_event",
    "activity",
];
const AUDIT_TABLES: [&str; 5] = [
    "entry",
    "entry_default",
    "agent_call",
    "agent_call_default",
    "processed_event",
];

async fn tables(test: &TestDb, schema: &str) -> Vec<String> {
    query_scalar(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = $1 AND c.relkind IN ('r', 'p') ORDER BY 1",
    )
    .bind(schema)
    .fetch_all(test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn the_tables_exist_in_their_schemas_and_none_in_public() {
    let test = TestDb::new().await.unwrap();
    for (schema, want) in [("events", &EVENTS_TABLES[..]), ("audit", &AUDIT_TABLES[..])] {
        let mut want: Vec<String> = want.iter().map(|s| (*s).to_owned()).collect();
        want.sort();
        let got = tables(&test, schema).await;
        // The history table sits beside the tables.
        let got: Vec<String> = got
            .into_iter()
            .filter(|t| t != "_sqlx_migrations")
            .collect();
        assert_eq!(got, want, "{schema}");
    }
    assert_eq!(tables(&test, "public").await, Vec::<String>::new());
}

#[tokio::test]
async fn each_crate_schema_has_its_own_history_table() {
    let test = TestDb::new().await.unwrap();
    for (schema, expected) in [("events", 12), ("audit", 3)] {
        let n: i64 = query_scalar(AssertSqlSafe(format!(
            "SELECT count(*) FROM {schema}._sqlx_migrations"
        )))
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!(n, expected, "{schema}");
    }
}

#[tokio::test]
async fn the_big_tables_are_range_partitioned_with_a_default_partition() {
    let test = TestDb::new().await.unwrap();
    for (parent, default) in [
        ("events.outbox", "events.outbox_default"),
        ("audit.entry", "audit.entry_default"),
        ("audit.agent_call", "audit.agent_call_default"),
    ] {
        let strategy: String = query_scalar(
            "SELECT partstrat::text FROM pg_partitioned_table WHERE partrelid = $1::regclass",
        )
        .bind(parent)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert_eq!(strategy, "r", "{parent}");
        let is_default: bool = query_scalar(
            "SELECT pg_get_expr(relpartbound, oid) = 'DEFAULT' FROM pg_class \
             WHERE oid = $1::regclass AND relispartition",
        )
        .bind(default)
        .fetch_one(test.admin())
        .await
        .unwrap();
        assert!(is_default, "{default}");
    }
}

#[tokio::test]
async fn the_outbox_indexes_sit_on_the_partitioned_table() {
    let test = TestDb::new().await.unwrap();
    let defs: Vec<String> = query_scalar(
        "SELECT indexdef FROM pg_indexes WHERE schemaname = 'events' AND tablename = 'outbox' \
         ORDER BY indexname",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    let joined = defs.join("\n");
    assert!(
        joined.contains("(occurred_at, id) WHERE (feed_seq IS NULL)"),
        "{joined}"
    );
    assert!(joined.contains("(feed_seq)"), "{joined}");
}

#[tokio::test]
async fn the_feed_sequence_exists() {
    let test = TestDb::new().await.unwrap();
    let n: i64 = query_scalar("SELECT nextval('events.feed_seq')")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn check_constraints_reject_unknown_values() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let bad_consumer_state = "INSERT INTO events.consumer (name, state) VALUES ('c', 'paused')";
    let bad_blocked_reason =
        "INSERT INTO events.consumer (name, state, blocked_reason) VALUES ('c', 'blocked', 'oops')";
    let bad_dead_reason = format!(
        "INSERT INTO events.dead_letter (id, consumer, event_id, feed_seq, reason, error, attempts) \
         VALUES ('{E1}', 'c', '{E2}', 1, 'weird', 'e', 1)"
    );
    let bad_category =
        audit_row("audit.entry", E1, "2026-10-22 10:00:00+00").replace("'security'", "'other'");
    let bad_outcome =
        audit_row("audit.entry", E1, "2026-10-22 10:00:00+00").replace("'success'", "'maybe'");
    let bad_call_category = audit_row("audit.agent_call", E1, "2026-10-22 10:00:00+00")
        .replace("'security'", "'other'");
    let bad_call_outcome =
        audit_row("audit.agent_call", E1, "2026-10-22 10:00:00+00").replace("'success'", "'maybe'");
    for sql in [
        bad_consumer_state.to_owned(),
        bad_blocked_reason.to_owned(),
        bad_dead_reason,
        bad_category,
        bad_outcome,
        bad_call_category,
        bad_call_outcome,
    ] {
        assert_eq!(code(pool, &sql).await, "23514", "{sql}");
    }
    // The valid forms are accepted.
    ok(pool, "INSERT INTO events.consumer (name) VALUES ('a')").await;
    ok(
        pool,
        "INSERT INTO events.consumer (name, state, blocked_reason) VALUES ('b', 'blocked', 'unsupported')",
    )
    .await;
    for category in ["security", "domain_write", "sensitive_read", "agent_call"] {
        ok(
            pool,
            &audit_row("audit.entry", E1, "2026-10-22 10:00:00+00")
                .replace("'security'", &format!("'{category}'"))
                .replace(E1, &uuid::Uuid::now_v7().to_string()),
        )
        .await;
    }
}

#[tokio::test]
async fn dead_letter_and_processed_event_keys_are_unique() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    let dead = |id: &str| {
        format!(
            "INSERT INTO events.dead_letter (id, consumer, event_id, feed_seq, reason, error, attempts) \
             VALUES ('{id}', 'c', '{E2}', 1, 'failed', 'e', 1)"
        )
    };
    ok(pool, &dead(E1)).await;
    assert_eq!(
        code(pool, &dead(&uuid::Uuid::now_v7().to_string())).await,
        "23505"
    );
    for table in ["events.processed_event", "audit.processed_event"] {
        let sql = format!("INSERT INTO {table} (consumer, event_id) VALUES ('c', '{E1}')");
        ok(pool, &sql).await;
        assert_eq!(code(pool, &sql).await, "23505", "{table}");
        ok(
            pool,
            &format!("INSERT INTO {table} (consumer, event_id) VALUES ('d', '{E1}')"),
        )
        .await;
    }
}

#[tokio::test]
async fn the_outbox_key_is_id_and_occurred_at() {
    let test = TestDb::new().await.unwrap();
    let pool = test.admin();
    ok(pool, &outbox_row(E1, "2026-10-22 10:00:00+00")).await;
    assert_eq!(
        code(pool, &outbox_row(E1, "2026-10-22 10:00:00+00")).await,
        "23505"
    );
    ok(pool, &outbox_row(E1, "2026-10-22 10:00:01+00")).await;
}

#[tokio::test]
async fn consumer_is_a_hot_row_table() {
    let test = TestDb::new().await.unwrap();
    let options: Vec<String> = query_scalar(
        "SELECT unnest(reloptions) FROM pg_class WHERE oid = 'events.consumer'::regclass ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert_eq!(
        options,
        ["autovacuum_vacuum_scale_factor=0.01", "fillfactor=70"]
    );
}

#[tokio::test]
async fn the_audit_role_can_insert_and_select_but_not_change_rows() {
    let test = TestDb::new().await.unwrap();
    for (i, table) in ["audit.entry", "audit.entry_default", "audit.agent_call"]
        .into_iter()
        .enumerate()
    {
        let id = uuid::Uuid::now_v7().to_string();
        // Inserting through a partition addresses it directly; the default partition accepts it.
        role_ok(
            &test,
            &AUDIT_SCHEMA,
            &audit_row(table, &id, "2026-10-22 10:00:00+00"),
        )
        .await;
        role_ok(&test, &AUDIT_SCHEMA, &format!("SELECT * FROM {table}")).await;
        for sql in [
            format!("UPDATE {table} SET action = 'x'"),
            format!("DELETE FROM {table}"),
            format!("TRUNCATE {table}"),
        ] {
            role_denied(&test, &AUDIT_SCHEMA, &sql).await;
        }
        let _ = i;
    }
    // The agent_call default partition too.
    for sql in [
        "UPDATE audit.agent_call_default SET action = 'x'",
        "DELETE FROM audit.agent_call_default",
        "TRUNCATE audit.agent_call_default",
    ] {
        role_denied(&test, &AUDIT_SCHEMA, sql).await;
    }
}

#[tokio::test]
async fn the_event_role_and_the_audit_role_do_not_see_each_others_tables() {
    let test = TestDb::new().await.unwrap();
    for table in ["audit.entry", "audit.agent_call", "audit.processed_event"] {
        for privilege in ["SELECT", "INSERT", "UPDATE", "DELETE"] {
            let has: bool = query_scalar("SELECT has_table_privilege('harness_events', $1, $2)")
                .bind(table)
                .bind(privilege)
                .fetch_one(test.admin())
                .await
                .unwrap();
            assert!(!has, "harness_events has {privilege} on {table}");
        }
    }
    for table in ["events.outbox", "events.consumer", "events.activity"] {
        for privilege in ["SELECT", "INSERT", "UPDATE", "DELETE"] {
            let has: bool = query_scalar("SELECT has_table_privilege('harness_audit', $1, $2)")
                .bind(table)
                .bind(privilege)
                .fetch_one(test.admin())
                .await
                .unwrap();
            assert!(!has, "harness_audit has {privilege} on {table}");
        }
    }
    role_denied(&test, &SCHEMA, "SELECT * FROM audit.entry").await;
    role_denied(&test, &AUDIT_SCHEMA, "SELECT * FROM events.outbox").await;
}

#[tokio::test]
async fn a_module_role_can_only_insert_into_the_outbox_and_the_audit_entry() {
    let test = TestDb::new().await.unwrap();
    for module in [WIDGETS, GADGETS] {
        role_ok(&test, &module, &outbox_row(E1, "2026-10-22 10:00:00+00")).await;
        role_ok(
            &test,
            &module,
            &audit_row("audit.entry", E1, "2026-10-22 10:00:00+00"),
        )
        .await;
        for table in ["events.outbox", "audit.entry"] {
            for sql in [
                format!("SELECT * FROM {table}"),
                format!("UPDATE {table} SET id = id"),
                format!("DELETE FROM {table}"),
            ] {
                role_denied(&test, &module, &sql).await;
            }
        }
        // Not granted at all.
        role_denied(&test, &module, "SELECT * FROM events.consumer").await;
        role_denied(
            &test,
            &module,
            &audit_row("audit.agent_call", E1, "2026-10-22 10:00:00+00"),
        )
        .await;
    }
}

#[tokio::test]
async fn wrapt_app_has_no_privilege_of_its_own() {
    let test = TestDb::new().await.unwrap();
    for table in [
        "events.outbox",
        "events.consumer",
        "events.activity",
        "audit.entry",
        "audit.entry_default",
        "audit.agent_call",
        "audit.processed_event",
    ] {
        for privilege in ["SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE"] {
            // `has_table_privilege` follows role membership; `harness_app` is a member of no
            // schema role (it only switches with SET ROLE).
            let has: bool = query_scalar("SELECT has_table_privilege('harness_app', $1, $2)")
                .bind(table)
                .bind(privilege)
                .fetch_one(test.admin())
                .await
                .unwrap();
            assert!(!has, "harness_app has {privilege} on {table}");
        }
    }
    // The last helper keeps `run` linked for failures as the superuser.
    assert!(run(test.admin(), "SELECT 1").await.is_ok());
}

/// Retention plan D7: the autovacuum profile of every events and audit table in the approved
/// list. Storage options cannot be set on a partitioned parent, so the default partitions carry
/// them (the weekly and monthly partitions get theirs from the creation code, see `partitions.rs`).
#[tokio::test]
async fn events_and_audit_tables_carry_their_autovacuum_profile() {
    let test = TestDb::new().await.unwrap();
    let ledger = [
        "autovacuum_analyze_scale_factor=0.1",
        "autovacuum_vacuum_insert_scale_factor=0.05",
        "autovacuum_vacuum_scale_factor=0.02",
    ];
    let cases: [(&str, &[&str]); 7] = [
        // Existing (PF-28 and the initial migration): unchanged.
        (
            "events.consumer",
            &["autovacuum_vacuum_scale_factor=0.01", "fillfactor=70"],
        ),
        ("events.processed_event", &ledger),
        ("audit.processed_event", &ledger),
        (
            "events.outbox_default",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
                "fillfactor=80",
            ],
        ),
        (
            "audit.entry_default",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
                "fillfactor=90",
            ],
        ),
        (
            "audit.agent_call_default",
            &[
                "autovacuum_analyze_scale_factor=0.05",
                "autovacuum_vacuum_insert_scale_factor=0.05",
                "autovacuum_vacuum_scale_factor=0.02",
                "fillfactor=90",
            ],
        ),
        // A table outside the list keeps the server defaults.
        ("events.dead_letter", &[]),
    ];
    for (table, expected) in cases {
        let mut options: Vec<String> =
            query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
                .bind(table)
                .fetch_all(test.admin())
                .await
                .unwrap();
        options.sort();
        let mut expected: Vec<&str> = expected.to_vec();
        expected.sort_unstable();
        assert_eq!(options, expected, "{table}");
    }
}
