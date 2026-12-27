//! Hourly expiry of reviewable pending proposals, including deleted/merged targets.
use super::repo;
use crate::{LateDeps, ShellDeps, inbox::internal};
use futures_core::future::BoxFuture;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{JobCtx, JobError, JobHandler, JobSpec, Misfire, Overlap, StaticSchedule};
use wrapt_shell_api::{ProposalState, ShellError};
const KIND: &str = "review.expire";
/// The maintenance expiry job's registration.
#[must_use]
pub fn expire_job(late: LateDeps) -> (JobSpec, Arc<dyn JobHandler>) {
    (
        JobSpec {
            kind: KIND,
            queue: "maintenance",
            max_attempts: 3,
            timeout: Duration::from_secs(300),
            critical: false,
        },
        Arc::new(Expire { late }),
    )
}
/// At minute 17 of every hour, without overlapping executions.
#[must_use]
pub fn expire_schedule() -> StaticSchedule {
    StaticSchedule {
        name: KIND,
        cron: "17 * * * *",
        timezone: "UTC",
        kind: KIND,
        args: json!({}),
        queue: None,
        misfire: Misfire::RunOnce,
        overlap: Overlap::Skip,
    }
}
struct Expire {
    late: LateDeps,
}
impl JobHandler for Expire {
    fn run<'a>(&'a self, cx: &'a JobCtx) -> BoxFuture<'a, Result<(), JobError>> {
        Box::pin(async move {
            let deps = self
                .late
                .get()
                .ok_or_else(|| JobError::retryable("the shell is not wired yet"))?;
            run(deps, cx)
                .await
                .map_err(|e| JobError::retryable(e.to_string()))
        })
    }
}
async fn run(deps: &ShellDeps, job: &JobCtx) -> Result<(), ShellError> {
    let cx = Ctx::system(KIND, deps.clock.clone());
    for _ in 0..50 {
        if job.cancelled().is_cancelled() {
            return Err(ShellError::Unavailable("cancelled".into()));
        }
        let mut tx = Tx::begin(&deps.db, crate::SCHEMA, &cx)
            .await
            .map_err(internal)?;
        let ids: Vec<uuid::Uuid> = sqlx::query_scalar(
            "SELECT id FROM shell.proposal WHERE state='pending' AND NOT test \
             AND decided_by IS NULL AND op IS NULL AND expires_at <= $1 \
             ORDER BY expires_at, id LIMIT 200",
        )
        .bind(cx.now())
        .fetch_all(&mut *tx)
        .await
        .map_err(internal)?;
        tx.rollback().await.map_err(internal)?;
        for id in &ids {
            let mut tx = Tx::begin(&deps.db, crate::SCHEMA, &cx)
                .await
                .map_err(internal)?;
            let row: Option<repo::Row> = sqlx::query_as(
                "SELECT * FROM shell.proposal WHERE id=$1 AND state='pending' AND NOT test \
                 AND decided_by IS NULL AND op IS NULL AND expires_at <= $2 \
                 FOR UPDATE SKIP LOCKED",
            )
            .bind(id)
            .bind(cx.now())
            .fetch_optional(&mut *tx)
            .await
            .map_err(internal)?;
            if let Some(row) = row {
                repo::transition(
                    deps,
                    &mut tx,
                    &cx,
                    row.id,
                    ProposalState::Pending,
                    ProposalState::Expired,
                    None,
                )
                .await?;
                super::inbox::resolve(deps, &mut tx, &row).await?;
            }
            tx.commit().await.map_err(internal)?;
        }
        if ids.len() < 200 {
            break;
        }
    }
    Ok(())
}
