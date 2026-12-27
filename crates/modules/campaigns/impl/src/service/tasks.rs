//! The campaign's tasks: reads of the `task_index` limited to what the caller can see, and
//! creation through Tasks with the campaign as the source.

use serde_json::{Value, json};
use wrapt_authz::Action;
use wrapt_campaigns_api::{
    CampaignTaskCreated, CampaignsError, NewCampaignTask, TaskIndexRow, TaskMode,
};
use wrapt_core::Ctx;
use wrapt_tasks_api::TasksError;

use super::write::agent_direct;
use super::{Failure, Service, invalid, is_agent, require_row, unavailable};
use crate::repo::{self, CampaignRow};

/// The longest task description an agent or a person may send, in characters.
pub(crate) const MAX_DESCRIPTION: usize = 4000;

pub(super) fn tasks_error(e: TasksError) -> CampaignsError {
    match e {
        TasksError::Invalid(errors) => CampaignsError::Invalid(errors),
        TasksError::Forbidden => CampaignsError::Forbidden,
        TasksError::NotFound => CampaignsError::NotFound,
        other => unavailable(other),
    }
}

impl Service {
    /// The Tasks service, or `Unavailable` (503) while Tasks is not enabled: nothing is written
    /// without it.
    pub(crate) fn tasks_handle(
        &self,
    ) -> Result<std::sync::Arc<dyn wrapt_tasks_api::TasksService>, CampaignsError> {
        self.deps.tasks.get().ok_or_else(|| {
            tracing::info!("a campaign task request was refused: the tasks module is not enabled");
            CampaignsError::Unavailable
        })
    }

    /// Puts a task Campaigns just created into the index at once; the consumer keeps it current.
    pub(crate) async fn index_task(
        &self,
        cx: &Ctx,
        row: &CampaignRow,
        task: &wrapt_tasks_api::Task,
    ) {
        let result: Result<(), Failure> = async {
            let mut tx = self.begin(cx).await?;
            repo::upsert_task_index(&mut tx, row.id, task).await?;
            tx.commit().await.map_err(Failure::from)?;
            Ok(())
        }
        .await;
        if result.is_err() {
            tracing::warn!("a campaign task could not be indexed");
        }
    }

    pub(crate) async fn tasks_in(&self, cx: &Ctx, key: &str) -> Result<Vec<TaskIndexRow>, Failure> {
        self.enabled(cx)?;
        let which = repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        let mut tx = self.begin_read(cx).await?;
        let row = repo::read_campaign(&mut tx, cx.principal(), which, false).await?;
        require_row(cx, Action::Read, &row.guard())?;
        let rows = repo::task_index(&mut tx, row.id).await?;
        tx.rollback().await.map_err(Failure::from)?;
        // Without Tasks no task is shown (the index may be stale and nothing can be read).
        let Some(tasks) = self.deps.tasks.get() else {
            return Ok(Vec::new());
        };
        // A task the caller cannot read is not shown, even to a reader of the campaign.
        let mut visible = Vec::new();
        for r in rows {
            match tasks.get(cx, &r.task_key).await {
                Ok(_) => visible.push(r),
                Err(TasksError::NotFound | TasksError::Forbidden) => {}
                Err(e) => return Err(tasks_error(e).into()),
            }
        }
        let ids: Vec<uuid::Uuid> = visible.iter().filter_map(|r| r.owner_id).collect();
        let people = self.user_refs(ids).await?;
        Ok(visible
            .into_iter()
            .map(|r| TaskIndexRow {
                task_key: r.task_key,
                title: r.title,
                status: r.status,
                owner: r.owner_id.and_then(|id| people.get(&id).cloned()),
                due_date: r.due_date,
                updated_at: r.updated_at,
            })
            .collect())
    }

    pub(crate) async fn add_task_in(
        &self,
        cx: &Ctx,
        key: &str,
        task: NewCampaignTask,
    ) -> Result<CampaignTaskCreated, Failure> {
        self.add_task_keyed(cx, key, task, None).await
    }

    /// As [`Self::add_task_in`], with the Tasks idempotency key an agent batch derives for the
    /// item, so a retried batch creates each task once.
    pub(crate) async fn add_task_keyed(
        &self,
        cx: &Ctx,
        key: &str,
        task: NewCampaignTask,
        idempotency_key: Option<String>,
    ) -> Result<CampaignTaskCreated, Failure> {
        self.enabled(cx)?;
        repo::parse_key(key).ok_or(CampaignsError::NotFound)?;
        if is_agent(cx) {
            agent_direct(cx)?;
        }
        let mut tx = self.begin_read(cx).await?;
        let (row, _) = self.writable(&mut tx, cx, key).await?;
        tx.rollback().await.map_err(Failure::from)?;
        self.create_task_for(cx, &row, task, idempotency_key).await
    }

    /// Creates a task of `row` through Tasks, with the campaign as its source. The caller has
    /// checked that the campaign may be changed.
    pub(crate) async fn create_task_for(
        &self,
        cx: &Ctx,
        row: &CampaignRow,
        task: NewCampaignTask,
        idempotency_key: Option<String>,
    ) -> Result<CampaignTaskCreated, Failure> {
        let title = task.title.trim().to_owned();
        if title.is_empty() || title.chars().count() > 255 {
            return Err(invalid("/title", "The title must be 1 to 255 characters.").into());
        }
        // A draft is plain text, whole and bounded; addresses are masked by the module's rule.
        let description = match task.description.as_deref().map(str::trim) {
            Some(d) if d.chars().count() > MAX_DESCRIPTION => {
                return Err(invalid(
                    "/description",
                    "The description must be at most 4000 characters.",
                )
                .into());
            }
            Some(d) if !d.is_empty() => Some(crate::leads::redact_emails(d)),
            _ => None,
        };
        let task_type = task.task_type.clone().unwrap_or_else(|| "mkt".to_owned());
        let mut input = json!({
            "title": title,
            "type": task_type,
            "source": {"ref": row.key()},
        });
        if let Some(o) = input.as_object_mut() {
            if let Some(a) = task.assignee_id {
                o.insert("assignee_id".into(), json!(a));
            }
            if let Some(d) = task.due_date {
                o.insert("due_date".into(), json!(d));
            }
            if let Some(text) = &description {
                o.insert("description_md".into(), Value::String(text.clone()));
            }
            if let Some(m) = task.mode {
                o.insert(
                    "mode".into(),
                    Value::String(
                        match m {
                            TaskMode::Create => "create",
                            TaskMode::Suggest => "suggest",
                        }
                        .into(),
                    ),
                );
            }
            if let Some(k) = idempotency_key {
                o.insert("idempotency_key".into(), Value::String(k));
            }
            // Only marketing tasks have the campaign field.
            if task_type == "mkt" {
                o.insert("custom".into(), json!({"campaign": row.slug}));
            }
        }
        let create = serde_json::from_value(input).map_err(unavailable)?;
        let tasks = self.tasks_handle()?;
        // The write into Tasks runs inside a fence hold: a purge waits for it to end.
        let hold = self.hold(cx).await?;
        let created = tasks.create(cx, create).await.map_err(tasks_error)?;
        hold.release().await?;
        self.index_task(cx, row, &created).await;
        Ok(CampaignTaskCreated {
            task_key: created.key,
        })
    }
}
