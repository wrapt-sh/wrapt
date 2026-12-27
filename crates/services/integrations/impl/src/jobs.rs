//! Job kinds, the queue and the schedules of the service: the proactive token refresh, delivery
//! processing, sync, and the daily reconcile and purge (D12). The composition root registers each
//! `*_job` constructor's `(JobSpec, handler)` and each schedule.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::sdk::ConnectorError;
use wrapt_jobs::{
    JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, QueueSpec, StaticSchedule,
};

use crate::QUEUE;
use crate::connections::SYNC_KIND;
use crate::deliveries::PROCESS_DELIVERY_KIND;
use crate::refresh::REFRESH_KIND;
use crate::service::Integrations;
use crate::sync::SyncArgs;

/// The kind of the sweep that finds expiring credentials.
pub const REFRESH_SWEEP_KIND: &str = "integrations.refresh_sweep";

/// The queue every integrations job runs on: eight at a time across the cluster (D19).
#[must_use]
pub const fn queue_spec() -> QueueSpec {
    QueueSpec::new(QUEUE, 8)
}

/// The spec of `integrations.sync`, which `connect` enqueues for the backfill (handler:
/// [`sync_job`]; tests that only enqueue may register a no-op under this spec).
#[must_use]
pub const fn sync_job_spec() -> JobSpec {
    JobSpec {
        kind: SYNC_KIND,
        queue: QUEUE,
        max_attempts: 10,
        timeout: Duration::from_secs(120),
        critical: false,
    }
}

/// Maps a connector error to a job outcome (D11/D12).
#[must_use]
pub fn job_error(error: &ConnectorError, now: Timestamp) -> JobError {
    match error {
        ConnectorError::RateLimited { retry_after } => JobError::snooze(*retry_after),
        ConnectorError::Unavailable { until } => {
            // Wait until the breaker closes.
            let secs = u64::try_from(until.as_jiff().duration_since(now.as_jiff()).as_secs())
                .unwrap_or(1)
                .max(1);
            JobError::snooze(Duration::from_secs(secs))
        }
        ConnectorError::Transient(m) => JobError::retryable(m.clone()),
        ConnectorError::Unauthorized => JobError::retryable("unauthorized"),
        ConnectorError::InvalidGrant(m) => JobError::permanent("invalid_grant", m.clone()),
        ConnectorError::Revoked(m) => JobError::permanent("revoked", m.clone()),
        ConnectorError::NotFound => JobError::permanent("not_found", "not found"),
        ConnectorError::Permanent { code, message } => {
            JobError::permanent(static_code(code), message.clone())
        }
        _ => JobError::retryable("unknown connector error"),
    }
}

/// The short, stable code of a connector error, as stored on cursors and deliveries (never the
/// provider's message).
#[must_use]
pub fn error_code(error: &ConnectorError) -> String {
    match error {
        ConnectorError::Unauthorized => "unauthorized".to_owned(),
        ConnectorError::InvalidGrant(_) => "invalid_grant".to_owned(),
        ConnectorError::Revoked(_) => "revoked".to_owned(),
        ConnectorError::RateLimited { .. } => "rate_limited".to_owned(),
        ConnectorError::Unavailable { .. } => "unavailable".to_owned(),
        ConnectorError::Transient(_) => "transient".to_owned(),
        ConnectorError::NotFound => "not_found".to_owned(),
        ConnectorError::Permanent { code, .. } => code.chars().take(64).collect(),
        _ => "error".to_owned(),
    }
}

/// `JobError::permanent` wants a `'static` code; the stored set is closed.
fn static_code(code: &str) -> &'static str {
    match code {
        "bad_config" => "bad_config",
        "no_refresher" => "no_refresher",
        "connection_inactive" => "connection_inactive",
        "unknown_provider" => "unknown_provider",
        _ => "permanent",
    }
}

struct RefreshSweep(Integrations);

impl JobHandler for RefreshSweep {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            match self.0.refresh_sweep().await {
                Ok(count) => {
                    tracing::debug!(count, "integrations: refresh sweep");
                    Ok(())
                }
                Err(error) => {
                    tracing::warn!(%error, "integrations: refresh sweep failed");
                    Err(JobError::retryable("sweep"))
                }
            }
        })
    }
}

struct Refresh(Integrations);

#[derive(Deserialize)]
struct RefreshArgs {
    credential_id: Uuid,
}

impl JobHandler for Refresh {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: RefreshArgs = cx.args()?;
            self.0
                .refresh_credential(args.credential_id)
                .await
                .map_err(|e| job_error(&e, cx.cx().now()))
        })
    }
}

/// The proactive-refresh sweep: finds credentials that expire within 15 minutes.
#[must_use]
pub fn refresh_sweep_job(service: Integrations) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: REFRESH_SWEEP_KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(RefreshSweep(service)),
    )
}

/// Renews one credential series (`{credential_id}`, unique per credential).
#[must_use]
pub fn refresh_job(service: Integrations) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: REFRESH_KIND,
            queue: QUEUE,
            max_attempts: 5,
            timeout: Duration::from_secs(60),
            critical: false,
        },
        Arc::new(Refresh(service)),
    )
}

/// The sweep runs every five minutes and skips a run that overlaps the previous one.
#[must_use]
pub fn refresh_sweep_schedule() -> StaticSchedule {
    StaticSchedule {
        name: REFRESH_SWEEP_KIND,
        kind: REFRESH_SWEEP_KIND,
        cron: "*/5 * * * *",
        timezone: "UTC",
        args: json!({}),
        queue: None,
        misfire: Misfire::Skip,
        overlap: Overlap::Skip,
    }
}

struct ProcessDelivery(Integrations);

#[derive(Deserialize)]
struct DeliveryArgs {
    delivery_id: Uuid,
}

impl JobHandler for ProcessDelivery {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: DeliveryArgs = cx.args()?;
            self.0
                .process_delivery(args.delivery_id, cx.attempt(), cx.max_attempts())
                .await
        })
    }
}

/// Processes one stored webhook delivery (`{delivery_id}`; ordered per resource by the ingress).
#[must_use]
pub fn process_delivery_job(service: Integrations) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: PROCESS_DELIVERY_KIND,
            queue: QUEUE,
            max_attempts: 10,
            timeout: Duration::from_secs(120),
            critical: false,
        },
        Arc::new(ProcessDelivery(service)),
    )
}

struct Sync(Integrations);

impl JobHandler for Sync {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let args: SyncArgs = cx.args()?;
            self.0
                .run_sync(&args, cx.attempt(), cx.max_attempts())
                .await
        })
    }
}

/// Runs a stream's sync (`{connection_id, stream, mode}`, unique per connection and stream).
#[must_use]
pub fn sync_job(service: Integrations) -> (JobSpec, Arc<dyn JobHandler>) {
    (sync_job_spec(), Arc::new(Sync(service)))
}

/// The kind of the daily reconcile.
pub const RECONCILE_KIND: &str = "integrations.reconcile";

struct Reconcile(Integrations);

impl JobHandler for Reconcile {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.0.run_reconcile().await.map_err(|e| {
                tracing::warn!(error = %e, "integrations: reconcile failed");
                JobError::retryable("reconcile")
            })
        })
    }
}

/// The daily reconcile: rediscovery, then a `reconcile` sync per active connection and stream.
#[must_use]
pub fn reconcile_job(service: Integrations) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: RECONCILE_KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(600),
            critical: false,
        },
        Arc::new(Reconcile(service)),
    )
}

/// The kind of the poll that enqueues incremental syncs of polled streams.
pub const POLL_KIND: &str = "integrations.poll";

struct Poll(Integrations);

impl JobHandler for Poll {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            self.0.run_poll().await.map_err(|e| {
                tracing::warn!(error = %e, "integrations: poll failed");
                JobError::retryable("poll")
            })
        })
    }
}

/// The poll: an incremental sync for every due, idle polled stream (ADR-0047 section 4).
#[must_use]
pub fn poll_job(service: Integrations) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: POLL_KIND,
            queue: QUEUE,
            max_attempts: 1,
            timeout: Duration::from_secs(55),
            critical: false,
        },
        Arc::new(Poll(service)),
    )
}

/// `* * * * *` UTC (every minute). A missed run fires once on recovery; a run that overlaps the
/// previous one is skipped.
#[must_use]
pub fn poll_schedule() -> StaticSchedule {
    StaticSchedule {
        name: POLL_KIND,
        kind: POLL_KIND,
        cron: "* * * * *",
        timezone: "UTC",
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// The kind of the issued-token job: due revocations, expiry and the stale-token sweep.
pub const ISSUED_TOKENS_KIND: &str = "integrations.issued_tokens";

struct IssuedTokens(Integrations);

impl JobHandler for IssuedTokens {
    fn run<'a>(&'a self, _cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            match self.0.run_issued_tokens().await {
                Ok(run) => {
                    tracing::debug!(?run, "integrations: issued tokens");
                    Ok(())
                }
                Err(error) => {
                    tracing::warn!(%error, "integrations: issued tokens failed");
                    Err(JobError::retryable("issued_tokens"))
                }
            }
        })
    }
}

/// Revokes issued provider tokens that are due, settles expired ones and sweeps live restricted
/// tokens for stale ones (ADR-0057 control 6). Never deletes rows.
#[must_use]
pub fn issued_tokens_job(service: Integrations) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: ISSUED_TOKENS_KIND,
            queue: QUEUE,
            max_attempts: 1,
            timeout: Duration::from_secs(55),
            critical: false,
        },
        Arc::new(IssuedTokens(service)),
    )
}

/// `* * * * *` UTC (every minute). A missed run fires once on recovery; a run that overlaps the
/// previous one is skipped.
#[must_use]
pub fn issued_tokens_schedule() -> StaticSchedule {
    StaticSchedule {
        name: ISSUED_TOKENS_KIND,
        kind: ISSUED_TOKENS_KIND,
        cron: "* * * * *",
        timezone: "UTC",
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}

/// `17 3 * * *` UTC. A missed run fires once on recovery.
#[must_use]
pub fn reconcile_schedule() -> StaticSchedule {
    StaticSchedule {
        name: RECONCILE_KIND,
        kind: RECONCILE_KIND,
        cron: "17 3 * * *",
        timezone: "UTC",
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
