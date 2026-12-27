//! The `DbtRunner` seam (plan DT7c D12, ADR-0073 section 4): how a dbt invocation is started,
//! watched and collected. The Docker runner lives in `wrapt-app`; [`NoRunner`] is the default
//! when `[revenue.dbt] runner = "none"`, and the scripted fake is in [`testing`](crate::testing).

use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Deserialize;

/// What dbt is asked to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbtCommand {
    /// `dbt run`: build every model.
    Run,
    /// `dbt test --select <select>` (the critical tests of an incremental build).
    Test {
        /// The dbt selector, `tag:critical`.
        select: String,
    },
    /// `dbt build --exclude <exclude>` (the nightly build: models and every test).
    Build {
        /// The dbt exclusion, `tag:real_data` on synthetic data.
        exclude: String,
    },
}

impl DbtCommand {
    /// The dbt arguments of the command.
    #[must_use]
    pub fn args(&self) -> Vec<String> {
        match self {
            Self::Run => vec!["run".to_owned()],
            Self::Test { select } => vec!["test".to_owned(), "--select".to_owned(), select.clone()],
            Self::Build { exclude } => {
                vec!["build".to_owned(), "--exclude".to_owned(), exclude.clone()]
            }
        }
    }
}

/// One dbt invocation against one build database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbtInvocation {
    /// The build database dbt writes to (`DBT_BUILD_SCHEMA`).
    pub build_db: String,
    /// The command.
    pub command: DbtCommand,
    /// dbt `--vars`: `raw_cutoff` (UTC, `YYYY-MM-DD HH:MM:SS`) and the methodology variables.
    pub vars: BTreeMap<String, String>,
    /// The reporting time zone of the session (`DBT_REPORTING_TIMEZONE`).
    pub timezone: String,
    /// ClickHouse session settings of the build (isolation, ADR-0073 section 4), by setting name.
    pub settings: BTreeMap<String, String>,
}

/// The isolation settings of a build's ClickHouse session (plan D3).
#[must_use]
pub fn isolation_settings() -> BTreeMap<String, String> {
    [
        ("max_threads", "8"),
        // 16 GiB.
        ("max_memory_usage", "17179869184"),
        ("priority", "10"),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v.to_owned()))
    .collect()
}

/// A started invocation, as the runner names it (the Docker runner: the container name).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct RunnerHandle(pub String);

/// Where an invocation is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunnerState {
    /// Still executing.
    Running,
    /// Finished with this process exit code (0: success).
    Exited {
        /// The exit code.
        code: i32,
    },
}

/// The two files dbt leaves in `target/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Artefacts {
    /// `manifest.json`.
    pub manifest: Vec<u8>,
    /// `run_results.json`.
    pub run_results: Vec<u8>,
}

/// Why a runner call failed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RunnerError {
    /// No runner is configured (`runner = "none"`).
    #[error("no dbt runner is configured")]
    Unavailable,
    /// The runner works and does not know the invocation: its container was removed, or the
    /// service that ran it restarted. Nothing of it runs any more.
    #[error("the dbt runner no longer has the invocation")]
    Lost,
    /// The runner could not do what was asked (Docker refused, the service does not answer, ...).
    #[error("the dbt runner failed: {0}")]
    Failed(String),
}

/// Starts dbt, watches it and collects its artefacts. `start` returns at once; the workflow polls.
#[async_trait]
pub trait DbtRunner: Send + Sync {
    /// Whether builds can run at all (the status shows it; the tick and `POST /builds` need it).
    fn configured(&self) -> bool;

    /// Whether the runner would take an invocation now. A runner that cannot be asked cheaply is
    /// taken at its configuration's word.
    ///
    /// # Errors
    /// [`RunnerError::Unavailable`] without a runner, [`RunnerError::Failed`] when it does not
    /// answer or refuses this server.
    async fn check(&self) -> Result<(), RunnerError> {
        if self.configured() {
            Ok(())
        } else {
            Err(RunnerError::Unavailable)
        }
    }

    /// Starts the invocation.
    ///
    /// # Errors
    /// [`RunnerError::Unavailable`] without a runner, [`RunnerError::Failed`] otherwise.
    async fn start(&self, invocation: DbtInvocation) -> Result<RunnerHandle, RunnerError>;

    /// Whether the invocation still runs, and its exit code once it does not.
    ///
    /// # Errors
    /// [`RunnerError::Lost`] when the runner is sure that the invocation is gone,
    /// [`RunnerError::Failed`] when it cannot tell.
    async fn poll(&self, handle: &RunnerHandle) -> Result<RunnerState, RunnerError>;

    /// `manifest.json` and `run_results.json` of a finished invocation.
    ///
    /// # Errors
    /// [`RunnerError::Failed`] when the files cannot be read.
    async fn artefacts(&self, handle: &RunnerHandle) -> Result<Artefacts, RunnerError>;

    /// Removes the invocation's resources; harmless when they are gone.
    ///
    /// # Errors
    /// [`RunnerError::Failed`] when removal fails.
    async fn cleanup(&self, handle: &RunnerHandle) -> Result<(), RunnerError>;

    /// Stops every invocation of the build database `build_db` and returns once none runs any
    /// more (the plugin purge, ADR-0115: a detached invocation outlives a cancelled job, so it
    /// must end before the warehouse is deleted). Harmless when the runner can check and nothing
    /// runs.
    ///
    /// # Errors
    /// [`RunnerError::Unavailable`] when the runner cannot check (no runner is configured);
    /// [`RunnerError::Failed`] when an invocation could not be stopped or still runs.
    async fn stop(&self, build_db: &str) -> Result<(), RunnerError>;
}

/// The runner of `runner = "none"`: nothing is configured and starting fails at once.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoRunner;

#[async_trait]
impl DbtRunner for NoRunner {
    fn configured(&self) -> bool {
        false
    }

    async fn start(&self, _invocation: DbtInvocation) -> Result<RunnerHandle, RunnerError> {
        Err(RunnerError::Unavailable)
    }

    async fn poll(&self, _handle: &RunnerHandle) -> Result<RunnerState, RunnerError> {
        Err(RunnerError::Unavailable)
    }

    async fn artefacts(&self, _handle: &RunnerHandle) -> Result<Artefacts, RunnerError> {
        Err(RunnerError::Unavailable)
    }

    async fn cleanup(&self, _handle: &RunnerHandle) -> Result<(), RunnerError> {
        Ok(())
    }

    async fn stop(&self, _build_db: &str) -> Result<(), RunnerError> {
        // Not a no-op: with no runner configured nothing can tell whether a detached invocation of
        // an earlier configuration survived, so the purge must not take silence for an end.
        Err(RunnerError::Unavailable)
    }
}

/// The counts a build records, read from `run_results.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSummary {
    /// Models (and seeds, snapshots) that succeeded.
    pub models_ok: i64,
    /// Models that failed or were skipped because an upstream model failed.
    pub models_failed: i64,
    /// Tests that passed.
    pub tests_passed: i64,
    /// Tests that failed or errored.
    pub tests_failed: i64,
    /// Tests that passed with a warning.
    pub tests_warned: i64,
    /// Names of the failed tests, in file order.
    pub failed_tests: Vec<String>,
}

/// `run_results.json` is not the file dbt writes.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("run_results.json is not valid: {0}")]
pub struct RunResultsError(String);

#[derive(Deserialize)]
struct RunResults {
    results: Vec<NodeResult>,
}

#[derive(Deserialize)]
struct NodeResult {
    status: String,
    unique_id: String,
}

/// Reads the counts from `run_results.json`. A node is a test when its `unique_id` starts with
/// `test.`; its name is the third segment (`test.<project>.<name>.<hash>`).
///
/// # Errors
/// [`RunResultsError`] when the bytes are not a dbt result file.
pub fn parse_run_results(bytes: &[u8]) -> Result<RunSummary, RunResultsError> {
    let parsed: RunResults =
        serde_json::from_slice(bytes).map_err(|e| RunResultsError(e.to_string()))?;
    let mut summary = RunSummary::default();
    for node in parsed.results {
        let is_test = node.unique_id.starts_with("test.");
        match (is_test, node.status.as_str()) {
            (true, "pass") => summary.tests_passed += 1,
            (true, "warn") => summary.tests_warned += 1,
            (true, "fail" | "error") => {
                summary.tests_failed += 1;
                let name = node.unique_id.split('.').nth(2).unwrap_or(&node.unique_id);
                summary.failed_tests.push(name.to_owned());
            }
            (false, "success" | "pass") => summary.models_ok += 1,
            (false, "error" | "fail" | "skipped") => summary.models_failed += 1,
            _ => {}
        }
    }
    Ok(summary)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counts_models_and_tests_by_status() {
        let json = br#"{"metadata":{},"results":[
            {"status":"success","unique_id":"model.harness_revenue.mrr_daily"},
            {"status":"success","unique_id":"model.harness_revenue.customers"},
            {"status":"error","unique_id":"model.harness_revenue.cohorts"},
            {"status":"skipped","unique_id":"model.harness_revenue.facts"},
            {"status":"pass","unique_id":"test.harness_revenue.mrr_matches.abc123"},
            {"status":"pass","unique_id":"test.harness_revenue.no_negative.def456"},
            {"status":"warn","unique_id":"test.harness_revenue.soft.0a1b"},
            {"status":"fail","unique_id":"test.harness_revenue.ledger_sums.9f9f"},
            {"status":"error","unique_id":"test.harness_revenue.broken_sql.1234"}
        ]}"#;
        let summary = parse_run_results(json).unwrap();
        assert_eq!(
            summary,
            RunSummary {
                models_ok: 2,
                models_failed: 2,
                tests_passed: 2,
                tests_failed: 2,
                tests_warned: 1,
                failed_tests: vec!["ledger_sums".to_owned(), "broken_sql".to_owned()],
            }
        );
    }

    #[test]
    fn a_file_that_is_not_run_results_is_an_error() {
        assert!(parse_run_results(b"not json").is_err());
        assert!(parse_run_results(br#"{"nodes":{}}"#).is_err());
    }

    #[test]
    fn commands_render_their_dbt_arguments() {
        assert_eq!(DbtCommand::Run.args(), ["run"]);
        assert_eq!(
            DbtCommand::Test {
                select: "tag:critical".into()
            }
            .args(),
            ["test", "--select", "tag:critical"]
        );
        assert_eq!(
            DbtCommand::Build {
                exclude: "tag:real_data".into()
            }
            .args(),
            ["build", "--exclude", "tag:real_data"]
        );
    }

    #[test]
    fn isolation_matches_the_plan() {
        let s = isolation_settings();
        assert_eq!(s["max_threads"], "8");
        assert_eq!(s["max_memory_usage"], (16_u64 << 30).to_string());
        assert_eq!(s["priority"], "10");
    }
}
