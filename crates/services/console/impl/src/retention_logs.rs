//! Retention of tunnel and preview history (retention plan D1): the job kind
//! `console.retention_logs`.
//!
//! * `console.tunnel` (`console_tunnel_days`, 365): one row per sandbox and machine, refreshed by
//!   every heartbeat in `last_seen_at`. A tunnel that still heartbeats is never old; one not seen
//!   for a year is a dead registration.
//! * `console.preview` (`console_preview_days`, 365): one row per exposed port, refreshed by every
//!   machine report in `last_seen_at`. A port a person opened inside the horizon stays too
//!   (`last_access_at`), even when the machine stopped reporting it.
//!
//! No foreign key links the two tables or points into either; each key decides its own table.

use std::sync::Arc;
use std::time::Duration;

use futures_core::future::BoxFuture;
use serde_json::json;
use wrapt_config::RetentionConfig;
use wrapt_core::Ctx;
use wrapt_db::Db;
use wrapt_db::retention::{Purged, RetentionError, Rule};
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};

use crate::SCHEMA;

/// The job kind and the schedule's name.
pub const KIND: &str = "console.retention_logs";
const QUEUE: &str = "maintenance";

const TUNNEL: Rule = Rule::new(SCHEMA, "tunnel", "last_seen_at");
const PREVIEW: Rule = Rule::new(SCHEMA, "preview", "last_seen_at")
    .only_where("(last_access_at IS NULL OR last_access_at < $1)");

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `console.tunnel` rows.
    pub tunnels: Purged,
    /// `console.preview` rows.
    pub previews: Purged,
}

/// Deletes tunnel and preview history past `console_tunnel_days` and `console_preview_days`. A
/// horizon of 0 keeps that table.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, RetentionError> {
    Ok(Report {
        tunnels: TUNNEL
            .purge(db, cx, config.console_tunnel_days, None)
            .await?,
        previews: PREVIEW
            .purge(db, cx, config.console_preview_days, None)
            .await?,
    })
}

struct RetentionLogs {
    config: RetentionConfig,
}

impl JobHandler for RetentionLogs {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let report = purge_logs(cx.db(), cx.cx(), &self.config)
                .await
                .map_err(|_| JobError::retryable("could not delete old tunnels and previews"))?;
            tracing::info!(
                tunnels = report.tunnels.deleted,
                previews = report.previews.deleted,
                "deleted old tunnel and preview history"
            );
            Ok(())
        })
    }
}

/// The `console.retention_logs` kind and its handler.
#[must_use]
pub fn retention_job(config: RetentionConfig) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: QUEUE,
            max_attempts: 3,
            timeout: Duration::from_secs(30 * 60),
            critical: false,
        },
        Arc::new(RetentionLogs { config }),
    )
}

/// Daily at 02:19 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "19 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
