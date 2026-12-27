//! `retention::Rule` against a real server (retention plan D8, task 2). Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec};
use wrapt_db::retention::{BATCH, Bound, MAX_BATCHES, MAX_DAYS, RetentionError, Rule};
use wrapt_db::{Schema, Tx};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

const SCHEMA: Schema = Schema::new("fx_dbtest_ret");

const M1: &str = "SET lock_timeout = '5s';\n\
    CREATE TABLE fx_dbtest_ret.item (id bigserial PRIMARY KEY, created_at timestamptz, \
        resolved boolean NOT NULL DEFAULT false, seq bigint NOT NULL DEFAULT 0);\n\
    CREATE TABLE fx_dbtest_ret.part (id bigserial, created_at timestamptz NOT NULL, \
        PRIMARY KEY (id, created_at)) PARTITION BY RANGE (created_at);\n\
    CREATE TABLE fx_dbtest_ret.part_old PARTITION OF fx_dbtest_ret.part \
        FOR VALUES FROM ('2026-01-01') TO ('2026-06-01');\n\
    CREATE TABLE fx_dbtest_ret.part_new PARTITION OF fx_dbtest_ret.part \
        FOR VALUES FROM ('2026-06-01') TO ('2027-01-01');\n-- retention tests";

fn rule() -> Rule {
    Rule::new(SCHEMA, "item", "created_at")
}

async fn test_db() -> TestDb {
    let order = MigrationOrder::from_toml(
        "[[migrator]]\nschema = \"fx_dbtest_ret\"\ncrate = \"wrapt-fixture-dbtest-ret\"\npath = \"p/ret\"\n",
    )
    .unwrap();
    let plan = MigrationPlan::new(
        &order,
        [MigratorSpec::from_migrations(
            SCHEMA,
            "wrapt-fixture-dbtest-ret",
            &[(1, M1)],
        )],
    )
    .unwrap();
    TestDb::with_plan(&plan).await.unwrap()
}

fn cx() -> Ctx {
    user_ctx(manual_clock())
}

fn now() -> Timestamp {
    cx().now()
}

/// Inserts `n` rows dated `age` days before the fixed clock.
async fn insert(test: &TestDb, n: i32, age: i32, resolved: bool, seq: i64) {
    sqlx::query(
        "INSERT INTO fx_dbtest_ret.item (created_at, resolved, seq) \
         SELECT $5 - make_interval(days => $1) + make_interval(secs => g), $2, $3 \
         FROM generate_series(1, $4) g",
    )
    .bind(age)
    .bind(resolved)
    .bind(seq)
    .bind(n)
    .bind(now())
    .execute(test.admin())
    .await
    .unwrap();
}

async fn count(test: &TestDb) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM fx_dbtest_ret.item")
        .fetch_one(test.admin())
        .await
        .unwrap()
}

async fn delete_once(test: &TestDb, rule: &Rule, before: Timestamp, bound: Option<Bound>) -> u64 {
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx()).await.unwrap();
    let n = rule.delete_batch(&mut tx, before, bound).await.unwrap();
    tx.commit().await.unwrap();
    n
}

#[tokio::test]
async fn a_batch_deletes_at_most_the_batch_size() {
    let test = test_db().await;
    insert(&test, 12, 40, false, 0).await;
    let rule = rule().batch(5);
    let before = Rule::cutoff(now(), 30).unwrap().unwrap();
    assert_eq!(delete_once(&test, &rule, before, None).await, 5);
    assert_eq!(count(&test).await, 7);
    assert_eq!(delete_once(&test, &rule, before, None).await, 5);
    assert_eq!(delete_once(&test, &rule, before, None).await, 2);
    assert_eq!(delete_once(&test, &rule, before, None).await, 0);
}

#[tokio::test]
async fn the_default_batch_is_5000_and_the_oldest_rows_go_first() {
    assert_eq!(rule().batch_size(), BATCH);
    assert_eq!(BATCH, 5_000);
    let test = test_db().await;
    insert(&test, 1, 100, false, 1).await;
    insert(&test, 1, 50, false, 2).await;
    insert(&test, 1, 40, false, 3).await;
    let before = Rule::cutoff(now(), 30).unwrap().unwrap();
    assert_eq!(delete_once(&test, &rule().batch(2), before, None).await, 2);
    let left: Vec<i64> = sqlx::query_scalar("SELECT seq FROM fx_dbtest_ret.item")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert_eq!(left, vec![3]);
}

#[tokio::test]
async fn it_honours_the_timestamp_column_and_leaves_younger_and_undated_rows() {
    let test = test_db().await;
    insert(&test, 3, 31, false, 1).await; // older than 30 days: goes
    insert(&test, 4, 29, false, 2).await; // younger: stays
    sqlx::query("INSERT INTO fx_dbtest_ret.item (created_at, seq) VALUES (NULL, 9)")
        .execute(test.admin())
        .await
        .unwrap();
    let report = rule().purge(test.db(), &cx(), 30, None).await.unwrap();
    assert_eq!((report.deleted, report.batches, report.more), (3, 1, false));
    assert_eq!(count(&test).await, 5);
    let gone: i64 = sqlx::query_scalar("SELECT count(*) FROM fx_dbtest_ret.item WHERE seq = 1")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(gone, 0);
}

#[tokio::test]
async fn the_cutoff_is_exact_to_the_second() {
    let test = test_db().await;
    sqlx::query(
        "INSERT INTO fx_dbtest_ret.item (created_at, seq) VALUES \
         ($1 - interval '30 days' - interval '1 second', 1), \
         ($1 - interval '30 days', 2), \
         ($1 - interval '30 days' + interval '1 second', 3)",
    )
    .bind(now())
    .execute(test.admin())
    .await
    .unwrap();
    // Strictly older than now - 30 days goes; the boundary instant and younger stay.
    let report = rule().purge(test.db(), &cx(), 30, None).await.unwrap();
    assert_eq!(report.deleted, 1);
    let left: Vec<i64> = sqlx::query_scalar("SELECT seq FROM fx_dbtest_ret.item ORDER BY seq")
        .fetch_all(test.admin())
        .await
        .unwrap();
    assert_eq!(left, vec![2, 3]);
}

#[tokio::test]
async fn an_extra_predicate_keeps_the_rows_it_rejects() {
    let test = test_db().await;
    insert(&test, 3, 100, true, 1).await; // old and resolved: goes
    insert(&test, 4, 100, false, 2).await; // old but unresolved: stays
    insert(&test, 2, 1, true, 3).await; // resolved but young: stays
    let rule = rule().only_where("resolved");
    let report = rule.purge(test.db(), &cx(), 90, None).await.unwrap();
    assert_eq!(report.deleted, 3);
    assert_eq!(count(&test).await, 6);
    let bad: i64 = sqlx::query_scalar("SELECT count(*) FROM fx_dbtest_ret.item WHERE seq = 1")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(bad, 0);
}

#[tokio::test]
async fn a_bound_limits_the_purge_to_rows_past_it() {
    let test = test_db().await;
    insert(&test, 2, 100, false, 5).await; // below the bound: goes
    insert(&test, 3, 100, false, 50).await; // at or above the bound: stays (can still replay)
    let rule = rule().only_where("seq < $3");
    let report = rule
        .purge(test.db(), &cx(), 90, Some(Bound::Int(10)))
        .await
        .unwrap();
    assert_eq!(report.deleted, 2);
    assert_eq!(count(&test).await, 3);

    let by_time = rule_with_time_bound();
    let before = Rule::cutoff(now(), 90).unwrap().unwrap();
    let cut = Rule::cutoff(now(), 200).unwrap().unwrap();
    insert(&test, 1, 300, false, 1).await; // older than the bound: goes
    insert(&test, 1, 150, false, 1).await; // newer than the bound: stays
    let n = delete_once(&test, &by_time, before, Some(Bound::Timestamp(cut))).await;
    assert_eq!(n, 1);
}

fn rule_with_time_bound() -> Rule {
    rule().only_where("created_at < $3")
}

#[tokio::test]
async fn a_predicate_and_its_bound_must_agree() {
    let test = test_db().await;
    let err = rule()
        .only_where("seq < $3")
        .purge(test.db(), &cx(), 30, None)
        .await
        .unwrap_err();
    assert!(matches!(err, RetentionError::Rule(_)), "{err:?}");
    let err = rule()
        .purge(test.db(), &cx(), 30, Some(Bound::Int(1)))
        .await
        .unwrap_err();
    assert!(matches!(err, RetentionError::Rule(_)), "{err:?}");
}

#[tokio::test]
async fn zero_days_keeps_everything_without_a_query() {
    let test = test_db().await;
    insert(&test, 5, 4000, false, 0).await;
    let report = rule().purge(test.db(), &cx(), 0, None).await.unwrap();
    assert!(report.kept);
    assert_eq!((report.deleted, report.batches), (0, 0));
    assert_eq!(count(&test).await, 5);
    assert_eq!(Rule::cutoff(now(), 0).unwrap(), None);
}

#[tokio::test]
async fn a_horizon_beyond_a_century_is_refused() {
    let err = Rule::cutoff(now(), MAX_DAYS + 1).unwrap_err();
    assert!(matches!(err, RetentionError::Days(d) if d == MAX_DAYS + 1));
    assert!(Rule::cutoff(now(), MAX_DAYS).unwrap().is_some());
    let test = test_db().await;
    let err = rule()
        .purge(test.db(), &cx(), u32::MAX, None)
        .await
        .unwrap_err();
    assert!(matches!(err, RetentionError::Days(_)));
}

#[tokio::test]
async fn a_purge_runs_batches_until_done_and_reports_when_more_remain() {
    let test = test_db().await;
    insert(&test, 23, 40, false, 0).await;
    let report = rule()
        .batch(5)
        .purge(test.db(), &cx(), 30, None)
        .await
        .unwrap();
    assert_eq!(
        (report.deleted, report.batches, report.more),
        (23, 5, false)
    );
    assert_eq!(count(&test).await, 0);

    // One call stops at MAX_BATCHES and says more may be due.
    insert(&test, i32::try_from(MAX_BATCHES).unwrap() + 3, 40, false, 0).await;
    let report = rule()
        .batch(1)
        .purge(test.db(), &cx(), 30, None)
        .await
        .unwrap();
    assert_eq!(report.batches, MAX_BATCHES);
    assert_eq!(report.deleted, u64::from(MAX_BATCHES));
    assert!(report.more);
    assert_eq!(count(&test).await, 3);
}

#[tokio::test]
async fn rows_locked_by_another_transaction_are_skipped_not_waited_for() {
    let test = test_db().await;
    insert(&test, 3, 40, false, 0).await;
    let mut other = test.admin().begin().await.unwrap();
    sqlx::query("SELECT 1 FROM fx_dbtest_ret.item ORDER BY id LIMIT 1 FOR UPDATE")
        .execute(&mut *other)
        .await
        .unwrap();
    let report = rule().purge(test.db(), &cx(), 30, None).await.unwrap();
    assert_eq!(report.deleted, 2);
    other.rollback().await.unwrap();
    assert_eq!(count(&test).await, 1);
}

#[tokio::test]
async fn a_partitioned_table_is_purged_across_its_partitions() {
    let test = test_db().await;
    sqlx::query(
        "INSERT INTO fx_dbtest_ret.part (created_at) VALUES \
         ('2026-02-01'), ('2026-03-01'), ('2026-07-01'), ('2026-10-10')",
    )
    .execute(test.admin())
    .await
    .unwrap();
    let part = Rule::new(SCHEMA, "part", "created_at").batch(1);
    let report = part.purge(test.db(), &cx(), 30, None).await.unwrap();
    assert_eq!(report.deleted, 3);
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM fx_dbtest_ret.part")
        .fetch_one(test.admin())
        .await
        .unwrap();
    assert_eq!(left, 1);
}

#[test]
fn a_batch_above_the_ceiling_is_rejected() {
    assert_eq!(rule().batch(BATCH).batch_size(), BATCH);
    assert_eq!(rule().batch(1).batch_size(), 1);
    assert!(std::panic::catch_unwind(|| rule().batch(BATCH + 1)).is_err());
    assert!(std::panic::catch_unwind(|| rule().batch(0)).is_err());
}

#[test]
fn a_bad_table_or_column_name_is_rejected_before_any_sql() {
    for (table, column) in [
        ("item; drop table x", "created_at"),
        ("item", "Created"),
        ("", "c"),
        ("a.b", "c"),
    ] {
        let result = std::panic::catch_unwind(|| Rule::new(SCHEMA, table, column));
        assert!(result.is_err(), "{table}.{column}");
    }
}

#[test]
fn the_statement_is_one_bounded_skip_locked_delete() {
    let sql = rule().only_where("resolved").delete_sql();
    assert!(sql.contains("LIMIT $2 FOR UPDATE SKIP LOCKED"), "{sql}");
    assert!(sql.contains("created_at < $1 AND (resolved)"), "{sql}");
    assert!(sql.contains("ORDER BY created_at"), "{sql}");
}
