//! Helpers for tests that run loops through the fixture body.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use serde_json::Value;
use sqlx::Row;
use wrapt_loops_api::{LoopDefinition, Run, RunLoop, RunMode, RunVersion};

use super::{Fx, digest_def, member};

pub fn number(key: &str) -> i64 {
    key.trim_start_matches("L-").parse().unwrap()
}

/// A published loop made from `def` (the fixture body runs a digest), its schedule synced.
pub async fn published(f: &Fx, def: LoopDefinition) -> String {
    let key = f.create("Fictional loop", def).await.loop_.key;
    f.publish(&key).await;
    f.drain().await;
    key
}

pub async fn digest(f: &Fx) -> String {
    published(f, digest_def()).await
}

pub async fn run_now(f: &Fx, key: &str) -> Run {
    f.service
        .run(
            &f.cx(member(1)),
            key,
            RunLoop {
                mode: RunMode::Normal,
                version: RunVersion::Current,
            },
        )
        .await
        .unwrap()
}

pub async fn run_test(f: &Fx, key: &str) -> Run {
    f.service
        .run(
            &f.cx(member(1)),
            key,
            RunLoop {
                mode: RunMode::Test,
                version: RunVersion::Current,
            },
        )
        .await
        .unwrap()
}

/// A normal run, drained to the end.
pub async fn run_and_drain(f: &Fx, key: &str) -> i64 {
    let run = run_now(f, key).await;
    f.drain().await;
    run.number
}

pub async fn col(f: &Fx, key: &str, n: i64, column: &str) -> Value {
    let sql = format!(
        "SELECT to_jsonb(r.{column}) FROM loops.run r JOIN loops.loop l ON l.id = r.loop_id
         WHERE l.number = $1 AND r.number = $2"
    );
    sqlx::query_scalar::<_, Option<Value>>(sqlx::AssertSqlSafe(sql))
        .bind(number(key))
        .bind(n)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
        .unwrap_or(Value::Null)
}

pub async fn status(f: &Fx, key: &str, n: i64) -> String {
    col(f, key, n, "status").await.as_str().unwrap().to_owned()
}

/// One output row.
#[derive(Debug, Clone, PartialEq)]
pub struct Out {
    pub kind: String,
    pub state: String,
    pub tool: Option<String>,
    pub target_ref: Option<String>,
    pub proposal_ref: Option<String>,
    pub reason: Option<String>,
    pub resolved_by: Option<uuid::Uuid>,
    pub preview: Option<Value>,
}

/// The outputs of run `n` of `key`, oldest first.
pub async fn outputs(f: &Fx, key: &str, n: i64) -> Vec<Out> {
    sqlx::query(
        "SELECT o.kind, o.state, o.tool, o.target_ref, o.proposal_ref, o.reason, o.resolved_by,
                o.preview
         FROM loops.output o JOIN loops.run r ON r.id = o.run_id
         JOIN loops.loop l ON l.id = r.loop_id
         WHERE l.number = $1 AND r.number = $2 ORDER BY o.created_at, o.id",
    )
    .bind(number(key))
    .bind(n)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| Out {
        kind: r.get("kind"),
        state: r.get("state"),
        tool: r.get("tool"),
        target_ref: r.get("target_ref"),
        proposal_ref: r.get("proposal_ref"),
        reason: r.get("reason"),
        resolved_by: r.get("resolved_by"),
        preview: r.get("preview"),
    })
    .collect()
}

pub async fn counters(f: &Fx, key: &str, n: i64) -> (i64, i64, i64, i64) {
    let c = |name: &'static str| async move { col(f, key, n, name).await.as_i64().unwrap() };
    (
        c("writes").await,
        c("proposals").await,
        c("task_creates").await,
        c("tool_calls").await,
    )
}
