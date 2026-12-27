//! Retention of retired Web Push keys (retention plan D2): the job kind `shell.retention_logs`.
//!
//! `shell.push_vapid_key` (`shell_push_vapid_key_days`, 30): rotation retires the active key and
//! deletes the subscriptions bound to it in the same transaction, so a retired key has no reader.
//! Its private key is secret material, so it goes 30 days after `retired_at`. The active key
//! (`retired_at IS NULL`) is never touched, and a retired key that a subscription still
//! references (the foreign key) stays until the subscription is gone.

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
pub const KIND: &str = "shell.retention_logs";
const QUEUE: &str = "maintenance";

const PUSH_VAPID_KEY: Rule = Rule::new(SCHEMA, "push_vapid_key", "retired_at").only_where(
    "retired_at IS NOT NULL \
     AND NOT EXISTS (SELECT 1 FROM shell.push_subscription s WHERE s.vapid_key_id = push_vapid_key.id)",
);

/// What one run deleted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Report {
    /// `shell.push_vapid_key` rows.
    pub push_vapid_keys: Purged,
}

/// Deletes retired push keys past `shell_push_vapid_key_days`. A horizon of 0 keeps them.
///
/// # Errors
/// A database error. Batches already committed stay deleted.
pub async fn purge_logs(
    db: &Db,
    cx: &Ctx,
    config: &RetentionConfig,
) -> Result<Report, RetentionError> {
    Ok(Report {
        push_vapid_keys: PUSH_VAPID_KEY
            .purge(db, cx, config.shell_push_vapid_key_days, None)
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
                .map_err(|_| JobError::retryable("could not delete retired push keys"))?;
            tracing::info!(
                push_vapid_keys = report.push_vapid_keys.deleted,
                "deleted retired push keys"
            );
            Ok(())
        })
    }
}

/// The `shell.retention_logs` kind and its handler.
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

/// Daily at 02:29 UTC, once after a missed fire, never overlapping.
#[must_use]
pub fn retention_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "29 2 * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
