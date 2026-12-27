//! The partition DDL of `wrapt_events::partitions`, run as `harness_migrator` (plan D3).
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{AssertSqlSafe, query_scalar};
use support::{E1, E2, as_migrator, audit_row, ok, outbox_row};
use wrapt_core::time::Date;
use wrapt_events::partitions::{monthly_audit, weekly_outbox};
use wrapt_testkit::TestDb;

async fn partition_of(test: &TestDb, table: &str, id: &str) -> String {
    query_scalar(AssertSqlSafe(format!(
        "SELECT tableoid::regclass::text FROM {table} WHERE id = '{id}'"
    )))
    .fetch_one(test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_weekly_outbox_partition_receives_its_range_and_the_default_keeps_the_rest() {
    let test = TestDb::new().await.unwrap();
    // 2030-01-07 is a Monday.
    let ddl = weekly_outbox("2030-01-07".parse::<Date>().unwrap()).unwrap();
    as_migrator(test.admin(), &[&ddl.sql]).await;

    ok(test.admin(), &outbox_row(E1, "2030-01-09 12:00:00+00")).await;
    ok(test.admin(), &outbox_row(E2, "2030-01-14 00:00:00+00")).await;
    ok(
        test.admin(),
        &outbox_row(
            "00000000-0000-7000-8000-000000000003",
            "2030-01-06 23:59:59+00",
        ),
    )
    .await;
    assert_eq!(partition_of(&test, "events.outbox", E1).await, ddl.name);
    // The upper bound is exclusive.
    assert_eq!(
        partition_of(&test, "events.outbox", E2).await,
        "events.outbox_default"
    );
    assert_eq!(
        partition_of(
            &test,
            "events.outbox",
            "00000000-0000-7000-8000-000000000003"
        )
        .await,
        "events.outbox_default"
    );
    // A row in the current week stays in the default.
    ok(
        test.admin(),
        &outbox_row("00000000-0000-7000-8000-000000000004", "now"),
    )
    .await;
    assert_eq!(
        partition_of(
            &test,
            "events.outbox",
            "00000000-0000-7000-8000-000000000004"
        )
        .await,
        "events.outbox_default"
    );
}

#[tokio::test]
async fn monthly_audit_partitions_receive_their_range() {
    let test = TestDb::new().await.unwrap();
    let ddl = monthly_audit("2030-02-01".parse::<Date>().unwrap()).unwrap();
    let statements: Vec<&str> = ddl.iter().map(|p| p.sql.as_str()).collect();
    as_migrator(test.admin(), &statements).await;

    for (table, partition) in [
        ("audit.entry", &ddl[0].name),
        ("audit.agent_call", &ddl[1].name),
    ] {
        ok(
            test.admin(),
            &audit_row(table, E1, "2030-02-15 09:00:00+00"),
        )
        .await;
        ok(
            test.admin(),
            &audit_row(table, E2, "2030-03-01 00:00:00+00"),
        )
        .await;
        assert_eq!(&partition_of(&test, table, E1).await, partition);
        assert_eq!(
            partition_of(&test, table, E2).await,
            format!("{table}_default")
        );
    }
}

#[tokio::test]
async fn the_partition_ddl_is_not_allowed_for_the_audit_role() {
    let test = TestDb::new().await.unwrap();
    let ddl = weekly_outbox("2030-01-07".parse::<Date>().unwrap()).unwrap();
    // Only the migrator owns the tables; a module or the events role cannot create partitions.
    support::role_denied(&test, &wrapt_events::SCHEMA, &ddl.sql).await;
}

const OUTBOX_PARTITION_OPTIONS: [&str; 4] = [
    "autovacuum_analyze_scale_factor=0.05",
    "autovacuum_vacuum_insert_scale_factor=0.05",
    "autovacuum_vacuum_scale_factor=0.02",
    "fillfactor=80",
];
const AUDIT_PARTITION_OPTIONS: [&str; 4] = [
    "autovacuum_analyze_scale_factor=0.05",
    "autovacuum_vacuum_insert_scale_factor=0.05",
    "autovacuum_vacuum_scale_factor=0.02",
    "fillfactor=90",
];

/// The sorted storage options of a table.
async fn reloptions(test: &TestDb, table: &str) -> Vec<String> {
    let mut options: Vec<String> =
        query_scalar("SELECT unnest(reloptions) FROM pg_class WHERE oid = $1::regclass")
            .bind(table)
            .fetch_all(test.admin())
            .await
            .unwrap();
    options.sort();
    options
}

/// Retention plan D7: the partition DDL carries the autovacuum profile, since a partitioned
/// parent cannot.
#[tokio::test]
async fn new_outbox_and_audit_partitions_carry_the_autovacuum_profile() {
    let test = TestDb::new().await.unwrap();
    let weekly = weekly_outbox("2030-01-07".parse::<Date>().unwrap()).unwrap();
    let monthly = monthly_audit("2030-02-01".parse::<Date>().unwrap()).unwrap();
    let mut statements: Vec<&str> = vec![weekly.sql.as_str()];
    statements.extend(monthly.iter().map(|p| p.sql.as_str()));
    as_migrator(test.admin(), &statements).await;

    assert_eq!(
        reloptions(&test, &weekly.name).await,
        OUTBOX_PARTITION_OPTIONS
    );
    for p in &monthly {
        assert_eq!(
            reloptions(&test, &p.name).await,
            AUDIT_PARTITION_OPTIONS,
            "{}",
            p.name
        );
    }
}

/// The same through the maintenance job's entry point, which creates the partitions in production.
#[tokio::test]
async fn partitions_created_by_the_maintenance_job_carry_the_autovacuum_profile() {
    let test = TestDb::new().await.unwrap();
    let report = wrapt_events::maintenance::maintain(
        test.admin(),
        &wrapt_events::maintenance::PartitionsConfig::default(),
        "2030-01-09".parse::<Date>().unwrap(),
    )
    .await
    .unwrap();
    assert!(!report.created.is_empty(), "{report:?}");
    let created: Vec<String> = query_scalar(
        "SELECT c.oid::regclass::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid \
         WHERE i.inhparent = ANY(ARRAY['events.outbox'::regclass, 'audit.entry'::regclass, \
           'audit.agent_call'::regclass]) AND c.relname !~ '_default$' ORDER BY 1",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(created.len() >= 7, "{created:?}");
    for name in created {
        let expected = if name.starts_with("events.") {
            OUTBOX_PARTITION_OPTIONS
        } else {
            AUDIT_PARTITION_OPTIONS
        };
        assert_eq!(reloptions(&test, &name).await, expected, "{name}");
    }
}

/// Partitions an older version of the job created bare get the options from the job's tuning step
/// (a migration cannot loop over partitions), and partitions that already have options are left
/// alone.
#[tokio::test]
async fn the_maintenance_job_tunes_partitions_that_were_created_bare() {
    let test = TestDb::new().await.unwrap();
    as_migrator(
        test.admin(),
        &[
            "CREATE TABLE events.outbox_p20300107 PARTITION OF events.outbox \
             FOR VALUES FROM ('2030-01-07 00:00:00+00') TO ('2030-01-14 00:00:00+00')",
            "CREATE TABLE audit.entry_p203001 PARTITION OF audit.entry \
             FOR VALUES FROM ('2030-01-01 00:00:00+00') TO ('2030-02-01 00:00:00+00')",
            "CREATE TABLE audit.agent_call_p203001 PARTITION OF audit.agent_call \
             FOR VALUES FROM ('2030-01-01 00:00:00+00') TO ('2030-02-01 00:00:00+00')",
            "CREATE TABLE audit.entry_p203002 PARTITION OF audit.entry \
             FOR VALUES FROM ('2030-02-01 00:00:00+00') TO ('2030-03-01 00:00:00+00') \
             WITH (fillfactor = 95)",
        ],
    )
    .await;
    let bare = [
        "events.outbox_p20300107",
        "audit.entry_p203001",
        "audit.agent_call_p203001",
    ];
    for table in bare {
        assert!(reloptions(&test, table).await.is_empty(), "{table}");
    }
    let report = wrapt_events::maintenance::maintain(
        test.admin(),
        &wrapt_events::maintenance::PartitionsConfig::default(),
        "2030-01-09".parse::<Date>().unwrap(),
    )
    .await
    .unwrap();
    for table in bare {
        assert!(
            report.tuned.iter().any(|t| t == table),
            "{table}: {report:?}"
        );
    }
    assert_eq!(
        reloptions(&test, "events.outbox_p20300107").await,
        OUTBOX_PARTITION_OPTIONS
    );
    for table in ["audit.entry_p203001", "audit.agent_call_p203001"] {
        assert_eq!(
            reloptions(&test, table).await,
            AUDIT_PARTITION_OPTIONS,
            "{table}"
        );
    }
    // Options set by hand are kept, and a second run tunes nothing.
    assert_eq!(
        reloptions(&test, "audit.entry_p203002").await,
        ["fillfactor=95"]
    );
    let again = wrapt_events::maintenance::maintain(
        test.admin(),
        &wrapt_events::maintenance::PartitionsConfig::default(),
        "2030-01-09".parse::<Date>().unwrap(),
    )
    .await
    .unwrap();
    assert!(again.tuned.is_empty(), "{again:?}");
}
