//! The exact restore sequence of plan D6 steps 4 to 6 on a real server and the whole
//! workspace plan: empty database, `prepare_roles` (roles and extensions, no schema), `pg_restore`
//! of a dump of a migrated database, then the normal bootstrap and migrations, after which the
//! app role can read and write a restored table. Needs `WRAPT_TEST_DATABASE_URL` and
//! `WRAPT_TEST_PG_BIN`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use sqlx::{AssertSqlSafe, PgConnection, query, query_scalar, raw_sql};
use wrapt_db::migrate::{prepare_roles, run_all};
use wrapt_db::relocation::{applied_migrations, compare_bundle, embedded_versions, empty_database};
use wrapt_testkit::{TestDb, workspace_plan};

async fn exec(conn: &mut PgConnection, sql: &str) {
    raw_sql(AssertSqlSafe(sql.to_owned()))
        .execute(&mut *conn)
        .await
        .unwrap();
}

#[tokio::test]
async fn empty_prepare_roles_restore_then_the_normal_bootstrap_leaves_a_working_database() {
    let Some(bin) = common::pg_bin() else { return };
    let (tools, log) = common::tools(bin);
    let plan = workspace_plan().await.unwrap();

    // The source: a migrated database (a clone of the template) with a row in a restored table,
    // created as the migrator so the schema's default privileges apply to it.
    let src = TestDb::with_plan(&plan).await.unwrap();
    let mut s = src.connect_admin().await.unwrap();
    exec(&mut s, "SET ROLE harness_migrator").await;
    exec(
        &mut s,
        "CREATE TABLE settings.zz_move_probe (id int PRIMARY KEY, note text NOT NULL)",
    )
    .await;
    exec(
        &mut s,
        "INSERT INTO settings.zz_move_probe VALUES (1, 'before the move')",
    )
    .await;
    exec(&mut s, "RESET ROLE").await;
    // What a bundle's manifest would carry, and the schemas to dump: everything but `relocation`.
    let bundle = applied_migrations(&mut s, &["relocation"]).await.unwrap();
    assert!(compare_bundle(&bundle, &embedded_versions(&plan)).is_empty());
    let schemas: Vec<String> = plan
        .specs()
        .iter()
        .map(|spec| spec.schema().name().to_owned())
        .filter(|name| name != "relocation")
        .collect();
    let names: Vec<&str> = schemas.iter().map(String::as_str).collect();
    let (src_conn, password) = common::conn(&src, "harness_migrator");
    let mut dump = Vec::new();
    tools.dump(&src_conn, &names, &mut dump).await.unwrap();

    // The target: an empty database. `empty_database` on it is a no-op; then roles and
    // extensions only.
    let dst = TestDb::empty().await.unwrap();
    let mut d = dst.connect_admin().await.unwrap();
    assert!(
        empty_database(&mut d, &["relocation"])
            .await
            .unwrap()
            .is_empty()
    );
    prepare_roles(&mut d, &plan).await.unwrap();
    let schemas_before: i64 = query_scalar(
        "SELECT count(*) FROM pg_namespace WHERE pg_get_userbyid(nspowner) = 'harness_migrator'",
    )
    .fetch_one(&mut d)
    .await
    .unwrap();
    assert_eq!(schemas_before, 0, "prepare_roles creates no schema");
    common::grant_migrator_create(&dst).await;

    // The restore creates the schemas (owned by the migrator), tables, data and grants.
    let (dst_conn, _) = common::conn(&dst, "harness_migrator");
    let mut input: &[u8] = &dump;
    tools.restore(&dst_conn, &mut input).await.unwrap();

    // The normal bootstrap and migrations find everything applied and add `relocation`.
    let report = run_all(&mut d, &plan).await.unwrap();
    assert!(
        report
            .migrators
            .iter()
            .all(|m| m.schema == "relocation" || m.applied.is_empty()),
        "nothing but relocation migrates: {:?}",
        report
            .migrators
            .iter()
            .filter(|m| !m.applied.is_empty())
            .map(|m| &m.schema)
            .collect::<Vec<_>>()
    );
    let restored = applied_migrations(&mut d, &["relocation"]).await.unwrap();
    assert_eq!(restored, bundle);

    // The app role reads and writes the restored table through its schema role, as the server does.
    exec(&mut d, "SET ROLE harness_app").await;
    exec(&mut d, "SET ROLE harness_settings").await;
    let note: String = query_scalar("SELECT note FROM settings.zz_move_probe WHERE id = 1")
        .fetch_one(&mut d)
        .await
        .unwrap();
    assert_eq!(note, "before the move");
    query("INSERT INTO settings.zz_move_probe VALUES (2, 'after the move')")
        .execute(&mut d)
        .await
        .unwrap();
    query("UPDATE settings.zz_move_probe SET note = 'edited' WHERE id = 1")
        .execute(&mut d)
        .await
        .unwrap();
    exec(&mut d, "RESET ROLE").await;
    let count: i64 = query_scalar("SELECT count(*) FROM settings.zz_move_probe")
        .fetch_one(&mut d)
        .await
        .unwrap();
    assert_eq!(count, 2);

    // `empty_database` empties the restored target again, keeping `relocation`.
    let dropped = empty_database(&mut d, &["relocation"]).await.unwrap();
    assert!(
        dropped.contains(&"settings".to_owned()) && !dropped.contains(&"relocation".to_owned())
    );
    common::assert_argv_clean(&log, &password);
}
