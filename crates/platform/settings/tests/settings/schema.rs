//! Settings storage, constraints and the production role's privileges (KR11 S1).

#![allow(clippy::expect_used)]

use sqlx::{PgPool, query, query_as, query_scalar};
use wrapt_core::time::Timestamp;
use wrapt_testkit::TestDb;

fn at() -> Timestamp {
    "2026-10-24T12:00:00Z".parse().expect("fixed timestamp")
}

async fn insert(pool: &PgPool, key: &str, version: i64) -> Result<(), sqlx::Error> {
    query("INSERT INTO settings.value (key, version, updated_at) VALUES ($1, $2, $3)")
        .bind(key)
        .bind(version)
        .bind(at())
        .execute(pool)
        .await
        .map(|_| ())
}

fn sqlstate(error: &sqlx::Error) -> String {
    error
        .as_database_error()
        .expect("database error")
        .code()
        .expect("SQLSTATE")
        .into_owned()
}

#[test]
fn migrator_uses_the_settings_schema_and_history_table() {
    let spec = wrapt_settings::migrator_spec();
    assert_eq!(wrapt_settings::SCHEMA.name(), "settings");
    assert_eq!(spec.schema(), &wrapt_settings::SCHEMA);
    assert_eq!(spec.crate_name(), "wrapt-settings");
    assert_eq!(spec.migrator().table_name, "settings._sqlx_migrations");
    assert_eq!(wrapt_settings::MIGRATOR.iter().count(), 3);
}

#[tokio::test]
async fn value_table_has_the_expected_columns_and_no_defaults() {
    let test = TestDb::new().await.expect("test database");
    let columns: Vec<(String, String, String, Option<String>)> = query_as(
        "SELECT column_name::text, data_type::text, is_nullable::text, column_default::text \
         FROM information_schema.columns \
         WHERE table_schema = 'settings' AND table_name = 'value' ORDER BY ordinal_position",
    )
    .fetch_all(test.admin())
    .await
    .expect("columns");
    let expected = [
        ("key", "text", "NO"),
        ("value", "jsonb", "YES"),
        ("version", "bigint", "NO"),
        ("updated_by", "jsonb", "YES"),
        ("updated_at", "timestamp with time zone", "NO"),
        ("project_id", "uuid", "YES"),
    ];
    assert_eq!(columns.len(), expected.len());
    for ((name, data_type, nullable, default), (want_name, want_type, want_nullable)) in
        columns.iter().zip(expected)
    {
        assert_eq!(
            (name.as_str(), data_type.as_str(), nullable.as_str()),
            (want_name, want_type, want_nullable)
        );
        assert_eq!(*default, None, "{name} has no server-generated default");
    }
    let public_count: i64 = query_scalar(
        "SELECT count(*) FROM information_schema.tables \
         WHERE table_schema = 'public' AND table_name = 'value'",
    )
    .fetch_one(test.admin())
    .await
    .expect("public tables");
    assert_eq!(public_count, 0);
}

#[tokio::test]
async fn key_check_enforces_grammar_length_and_primary_key() {
    let test = TestDb::new().await.expect("test database");
    insert(test.admin(), "tasks.enabled", 1)
        .await
        .expect("valid key");
    let max_length = format!("a.{}", "b".repeat(98));
    insert(test.admin(), &max_length, 1)
        .await
        .expect("100-character key");
    let too_long = format!("a.{}", "b".repeat(99));
    for key in ["Bad.Key", "nodot", "a..b", "1a.b", &too_long] {
        let error = insert(test.admin(), key, 1).await.expect_err("invalid key");
        assert_eq!(sqlstate(&error), "23514", "{key}");
    }
    let duplicate = insert(test.admin(), "tasks.enabled", 1)
        .await
        .expect_err("duplicate key");
    assert_eq!(sqlstate(&duplicate), "23505");
}

#[tokio::test]
async fn version_check_requires_a_positive_version() {
    let test = TestDb::new().await.expect("test database");
    for version in [0, -1] {
        let error = insert(test.admin(), "tasks.enabled", version)
            .await
            .expect_err("invalid version");
        assert_eq!(sqlstate(&error), "23514", "version {version}");
    }
    insert(test.admin(), "tasks.enabled", 1)
        .await
        .expect("initial version");
}

#[tokio::test]
async fn settings_role_can_select_insert_update_and_delete() {
    let test = TestDb::new().await.expect("test database");
    let mut tx = test.db().pool().begin().await.expect("app transaction");
    query("SET LOCAL ROLE harness_settings")
        .execute(&mut *tx)
        .await
        .expect("settings role");
    let role: String = query_scalar("SELECT current_user::text")
        .fetch_one(&mut *tx)
        .await
        .expect("current role");
    assert_eq!(role, "harness_settings");
    query("INSERT INTO settings.value (key, value, version, updated_by, updated_at) VALUES ('tasks.enabled', 'false', 1, NULL, $1)")
        .bind(at()).execute(&mut *tx).await.expect("insert");
    let value: serde_json::Value =
        query_scalar("SELECT value FROM settings.value WHERE key = 'tasks.enabled'")
            .fetch_one(&mut *tx)
            .await
            .expect("select");
    assert_eq!(value, serde_json::json!(false));
    let updated =
        query("UPDATE settings.value SET value = NULL, version = 2 WHERE key = 'tasks.enabled'")
            .execute(&mut *tx)
            .await
            .expect("update");
    assert_eq!(updated.rows_affected(), 1);
    let reset: (Option<serde_json::Value>, i64, Timestamp) = query_as(
        "SELECT value, version, updated_at FROM settings.value WHERE key = 'tasks.enabled'",
    )
    .fetch_one(&mut *tx)
    .await
    .expect("reset row");
    assert_eq!(reset, (None, 2, at()));
    let deleted = query("DELETE FROM settings.value WHERE key = 'tasks.enabled'")
        .execute(&mut *tx)
        .await
        .expect("delete");
    assert_eq!(deleted.rows_affected(), 1);
    tx.commit().await.expect("commit");
}
