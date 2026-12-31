//! The rows of `plugins.program`, inside the caller's transaction.

use sqlx::FromRow;
use wrapt_db::Tx;

/// What is under way with a plugin's program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Ready,
    Installing,
    Updating,
    Purging,
}

impl Step {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Installing => "installing",
            Self::Updating => "updating",
            Self::Purging => "purging",
        }
    }
}

#[derive(Debug, Clone, FromRow)]
pub(crate) struct ProgramRow {
    pub plugin_id: String,
    step: String,
    pub next_version: Option<String>,
    pub schema_before: Option<Vec<i64>>,
    pub oldest_program: String,
    pub described: Option<serde_json::Value>,
    pub problem: Option<String>,
}

impl ProgramRow {
    pub(crate) fn step(&self) -> Step {
        match self.step.as_str() {
            "installing" => Step::Installing,
            "updating" => Step::Updating,
            "purging" => Step::Purging,
            _ => Step::Ready,
        }
    }
}

impl ProgramRow {
    /// Whether installing `version` can help: the installed program does not run, and `version`
    /// can work with the schema as it is.
    pub(crate) fn is_repaired_by(&self, version: &semver::Version) -> bool {
        self.problem
            .as_ref()
            .is_some_and(|p| !p.starts_with(super::change::TAKEN_BACK))
            && semver::Version::parse(&self.oldest_program).is_ok_and(|oldest| *version >= oldest)
    }
}

const COLUMNS: &str =
    "plugin_id, step, next_version, schema_before, oldest_program, described, problem";

pub(crate) async fn all(tx: &mut Tx) -> Result<Vec<ProgramRow>, sqlx::Error> {
    let sql = format!("SELECT {COLUMNS} FROM plugins.program ORDER BY plugin_id");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .fetch_all(&mut **tx)
        .await
}

pub(crate) async fn one(tx: &mut Tx, id: &str) -> Result<Option<ProgramRow>, sqlx::Error> {
    let sql = format!("SELECT {COLUMNS} FROM plugins.program WHERE plugin_id = $1");
    sqlx::query_as(sqlx::AssertSqlSafe(sql))
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
}

/// Writes down that a change begins: a crash from here on is taken back at the next start.
pub(crate) async fn begin(
    tx: &mut Tx,
    id: &str,
    step: Step,
    next_version: Option<&str>,
    schema_before: Option<&[i64]>,
    oldest_program: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO plugins.program AS p \
           (plugin_id, step, next_version, schema_before, oldest_program) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (plugin_id) DO UPDATE SET step = EXCLUDED.step, \
           next_version = EXCLUDED.next_version, schema_before = EXCLUDED.schema_before, \
           updated_at = now()",
    )
    .bind(id)
    .bind(step.as_str())
    .bind(next_version)
    .bind(schema_before)
    .bind(oldest_program)
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// The change is over and brought a new version, which said `described` about itself.
pub(crate) async fn changed(
    tx: &mut Tx,
    id: &str,
    oldest_program: &str,
    described: &serde_json::Value,
) -> Result<(), sqlx::Error> {
    ready(tx, id, oldest_program, None).await?;
    sqlx::query("UPDATE plugins.program SET described = $2 WHERE plugin_id = $1")
        .bind(id)
        .bind(described)
        .execute(&mut **tx)
        .await
        .map(drop)
}

/// The change is over. `problem`: what an administrator should know about it.
pub(crate) async fn ready(
    tx: &mut Tx,
    id: &str,
    oldest_program: &str,
    problem: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.program SET step = 'ready', next_version = NULL, schema_before = NULL, \
         oldest_program = $2, problem = $3, updated_at = now() WHERE plugin_id = $1",
    )
    .bind(id)
    .bind(oldest_program)
    .bind(problem)
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// Keeps or clears why the program does not run.
pub(crate) async fn set_problem(
    tx: &mut Tx,
    id: &str,
    problem: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.program SET problem = $2, updated_at = now() \
         WHERE plugin_id = $1 AND problem IS DISTINCT FROM $2",
    )
    .bind(id)
    .bind(problem)
    .execute(&mut **tx)
    .await
    .map(drop)
}

pub(crate) async fn forget(tx: &mut Tx, id: &str) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM plugins.program WHERE plugin_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await
        .map(drop)
}
