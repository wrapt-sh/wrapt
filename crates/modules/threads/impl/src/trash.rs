//! The thread trash (retention plan D3, threads half; ADR-0019).
//!
//! A thread whose `deleted_at` is older than the sweep's `threads.trash` cutoff is hard-deleted:
//! its graph entity is taken to `purged`, its session archives, every child row and the thread
//! row go, and its console recordings are purged first. The rule lives in the privacy sweeper
//! (not a module job) so legal holds apply.
//!
//! Skipped, and picked up by a later sweep once they no longer apply:
//! * threads under a legal hold (`cutoffs.holds`);
//! * threads with live runtime: a pool lease that is not released, or a sandbox that is not
//!   `pending`, `terminated` or `failed` or that still holds a grant;
//! * threads whose sandbox still references storage (`workspace_ref` or `snapshot_ref`):
//!   finishing a thread keeps that storage on purpose and the sandbox row is the only reference
//!   to it, so the thread stays until the storage is cleaned up. Nothing cleans up the storage of
//!   deleted threads today; that belongs to the future delete action;
//! * threads restored between the sweep reading its cutoff and the purge: each thread is locked
//!   (`FOR UPDATE`) and re-checked in its own short transaction, so a restore either wins (the
//!   thread stays, with its recordings) or the purge does.
//!
//! The recordings of a thread are purged only after its lock and re-check succeed, while the lock
//! is held and before its rows go. A failed purge rolls the thread back, so it stays for the next
//! sweep (the purge is idempotent).

use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_graph::GraphError;
use wrapt_privacy_api::{Cutoffs, PrivacyCtx, PrivacyError};
use wrapt_threads_api::ThreadId;

use crate::privacy::{ThreadsPrivacy, unavailable};

/// Candidates read per page.
const PAGE: i64 = 200;

/// Tables that hold a `thread_id` foreign key to `threads.thread`, none of them referencing
/// another. `threads.event` is the partitioned parent, so the delete reaches every monthly
/// partition and the default one. Session archives and their parts are deleted separately.
const CHILDREN: [&str; 18] = [
    "thread_source",
    "thread_repo",
    "thread_member",
    "context_ref",
    "event",
    "event_receipt",
    "event_blob",
    "sandbox",
    "provision_step",
    "driver_command",
    "approval",
    "subagent",
    "pr_link",
    "thread_usage",
    "thread_handover",
    "pool_lease",
    "thread_skill",
    "thread_harness",
];

/// A thread in the trash past the cutoff, not held, with nothing running (`$1` its id or ids,
/// `$2` the cutoff, `$3` the held ids).
const ELIGIBLE: &str = "t.deleted_at < $2 AND NOT (t.id = ANY($3)) \
    AND NOT EXISTS (SELECT 1 FROM threads.pool_lease l WHERE l.thread_id = t.id AND l.state <> 'released') \
    AND NOT EXISTS (SELECT 1 FROM threads.sandbox s WHERE s.thread_id = t.id \
        AND (s.grant_state <> 'none' OR s.state NOT IN ('pending', 'terminated', 'failed') \
            OR s.workspace_ref IS NOT NULL OR s.snapshot_ref IS NOT NULL))";

impl ThreadsPrivacy {
    /// Purges the threads that sat in the trash since before `before`. Returns how many went.
    pub(crate) async fn purge_trash(
        &self,
        cx: &PrivacyCtx,
        before: Timestamp,
        cutoffs: &Cutoffs,
    ) -> Result<u64, PrivacyError> {
        let held: Vec<Uuid> = cutoffs.holds.iter().collect();
        let page_sql = format!(
            "SELECT t.id FROM threads.thread t WHERE t.id > $1 AND {ELIGIBLE} ORDER BY t.id LIMIT $4"
        );
        let mut purged = 0;
        let mut after = Uuid::nil();
        loop {
            let mut tx = self.begin(cx).await?;
            let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(page_sql.clone()))
                .bind(after)
                .bind(before)
                .bind(&held)
                .bind(PAGE)
                .fetch_all(&mut *tx)
                .await
                .map_err(unavailable)?;
            tx.rollback().await.map_err(unavailable)?;
            let Some(last) = ids.last().copied() else {
                return Ok(purged);
            };
            for id in ids {
                if self.purge_one(cx, id, before, &held).await? {
                    purged += 1;
                }
            }
            after = last;
        }
    }

    /// One thread, in its own transaction. False when it is gone, restored, held or running now.
    async fn purge_one(
        &self,
        cx: &PrivacyCtx,
        id: Uuid,
        before: Timestamp,
        held: &[Uuid],
    ) -> Result<bool, PrivacyError> {
        let mut tx = self.begin(cx).await?;
        let lock = format!(
            "SELECT t.id FROM threads.thread t WHERE t.id = $1 AND {ELIGIBLE} FOR UPDATE OF t"
        );
        let locked: Option<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(lock))
            .bind(id)
            .bind(before)
            .bind(held)
            .fetch_optional(&mut *tx)
            .await
            .map_err(unavailable)?;
        if locked.is_none() {
            tx.rollback().await.map_err(unavailable)?;
            return Ok(false);
        }
        // The lock is held: a restore can no longer slip in, so the recordings may go now. A
        // failure rolls the transaction back (on drop) and the next sweep retries.
        self.deps
            .console
            .purge_thread_recordings(&cx.ctx, &[id])
            .await
            .map_err(unavailable)?;
        // Deleted goes to purged; active or archived is deleted first. Anything else (no entity,
        // erased, purged) has nothing left to take.
        match self.deps.graph.delete(&mut tx, id).await {
            Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
            Err(e) => return Err(unavailable(e)),
        }
        match self.deps.graph.purge(&mut tx, id).await {
            Ok(()) | Err(GraphError::NotFound | GraphError::InvalidState(_)) => {}
            Err(e) => return Err(unavailable(e)),
        }
        crate::sandbox::purge_session_archives(&mut tx, ThreadId::from_uuid(id))
            .await
            .map_err(unavailable)?;
        for table in CHILDREN {
            // Table names are constants of this module, never input.
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM threads.{table} WHERE thread_id = $1"
            )))
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        }
        sqlx::query("DELETE FROM threads.thread WHERE id = $1")
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(unavailable)?;
        tx.commit().await.map_err(unavailable)?;
        Ok(true)
    }
}
