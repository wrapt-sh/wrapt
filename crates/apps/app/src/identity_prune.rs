//! `identity.tokens.prune` (AG3 plan D7): deletes agent tokens and service-account tokens that
//! expired more than 24 hours ago, and gateway tickets, daily. Agent tokens live 30 minutes and are minted every
//! 30 seconds or so per running sandbox, so without it the table only grows.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_core::time::Clock;
use wrapt_identity::Identity;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

/// The job kind and the schedule's name.
pub(crate) const KIND: &str = "identity.tokens.prune";
const QUEUE: &str = "maintenance";

struct TokenPrune {
    identity: Identity,
    clock: Arc<dyn Clock>,
}

impl JobHandler for TokenPrune {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system("identity.tokens.prune", self.clock.clone());
            let report = self
                .identity
                .prune_tokens(&cx)
                .await
                .map_err(|_| JobError::retryable("could not delete expired tokens"))?;
            tracing::info!(
                agent_tokens = report.agent_tokens,
                service_account_tokens = report.service_account_tokens,
                tickets = report.tickets,
                desktop_logins = report.desktop_logins,
                "pruned expired tokens"
            );
            Ok(())
        })
    }
}

/// The kind and its handler.
pub(crate) fn job(identity: Identity, clock: Arc<dyn Clock>) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(10 * 60),
            critical: false,
        },
        Arc::new(TokenPrune { identity, clock }),
    )
}

/// Daily at 03:31 UTC (after `http.idempotency.purge` at 03:23), once after a missed fire, never
/// overlapping.
pub(crate) fn schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "31 3 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// The retention job kind (retention plan D2) and the schedule's name.
pub(crate) const RETENTION_KIND: &str = "identity.retention_logs";

struct RetentionLogs {
    identity: Identity,
    clock: Arc<dyn Clock>,
    config: RetentionConfig,
}

impl JobHandler for RetentionLogs {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let cx = Ctx::system(RETENTION_KIND, self.clock.clone());
            let report = self
                .identity
                .purge_logs(&cx, &self.config)
                .await
                .map_err(|_| JobError::retryable("could not delete ended sessions and tokens"))?;
            tracing::info!(
                cli_logins = report.cli_logins.deleted,
                sessions = report.sessions.deleted,
                pats = report.pats.deleted,
                agent_tokens = report.agent_tokens.deleted,
                agent_grants = report.agent_grants.deleted,
                "deleted ended sessions, tokens and grants"
            );
            Ok(())
        })
    }
}

/// The retention kind and its handler.
pub(crate) fn retention_job(
    identity: Identity,
    clock: Arc<dyn Clock>,
    config: RetentionConfig,
) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: RETENTION_KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(RetentionLogs {
            identity,
            clock,
            config,
        }),
    )
}

/// Daily at 03:59 UTC, once after a missed fire, never overlapping.
pub(crate) fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: RETENTION_KIND,
        cron: "59 3 * * *",
        timezone: "UTC",
        kind: RETENTION_KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
