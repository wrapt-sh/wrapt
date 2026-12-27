//! `occ::finish_update` against a real server (plan T11). Needs `WRAPT_TEST_DATABASE_URL`.

// Test helpers outside #[test] functions also unwrap: a failing helper must fail the test.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use sqlx::{query, query_scalar};
use uuid::Uuid;
use wrapt_core::{ErrorCode, HasErrorCode, Version, VersionConflict, id};
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec};
use wrapt_db::occ::{TableNameError, VersionedTable, finish_update};
use wrapt_db::{DbError, Schema, Tx};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

id!(
    /// Id of a document in this test.
    pub DocId
);

const SCHEMA: Schema = Schema::new("fx_dbtest_occ");
const DOC: VersionedTable = VersionedTable::new("fx_dbtest_occ.doc");
const OTHER: VersionedTable = VersionedTable::new("fx_dbtest_other.doc");

const M1: &str = "SET lock_timeout = '5s';\n\
    CREATE TABLE fx_dbtest_occ.doc (id uuid PRIMARY KEY, version bigint NOT NULL DEFAULT 1, \
    title text NOT NULL);\n-- occ tests";

fn v(n: i64) -> Version {
    Version::try_from(n).unwrap()
}

async fn test_db() -> TestDb {
    let order = MigrationOrder::from_toml(
        "[[migrator]]\nschema = \"fx_dbtest_occ\"\ncrate = \"wrapt-fixture-dbtest-occ\"\npath = \"p/occ\"\n",
    )
    .unwrap();
    let plan = MigrationPlan::new(
        &order,
        [MigratorSpec::from_migrations(
            SCHEMA,
            "wrapt-fixture-dbtest-occ",
            &[(1, M1)],
        )],
    )
    .unwrap();
    TestDb::with_plan(&plan).await.unwrap()
}

async fn insert(test: &TestDb, title: &str) -> Uuid {
    let id = Uuid::now_v7();
    query("INSERT INTO fx_dbtest_occ.doc (id, title) VALUES ($1, $2)")
        .bind(id)
        .bind(title)
        .execute(test.admin())
        .await
        .unwrap();
    id
}

/// The D10 convention: the module's own compile-checked update, interpreted by the helper.
async fn rename(
    tx: &mut Tx,
    id: Uuid,
    expected: Option<Version>,
    title: &str,
) -> Result<Version, DbError> {
    let returned: Option<Version> = query_scalar(
        "UPDATE fx_dbtest_occ.doc SET title = $3, version = version + 1 \
         WHERE id = $1 AND ($2::int8 IS NULL OR version = $2) RETURNING version",
    )
    .bind(id)
    .bind(expected)
    .bind(title)
    .fetch_optional(&mut **tx)
    .await?;
    finish_update(tx, DOC, id, expected, returned).await
}

async fn stored(test: &TestDb, id: Uuid) -> (i64, String) {
    sqlx::query_as("SELECT version, title FROM fx_dbtest_occ.doc WHERE id = $1")
        .bind(id)
        .fetch_one(test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_matching_expected_version_gives_the_next_version() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let id = insert(&test, "one").await;
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    assert_eq!(rename(&mut tx, id, Some(v(1)), "two").await.unwrap(), v(2));
    assert_eq!(
        rename(&mut tx, id, Some(v(2)), "three").await.unwrap(),
        v(3)
    );
    tx.commit().await.unwrap();
    assert_eq!(stored(&test, id).await, (3, "three".to_owned()));
}

#[tokio::test]
async fn a_stale_expected_version_is_a_version_conflict_and_changes_nothing() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let id = insert(&test, "one").await;
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    let err = rename(&mut tx, id, Some(v(7)), "two").await.unwrap_err();
    match &err {
        DbError::VersionConflict(VersionConflict { expected, actual }) => {
            assert_eq!((*expected, *actual), (v(7), v(1)));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(err.error_code(), ErrorCode::VersionConflict);
    assert!(err.to_string().contains('7') && err.to_string().contains('1'));
    tx.commit().await.unwrap();
    assert_eq!(stored(&test, id).await, (1, "one".to_owned()));
}

#[tokio::test]
async fn an_unknown_id_is_not_found_with_or_without_an_expected_version() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    for expected in [Some(v(1)), None] {
        let err = rename(&mut tx, Uuid::now_v7(), expected, "x")
            .await
            .unwrap_err();
        assert!(matches!(err, DbError::NotFound), "{err:?}");
        assert_eq!(err.error_code(), ErrorCode::NotFound);
    }
}

#[tokio::test]
async fn without_an_expected_version_the_last_writer_wins_and_the_version_still_increments() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let id = insert(&test, "one").await;
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    assert_eq!(rename(&mut tx, id, None, "two").await.unwrap(), v(2));
    assert_eq!(rename(&mut tx, id, None, "three").await.unwrap(), v(3));
    tx.commit().await.unwrap();
    assert_eq!(stored(&test, id).await, (3, "three".to_owned()));
}

#[tokio::test]
async fn two_transactions_with_the_same_expected_version_one_wins() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let id = insert(&test, "one").await;

    let mut first = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    assert_eq!(
        rename(&mut first, id, Some(v(1)), "first").await.unwrap(),
        v(2)
    );

    // The second update blocks on the row lock until the first commits, then re-checks its
    // `version = 1` condition against the committed row and matches nothing.
    let db = test.db().clone();
    let second = tokio::spawn(async move {
        let cx = user_ctx(manual_clock());
        let mut tx = Tx::begin(&db, SCHEMA, &cx).await.unwrap();
        rename(&mut tx, id, Some(v(1)), "second").await
    });
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        !second.is_finished(),
        "the second writer waits for the row lock"
    );
    first.commit().await.unwrap();

    match second.await.unwrap() {
        Err(DbError::VersionConflict(VersionConflict { expected, actual })) => {
            assert_eq!((expected, actual), (v(1), v(2)));
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(stored(&test, id).await, (2, "first".to_owned()));
}

#[tokio::test]
async fn a_table_outside_the_transactions_schema_is_a_typed_error() {
    let test = test_db().await;
    let cx = user_ctx(manual_clock());
    let mut tx = Tx::begin(test.db(), SCHEMA, &cx).await.unwrap();
    // Even when the update returned a version: the misuse is caught up front.
    for returned in [None, Some(v(2))] {
        let err = finish_update(&mut tx, OTHER, Uuid::now_v7(), None, returned)
            .await
            .unwrap_err();
        match &err {
            DbError::WrongSchema { table, schema } => {
                assert_eq!(
                    (table.as_str(), schema.as_str()),
                    ("fx_dbtest_other.doc", "fx_dbtest_occ")
                );
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(err.error_code(), ErrorCode::Internal);
    }
}

#[test]
fn versioned_table_accepts_qualified_names_and_exposes_the_parts() {
    let t = VersionedTable::try_new("tasks.task").unwrap();
    assert_eq!((t.schema(), t.table()), ("tasks", "task"));
    assert_eq!(t.qualified(), "tasks.task");
    assert_eq!(DOC.schema(), "fx_dbtest_occ");
}

#[test]
fn versioned_table_rejects_malformed_names() {
    for (bad, want) in [
        ("task", TableNameError::NotQualified),
        ("", TableNameError::NotQualified),
        (".task", TableNameError::BadSchema),
        ("tasks.", TableNameError::BadTable),
        ("tasks.task.extra", TableNameError::NotQualified),
        ("Tasks.task", TableNameError::BadSchema),
        ("tasks.Task", TableNameError::BadTable),
        ("tasks.ta-sk", TableNameError::BadTable),
        ("tasks.1task", TableNameError::BadTable),
        ("\"tasks\".task", TableNameError::BadSchema),
        ("tasks.task; drop table x", TableNameError::BadTable),
    ] {
        assert_eq!(VersionedTable::try_new(bad), Err(want), "{bad:?}");
    }
}

#[test]
#[should_panic(expected = "invalid versioned table")]
fn versioned_table_new_panics_on_a_bad_name() {
    let _ = VersionedTable::new(std::hint::black_box("task"));
}
