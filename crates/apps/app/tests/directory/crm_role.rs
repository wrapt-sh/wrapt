//! The CRM's database roles have no privileges on the Directory's tables outside a delegated
//! scope, however they are reached (ADR-0126 section 2).

use sqlx::{AssertSqlSafe, Connection, PgConnection, Row};
use wrapt_testkit::TestDb;

use crate::support::login::{url, with_login};

/// Every table of the `directory` schema, read from the catalogue so a later table is covered.
async fn tables(test: &TestDb) -> Vec<(String, String)> {
    let rows = sqlx::query(
        "SELECT t.table_name, \
                (SELECT c.column_name FROM information_schema.columns c \
                 WHERE c.table_schema = t.table_schema AND c.table_name = t.table_name \
                 ORDER BY c.ordinal_position LIMIT 1) AS first_column \
         FROM information_schema.tables t \
         WHERE t.table_schema = 'directory' AND t.table_type = 'BASE TABLE' \
         ORDER BY t.table_name",
    )
    .fetch_all(test.admin())
    .await
    .unwrap();
    assert!(rows.len() >= 10, "the Directory's tables exist");
    rows.iter()
        .map(|r| {
            (
                r.get("table_name"),
                r.get::<Option<String>, _>("first_column").unwrap(),
            )
        })
        .collect()
}

/// Each statement refused for lack of privilege, run in a transaction of its own as `role`.
async fn refused(conn: &mut PgConnection, role: Option<&str>, tables: &[(String, String)]) {
    for (table, column) in tables {
        for sql in [
            format!("SELECT 1 FROM directory.{table} LIMIT 1"),
            format!("INSERT INTO directory.{table} DEFAULT VALUES"),
            format!("UPDATE directory.{table} SET {column} = {column} WHERE false"),
            format!("DELETE FROM directory.{table} WHERE false"),
        ] {
            let mut tx = conn.begin().await.unwrap();
            if let Some(role) = role {
                sqlx::raw_sql(AssertSqlSafe(format!("SET LOCAL ROLE {role}")))
                    .execute(&mut *tx)
                    .await
                    .unwrap();
            }
            let err = sqlx::raw_sql(AssertSqlSafe(sql.clone()))
                .execute(&mut *tx)
                .await
                .unwrap_err();
            let code = err
                .as_database_error()
                .and_then(|e| e.code().map(|c| c.to_string()));
            assert_eq!(
                code.as_deref(),
                Some("42501"),
                "{sql} as {role:?} must be refused for privilege: {err}"
            );
            tx.rollback().await.ok();
        }
    }
}

#[tokio::test]
async fn crm_role_has_no_directory_privileges() {
    let test = TestDb::new().await.unwrap();
    let tables = tables(&test).await;

    // (a) The schema role of the CRM, switched to from the application's connection.
    let mut conn = test.connect_admin().await.unwrap();
    sqlx::raw_sql("SET ROLE harness_app")
        .execute(&mut conn)
        .await
        .unwrap();
    refused(&mut conn, Some("harness_crm"), &tables).await;
    conn.close().await.ok();

    // (b) The CRM's own login role, which is what its pool connects as.
    with_login("crm", &test.connect_options(), || async {
        let options: sqlx::postgres::PgConnectOptions = url(&test, "crm").expose().parse().unwrap();
        let mut conn = PgConnection::connect_with(&options).await.unwrap();
        refused(&mut conn, None, &tables).await;
        refused(&mut conn, Some("harness_crm"), &tables).await;

        // Inside a scope the login role can act as the Directory: the bootstrap gave it
        // membership of `harness_directory` because the Directory delegates to the CRM.
        let mut tx = conn.begin().await.unwrap();
        sqlx::raw_sql("SET LOCAL ROLE harness_crm")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::raw_sql("SET LOCAL ROLE harness_directory")
            .execute(&mut *tx)
            .await
            .unwrap();
        for (table, _) in &tables {
            sqlx::raw_sql(AssertSqlSafe(format!(
                "SELECT 1 FROM directory.{table} LIMIT 1"
            )))
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        tx.rollback().await.unwrap();
    })
    .await;
}
