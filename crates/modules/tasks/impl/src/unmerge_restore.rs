//! The restore of a merge's moved fields (ADR-0126 section 8, OD4 a, DR5c part 2).
//!
//! For every `tasks.merge_move` row of the merge record that no undo has looked at, the field goes
//! back to the value before the merge, through Tasks' own update path (so `tasks.task.updated` is
//! announced and the history stays truthful), only while the task's field still holds the value the
//! merge wrote. The unit of the log is one field, so the comparison is on the field's value, not on
//! the task's version: a later edit of another field (the version moved on) does not stop the
//! restore, an edit of the field itself does. What is not restored is recorded, never a value:
//!
//! * `restored`: the field is back to what it was before the merge;
//! * `kept_changed`: the field holds another value now (an edit, a later merge);
//! * `kept_deleted`: the task is in the trash or gone;
//! * `kept_conflict`: Tasks refused the write (for example the field is no longer defined).
//!
//! Rows are taken latest first (`at` descending, per task all the fields of one update together), so
//! chained merges unwind in order. A row marked `undone_at` is never looked at again.

use std::collections::BTreeMap;

use serde_json::{Map, Value};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_tasks_api::TaskPatch;

use crate::repo::Which;
use crate::service::{Failure, Service};
use crate::unmerged::{DirectoryUnmerge, lock_merge};

/// One logged field of a task.
struct Logged {
    field: String,
    before: String,
    after: String,
}

async fn mark(
    tx: &mut Tx,
    record: Uuid,
    task: Uuid,
    fields: &[&str],
    outcome: &str,
) -> Result<(), Failure> {
    let fields: Vec<String> = fields.iter().map(|f| (*f).to_owned()).collect();
    sqlx::query(
        "UPDATE tasks.merge_move SET undone_at = now(), undo_outcome = $4 \
         WHERE merge_record_id = $1 AND task_id = $2 AND field = ANY($3) AND undone_at IS NULL",
    )
    .bind(record)
    .bind(task)
    .bind(&fields)
    .bind(outcome)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// Puts back what the merge moved; whether any row of the log was looked at.
pub(crate) async fn apply(
    service: &Service,
    tx: &mut Tx,
    acx: &Ctx,
    causation: Option<Uuid>,
    undone: DirectoryUnmerge,
) -> Result<bool, Failure> {
    let record = undone.record;
    // A merge's pages and its undo never run at the same time.
    lock_merge(tx, record).await?;
    let rows = sqlx::query(
        "SELECT task_id, field, before_value, after_value FROM tasks.merge_move \
         WHERE merge_record_id = $1 AND undone_at IS NULL \
         ORDER BY at DESC, task_id, field FOR UPDATE",
    )
    .bind(record)
    .fetch_all(&mut **tx)
    .await?;
    if rows.is_empty() {
        return Ok(false);
    }
    // Per task, in the order of the first row of each (latest first).
    let mut order: Vec<Uuid> = Vec::new();
    let mut by_task: BTreeMap<Uuid, Vec<Logged>> = BTreeMap::new();
    for row in &rows {
        let task: Uuid = row.try_get("task_id")?;
        if !by_task.contains_key(&task) {
            order.push(task);
        }
        by_task.entry(task).or_default().push(Logged {
            field: row.try_get("field")?,
            before: row.try_get("before_value")?,
            after: row.try_get("after_value")?,
        });
    }
    for task in order {
        let logged = by_task.remove(&task).unwrap_or_default();
        Box::pin(restore_task(
            service, tx, acx, causation, record, task, &logged,
        ))
        .await?;
    }
    Ok(true)
}

async fn restore_task(
    service: &Service,
    tx: &mut Tx,
    acx: &Ctx,
    causation: Option<Uuid>,
    record: Uuid,
    task: Uuid,
    logged: &[Logged],
) -> Result<(), Failure> {
    let all: Vec<&str> = logged.iter().map(|l| l.field.as_str()).collect();
    let row = sqlx::query(
        "SELECT custom, source_ref, deleted_at IS NOT NULL AS trashed FROM tasks.task \
         WHERE id = $1 FOR UPDATE",
    )
    .bind(task)
    .fetch_optional(&mut **tx)
    .await?;
    let Some(row) = row else {
        return mark(tx, record, task, &all, "kept_deleted").await;
    };
    if row.try_get::<bool, _>("trashed")? {
        return mark(tx, record, task, &all, "kept_deleted").await;
    }
    let custom: Value = row.try_get("custom")?;
    let source_ref: Option<String> = row.try_get("source_ref")?;

    let mut patch = Map::new();
    let mut source: Option<String> = None;
    let mut restore: Vec<&str> = Vec::new();
    let mut changed: Vec<&str> = Vec::new();
    for l in logged {
        let current = match l.field.strip_prefix("custom.") {
            Some(key) => custom.get(key).and_then(Value::as_str).map(str::to_owned),
            None => source_ref.clone(),
        };
        if current.as_deref() != Some(l.after.as_str()) {
            changed.push(&l.field);
            continue;
        }
        restore.push(&l.field);
        match l.field.strip_prefix("custom.") {
            Some(key) => {
                patch.insert(key.to_owned(), Value::String(l.before.clone()));
            }
            None => source = Some(l.before.clone()),
        }
    }
    if !changed.is_empty() {
        mark(tx, record, task, &changed, "kept_changed").await?;
    }
    if restore.is_empty() {
        return Ok(());
    }
    let patch: TaskPatch = serde_json::from_value(serde_json::json!({ "custom": patch }))
        .map_err(|e| Failure::Error(crate::service::unavailable(e)))?;
    let mut writer = service.with_automation(causation, None);
    if let Some(before) = source {
        writer = writer.with_crm_source(before);
    }
    match writer
        .update_in(tx, acx, Which::Id(task), patch, None, None)
        .await
    {
        Ok(_) => mark(tx, record, task, &restore, "restored").await,
        // Tasks refused the write (the field is gone from the type, the value no longer valid):
        // the task keeps its state and the undo goes on.
        Err(Failure::Error(error)) => {
            tracing::warn!(
                ?error,
                "a task field was not restored: the write was refused"
            );
            mark(tx, record, task, &restore, "kept_conflict").await
        }
        Err(other) => Err(other),
    }
}
