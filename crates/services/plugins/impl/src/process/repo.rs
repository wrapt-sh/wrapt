//! The rows of `plugins.program`, inside the caller's transaction.

use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use sqlx::types::Json;
use wrapt_db::Tx;
use wrapt_plugin_sdk::manifest::Manifest;

/// What is under way with a plugin's program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Step {
    Ready,
    Installing,
    Updating,
    /// The new version is installed and must begin its work.
    Activating,
    Purging,
}

impl Step {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "ready",
            Self::Installing => "installing",
            Self::Updating => "updating",
            Self::Activating => "activating",
            Self::Purging => "purging",
        }
    }
}

/// The version that an update can go back to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Before {
    pub version: String,
    pub oldest_program: String,
    pub described: Option<serde_json::Value>,
}

#[derive(Debug, Clone, FromRow)]
pub(crate) struct ProgramRow {
    pub plugin_id: String,
    step: String,
    pub next_version: Option<String>,
    pub before: Option<Json<Before>>,
    pub oldest_program: String,
    pub described: Option<serde_json::Value>,
    pub problem: Option<String>,
}

impl ProgramRow {
    pub(crate) fn step(&self) -> Step {
        match self.step.as_str() {
            "installing" => Step::Installing,
            "updating" => Step::Updating,
            "activating" => Step::Activating,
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

const COLUMNS: &str = "plugin_id, step, next_version, before, oldest_program, described, problem";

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

/// Writes down that a change begins: a crash from here on is taken back at the next start. `paths`
/// are those of the new version.
pub(crate) async fn begin(
    tx: &mut Tx,
    id: &str,
    step: Step,
    next_version: Option<&str>,
    paths: &[String],
    oldest_program: &str,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO plugins.program AS p \
           (plugin_id, step, next_version, paths, oldest_program) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (plugin_id) DO UPDATE SET step = EXCLUDED.step, \
           next_version = EXCLUDED.next_version, before = NULL, \
           paths = ARRAY(SELECT DISTINCT unnest(p.paths || EXCLUDED.paths)), \
           updated_at = now()",
    )
    .bind(id)
    .bind(step.as_str())
    .bind(next_version)
    .bind(paths)
    .bind(oldest_program)
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// One of `paths` that belongs to another plugin than `id`, installed or on its way.
pub(crate) async fn taken_path(
    tx: &mut Tx,
    id: &str,
    paths: &[String],
) -> Result<Option<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT path FROM unnest($2::text[]) AS path \
         JOIN plugins.program p ON p.plugin_id <> $1 AND path = ANY (p.paths) LIMIT 1",
    )
    .bind(id)
    .bind(paths)
    .fetch_optional(&mut **tx)
    .await
}

/// The new version is installed, in the same transaction, and said `described` about itself. Until
/// it has begun its work, `before` can come back.
pub(crate) async fn installed(
    tx: &mut Tx,
    id: &str,
    oldest_program: &str,
    described: &serde_json::Value,
    before: Option<&Before>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.program SET step = 'activating', oldest_program = $2, described = $3, \
         before = $4, problem = NULL, updated_at = now() WHERE plugin_id = $1",
    )
    .bind(id)
    .bind(oldest_program)
    .bind(described)
    .bind(before.map(Json))
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// The new version is not installed any more, in the same transaction: the change is where it was
/// before [`installed`].
pub(crate) async fn uninstalled(
    tx: &mut Tx,
    id: &str,
    before: Option<&Before>,
) -> Result<(), sqlx::Error> {
    let step = before.map_or(Step::Installing, |_| Step::Updating);
    sqlx::query(
        "UPDATE plugins.program SET step = $2, oldest_program = COALESCE($3, oldest_program), \
         described = $4, before = NULL, updated_at = now() WHERE plugin_id = $1",
    )
    .bind(id)
    .bind(step.as_str())
    .bind(before.map(|b| &b.oldest_program))
    .bind(before.and_then(|b| b.described.as_ref()))
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// The change is over and `manifest` is installed. `problem`: what an administrator should know
/// about the change.
pub(crate) async fn ready(
    tx: &mut Tx,
    manifest: &Manifest,
    oldest_program: &str,
    problem: Option<&str>,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE plugins.program SET step = 'ready', next_version = NULL, before = NULL, \
         paths = $2, oldest_program = $3, problem = $4, updated_at = now() WHERE plugin_id = $1",
    )
    .bind(&manifest.plugin.id)
    .bind(paths(manifest))
    .bind(oldest_program)
    .bind(problem)
    .execute(&mut **tx)
    .await
    .map(drop)
}

/// The public paths of a plugin.
pub(crate) fn paths(manifest: &Manifest) -> &[String] {
    manifest.process.as_ref().map_or(&[], |p| &p.paths)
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
