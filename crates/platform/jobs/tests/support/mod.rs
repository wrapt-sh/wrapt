//! Shared fixtures: a registry of `fx.*` job kinds, contexts and small database helpers.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

pub mod fixtures;
pub mod log;
pub mod sched;
pub mod workflows;

use std::future::ready;
use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use sqlx::{PgPool, Row};
use wrapt_core::Ctx;
use wrapt_core::time::{Clock, ManualClock};
use wrapt_db::Db;
use wrapt_jobs::{
    Generation, JobCtx, JobError, JobHandler, JobSpec, Jobs, JobsBuilder, Misfire, Overlap,
    StaticSchedule,
};
use wrapt_testkit::{TestDb, manual_clock, user_ctx};

/// A handler that does nothing.
pub struct Noop;

impl JobHandler for Noop {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(ready(Ok(())))
    }
}

pub fn spec(kind: &'static str, queue: &'static str) -> JobSpec {
    JobSpec {
        kind,
        queue,
        max_attempts: 3,
        timeout: Duration::from_secs(30),
        critical: false,
    }
}

pub fn schedule(name: &'static str, kind: &'static str, cron: &'static str) -> StaticSchedule {
    StaticSchedule {
        name,
        cron,
        timezone: "Europe/Berlin",
        kind,
        args: json!({"scope": "all"}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// The fixture registry: kinds `fx.ok` (default), `fx.llm` (llm) and `fx.bulk` (bulk).
pub fn builder(clock: Arc<dyn Clock>) -> JobsBuilder {
    Jobs::builder(clock)
        .job_kind(spec("fx.ok", "default"), Arc::new(Noop))
        .job_kind(spec("fx.llm", "llm"), Arc::new(Noop))
        .job_kind(spec("fx.bulk", "bulk"), Arc::new(Noop))
}

pub fn system_cx(clock: Arc<ManualClock>) -> Ctx {
    let clock: Arc<dyn Clock> = clock;
    Ctx::system("deploy", clock)
}

/// A database with the whole workspace schema, a manual clock, a user context and the fixture
/// registry reconciled at generation 1.
pub struct Env {
    pub test: TestDb,
    /// The test database's application handle with a generous statement timeout (see [`db`]).
    pub db: Db,
    pub clock: Arc<ManualClock>,
    pub cx: Ctx,
    pub jobs: Jobs,
}

pub async fn env() -> Env {
    let test = TestDb::new().await.unwrap();
    let clock = manual_clock();
    let cx = user_ctx(clock.clone());
    let jobs = builder(clock.clone()).build().unwrap();
    let db = db(&test);
    jobs.sync(&db, &system_cx(clock.clone()), Generation(1))
        .await
        .unwrap();
    Env {
        test,
        db,
        clock,
        cx,
        jobs,
    }
}

/// Every row of `table` as JSON text, sorted, for before-and-after comparisons.
pub async fn snapshot(pool: &PgPool, table: &'static str) -> Vec<String> {
    let sql = format!("SELECT to_jsonb(t)::text FROM {table} t ORDER BY 1");
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .fetch_all(pool)
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.get::<String, _>(0))
        .collect()
}

/// The SQLSTATE of a database error.
pub fn sqlstate(e: &sqlx::Error) -> String {
    match e {
        sqlx::Error::Database(db) => db
            .code()
            .map(std::borrow::Cow::into_owned)
            .unwrap_or_default(),
        other => panic!("not a database error: {other}"),
    }
}

/// The test database's application handle with a statement timeout of 60 s instead of the
/// server's 5 s: on a loaded machine a healthy statement can take longer than 5 s, and that must
/// not fail a test whose subject is not the timeout.
pub fn db(test: &TestDb) -> Db {
    test.db().with_statement_timeout(Duration::from_secs(60))
}
