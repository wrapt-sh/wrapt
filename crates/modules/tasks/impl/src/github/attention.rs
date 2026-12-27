//! The R4 notice predicate and the `attention` flag (plan D8).
//!
//! **P(task)** = the task is `in_review`, no live closing pull-request link of it is `draft` or
//! `open`, and at least one live closing pull-request link of it is `closed` with
//! `attention = true`. The consumer sets `attention` on the row that closes unmerged while P
//! turns true (and puts `closed_unmerged_notice` on its `state_changed` event). [`settle`]
//! keeps the flag honest afterwards: when P turns false through a link change it clears the
//! flag and emits `tasks.code_link.attention_cleared`, which resolves the Inbox item.

use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_tasks_api::{AttentionClearedReason, CodeLinkAttentionClearedV1};

use super::store::{self, LinkRow};
use crate::{
    repo::{self, Which},
    service::{Failure, Service},
};

fn open_closing(r: &LinkRow) -> bool {
    r.live() && r.closing && matches!(r.state.as_str(), "draft" | "open")
}

fn flagged_closed(r: &LinkRow) -> bool {
    r.live() && r.closing && r.state == "closed" && r.attention
}

/// P over a task's status and its pull-request links (live ones, plus tombstones that still
/// carry the flag, which never count).
#[must_use]
pub(crate) fn holds_for(status: &str, rows: &[LinkRow]) -> bool {
    status == "in_review" && !rows.iter().any(open_closing) && rows.iter().any(flagged_closed)
}

/// Evaluates P for a task against the database.
///
/// # Errors
/// A database failure.
pub(crate) async fn holds(tx: &mut Tx, task_id: Uuid) -> Result<bool, Failure> {
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM tasks.task WHERE id=$1 AND deleted_at IS NULL")
            .bind(task_id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(status) = status else {
        return Ok(false);
    };
    let rows = store::attention_candidates(tx, task_id).await?;
    Ok(holds_for(&status, &rows))
}

fn reason(row: &LinkRow, any_open: bool) -> AttentionClearedReason {
    if !row.live() {
        AttentionClearedReason::Unlinked
    } else if !row.closing {
        AttentionClearedReason::NotClosing
    } else if row.state != "closed" {
        AttentionClearedReason::Reopened
    } else if any_open {
        AttentionClearedReason::OpenPr
    } else {
        // Closed, closing, nothing open: the task left `in_review`, which `status_changed`
        // resolves; the caller never emits for it.
        AttentionClearedReason::Reopened
    }
}

/// Reconciles the `attention` flags of `task_id` with the predicate P. Call it after **every**
/// write to the task's code links (the `tasks.github` consumer, a manual link, an unlink), in
/// the same transaction, with the task row already locked and after any status move.
///
/// - If P holds, flags on rows that no longer count (tombstoned or non-closing ones) are cleared
///   silently; the notice stays.
/// - If P does not hold and some row still carries a flag, the flags are cleared. While the task
///   is `in_review` each cleared row emits `tasks.code_link.attention_cleared` (no activity)
///   with the reason `reopened`, `open_pr`, `unlinked` or `not_closing`, which resolves the
///   Inbox item. When the task already left `in_review` the flags are dropped silently:
///   `tasks.task.status_changed` (or `archived` / `deleted`) resolved the item.
///
/// It is idempotent: a second call finds nothing to clear and emits nothing.
///
/// # Errors
/// A database failure or a failed event write.
pub(crate) async fn settle(
    service: &Service,
    tx: &mut Tx,
    cx: &Ctx,
    task_id: Uuid,
) -> Result<(), Failure> {
    let rows = store::attention_candidates(tx, task_id).await?;
    if !rows.iter().any(|r| r.attention) {
        return Ok(());
    }
    let status: Option<String> =
        sqlx::query_scalar("SELECT status FROM tasks.task WHERE id=$1 AND deleted_at IS NULL")
            .bind(task_id)
            .fetch_optional(&mut **tx)
            .await?;
    let Some(status) = status else {
        return Ok(());
    };
    let holds = holds_for(&status, &rows);
    let any_open = rows.iter().any(open_closing);
    let now = cx.now();
    let mut task = None;
    for mut row in rows.into_iter().filter(|r| r.attention) {
        if holds && flagged_closed(&row) {
            continue;
        }
        let why = reason(&row, any_open);
        row.attention = false;
        row.updated_at = now;
        store::save(tx, &row).await?;
        if holds || status != "in_review" {
            continue;
        }
        if task.is_none() {
            task = Some(
                repo::read(
                    tx,
                    &service.deps.graph,
                    cx.principal(),
                    Which::Id(task_id),
                    false,
                    true,
                )
                .await?
                .row,
            );
        }
        if let Some(task) = &task {
            service
                .emit(
                    tx,
                    "tasks.code_link.attention_cleared",
                    task,
                    &CodeLinkAttentionClearedV1 {
                        link_id: row.id,
                        reason: why,
                    },
                    None,
                    None,
                )
                .await?;
        }
    }
    Ok(())
}
