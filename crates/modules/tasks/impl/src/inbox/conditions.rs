//! Conditions read the current row with the recipient's Content predicate, independent of
//! the module gate. Due notices retain their original date in the dedupe key.
use crate::{
    LateTasks, SCHEMA,
    repo::{self, TaskRow},
    service::Failure,
};
use async_trait::async_trait;
use std::sync::Arc;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_shell_api::{ConditionCheck, ConditionItem};
use wrapt_tasks_api::TasksError;

const TYPES: &[&str] = &[
    "tasks.suggested",
    "tasks.suggestion_reminder",
    "tasks.suggestion_escalation",
    "tasks.due_soon",
    "tasks.overdue",
    "tasks.pr_closed_unmerged",
];

/// The Tasks condition checks; the late cell is filled in every process role.
#[must_use]
pub fn condition_checks(late: LateTasks) -> Vec<(&'static str, Arc<dyn ConditionCheck>)> {
    let check: Arc<dyn ConditionCheck> = Arc::new(TaskCondition { late });
    TYPES
        .iter()
        .map(|kind| (*kind, Arc::clone(&check)))
        .collect()
}
struct TaskCondition {
    late: LateTasks,
}

#[async_trait]
impl ConditionCheck for TaskCondition {
    #[tracing::instrument(skip_all)]
    async fn still_true(&self, cx: &Ctx, item: &ConditionItem) -> bool {
        if !TYPES.contains(&item.type_id.as_str()) {
            return false;
        }
        // A failed read cannot prove that work ended. The shell still enforces subject ACLs.
        self.check(cx, item).await.unwrap_or(true)
    }
}
impl TaskCondition {
    async fn check(&self, cx: &Ctx, item: &ConditionItem) -> Option<bool> {
        let kind = item.type_id.as_str();
        let deps = self.late.get()?;
        let Some(reference) = item.subject_ref.as_ref() else {
            return Some(false);
        };
        let Some(which) = repo::parse_key(&reference.to_string()) else {
            return Some(false);
        };
        let mut pr_closed = false;
        let row: TaskRow = {
            // fence-ok: a condition check is a read.
            let mut tx = Tx::begin(&deps.db, SCHEMA, cx).await.ok()?;
            let record =
                match repo::read(&mut tx, &deps.graph, cx.principal(), which, false, false).await {
                    Ok(record) => record,
                    Err(Failure::Error(TasksError::NotFound | TasksError::Forbidden)) => {
                        return Some(false);
                    }
                    Err(_) => return None,
                };
            if kind == "tasks.pr_closed_unmerged" {
                pr_closed = crate::github::attention::holds(&mut tx, record.row.id)
                    .await
                    .ok()?;
            }
            tx.rollback().await.ok()?;
            record.row
        };
        if row.archived_at.is_some() {
            return Some(false);
        }
        let recipient = cx.principal().user_id.as_uuid();
        if kind == "tasks.pr_closed_unmerged" {
            // The notice is about the task and goes to its assignee (plan D8).
            return Some(pr_closed && row.assignee_id == Some(recipient));
        }
        let routed = |field| {
            row.suggestion
                .as_ref()?
                .get(field)?
                .as_str()?
                .parse::<uuid::Uuid>()
                .ok()
        };
        if kind.starts_with("tasks.suggestion") || kind == "tasks.suggested" {
            let expected = if kind == "tasks.suggestion_escalation" {
                routed("owner_hint").or_else(|| routed("assignee_hint"))
            } else {
                routed("assignee_hint").or_else(|| routed("owner_hint"))
            };
            return Some(row.status == "suggested" && expected == Some(recipient));
        }
        if row.assignee_id != Some(recipient)
            || !matches!(
                row.status.as_str(),
                "backlog" | "todo" | "in_progress" | "in_review"
            )
        {
            return Some(false);
        }
        let Some(due) = row.due_date else {
            return Some(false);
        };
        let expected = format!("{}:{}:{due}", kind.strip_prefix("tasks.")?, row.id);
        if item.dedupe_key.as_deref() != Some(&expected) {
            return Some(false);
        }
        let name = deps.zones.time_zone(cx.principal().user_id).await.ok()?;
        let zone = jiff::tz::TimeZone::get(&name).ok()?;
        let today = cx.now().as_jiff().to_zoned(zone).date();
        let due = due.as_jiff();
        Some(if kind == "tasks.overdue" {
            due < today
        } else {
            due == today || today.checked_add(jiff::Span::new().days(1)).ok() == Some(due)
        })
    }
}
