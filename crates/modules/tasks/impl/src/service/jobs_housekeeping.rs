//! Independent, restartable maintenance transactions (plan D5, D10 and F3). The trash purge and
//! the description-history pruning are retention rules now: the privacy sweeper runs them through
//! `TasksPrivacy::expire` (SV7 D5), so legal holds apply. Archiving, rank repair and
//! the tool-request ledger stay here.
use super::*;
use wrapt_core::Timestamp;
use wrapt_privacy_api::LegalHolds;

impl Service {
    pub(crate) async fn run_housekeeping(&self, cx: &Ctx) -> Result<(), Failure> {
        // The 24-hour tool-request ledger is retention: it expires through a fence-exempt
        // transaction first, so a failed purge that leaves the fence set (the plugin stays in
        // maintenance) does not keep the stored tool results. Every other write below stays
        // fenced (PL7, ADR-0115).
        self.enabled(cx)?;
        let now = cx.now();
        crate::fence::retry_tx_exempt(&self.deps.db, cx, move |tx| {
            Box::pin(async move {
                sqlx::query(
                    "DELETE FROM tasks.tool_request WHERE created_at < $1 - INTERVAL '24 hours'",
                )
                .bind(now)
                .execute(&mut **tx)
                .await?;
                Ok(())
            })
        })
        .await?;
        let archive_before = jobs::days_before(
            cx.now(),
            i64::from(self.deps.settings.get(&crate::ARCHIVE_AFTER_DAYS)),
        );
        let mut after = None;
        loop {
            self.enabled(cx)?;
            let ids = self.maintenance_page(cx, "t.deleted_at IS NULL AND t.archived_at IS NULL AND ((t.status='done' AND t.completed_at <= $2) OR (t.status='canceled' AND t.canceled_at <= $2))", after, archive_before).await?;
            if ids.is_empty() {
                break;
            }
            for id in &ids {
                let (s, caller, id) = (self.clone(), cx.clone(), *id);
                crate::fence::retry_tx(&self.deps.db, cx, move |tx| {
                    let (s, cx) = (s.clone(), caller.clone());
                    Box::pin(async move { s.auto_archive_in(tx, &cx, id, archive_before).await })
                })
                .await?;
            }
            after = ids.last().copied();
        }
        self.enabled(cx)?;
        let columns: Vec<String> = {
            let mut tx = self.begin(cx).await?;
            let columns = sqlx::query_scalar("SELECT DISTINCT status FROM tasks.task WHERE deleted_at IS NULL AND archived_at IS NULL AND length(rank)>64 ORDER BY status").fetch_all(&mut *tx).await?;
            tx.rollback().await?;
            columns
        };
        for status in columns {
            self.enabled(cx)?;
            self.rebalance_column(status.parse().map_err(unavailable)?)
                .await?;
        }
        Ok(())
    }

    async fn auto_archive_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        before: Timestamp,
    ) -> Result<(), Failure> {
        self.enabled(cx)?;
        let Some(row) = self.maintenance_row(tx, cx, id).await? else {
            return Ok(());
        };
        let since = match row.status.as_str() {
            "done" => row.completed_at,
            "canceled" => row.canceled_at,
            _ => None,
        };
        if row.deleted_at.is_none()
            && row.archived_at.is_none()
            && since.is_some_and(|at| at <= before)
        {
            self.lifecycle_in(tx, cx, Which::Id(id), Lifecycle::Archive, None, None)
                .await?;
        }
        Ok(())
    }

    async fn purge_task_in(
        &self,
        tx: &mut Tx,
        cx: &Ctx,
        id: Uuid,
        before: Timestamp,
    ) -> Result<bool, Failure> {
        self.enabled(cx)?;
        // Every reparent or create that touches this task's children locks this task before rows too. The children set is stable while
        // we lock the parent and every child together, including trash, in ascending id order.
        Self::hierarchy_locks(tx, &[id]).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT {} FROM tasks.task t WHERE t.id=$1 OR t.parent_id=$1 ORDER BY t.id FOR UPDATE OF t", repo::COLUMNS
        ))).bind(id).fetch_all(&mut **tx).await?;
        let rows = rows
            .iter()
            .map(repo::row_of)
            .collect::<Result<Vec<_>, _>>()?;
        let Some(parent) = rows.iter().find(|r| r.id == id) else {
            return Ok(false);
        };
        if !parent.deleted_at.is_some_and(|at| at < before) {
            return Ok(false);
        }
        for child in rows.iter().filter(|r| r.parent_id == Some(id)) {
            let mut child = child.clone();
            child.parent_id = None;
            stamp(&mut child, cx)?;
            repo::save(tx, &child).await?;
            self.deps
                .graph
                .set_fk_link(tx, child.id, None, "subtask_of", "parent_id")
                .await?;
            if child.deleted_at.is_none() {
                self.parent_changed(tx, cx, &child, Some(id), None).await?;
            }
        }
        sqlx::query("DELETE FROM tasks.relation WHERE from_id=$1 OR to_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM tasks.task_label WHERE task_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM tasks.subscription WHERE task_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM tasks.favourite WHERE task_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM tasks.code_link WHERE task_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        sqlx::query("DELETE FROM tasks.description_history WHERE task_id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        self.deps.graph.purge(tx, id).await?;
        sqlx::query("DELETE FROM tasks.task WHERE id=$1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
        Ok(true)
    }

    /// Purges the tasks trashed before `before`, skipping held ones. Returns how many it purged.
    pub(crate) async fn purge_trash(
        &self,
        cx: &Ctx,
        before: Timestamp,
        holds: &LegalHolds,
    ) -> Result<u64, Failure> {
        let mut purged = 0;
        let mut after = None;
        loop {
            self.enabled(cx)?;
            let ids = self
                .maintenance_page(cx, "t.deleted_at < $2", after, before)
                .await?;
            if ids.is_empty() {
                return Ok(purged);
            }
            for id in ids.iter().filter(|id| !holds.is_held(**id)) {
                let (s, caller, id) = (self.clone(), cx.clone(), *id);
                let done = crate::fence::retry_tx_exempt(&self.deps.db, cx, move |tx| {
                    let (s, cx) = (s.clone(), caller.clone());
                    Box::pin(async move { s.purge_task_in(tx, &cx, id, before).await })
                })
                .await?;
                purged += u64::from(done);
            }
            after = ids.last().copied();
        }
    }

    /// Deletes description revisions created before `before`, except those of held tasks.
    pub(crate) async fn prune_history(
        &self,
        cx: &Ctx,
        before: Timestamp,
        holds: &LegalHolds,
    ) -> Result<u64, Failure> {
        let held: Vec<Uuid> = holds.iter().collect();
        let mut total = 0;
        loop {
            self.enabled(cx)?;
            let held = held.clone();
            let count = crate::fence::retry_tx_exempt(&self.deps.db, cx, move |tx| {
                let held = held.clone();
                Box::pin(async move {
                    let count = sqlx::query("WITH old AS (SELECT task_id,rev FROM tasks.description_history WHERE created_at < $1 AND NOT task_id = ANY($3) ORDER BY task_id,rev LIMIT $2 FOR UPDATE) DELETE FROM tasks.description_history h USING old WHERE h.task_id=old.task_id AND h.rev=old.rev")
                        .bind(before).bind(jobs::PAGE).bind(held).execute(&mut **tx).await?.rows_affected();
                    Ok::<_,Failure>(count)
                })
            }).await?;
            total += count;
            if count < u64::try_from(jobs::PAGE).map_err(unavailable)? {
                return Ok(total);
            }
        }
    }
}
