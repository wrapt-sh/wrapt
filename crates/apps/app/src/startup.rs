//! [`App::startup_checks`]: the database matches the binary before anything listens or claims
//! (plan D9).

use std::fmt;

use wrapt_core::Ctx;
use wrapt_db::Schema;
use wrapt_db::migrate::{VersionCheckError, check_versions};
use wrapt_jobs::{CheckReport, JobsError};

use crate::App;

/// One reason startup is refused.
#[derive(Debug)]
pub enum StartupProblem {
    /// The migrations do not match (the operator runs `wrapt-server migrate`).
    Versions(VersionCheckError),
    /// `Graph::sync_registry` failed.
    GraphSync(wrapt_graph::GraphError),
    /// `Graph::check_database` found problems.
    Graph(wrapt_graph::StartupCheckError),
    /// `Events::check_database` found problems (including the platform writers' grants).
    Events(wrapt_events::StartupCheckError),
    /// `wrapt_jobs::check_database` found problems.
    JobsGrants(wrapt_jobs::StartupCheckError),
    /// `Jobs::check` or `Jobs::check_queues` refused (a queue row is missing: `Jobs::sync` has
    /// not run).
    JobsReconcile(JobsError),
    /// The ClickHouse ledger is behind or differs from this binary's migrations (the operator
    /// runs `wrapt-server migrate`).
    ClickHouse(String),
    /// The first-project passes failed: the members of Default, or its currency (a CRM pipeline
    /// whose currency differs from the stored one stops start-up, ADR-0112 "Currency").
    Projects(String),
}

impl fmt::Display for StartupProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Versions(e) => write!(f, "{e}"),
            Self::GraphSync(e) => write!(f, "the graph registry could not be synced: {e}"),
            Self::Graph(e) => write!(f, "{e}"),
            Self::Events(e) => write!(f, "{e}"),
            Self::JobsGrants(e) => write!(f, "{e}"),
            Self::ClickHouse(message) | Self::Projects(message) => write!(f, "{message}"),
            Self::JobsReconcile(e) => write!(
                f,
                "the jobs definitions are not reconciled ({e}); run `wrapt-server migrate`"
            ),
        }
    }
}

/// Every problem the startup checks found.
#[derive(Debug, thiserror::Error)]
pub struct StartupError {
    /// What is wrong; never empty.
    pub problems: Vec<StartupProblem>,
}

impl fmt::Display for StartupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "startup checks failed ({} problem(s))",
            self.problems.len()
        )?;
        for problem in &self.problems {
            write!(f, "\n- {problem}")?;
        }
        Ok(())
    }
}

/// What the ClickHouse startup check found when it did not stop startup.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum ClickHouseStatus {
    /// `[clickhouse]` resolves to no URL.
    #[default]
    NotConfigured,
    /// Every registered schema is applied. `newer` lists applied versions this binary does not
    /// embed (a newer binary migrated; a rollback tolerates it, ADR-0003).
    Current {
        /// Applied versions this binary does not embed, over all schemas.
        newer: Vec<u64>,
    },
    /// The server could not be reached; the process starts anyway (ClickHouse is optional in
    /// development, ADR-0092).
    Unreachable {
        /// The configured URL.
        url: String,
    },
}

/// What the checks found that does not stop startup.
#[derive(Debug, Clone, Default)]
pub struct StartupReport {
    /// The ClickHouse check's outcome.
    pub clickhouse: ClickHouseStatus,
    /// Differences between this binary's queues and schedules and the stored ones (logged as
    /// warnings: an N-1 binary may run against a newer definition).
    pub jobs: CheckReport,
    /// Live CRM deals that hold a value only because the retired per-unit rate gave it (logged
    /// as an error with the operator's action; never stops start-up).
    pub fallback_priced_deals: u64,
}

/// The error the start-up logs for `count` fallback-priced deals, or `None` for zero.
#[must_use]
pub fn fallback_priced_deals_message(count: u64) -> Option<String> {
    (count > 0).then(|| {
        format!(
            "{count} CRM deal(s) hold a value that came from the retired per-unit rate (no price, \
             not typed). They keep their value but no longer follow the company's size; on the \
             CRM pricing screen set a manual value or pick a Stripe price for each (ADR-0111 CP3c)"
        )
    })
}

impl App {
    /// The ClickHouse check (DT2 plan D6): `check` for every registered schema. Behind or modified
    /// is a problem; newer versions are tolerated (rollback); an unreachable server is
    /// one warning.
    async fn check_clickhouse(&self, problems: &mut Vec<StartupProblem>) -> ClickHouseStatus {
        use wrapt_clickhouse::migrate::{MigrateError, SchemaState, check};

        let Some(ch) = &self.platform.clickhouse else {
            tracing::info!("clickhouse: not configured, analytics store skipped");
            return ClickHouseStatus::NotConfigured;
        };
        let mut all_newer = Vec::new();
        for spec in &self.clickhouse_schemas {
            match check(ch, spec, ch.databases()).await {
                Ok(SchemaState::Current { newer }) => {
                    if newer.is_empty() {
                        tracing::info!(owner = spec.owner, "clickhouse schema is current");
                    } else {
                        tracing::info!(
                            owner = spec.owner,
                            ?newer,
                            "clickhouse schema is current; it holds versions this binary does \
                             not embed (a newer release migrated it; rollback tolerated)"
                        );
                    }
                    all_newer.extend(newer);
                }
                Ok(SchemaState::Behind { pending }) => {
                    problems.push(StartupProblem::ClickHouse(format!(
                        "the ClickHouse schema `{}` at {} is behind: migrations {pending:?} are \
                         not applied; run `wrapt-server migrate`",
                        spec.owner,
                        ch.url()
                    )));
                }
                Ok(SchemaState::Modified { versions }) => {
                    problems.push(StartupProblem::ClickHouse(format!(
                        "the ClickHouse schema `{}` at {} was modified after it ran: migrations \
                         {versions:?} differ from this binary's files; run `wrapt-server \
                         migrate` from the release that applied them",
                        spec.owner,
                        ch.url()
                    )));
                }
                Err(MigrateError::ClickHouse(e)) if e.is_unreachable() => {
                    tracing::warn!(
                        url = ch.url(),
                        "clickhouse is configured but unreachable; the analytics store is \
                         unavailable until it is started"
                    );
                    return ClickHouseStatus::Unreachable {
                        url: ch.url().to_owned(),
                    };
                }
                Err(e) => problems.push(StartupProblem::ClickHouse(format!(
                    "the ClickHouse schema `{}` at {} cannot be checked: {e}",
                    spec.owner,
                    ch.url()
                ))),
            }
        }
        ClickHouseStatus::Current { newer: all_newer }
    }

    /// Runs the startup checks.
    ///
    /// 1. `check_versions`: the migrations match this binary. When this fails the other checks
    ///    cannot mean anything, so they are skipped and the version problems are returned alone.
    /// 2. `Graph::sync_registry`, then `Graph::check_database`.
    /// 3. `Events::check_database` over the module schemas and platform writers (their roles
    ///    write the security audit).
    /// 4. `wrapt_jobs::check_database` over the module schemas and mail (its role enqueues).
    /// 5. `Jobs::check` (the server and a worker without a queue list) or `Jobs::check_queues`
    ///    (a worker with `served_queues`).
    ///
    /// # Errors
    /// [`StartupError`] with every problem of the checks that ran.
    pub async fn startup_checks(
        &self,
        served_queues: Option<&[&str]>,
    ) -> Result<StartupReport, StartupError> {
        let platform = &self.platform;
        let db = &platform.db;
        if let Err(error) = check_versions(db, &self.plan).await {
            return Err(StartupError {
                problems: vec![StartupProblem::Versions(error)],
            });
        }

        let mut problems = Vec::new();
        let cx = Ctx::system("startup", platform.clock.clone());
        match platform.graph.sync_registry(db, &cx).await {
            Ok(()) => {
                if let Err(e) = platform.graph.check_database(db, &cx).await {
                    problems.push(StartupProblem::Graph(e));
                }
            }
            Err(e) => problems.push(StartupProblem::GraphSync(e)),
        }

        let mut writers = self.module_schemas();
        writers.push(wrapt_identity::SCHEMA);
        writers.push(wrapt_settings::SCHEMA);
        writers.push(wrapt_events::SCHEMA);
        writers.push(wrapt_jobs::SCHEMA);
        if let Err(e) = platform.events.check_database(db, &writers).await {
            problems.push(StartupProblem::Events(e));
        }
        // The projects registry never enqueues a job, so it holds no `jobs` grants (least
        // privilege); every other module and service does.
        let mut enqueuers: Vec<Schema> = self.job_enqueuer_schemas();
        enqueuers.push(wrapt_mail::SCHEMA);
        if let Err(e) = self.jobs.check_database(db, &enqueuers).await {
            problems.push(StartupProblem::JobsGrants(e));
        }

        let mut report = StartupReport::default();
        let checked = match served_queues {
            Some(queues) if !queues.is_empty() => self.jobs.check_queues(db, queues).await,
            _ => self.jobs.check(db).await,
        };
        match checked {
            Ok(found) => {
                for (what, names) in [
                    ("queue limits differ", &found.queue_limits_differ),
                    ("schedule definitions differ", &found.schedules_differ),
                    ("schedules have no row", &found.schedules_missing),
                    ("schedules are disabled", &found.schedules_disabled),
                ] {
                    if !names.is_empty() {
                        tracing::warn!(?names, "jobs check: {what}");
                    }
                }
                report.jobs = found;
            }
            Err(e) => problems.push(StartupProblem::JobsReconcile(e)),
        }

        report.clickhouse = self.check_clickhouse(&mut problems).await;

        // The first project's members and currency, once the graph and every module are
        // registered (idempotent; skipped when an earlier check failed so one root cause is
        // reported).
        if problems.is_empty()
            && let Err(message) = crate::services::projects::initialize(platform).await
        {
            problems.push(StartupProblem::Projects(message));
        }
        if problems.is_empty()
            && let Err(message) =
                Box::pin(crate::services::projects::activate_when_ready(platform)).await
        {
            // Never stops start-up: the hourly job retries.
            tracing::warn!(%message, "projects isolation was not switched on");
        }

        // Deals that only held a value through the retired per-unit rate (ADR-0111 "CP3c"): keep
        // them, say so, never stop start-up over a recoverable condition.
        #[cfg(feature = "bundled-plugins")]
        if problems.is_empty() {
            match crate::modules::crm::stored_amounts(platform)
                .fallback_priced_deals()
                .await
            {
                Ok(count) => {
                    report.fallback_priced_deals = count;
                    if let Some(message) = fallback_priced_deals_message(count) {
                        tracing::error!(count, "{message}");
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the fallback-priced deals could not be counted");
                }
            }
        }

        if problems.is_empty() {
            Ok(report)
        } else {
            for problem in &problems {
                tracing::error!("{problem}");
            }
            Err(StartupError { problems })
        }
    }
}
