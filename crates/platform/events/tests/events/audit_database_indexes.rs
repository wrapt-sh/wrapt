//! The outbox causation index (database audit P18, 2026-12-01): `causation::chain` reads
//! `WHERE causation_id = $1` and the outbox is partitioned by week, so the index is built per
//! partition: by the migrations for the default partition, by `CREATE TABLE ... PARTITION OF` for
//! new weeks and by the `events.partitions` job for weekly partitions that already existed.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use sqlx::{AssertSqlSafe, PgPool};
use support::{as_migrator, outbox_row};
use uuid::Uuid;
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec, run_all};
use wrapt_events::maintenance::{PartitionsConfig, maintain};
use wrapt_events::partitions::weekly_outbox;
use wrapt_testkit::explain::{assert_plan_uses_index, explain_with};
use wrapt_testkit::{TestDb, workspace_root};

/// The no-transaction migration: the default partition's index.
const M1: i64 = 20_261_201_110_000;
/// The transactional migration: the parent index (ONLY) and the attach.
const M2: i64 = 20_261_201_110_100;
/// The autovacuum profiles (retention plan D7), applied after the two above.
const M3: i64 = 20_261_203_120_000;
/// The resolved dead-letter index (retention plan D1), a plain index on `events.dead_letter`.
const M4: i64 = 20_261_203_131_000;

const EFFECTS_SQL: &str = "SELECT id, type AS event_type, occurred_at, subject_ref, actor \
     FROM events.outbox WHERE causation_id = $1 \
     ORDER BY feed_seq ASC NULLS LAST, occurred_at, id LIMIT 50";

fn date(s: &str) -> wrapt_core::time::Date {
    s.parse().unwrap()
}

/// The workspace plan with the `events` migrations cut after `last` (inclusive), or the whole plan
/// when `last` is `None`.
async fn plan(last: Option<i64>) -> MigrationPlan {
    let order = MigrationOrder::declared().unwrap();
    let root = workspace_root();
    let mut specs = Vec::new();
    for entry in order.entries() {
        let dir = root.join(&entry.path).join(&entry.migrations);
        let spec = MigratorSpec::from_dir(entry.schema.clone(), &entry.crate_name, &dir)
            .await
            .unwrap();
        let cut = match last {
            Some(last) if entry.schema.name() == "events" => {
                let kept: Vec<(i64, String)> = spec
                    .migrator()
                    .iter()
                    .filter(|m| m.version <= last)
                    .map(|m| (m.version, m.sql.as_str().to_owned()))
                    .collect();
                let kept: Vec<(i64, &str)> = kept.iter().map(|(v, s)| (*v, s.as_str())).collect();
                MigratorSpec::from_migrations(entry.schema.clone(), &entry.crate_name, &kept)
            }
            _ => spec,
        };
        specs.push(cut);
    }
    MigrationPlan::new(&order, specs).unwrap()
}

/// Whether `partition` (qualified) has a valid index on `causation_id` attached to the parent's.
async fn indexed(pool: &PgPool, partition: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_index i \
           JOIN pg_class ic ON ic.oid = i.indexrelid \
           JOIN pg_inherits h ON h.inhrelid = ic.oid \
           WHERE i.indrelid = $1::text::regclass AND i.indisvalid \
             AND ic.relname LIKE '%causation_id_idx' \
             AND h.inhparent = 'events.outbox_causation_id_idx'::regclass)",
    )
    .bind(partition)
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn parent_valid(pool: &PgPool) -> bool {
    sqlx::query_scalar(
        "SELECT indisvalid FROM pg_index WHERE indexrelid = 'events.outbox_causation_id_idx'::regclass",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

async fn invalid_indexes(pool: &PgPool) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid \
         JOIN pg_namespace n ON n.oid = c.relnamespace \
         WHERE n.nspname = 'events' AND NOT i.indisvalid ORDER BY 1",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

#[tokio::test]
async fn the_effects_query_uses_a_causation_index_on_the_default_partition() {
    let test = TestDb::new().await.unwrap();
    let mut tx = test.admin().begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let plan = explain_with(&mut tx, EFFECTS_SQL, |q| q.bind(Uuid::from_u128(0x77))).await;
    assert_plan_uses_index(&plan, "outbox_default_causation_id_idx");
    assert!(parent_valid(test.admin()).await);
    test.close().await.unwrap();
}

#[tokio::test]
async fn a_weekly_partition_created_after_the_migrations_has_its_index_without_the_job() {
    let test = TestDb::new().await.unwrap();
    let ddl = weekly_outbox(date("2026-11-02")).unwrap();
    as_migrator(test.admin(), &[&ddl.sql]).await;
    assert!(indexed(test.admin(), &ddl.name).await);
    assert!(parent_valid(test.admin()).await);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_job_indexes_a_partition_that_predates_the_migrations_and_validates_the_parent() {
    // The schema before this change: no migration of it applied.
    let before = plan(Some(M1 - 1)).await;
    let test = TestDb::with_plan(&before).await.unwrap();
    let ddl = weekly_outbox(date("2026-11-02")).unwrap();
    as_migrator(test.admin(), &[&ddl.sql]).await;
    let mut conn = test.connect_admin().await.unwrap();
    let report = run_all(&mut conn, &plan(None).await).await.unwrap();
    let applied: Vec<i64> = report
        .migrators
        .iter()
        .filter(|m| m.schema == "events")
        .flat_map(|m| m.applied.clone())
        .collect();
    assert_eq!(applied, [M1, M2, M3, M4]);
    // Expand-only: the old partition has no index and the parent index waits for it.
    assert!(!indexed(test.admin(), &ddl.name).await);
    assert!(!parent_valid(test.admin()).await);

    let first = maintain(
        test.admin(),
        &PartitionsConfig::default(),
        date("2026-11-02"),
    )
    .await
    .unwrap();
    assert_eq!(first.indexed, std::slice::from_ref(&ddl.name));
    assert!(indexed(test.admin(), &ddl.name).await);
    assert!(parent_valid(test.admin()).await);
    assert_eq!(invalid_indexes(test.admin()).await, Vec::<String>::new());

    let second = maintain(
        test.admin(),
        &PartitionsConfig::default(),
        date("2026-11-02"),
    )
    .await
    .unwrap();
    assert!(second.indexed.is_empty(), "{:?}", second.indexed);
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_job_replaces_an_invalid_leftover_of_an_interrupted_run() {
    let before = plan(Some(M1 - 1)).await;
    let test = TestDb::with_plan(&before).await.unwrap();
    let ddl = weekly_outbox(date("2026-11-02")).unwrap();
    as_migrator(test.admin(), &[&ddl.sql]).await;
    let mut conn = test.connect_admin().await.unwrap();
    run_all(&mut conn, &plan(None).await).await.unwrap();

    // A failed `CREATE INDEX CONCURRENTLY` leaves an invalid index under the job's name: two rows
    // with the same cause break a unique build.
    let cause = Uuid::from_u128(0xCA);
    for (n, id) in [
        "00000000-0000-0000-0000-0000000000a1",
        "00000000-0000-0000-0000-0000000000a2",
    ]
    .into_iter()
    .enumerate()
    {
        let insert = outbox_row(id, &format!("2026-11-03 00:00:0{n}+00"));
        sqlx::query(AssertSqlSafe(insert))
            .execute(test.admin())
            .await
            .unwrap();
    }
    sqlx::query("UPDATE events.outbox SET causation_id = $1")
        .bind(cause)
        .execute(test.admin())
        .await
        .unwrap();
    let leftover = sqlx::raw_sql(
        "CREATE UNIQUE INDEX CONCURRENTLY outbox_p20261102_causation_id_idx \
         ON events.outbox_p20261102 (causation_id) WHERE causation_id IS NOT NULL",
    )
    .execute(test.admin())
    .await;
    assert!(leftover.is_err());
    // The parent index is invalid too: the weekly partition has no valid index attached yet.
    assert_eq!(
        invalid_indexes(test.admin()).await,
        [
            "outbox_causation_id_idx",
            "outbox_p20261102_causation_id_idx"
        ]
    );

    let report = maintain(
        test.admin(),
        &PartitionsConfig::default(),
        date("2026-11-02"),
    )
    .await
    .unwrap();
    assert_eq!(report.indexed, std::slice::from_ref(&ddl.name));
    assert!(indexed(test.admin(), &ddl.name).await);
    assert!(parent_valid(test.admin()).await);
    assert_eq!(invalid_indexes(test.admin()).await, Vec::<String>::new());
    let unique: bool = sqlx::query_scalar(
        "SELECT indisunique FROM pg_index WHERE indexrelid = 'events.outbox_p20261102_causation_id_idx'::regclass",
    )
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert!(!unique, "the leftover was replaced by the job's index");
    test.close().await.unwrap();
}

#[tokio::test]
async fn the_migrator_resumes_after_a_stop_following_the_first_migration() {
    // Stopped after migration 1: only the default partition's index exists, no parent index.
    let stopped = plan(Some(M1)).await;
    let test = TestDb::with_plan(&stopped).await.unwrap();
    assert!(invalid_indexes(test.admin()).await.is_empty());
    let parent_exists: bool =
        sqlx::query_scalar("SELECT to_regclass('events.outbox_causation_id_idx') IS NOT NULL")
            .fetch_one(test.admin())
            .await
            .unwrap();
    assert!(!parent_exists);

    let mut conn = test.connect_admin().await.unwrap();
    let report = run_all(&mut conn, &plan(None).await).await.unwrap();
    let applied: Vec<i64> = report
        .migrators
        .iter()
        .filter(|m| m.schema == "events")
        .flat_map(|m| m.applied.clone())
        .collect();
    assert_eq!(applied, [M2, M3, M4]);
    assert!(invalid_indexes(test.admin()).await.is_empty());
    assert!(parent_valid(test.admin()).await);
    test.close().await.unwrap();
}
