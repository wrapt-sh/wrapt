//! Bounded keyset discovery for maintenance. Every candidate is rechecked under a row lock.
use super::*;
use wrapt_core::Timestamp;

pub(super) const PAGE: i64 = 200;

pub(super) fn days_before(now: Timestamp, days: i64) -> Timestamp {
    Timestamp::from_jiff(
        now.as_jiff()
            .checked_sub(jiff::SignedDuration::from_hours(24 * days))
            .unwrap_or(jiff::Timestamp::MIN),
    )
}

impl Service {
    pub(super) async fn maintenance_page(
        &self,
        cx: &Ctx,
        predicate: &'static str,
        after: Option<Uuid>,
        cutoff: Timestamp,
    ) -> Result<Vec<Uuid>, Failure> {
        // fence-ok: a read; the work that follows runs in a fenced (or privacy-exempt) transaction.
        let mut tx = wrapt_db::Tx::begin(&self.deps.db, crate::SCHEMA, cx).await?;
        let ids = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT t.id FROM tasks.task t WHERE ({predicate}) AND ($1::uuid IS NULL OR t.id>$1) ORDER BY t.id LIMIT $3"
        ))).bind(after).bind(cutoff).bind(PAGE).fetch_all(&mut *tx).await?;
        tx.rollback().await?;
        Ok(ids)
    }

    /// A system job's locked row, including trash. A concurrent purge is a harmless skip.
    pub(super) async fn maintenance_row(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
    ) -> Result<Option<TaskRow>, Failure> {
        match repo::read(
            tx,
            &self.deps.graph,
            cx.principal(),
            Which::Id(id),
            true,
            true,
        )
        .await
        {
            Ok(record) => Ok(Some(record.row)),
            Err(Failure::Error(TasksError::NotFound)) => Ok(None),
            Err(error) => Err(error),
        }
    }
}
