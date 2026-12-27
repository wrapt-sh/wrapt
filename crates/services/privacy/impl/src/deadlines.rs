//! The 30-day deadline (plan D8): at day 20 an open request raises `privacy.request.due_soon`
//! once; at day 25 with a failed handler it raises `privacy.request.at_risk` once.

use sqlx::AssertSqlSafe;
use uuid::Uuid;
use wrapt_core::time::Timestamp;
use wrapt_privacy_api::RequestType;
use wrapt_privacy_api::events::{
    REQUEST_AT_RISK, REQUEST_DUE_SOON, RequestAtRiskV1, RequestDueSoonV1,
};

use crate::error::AdminResult;
use crate::events as ev;
use crate::rows::{plus_days, secs_between};
use crate::service::Privacy;

/// The day on which the first alert fires.
pub const DUE_SOON_DAY: i64 = 20;
/// The day on which a request with a failed handler escalates.
pub const AT_RISK_DAY: i64 = 25;

/// What one deadline check did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DeadlineReport {
    /// `due_soon` events emitted.
    pub due_soon: u32,
    /// `at_risk` events emitted.
    pub at_risk: u32,
}

const OPEN: &str = "('received', 'verified', 'in_progress', 'failed')";

impl Privacy {
    /// Emits the day-20 and day-25 events that are due, each once per request (`alerted_at` and
    /// `escalated_at`), and refreshes the open-request gauges.
    ///
    /// # Errors
    /// Database trouble.
    pub async fn check_deadlines(&self) -> AdminResult<DeadlineReport> {
        let now = self.now();
        let day20 = plus_days(now, -DUE_SOON_DAY)?;
        let day25 = plus_days(now, -AT_RISK_DAY)?;
        let mut tx = self.read_tx().await?;
        let candidates: Vec<Uuid> = sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT r.id FROM privacy.request r WHERE r.status IN {OPEN} AND \
             ((r.alerted_at IS NULL AND r.received_at <= $1) OR \
              (r.escalated_at IS NULL AND r.received_at <= $2 AND \
               (r.status = 'failed' OR EXISTS \
               (SELECT 1 FROM privacy.request_task t WHERE t.request_id = r.id AND t.status = 'failed')))) \
             ORDER BY r.received_at"
        )))
        .bind(day20)
        .bind(day25)
        .fetch_all(&mut *tx)
        .await?;
        drop(tx);
        let mut report = DeadlineReport::default();
        let recipients = if candidates.is_empty() {
            Vec::new()
        } else {
            self.active_admins().await?
        };
        for id in candidates {
            let mut tx = self.begin(&self.system_cx()).await?;
            let row = Self::lock_request(&mut tx, id).await?;
            let status = row.status()?;
            if !status.is_open() {
                continue;
            }
            let request_type: RequestType = row.request_type()?;
            let days_open = secs_between(row.received_at, now).div_euclid(86_400);
            if row.alerted_at.is_none() && days_open >= DUE_SOON_DAY {
                sqlx::query(
                    "UPDATE privacy.request SET alerted_at = $2, updated_at = $2 WHERE id = $1",
                )
                .bind(id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
                ev::emit(
                    &self.0.events,
                    &mut tx,
                    REQUEST_DUE_SOON,
                    id,
                    &RequestDueSoonV1 {
                        request_id: id,
                        request_type,
                        status,
                        due_at: row.due_at,
                        days_open,
                        recipients: recipients.clone(),
                    },
                )
                .await?;
                report.due_soon += 1;
            }
            if row.escalated_at.is_none() && days_open >= AT_RISK_DAY {
                let failed: i64 = sqlx::query_scalar(
                    "SELECT count(*) FROM privacy.request_task \
                     WHERE request_id = $1 AND status = 'failed'",
                )
                .bind(id)
                .fetch_one(&mut *tx)
                .await?;
                // A request that failed with every task done (its export assembly gave up) is
                // at risk too.
                let failed = if status == wrapt_privacy_api::RequestStatus::Failed {
                    failed.max(1)
                } else {
                    failed
                };
                if failed > 0 {
                    sqlx::query(
                        "UPDATE privacy.request SET escalated_at = $2, updated_at = $2 \
                         WHERE id = $1",
                    )
                    .bind(id)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
                    ev::emit(
                        &self.0.events,
                        &mut tx,
                        REQUEST_AT_RISK,
                        id,
                        &RequestAtRiskV1 {
                            request_id: id,
                            request_type,
                            status,
                            due_at: row.due_at,
                            days_open,
                            failed_tasks: u32::try_from(failed).unwrap_or(u32::MAX),
                            recipients: recipients.clone(),
                        },
                    )
                    .await?;
                    report.at_risk += 1;
                }
            }
            tx.commit().await?;
        }
        self.refresh_gauges(now).await?;
        Ok(report)
    }

    async fn refresh_gauges(&self, now: Timestamp) -> AdminResult<()> {
        let mut tx = self.read_tx().await?;
        let (open, nearest): (i64, Option<Timestamp>) = sqlx::query_as(AssertSqlSafe(format!(
            "SELECT count(*), min(due_at) FROM privacy.request WHERE status IN {OPEN}"
        )))
        .fetch_one(&mut *tx)
        .await?;
        let days = nearest.map(|due| secs_between(now, due).div_euclid(86_400));
        self.0
            .metrics
            .set_open(u64::try_from(open).unwrap_or(0), days);
        Ok(())
    }
}
