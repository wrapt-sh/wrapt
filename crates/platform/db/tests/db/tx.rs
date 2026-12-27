//! `Tx` and `DbError` against a real server (plan T10). Needs `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::print_stderr)]

use std::time::Duration;

use sqlx::{AssertSqlSafe, Row, query, query_scalar, raw_sql};
use uuid::Uuid;
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec};
use wrapt_db::{Db, DbError, Schema, Tx, TxOptions, Unavailable};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

const A: Schema = Schema::new("fx_dbtest_a");
const B: Schema = Schema::new("fx_dbtest_b");

const A1: &str = "SET lock_timeout = '5s';\n\
    CREATE TABLE fx_dbtest_a.item (id int PRIMARY KEY, label text UNIQUE);";
const B1: &str = "SET lock_timeout = '5s';\nCREATE TABLE fx_dbtest_b.thing (id int PRIMARY KEY);";

/// The plan of schemas `fx_dbtest_a` and `fx_dbtest_b`; the marker keeps the template of this
/// test file apart from other files' (the content decides the template name).
fn plan() -> MigrationPlan {
    let order = MigrationOrder::from_toml(
        "[[migrator]]\nschema = \"fx_dbtest_a\"\ncrate = \"wrapt-fixture-dbtest-a\"\npath = \"p/a\"\n\
         [[migrator]]\nschema = \"fx_dbtest_b\"\ncrate = \"wrapt-fixture-dbtest-b\"\npath = \"p/b\"\n",
    )
    .unwrap();
    let a = format!("{A1}\n-- tx tests");
    let b = format!("{B1}\n-- tx tests");
    MigrationPlan::new(
        &order,
        [
            MigratorSpec::from_migrations(A, "wrapt-fixture-dbtest-a", &[(1, &a)]),
            MigratorSpec::from_migrations(B, "wrapt-fixture-dbtest-b", &[(1, &b)]),
        ],
    )
    .unwrap()
}

async fn test_db() -> TestDb {
    TestDb::with_plan(&plan()).await.unwrap()
}

async fn count_items(db: &TestDb) -> i64 {
    query_scalar("SELECT count(*) FROM fx_dbtest_a.item")
        .fetch_one(db.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_transaction_runs_as_the_schema_role_with_the_default_timeout() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let mut tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    let (user, timeout): (String, String) =
        sqlx::query_as("SELECT current_user::text, current_setting('statement_timeout')")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    assert_eq!(user, "harness_fx_dbtest_a");
    assert_eq!(timeout, "5s");
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn the_accessors_return_what_was_given() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    assert_eq!(tx.schema(), &A);
    assert_eq!(tx.actor(), Some(cx.actor()));
    assert_eq!(tx.correlation_id(), Some(cx.correlation_id()));
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn options_override_the_statement_timeout_of_one_transaction() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let opts = TxOptions {
        statement_timeout: Some(Duration::from_millis(100)),
    };
    let mut tx = Tx::begin_with(test.db(), A, &cx, opts).await.unwrap();
    let shown: String = query_scalar("SELECT current_setting('statement_timeout')")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(shown, "100ms");
    let err = DbError::from(
        query("SELECT pg_sleep(1)")
            .execute(&mut *tx)
            .await
            .unwrap_err(),
    );
    assert!(matches!(
        err,
        DbError::Unavailable {
            reason: Unavailable::StatementTimeout,
            ..
        }
    ));
    assert_eq!(err.error_code(), ErrorCode::ServiceUnavailable);
}

#[tokio::test]
async fn the_db_default_can_be_changed_with_a_cheap_copy() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let slow = test.db().with_statement_timeout(Duration::from_secs(60));
    let mut tx = Tx::begin(&slow, A, &cx).await.unwrap();
    let shown: String = query_scalar("SELECT current_setting('statement_timeout')")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_eq!(shown, "1min");
}

#[tokio::test]
async fn dropping_without_commit_discards_and_commit_keeps() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());

    let mut tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    query("INSERT INTO fx_dbtest_a.item (id, label) VALUES (1, 'one')")
        .execute(&mut *tx)
        .await
        .unwrap();
    drop(tx);
    assert_eq!(count_items(&test).await, 0, "dropped without commit");

    let mut tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    query("INSERT INTO fx_dbtest_a.item (id, label) VALUES (1, 'one')")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(count_items(&test).await, 1, "committed");

    let mut tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    query("INSERT INTO fx_dbtest_a.item (id, label) VALUES (2, 'two')")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(count_items(&test).await, 1, "rolled back");
}

#[tokio::test]
async fn another_schema_is_permission_denied_and_internal() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let mut tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    let err = DbError::from(
        query("SELECT * FROM fx_dbtest_b.thing")
            .fetch_all(&mut *tx)
            .await
            .unwrap_err(),
    );
    assert!(matches!(err, DbError::PermissionDenied { .. }), "{err:?}");
    assert_eq!(err.error_code(), ErrorCode::Internal);
    assert!(err.to_string().contains("42501"));
}

#[tokio::test]
async fn the_app_pool_cannot_read_a_schema_outside_a_transaction() {
    let test = test_db().await;
    for table in ["fx_dbtest_a.item", "fx_dbtest_b.thing"] {
        let err = DbError::from(
            query(AssertSqlSafe(format!("SELECT * FROM {table}")))
                .fetch_all(test.db().pool())
                .await
                .unwrap_err(),
        );
        assert!(
            matches!(err, DbError::PermissionDenied { .. }),
            "{table}: {err:?}"
        );
    }
}

#[tokio::test]
async fn a_unique_violation_is_a_conflict_that_names_the_constraint_but_not_the_row() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let mut tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    query("INSERT INTO fx_dbtest_a.item (id, label) VALUES (1, 'secret-row-value')")
        .execute(&mut *tx)
        .await
        .unwrap();
    let err = DbError::from(
        query("INSERT INTO fx_dbtest_a.item (id, label) VALUES (2, 'secret-row-value')")
            .execute(&mut *tx)
            .await
            .unwrap_err(),
    );
    match &err {
        DbError::Conflict { constraint, .. } => {
            assert_eq!(constraint.as_deref(), Some("item_label_key"));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(err.error_code(), ErrorCode::Conflict);
    let shown = err.to_string();
    assert!(shown.contains("item_label_key"), "{shown}");
    assert!(!shown.contains("secret-row-value"), "{shown}");
}

#[tokio::test]
async fn beginning_with_a_missing_role_is_a_typed_error_and_does_not_poison_the_pool() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    // One connection, as the superuser (so the failure is the missing role, not privileges).
    let db = Db::from_pool(
        Db::pool_options(1, Duration::from_secs(5)).connect_lazy_with(test.connect_options()),
        Duration::from_secs(5),
    );

    let mut conn = db.pool().acquire().await.unwrap();
    let before: i32 = query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    drop(conn);

    let missing = Schema::parse(&format!(
        "fx_nope_{}",
        &Uuid::now_v7().simple().to_string()[20..]
    ))
    .unwrap();
    let err = Tx::begin(&db, missing.clone(), &cx).await.unwrap_err();
    match &err {
        DbError::RoleSwitch { schema, .. } => assert_eq!(schema, missing.name()),
        other => panic!("{other:?}"),
    }
    assert_eq!(err.error_code(), ErrorCode::Internal);
    assert!(!err.to_string().contains("postgres://"));

    let mut tx = Tx::begin(&db, A, &cx).await.unwrap();
    let after: i32 = query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    assert_ne!(
        before, after,
        "the failed connection was closed, not reused"
    );
    tx.commit().await.unwrap();
}

#[tokio::test]
async fn pool_exhaustion_while_beginning_is_service_unavailable() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let db = Db::from_pool(
        Db::pool_options(1, Duration::from_millis(200)).connect_lazy_with(test.connect_options()),
        Duration::from_secs(5),
    );
    let _held = Tx::begin(&db, A, &cx).await.unwrap();
    let err = Tx::begin(&db, A, &cx).await.unwrap_err();
    assert!(matches!(
        err,
        DbError::Unavailable {
            reason: Unavailable::PoolTimeout,
            ..
        }
    ));
    assert_eq!(err.error_code(), ErrorCode::ServiceUnavailable);
}

/// The state a cancelled `Tx::begin` leaves behind: its `BEGIN; SET LOCAL ROLE …` batch reached
/// the server but sqlx never learned of it (transaction depth 0), so nothing queues a rollback.
/// The release check must see the open transaction block and close the connection.
#[tokio::test]
async fn a_connection_released_inside_an_open_transaction_block_is_closed() {
    let test = test_db().await;
    let pool =
        Db::pool_options(1, Duration::from_secs(5)).connect_lazy_with(test.connect_options());

    let mut conn = pool.acquire().await.unwrap();
    let before: i32 = query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *conn)
        .await
        .unwrap();
    raw_sql("BEGIN; SET LOCAL ROLE \"harness_fx_dbtest_a\"")
        .execute(&mut *conn)
        .await
        .unwrap();
    drop(conn);

    let mut conn = pool.acquire().await.unwrap();
    // A simple query: its statement and transaction start together only in a fresh implicit
    // transaction (the extended protocol would start the transaction at Parse).
    let row = raw_sql(
        "SELECT pg_backend_pid(), statement_timestamp() = transaction_timestamp(), \
         current_user = session_user",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    let (after, fresh, plain): (i32, bool, bool) = (row.get(0), row.get(1), row.get(2));
    assert_ne!(
        before, after,
        "the connection with an open transaction was reused"
    );
    assert!(fresh, "the next borrower inherited an open transaction");
    assert!(plain, "the next borrower inherited the switched role");
}

/// The release check must not close clean connections: with a one-connection pool the next
/// borrower gets the same backend after a plain query, a committed `Tx` and a dropped `Tx`. (Were
/// the check sent through the extended protocol, it would be false on every clean connection and
/// each release would silently close it.)
#[tokio::test]
async fn a_clean_connection_is_returned_and_reused() {
    let test = test_db().await;
    let pool =
        Db::pool_options(1, Duration::from_secs(5)).connect_lazy_with(test.connect_options());
    let db = Db::from_pool(pool.clone(), Duration::from_secs(5));
    let cx = user_ctx(manual_clock());

    async fn pid(pool: &sqlx::PgPool) -> i32 {
        query_scalar("SELECT pg_backend_pid()")
            .fetch_one(pool)
            .await
            .unwrap()
    }

    let first = pid(&pool).await;
    assert_eq!(pid(&pool).await, first, "after a plain query");

    let mut tx = Tx::begin(&db, A, &cx).await.unwrap();
    query("INSERT INTO fx_dbtest_a.item (id, label) VALUES (1, 'one')")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(pid(&pool).await, first, "after a committed Tx");

    let mut tx = Tx::begin(&db, A, &cx).await.unwrap();
    query("INSERT INTO fx_dbtest_a.item (id, label) VALUES (2, 'two')")
        .execute(&mut *tx)
        .await
        .unwrap();
    drop(tx);
    assert_eq!(pid(&pool).await, first, "after a dropped Tx");
}

#[tokio::test]
async fn after_commit_hooks_run_after_commit_only_and_get_the_db() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let ran = Arc::new(AtomicUsize::new(0));
    let hook = |ran: &Arc<AtomicUsize>| {
        let ran = Arc::clone(ran);
        move |db: &Db| {
            let _pool = db.pool();
            ran.fetch_add(1, Ordering::SeqCst);
        }
    };

    // Commit: the hook runs after it, not before.
    let mut tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    tx.after_commit(hook(&ran));
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    tx.commit().await.unwrap();
    assert_eq!(ran.load(Ordering::SeqCst), 1);

    // Rollback and drop: never.
    let mut tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    tx.after_commit(hook(&ran));
    tx.rollback().await.unwrap();
    let mut tx = Tx::begin(test.db(), A, &cx).await.unwrap();
    tx.after_commit(hook(&ran));
    drop(tx);
    assert_eq!(ran.load(Ordering::SeqCst), 1);
}
