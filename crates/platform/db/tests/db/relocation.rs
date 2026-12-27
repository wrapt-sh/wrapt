//! The database helpers of a move (OV4f, plan D6) against a real server: applied migrations,
//! embedded versions against a bundle's, emptying a database and preparing roles. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::{AssertSqlSafe, PgConnection, query_scalar, raw_sql};
use wrapt_db::Schema;
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec, prepare_roles, run_all};
use wrapt_db::relocation::{
    MigrationProblem, RelocationDbError, applied_migrations, compare_bundle, embedded_versions,
    empty_database,
};
use wrapt_testkit::TestDb;

const A: &str = "fx_reloc_a";
const B: &str = "fx_reloc_b";
const CRATE_A: &str = "wrapt-fixture-reloc-a";
const CRATE_B: &str = "wrapt-fixture-reloc-b";

const A1: &str = "SET lock_timeout = '5s';\nCREATE TABLE fx_reloc_a.item (id int PRIMARY KEY, label text NOT NULL);";
const A2: &str = "SET lock_timeout = '5s';\nCREATE TABLE fx_reloc_a.extra (id int PRIMARY KEY);";
const B1: &str = "SET lock_timeout = '5s';\nCREATE TABLE fx_reloc_b.thing (id int PRIMARY KEY);";

fn order() -> MigrationOrder {
    let mut text = String::new();
    for (schema, krate) in [(A, CRATE_A), (B, CRATE_B)] {
        text.push_str(&format!(
            "[[migrator]]\nschema = \"{schema}\"\ncrate = \"{krate}\"\npath = \"crates/fixtures/{krate}\"\n"
        ));
    }
    MigrationOrder::from_toml(&text).unwrap()
}

fn spec(schema: &str, krate: &str, migrations: &[(i64, &str)]) -> MigratorSpec {
    MigratorSpec::from_migrations(Schema::parse(schema).unwrap(), krate, migrations)
}

fn plan(a: &[(i64, &str)], b: &[(i64, &str)]) -> MigrationPlan {
    MigrationPlan::new(&order(), [spec(A, CRATE_A, a), spec(B, CRATE_B, b)]).unwrap()
}

async fn schema_exists(conn: &mut PgConnection, name: &str) -> bool {
    query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)")
        .bind(name)
        .fetch_one(conn)
        .await
        .unwrap()
}

async fn extensions(conn: &mut PgConnection) -> i64 {
    query_scalar("SELECT count(*) FROM pg_extension WHERE extname IN ('pg_trgm', 'unaccent')")
        .fetch_one(conn)
        .await
        .unwrap()
}

async fn migrated(plan: &MigrationPlan) -> (TestDb, PgConnection) {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    run_all(&mut conn, plan).await.unwrap();
    (db, conn)
}

#[tokio::test]
async fn applied_migrations_lists_versions_and_checksums_per_schema() {
    let plan = plan(&[(1, A1), (2, A2)], &[(1, B1)]);
    let (_db, mut conn) = migrated(&plan).await;
    let applied = applied_migrations(&mut conn, &[]).await.unwrap();
    assert_eq!(
        applied.keys().map(String::as_str).collect::<Vec<_>>(),
        [A, B]
    );
    let versions: Vec<i64> = applied[A].iter().map(|m| m.version).collect();
    assert_eq!(versions, [1, 2]);
    // Checksums are the embedded ones, as lowercase hex of the sha384 sqlx stores.
    let embedded = embedded_versions(&plan);
    assert_eq!(applied, embedded);
    assert!(applied[A].iter().all(|m| m.checksum.len() == 96));
    assert!(applied[A][0].checksum != applied[A][1].checksum);
    // Excluded schemas are not listed.
    let without_b = applied_migrations(&mut conn, &[B]).await.unwrap();
    assert!(without_b.contains_key(A) && !without_b.contains_key(B));
}

#[tokio::test]
async fn a_bundle_is_compared_with_the_binary_that_would_restore_it() {
    let source = plan(&[(1, A1), (2, A2)], &[(1, B1)]);
    let (_db, mut conn) = migrated(&source).await;
    let bundle = applied_migrations(&mut conn, &[]).await.unwrap();

    // The same binary, and a newer one (an extra migration of A): both restore it.
    assert!(compare_bundle(&bundle, &embedded_versions(&source)).is_empty());
    let newer_binary = plan(&[(1, A1), (2, A2), (3, "SELECT 1")], &[(1, B1)]);
    assert!(compare_bundle(&bundle, &embedded_versions(&newer_binary)).is_empty());

    // An older binary does not embed migration 2 of A: the bundle is newer.
    let older_binary = plan(&[(1, A1)], &[(1, B1)]);
    assert_eq!(
        compare_bundle(&bundle, &embedded_versions(&older_binary)),
        [MigrationProblem::BundleNewer {
            schema: A.into(),
            version: 2
        }]
    );
    // A binary whose migration 1 reads differently: a checksum mismatch.
    let edited = plan(&[(1, "SELECT 2"), (2, A2)], &[(1, B1)]);
    assert_eq!(
        compare_bundle(&bundle, &embedded_versions(&edited)),
        [MigrationProblem::ChecksumMismatch {
            schema: A.into(),
            version: 1
        }]
    );
}

#[tokio::test]
async fn empty_database_drops_the_migrators_schemas_but_keeps_the_kept_ones_and_public() {
    let plan = plan(&[(1, A1)], &[(1, B1)]);
    let (_db, mut conn) = migrated(&plan).await;
    assert_eq!(extensions(&mut conn).await, 2);

    let dropped = empty_database(&mut conn, &[A]).await.unwrap();
    assert_eq!(dropped, [B]);
    assert!(schema_exists(&mut conn, A).await);
    assert!(!schema_exists(&mut conn, B).await);
    assert!(schema_exists(&mut conn, "public").await);
    // The data of the kept schema is intact, the extensions in `public` stay.
    let tables: i64 = query_scalar(
        "SELECT count(*) FROM information_schema.tables WHERE table_schema = 'fx_reloc_a'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert!(tables >= 2, "{tables}"); // item and its history table
    assert_eq!(extensions(&mut conn).await, 2);

    // Running it again with nothing to drop is fine; with no keep list it drops the rest.
    assert!(empty_database(&mut conn, &[A]).await.unwrap().is_empty());
    assert_eq!(empty_database(&mut conn, &[]).await.unwrap(), [A]);
    assert!(!schema_exists(&mut conn, A).await);
}

#[tokio::test]
async fn empty_database_refuses_a_schema_it_does_not_own_and_drops_nothing() {
    let plan = plan(&[(1, A1)], &[(1, B1)]);
    let (_db, mut conn) = migrated(&plan).await;
    // Created by the connecting superuser: harness_migrator does not own it.
    raw_sql(AssertSqlSafe("CREATE SCHEMA zz_foreign".to_owned()))
        .execute(&mut conn)
        .await
        .unwrap();
    let err = empty_database(&mut conn, &[]).await.unwrap_err();
    match err {
        RelocationDbError::ForeignSchema { schema, owner } => {
            assert_eq!(schema, "zz_foreign");
            assert_ne!(owner, "harness_migrator");
        }
        other @ RelocationDbError::Database(_) => panic!("{other}"),
    }
    // The check runs before any drop.
    assert!(schema_exists(&mut conn, A).await);
    assert!(schema_exists(&mut conn, B).await);
    // Keeping the foreign schema is the caller's explicit choice.
    let dropped = empty_database(&mut conn, &["zz_foreign"]).await.unwrap();
    assert_eq!(dropped, [A, B]);
}

#[tokio::test]
async fn prepare_roles_creates_roles_and_extensions_and_no_schema() {
    let plan = plan(&[(1, A1)], &[(1, B1)]);
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    prepare_roles(&mut conn, &plan).await.unwrap();
    // Twice is fine.
    prepare_roles(&mut conn, &plan).await.unwrap();

    for schema in [A, B] {
        assert!(!schema_exists(&mut conn, schema).await, "{schema}");
    }
    let roles: i64 = query_scalar(
        "SELECT count(*) FROM pg_roles WHERE rolname IN \
         ('harness_migrator', 'harness_app', 'harness_fx_reloc_a', 'harness_fx_reloc_b')",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(roles, 4);
    let members: i64 = query_scalar(
        "SELECT count(*) FROM pg_auth_members m WHERE \
         m.roleid IN (SELECT oid FROM pg_roles WHERE rolname IN ('harness_fx_reloc_a', 'harness_fx_reloc_b')) \
         AND m.member = (SELECT oid FROM pg_roles WHERE rolname = 'harness_app') \
         AND m.set_option AND NOT m.inherit_option",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(members, 2);
    let extensions: i64 =
        query_scalar("SELECT count(*) FROM pg_extension WHERE extname IN ('pg_trgm', 'unaccent')")
            .fetch_one(&mut conn)
            .await
            .unwrap();
    assert_eq!(extensions, 2);
    // No schema of the plan, and no schema the migrator owns, exists.
    let owned: i64 = query_scalar(
        "SELECT count(*) FROM pg_namespace WHERE pg_get_userbyid(nspowner) = 'harness_migrator'",
    )
    .fetch_one(&mut conn)
    .await
    .unwrap();
    assert_eq!(owned, 0);
}
