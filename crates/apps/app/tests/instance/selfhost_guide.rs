//! The SQL of `docs/self-hosting.md`, "A plugin was malicious", on the database of this build.
//! Nobody tries it before the day it is needed. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

fn section() -> String {
    let path = wrapt_testkit::workspace_root().join("docs/self-hosting.md");
    let guide = std::fs::read_to_string(path).unwrap();
    let (_, rest) = guide.split_once("\n## A plugin was malicious\n").unwrap();
    rest.split_once("\n## ").unwrap().0.to_owned()
}

#[tokio::test]
async fn the_commands_for_a_malicious_plugin_fit_the_database() {
    let t = support::app_with(Vec::new()).await;
    let section = section();

    let versions = "SELECT plugin_id, version, sha256 FROM plugins.plugin_version";
    assert_eq!(section.matches(versions).count(), 2);
    sqlx::query(versions)
        .fetch_all(t.test.admin())
        .await
        .unwrap();

    let (_, rest) = section.split_once("<<'SQL'\n").unwrap();
    let sql = rest.split_once("\nSQL\n").unwrap().0;
    // `psql` puts the new password in.
    let (password, sql) = sql.split_once('\n').unwrap();
    assert_eq!(password, "ALTER ROLE CURRENT_USER PASSWORD :'new';");
    // Whatever somebody could still come in with.
    let doors: Vec<String> = sqlx::query_scalar(
        "SELECT c.table_schema || '.' || c.table_name FROM information_schema.columns c \
         JOIN information_schema.columns h USING (table_schema, table_name) \
         WHERE c.table_schema = 'identity' AND c.column_name = 'revoked_at' \
           AND h.column_name IN ('token_hash', 'id_hash') ORDER BY 1",
    )
    .fetch_all(t.test.admin())
    .await
    .unwrap();
    for door in &doors {
        assert!(sql.contains(&format!("UPDATE {door} ")), "{door}: {sql}");
    }
    assert_eq!(sql.lines().count(), doors.len(), "{doors:?}");
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(t.test.admin())
        .await
        .unwrap();
}
