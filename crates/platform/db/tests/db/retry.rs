//! `retry_tx` against a real server (plan T1). Needs `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use sqlx::{AssertSqlSafe, query, query_scalar, raw_sql};
use tokio::sync::Barrier;
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec};
use wrapt_db::{DbError, RetryPolicy, Schema, Tx, TxOptions, retry_tx, retry_tx_with};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

const SCHEMA: Schema = Schema::new("fx_dbtest_retry");

const M1: &str = "SET lock_timeout = '5s';\n\
    CREATE TABLE fx_dbtest_retry.item (id int PRIMARY KEY, grp int NOT NULL DEFAULT 0, label text);\n\
    CREATE SEQUENCE fx_dbtest_retry.commit_failures;\n\
    CREATE FUNCTION fx_dbtest_retry.fail_commit() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $f$\n\
    BEGIN\n\
      IF NEW.label = 'commit-fails' AND nextval('fx_dbtest_retry.commit_failures') <= 2 THEN\n\
        RAISE EXCEPTION 'serialization failure at commit' USING ERRCODE = '40001';\n\
      END IF;\n\
      RETURN NULL;\n\
    END $f$;\n\
    CREATE CONSTRAINT TRIGGER item_fail_commit AFTER INSERT ON fx_dbtest_retry.item\n\
      DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION fx_dbtest_retry.fail_commit();\n\
    -- retry tests";

async fn test_db() -> TestDb {
    let order = MigrationOrder::from_toml(
        "[[migrator]]\nschema = \"fx_dbtest_retry\"\ncrate = \"wrapt-fixture-dbtest-retry\"\npath = \"p/retry\"\n",
    )
    .unwrap();
    let plan = MigrationPlan::new(
        &order,
        [MigratorSpec::from_migrations(
            SCHEMA,
            "wrapt-fixture-dbtest-retry",
            &[(1, M1)],
        )],
    )
    .unwrap();
    TestDb::with_plan(&plan).await.unwrap()
}

fn fast() -> RetryPolicy {
    RetryPolicy {
        max_attempts: 5,
        initial: Duration::from_millis(1),
        max: Duration::from_millis(5),
    }
}

async fn raise(tx: &mut Tx, code: &str) -> Result<(), DbError> {
    let sql = format!("DO $$ BEGIN RAISE EXCEPTION 'injected' USING ERRCODE = '{code}'; END $$");
    raw_sql(AssertSqlSafe(sql)).execute(&mut **tx).await?;
    Ok(())
}

async fn items(test: &TestDb) -> i64 {
    query_scalar("SELECT count(*) FROM fx_dbtest_retry.item")
        .fetch_one(test.admin())
        .await
        .unwrap()
}

async fn injected_conflict_is_retried(code: &'static str) {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let calls = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&calls);
    let out: Result<u32, DbError> = retry_tx(test.db(), SCHEMA, &cx, &fast(), move |tx| {
        let seen = Arc::clone(&seen);
        Box::pin(async move {
            let n = seen.fetch_add(1, Ordering::SeqCst) + 1;
            if n <= 2 {
                raise(tx, code).await?;
            }
            query("INSERT INTO fx_dbtest_retry.item (id) VALUES (1)")
                .execute(&mut **tx)
                .await?;
            Ok(n)
        })
    })
    .await;
    assert_eq!(out.unwrap(), 3);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(items(&test).await, 1);
}

#[tokio::test]
async fn a_serialization_failure_is_retried_and_the_row_is_written_once() {
    injected_conflict_is_retried("40001").await;
}

#[tokio::test]
async fn a_deadlock_error_is_retried_and_the_row_is_written_once() {
    injected_conflict_is_retried("40P01").await;
}

#[tokio::test]
async fn a_conflict_that_never_clears_stops_after_max_attempts_with_that_error() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let calls = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&calls);
    let policy = RetryPolicy {
        max_attempts: 4,
        ..fast()
    };
    let out: Result<(), DbError> = retry_tx(test.db(), SCHEMA, &cx, &policy, move |tx| {
        let seen = Arc::clone(&seen);
        Box::pin(async move {
            seen.fetch_add(1, Ordering::SeqCst);
            raise(tx, "40001").await
        })
    })
    .await;
    let err = out.unwrap_err();
    assert_eq!(err.sqlstate(), Some("40001"));
    assert_eq!(calls.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn other_errors_are_returned_after_one_call() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    // 23505 from a real unique violation, 42501 and 23514 injected.
    query("INSERT INTO fx_dbtest_retry.item (id) VALUES (7)")
        .execute(test.admin())
        .await
        .unwrap();
    for code in ["23505", "42501", "23514"] {
        let calls = Arc::new(AtomicU32::new(0));
        let seen = Arc::clone(&calls);
        let out: Result<(), DbError> = retry_tx(test.db(), SCHEMA, &cx, &fast(), move |tx| {
            let seen = Arc::clone(&seen);
            Box::pin(async move {
                seen.fetch_add(1, Ordering::SeqCst);
                if code == "23505" {
                    query("INSERT INTO fx_dbtest_retry.item (id) VALUES (7)")
                        .execute(&mut **tx)
                        .await?;
                    Ok(())
                } else {
                    raise(tx, code).await
                }
            })
        })
        .await;
        let err = out.unwrap_err();
        assert_eq!(err.sqlstate(), Some(code));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "{code}");
    }
}

#[tokio::test]
async fn a_real_deadlock_ends_with_both_transactions_committed() {
    let test = test_db().await;
    let admin = test.admin();
    query("INSERT INTO fx_dbtest_retry.item (id) VALUES (1), (2)")
        .execute(admin)
        .await
        .unwrap();
    // Make the detector quick; the setting applies to connections opened afterwards.
    let db_name = test.name().to_owned();
    raw_sql(AssertSqlSafe(format!(
        "ALTER DATABASE \"{db_name}\" SET deadlock_timeout = '50ms'"
    )))
    .execute(admin)
    .await
    .unwrap();
    let barrier = Arc::new(Barrier::new(2));
    let total_calls = Arc::new(AtomicU32::new(0));
    let mut tasks = Vec::new();
    for (first, second) in [(1_i32, 2_i32), (2, 1)] {
        let db = test.db().clone();
        let barrier = Arc::clone(&barrier);
        let total_calls = Arc::clone(&total_calls);
        tasks.push(tokio::spawn(async move {
            let cx = user_ctx(manual_clock());
            let first_run = Arc::new(AtomicU32::new(0));
            retry_tx(&db, SCHEMA, &cx, &fast(), move |tx| {
                let barrier = Arc::clone(&barrier);
                let total_calls = Arc::clone(&total_calls);
                let first_run = Arc::clone(&first_run);
                Box::pin(async move {
                    total_calls.fetch_add(1, Ordering::SeqCst);
                    query("UPDATE fx_dbtest_retry.item SET grp = grp + 1 WHERE id = $1")
                        .bind(first)
                        .execute(&mut **tx)
                        .await?;
                    if first_run.fetch_add(1, Ordering::SeqCst) == 0 {
                        barrier.wait().await;
                    }
                    query("UPDATE fx_dbtest_retry.item SET grp = grp + 1 WHERE id = $1")
                        .bind(second)
                        .execute(&mut **tx)
                        .await?;
                    Ok::<(), DbError>(())
                })
            })
            .await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert!(total_calls.load(Ordering::SeqCst) >= 3, "one side retried");
    let sum: i64 = query_scalar("SELECT sum(grp)::bigint FROM fx_dbtest_retry.item")
        .fetch_one(admin)
        .await
        .unwrap();
    assert_eq!(sum, 4, "both transactions committed both updates");
}

#[tokio::test]
async fn a_real_serialization_failure_ends_with_both_transactions_committed() {
    let test = test_db().await;
    let barrier = Arc::new(Barrier::new(2));
    let total_calls = Arc::new(AtomicU32::new(0));
    let mut tasks = Vec::new();
    // Write skew: each transaction reads the other's group and inserts into its own.
    for (read_grp, write_id, write_grp) in [(2_i32, 10_i32, 1_i32), (1, 20, 2)] {
        let db = test.db().clone();
        let barrier = Arc::clone(&barrier);
        let total_calls = Arc::clone(&total_calls);
        tasks.push(tokio::spawn(async move {
            let cx = user_ctx(manual_clock());
            let first_run = Arc::new(AtomicU32::new(0));
            retry_tx(&db, SCHEMA, &cx, &fast(), move |tx| {
                let barrier = Arc::clone(&barrier);
                let total_calls = Arc::clone(&total_calls);
                let first_run = Arc::clone(&first_run);
                Box::pin(async move {
                    total_calls.fetch_add(1, Ordering::SeqCst);
                    raw_sql("SET TRANSACTION ISOLATION LEVEL SERIALIZABLE")
                        .execute(&mut **tx)
                        .await?;
                    let _seen: i64 =
                        query_scalar("SELECT count(*) FROM fx_dbtest_retry.item WHERE grp = $1")
                            .bind(read_grp)
                            .fetch_one(&mut **tx)
                            .await?;
                    if first_run.fetch_add(1, Ordering::SeqCst) == 0 {
                        barrier.wait().await;
                    }
                    query("INSERT INTO fx_dbtest_retry.item (id, grp) VALUES ($1, $2)")
                        .bind(write_id)
                        .bind(write_grp)
                        .execute(&mut **tx)
                        .await?;
                    Ok::<(), DbError>(())
                })
            })
            .await
        }));
    }
    for task in tasks {
        task.await.unwrap().unwrap();
    }
    assert!(total_calls.load(Ordering::SeqCst) >= 3, "one side retried");
    assert_eq!(items(&test).await, 2);
}

#[tokio::test]
async fn a_transient_failure_at_commit_is_retried() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let calls = Arc::new(AtomicU32::new(0));
    let seen = Arc::clone(&calls);
    let out: Result<(), DbError> = retry_tx_with(
        test.db(),
        SCHEMA,
        &cx,
        TxOptions::default(),
        &fast(),
        move |tx| {
            let seen = Arc::clone(&seen);
            Box::pin(async move {
                seen.fetch_add(1, Ordering::SeqCst);
                // The deferred constraint trigger raises 40001 when the transaction commits,
                // for the first two commits.
                query("INSERT INTO fx_dbtest_retry.item (id, label) VALUES (5, 'commit-fails')")
                    .execute(&mut **tx)
                    .await?;
                Ok(())
            })
        },
    )
    .await;
    out.unwrap();
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert_eq!(items(&test).await, 1);
}
