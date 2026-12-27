//! The retention sweeper (plan D5, D6): `privacy.sweep` plans one `privacy.expire` per handler
//! with the cutoffs of its `Sweeper` rules (the rule default, or the audited override), and each
//! expire job calls the handler with a fresh legal-hold snapshot.

use std::collections::BTreeMap;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_core::time::Timestamp;
use wrapt_jobs::JobDraft;
use wrapt_privacy_api::{Cutoffs, Enforcement, ExpireReport, LegalHolds, PrivacyCtx, Retention};

use crate::error::AdminResult;
use crate::jobs::EXPIRE_KIND;
use crate::rows::clip;
use crate::service::Privacy;
use wrapt_privacy_api::SweepView;

/// What one run of an expire job came to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpireOutcome {
    /// The handler ran and the report is stored.
    Done,
    /// Nothing to do: the row is done already, or gone.
    Skipped,
    /// The handler was unavailable; run again with backoff.
    Retry,
    /// The handler failed for good.
    Failed,
}

impl Privacy {
    /// Plans a sweep: a new run id, one `privacy.sweep` row (pending, with the cutoffs) and one
    /// `privacy.expire` job for every registry entry that has a handler.
    ///
    /// # Errors
    /// [`PrivacyAdminError::Unavailable`] before the registry and the jobs are bound.
    pub async fn plan_sweep(&self) -> AdminResult<Uuid> {
        let registry = self.registry()?.clone();
        let jobs = self.jobs()?;
        let now = self.now();
        let run_id = Uuid::now_v7();
        let mut tx = self.begin(&self.system_cx()).await?;
        let overrides: Vec<(String, i32)> =
            sqlx::query_as("SELECT rule, days FROM privacy.retention_override")
                .fetch_all(&mut *tx)
                .await?;
        let overrides: BTreeMap<String, i32> = overrides.into_iter().collect();
        for entry in registry.entries() {
            if entry.handler.is_none() {
                continue;
            }
            let mut before: BTreeMap<String, Timestamp> = BTreeMap::new();
            for rule in entry
                .retention
                .iter()
                .filter(|r| matches!(r.enforcement, Enforcement::Sweeper))
            {
                let retention = overrides.get(rule.key).map_or(rule.default, |days| {
                    Retention::Days(u32::try_from(*days).unwrap_or(u32::MAX))
                });
                if let Some(cutoff) = retention.cutoff_from(now) {
                    before.insert(rule.key.to_owned(), cutoff);
                }
            }
            let cutoffs = Cutoffs {
                now,
                before,
                holds: LegalHolds::empty(),
            };
            sqlx::query(
                "INSERT INTO privacy.sweep (run_id, module, status, cutoffs, created_at) \
                 VALUES ($1, $2, 'pending', $3, $4)",
            )
            .bind(run_id)
            .bind(entry.module)
            .bind(serde_json::to_value(&cutoffs)?)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            jobs.enqueue(
                &mut tx,
                JobDraft::new(
                    EXPIRE_KIND,
                    &json!({"run_id": run_id, "module": entry.module}),
                )
                .unique_key(&format!("privacy.expire:{run_id}:{}", entry.module)),
            )
            .await?;
        }
        tx.commit().await?;
        Ok(run_id)
    }

    /// Runs one handler's part of a sweep: loads the cutoffs, takes a fresh holds snapshot, calls
    /// `expire` and records the report, status and error. `attempt` and `max_attempts` are the
    /// job's: an unavailable handler on the last attempt fails the row.
    ///
    /// # Errors
    /// Only database trouble; a handler's failure is an [`ExpireOutcome`].
    pub async fn run_expire(
        &self,
        run_id: Uuid,
        module: &str,
        attempt: u32,
        max_attempts: u32,
    ) -> AdminResult<ExpireOutcome> {
        let now = self.now();
        let mut tx = self.begin(&self.system_cx()).await?;
        let row: Option<(String, Value)> = sqlx::query_as(
            "UPDATE privacy.sweep SET status = 'running', started_at = COALESCE(started_at, $3) \
             WHERE run_id = $1 AND module = $2 AND status IN ('pending', 'running') \
             RETURNING status, cutoffs",
        )
        .bind(run_id)
        .bind(module)
        .bind(now)
        .fetch_optional(&mut *tx)
        .await?;
        tx.commit().await?;
        let Some((_, cutoffs)) = row else {
            return Ok(ExpireOutcome::Skipped);
        };
        let mut cutoffs: Cutoffs = serde_json::from_value(cutoffs)?;
        cutoffs.holds = self.snapshot_holds().await?;
        let Some(handler) = self.registry()?.handler(module) else {
            self.finish_sweep(run_id, module, "failed", json!({}), Some("no handler"))
                .await?;
            return Ok(ExpireOutcome::Failed);
        };
        let pcx = PrivacyCtx::system(module, self.0.clock.clone(), cutoffs.holds.clone(), None);
        match handler.expire(&pcx, &cutoffs).await {
            Ok(report) => {
                self.record_sweep_metrics(&report);
                self.finish_sweep(run_id, module, "done", serde_json::to_value(&report)?, None)
                    .await?;
                Ok(ExpireOutcome::Done)
            }
            Err(wrapt_privacy_api::PrivacyError::Unavailable(message))
                if attempt < max_attempts =>
            {
                let mut tx = self.begin(&self.system_cx()).await?;
                sqlx::query(
                    "UPDATE privacy.sweep SET status = 'pending', error = $3 \
                     WHERE run_id = $1 AND module = $2",
                )
                .bind(run_id)
                .bind(module)
                .bind(clip(&format!("unavailable: {message}"), 300))
                .execute(&mut *tx)
                .await?;
                tx.commit().await?;
                self.0.metrics.inc_handler_failure(module);
                Ok(ExpireOutcome::Retry)
            }
            Err(error) => {
                self.0.metrics.inc_handler_failure(module);
                self.finish_sweep(
                    run_id,
                    module,
                    "failed",
                    json!({}),
                    Some(&clip(&error.to_string(), 300)),
                )
                .await?;
                Ok(ExpireOutcome::Failed)
            }
        }
    }

    fn record_sweep_metrics(&self, report: &ExpireReport) {
        let Ok(registry) = self.registry() else {
            return;
        };
        for entry in &report.entries {
            let category = registry
                .rule(&entry.rule)
                .map_or("unknown", |r| r.category.as_str());
            self.0.metrics.add_sweep_deleted(category, entry.deleted);
        }
    }

    async fn finish_sweep(
        &self,
        run_id: Uuid,
        module: &str,
        status: &str,
        report: Value,
        error: Option<&str>,
    ) -> AdminResult<()> {
        let mut tx = self.begin(&self.system_cx()).await?;
        sqlx::query(
            "UPDATE privacy.sweep SET status = $3, report = $4, error = $5, finished_at = $6 \
             WHERE run_id = $1 AND module = $2",
        )
        .bind(run_id)
        .bind(module)
        .bind(status)
        .bind(report)
        .bind(error)
        .bind(self.now())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    /// The most recent sweep rows, newest first (admin).
    ///
    /// # Errors
    /// [`PrivacyAdminError::Forbidden`].
    pub async fn sweeps(&self, cx: &Ctx, limit: u32) -> AdminResult<Vec<SweepView>> {
        Self::admin(cx)?;
        let mut tx = self.read_tx().await?;
        type Row = (
            Uuid,
            String,
            String,
            Value,
            Option<String>,
            Timestamp,
            Option<Timestamp>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT run_id, module, status, report, error, created_at, finished_at \
             FROM privacy.sweep ORDER BY created_at DESC, run_id DESC, module LIMIT $1",
        )
        .bind(i64::from(limit.clamp(1, 500)))
        .fetch_all(&mut *tx)
        .await?;
        Ok(rows
            .into_iter()
            .map(
                |(run_id, module, status, report, error, created_at, finished_at)| SweepView {
                    run_id,
                    module,
                    status,
                    report,
                    error,
                    created_at,
                    finished_at,
                },
            )
            .collect())
    }
}
