//! The N-1 start-up check shared by `plugin_rollback.rs` and every `*_plugin_states.rs`: the
//! frozen expectations of the first public release (`fixtures/n1_schemas.json`, never regenerated) and
//! what its start-up version check does with them.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use sqlx::{AssertSqlSafe, Executor, PgPool, query_as, query_scalar};
use wrapt_testkit::TestDb;

const FIXTURE: &str = include_str!("../fixtures/n1_schemas.json");

pub fn fixture() -> Value {
    serde_json::from_str(FIXTURE).unwrap()
}

fn statement(fx: &Value, name: &str, schema: &str) -> String {
    fx["startup_statements"][name]
        .as_str()
        .unwrap()
        .replace("{schema}", schema)
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::new(), |mut s, b| {
        write!(s, "{b:02x}").unwrap();
        s
    })
}

/// What the N-1 binary's start-up version check does, with its frozen statements, as `harness_app`
/// (the application session) switching to each schema role. Returns every problem found.
pub async fn n1_startup_check(pool: &PgPool, fx: &Value) -> Vec<String> {
    let mut problems = Vec::new();
    for s in fx["schemas"].as_array().unwrap() {
        let schema = s["schema"].as_str().unwrap();
        let mut tx = pool.begin().await.unwrap();
        tx.execute(AssertSqlSafe(statement(fx, "role_switch", schema)))
            .await
            .unwrap();
        let exists: bool = query_scalar(AssertSqlSafe(statement(fx, "history_exists", schema)))
            .bind(format!("\"{schema}\".\"_sqlx_migrations\""))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        if !exists {
            problems.push(format!("{schema}: not migrated"));
            continue;
        }
        let rows: Vec<(i64, Vec<u8>, bool)> =
            query_as(AssertSqlSafe(statement(fx, "history_rows", schema)))
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        tx.rollback().await.unwrap();
        for m in s["migrations"].as_array().unwrap() {
            let version = m["version"].as_i64().unwrap();
            match rows.iter().find(|(v, _, _)| *v == version) {
                None => problems.push(format!("{schema}: behind, missing {version}")),
                Some((_, _, false)) => problems.push(format!("{schema}: dirty {version}")),
                Some((_, sum, true)) => {
                    if hex(sum) != m["checksum_sha384"].as_str().unwrap() {
                        problems.push(format!("{schema}: checksum mismatch {version}"));
                    }
                }
            }
        }
    }
    problems
}

/// For the end of a plugin's purge test: `schema` and its migration history are still there
/// (retiring a schema is a contract step), so the previous release starts. It reads nothing but
/// the migration tables, which only a purge could touch; the other states need no check.
pub async fn assert_the_previous_release_starts(test: &TestDb, schema: &str) {
    let applied: i64 = query_scalar(AssertSqlSafe(format!(
        "SELECT count(*) FROM {schema}._sqlx_migrations"
    )))
    .fetch_one(test.admin())
    .await
    .unwrap();
    assert!(applied > 0, "the migration history of {schema} stays");
    let problems = n1_startup_check(test.db().pool(), &fixture()).await;
    assert!(problems.is_empty(), "{problems:?}");
}
