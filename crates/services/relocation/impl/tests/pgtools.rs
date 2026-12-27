//! `pg_dump` and `pg_restore` through `wrapt_relocation::pgtools` against a real server (plan D4,
//! D6 step 5). Needs `WRAPT_TEST_DATABASE_URL` and `WRAPT_TEST_PG_BIN` (the tools' directory;
//! locally `/opt/homebrew/opt/postgresql@18/bin`, in CI the shims of `dev/pg-tools`).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use sqlx::{Row, query, query_scalar};
use wrapt_db::Schema;
use wrapt_db::migrate::{MigrationOrder, MigrationPlan, MigratorSpec, prepare_roles, run_all};
use wrapt_relocation::pgtools::PgToolError;
use wrapt_testkit::TestDb;

const S: &str = "fx_reloc_pg";
const MIGRATION: &str = "SET lock_timeout = '5s';\n\
    CREATE TABLE fx_reloc_pg.note (id int PRIMARY KEY, body text NOT NULL);\n\
    CREATE SEQUENCE fx_reloc_pg.note_seq;";

fn plan() -> MigrationPlan {
    let order = MigrationOrder::from_toml(
        "[[migrator]]\nschema = \"fx_reloc_pg\"\ncrate = \"wrapt-fixture-reloc-pg\"\npath = \"crates/fixtures/wrapt-fixture-reloc-pg\"\n",
    )
    .unwrap();
    MigrationPlan::new(
        &order,
        [MigratorSpec::from_migrations(
            Schema::parse(S).unwrap(),
            "wrapt-fixture-reloc-pg",
            &[(1, MIGRATION)],
        )],
    )
    .unwrap()
}

async fn source() -> TestDb {
    let db = TestDb::empty().await.unwrap();
    let mut conn = db.connect_admin().await.unwrap();
    run_all(&mut conn, &plan()).await.unwrap();
    query("INSERT INTO fx_reloc_pg.note (id, body) VALUES (1, 'one'), (2, 'two')")
        .execute(&mut conn)
        .await
        .unwrap();
    db
}

#[tokio::test]
async fn a_schema_is_dumped_and_restored_with_credentials_only_in_the_environment() {
    let Some(bin) = common::pg_bin() else { return };
    let (tools, log) = common::tools(bin);
    let src = source().await;
    let (src_conn, password) = common::conn(&src, "harness_migrator");

    let mut dump = Vec::new();
    let n = tools.dump(&src_conn, &[S], &mut dump).await.unwrap();
    assert_eq!(n, u64::try_from(dump.len()).unwrap());
    assert!(dump.starts_with(b"PGDMP"), "custom format");

    // Into a database that has the roles and extensions and no schema.
    let dst = TestDb::empty().await.unwrap();
    let mut admin = dst.connect_admin().await.unwrap();
    prepare_roles(&mut admin, &plan()).await.unwrap();
    common::grant_migrator_create(&dst).await;
    let (dst_conn, _) = common::conn(&dst, "harness_migrator");
    let mut input: &[u8] = &dump;
    tools.restore(&dst_conn, &mut input).await.unwrap();

    let rows = query("SELECT id, body FROM fx_reloc_pg.note ORDER BY id")
        .fetch_all(&mut admin)
        .await
        .unwrap();
    let got: Vec<(i32, String)> = rows.iter().map(|r| (r.get(0), r.get(1))).collect();
    assert_eq!(got, [(1, "one".to_owned()), (2, "two".to_owned())]);
    let owner: String = query_scalar(
        "SELECT pg_get_userbyid(nspowner)::text FROM pg_namespace WHERE nspname = 'fx_reloc_pg'",
    )
    .fetch_one(&mut admin)
    .await
    .unwrap();
    assert_eq!(
        owner, "harness_migrator",
        "--no-owner plus --role: the migrator owns it"
    );

    // Two spawns, no secret, host, port or user in argv; the flags are the documented ones.
    common::assert_argv_clean(&log, &password);
    let calls = log.calls();
    assert_eq!(calls.len(), 2);
    for flag in ["--format=custom", "--no-owner"] {
        assert!(calls[0].contains(&flag.to_owned()), "{flag}");
    }
    for flag in ["--single-transaction", "--exit-on-error", "--no-owner"] {
        assert!(calls[1].contains(&flag.to_owned()), "{flag}");
    }
}

#[tokio::test]
async fn a_failed_restore_rolls_back_and_its_stderr_is_redacted_and_bounded() {
    let Some(bin) = common::pg_bin() else { return };
    let (tools, log) = common::tools(bin);
    let src = source().await;
    let (src_conn, password) = common::conn(&src, "harness_migrator");
    let mut dump = Vec::new();
    tools.dump(&src_conn, &[S], &mut dump).await.unwrap();

    // The target already has the schema, with other data: the restore fails on `CREATE SCHEMA`
    // and the single transaction leaves the target as it was.
    let dst = source().await;
    let mut admin = dst.connect_admin().await.unwrap();
    common::grant_migrator_create(&dst).await;
    query("UPDATE fx_reloc_pg.note SET body = 'kept' WHERE id = 1")
        .execute(&mut admin)
        .await
        .unwrap();
    let (dst_conn, _) = common::conn(&dst, "harness_migrator");
    let mut input: &[u8] = &dump;
    let err = tools.restore(&dst_conn, &mut input).await.unwrap_err();
    match &err {
        PgToolError::Failed { tool, stderr, .. } => {
            assert_eq!(*tool, "pg_restore");
            assert!(
                stderr.contains("already exists"),
                "the restore failed for the right reason: {stderr}"
            );
            assert!(stderr.len() <= 2048);
            assert!(!stderr.contains(&password), "{stderr}");
        }
        other => panic!("{other}"),
    }
    let body: String = query_scalar("SELECT body FROM fx_reloc_pg.note WHERE id = 1")
        .fetch_one(&mut admin)
        .await
        .unwrap();
    assert_eq!(body, "kept");

    // Something that is not a dump fails the same way.
    let mut garbage: &[u8] = b"this is not a dump at all";
    assert!(matches!(
        tools.restore(&dst_conn, &mut garbage).await,
        Err(PgToolError::Failed { .. })
    ));
    common::assert_argv_clean(&log, &password);
}

#[tokio::test]
async fn an_unreachable_server_fails_without_echoing_the_credentials() {
    let Some(bin) = common::pg_bin() else { return };
    let (tools, log) = common::tools(bin);
    let src = source().await;
    let (_, _) = common::conn(&src, "harness_migrator");
    // Port 1 refuses connections: the tool fails and its message names no password.
    let url = wrapt_config::Secret::new("postgres://someone:hunter2-hunter2@127.0.0.1:1/nodb");
    let conn = wrapt_relocation::pgtools::PgConn::from_url(&url).unwrap();
    let mut out = Vec::new();
    let err = tools.dump(&conn, &[S], &mut out).await.unwrap_err();
    let text = err.to_string();
    assert!(matches!(err, PgToolError::Failed { .. }), "{text}");
    assert!(!text.contains("hunter2"), "{text}");
    common::assert_argv_clean(&log, "hunter2-hunter2");
}
