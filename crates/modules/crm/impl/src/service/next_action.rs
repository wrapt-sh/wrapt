//! The next-action write path (CC4 D8, ADR-0086): `:setNextAction` creates or updates a Tasks
//! `sales` task through the C1 `TasksService`, then projects the task's snapshot and recomputes
//! the mirror in a CRM transaction; `:close … next_actions: complete` persists a durable
//! `crm.complete_task` job per open next-action task in the closing transaction.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_authz::Action;
use wrapt_core::{Ctx, actor::ActorKind};
use wrapt_crm_api::{CrmError, DEAL, Deal, NextActionKind, SetNextAction};
use wrapt_db::Tx;
use wrapt_jobs::JobDraft;
use wrapt_tasks_api::{CreateTask, EditDescription, Task, TaskPatch, TaskStatus, TasksError};

use super::{Failure, Service, in_tx, invalid, is_agent, unavailable, view};
use crate::jobs::COMPLETE_TASK;
use crate::repo::{self, DealRow, Which};

/// Maps a Tasks failure to the CRM's: a dependency outage is `Unavailable`.
pub(crate) fn from_tasks(e: TasksError) -> CrmError {
    match e {
        TasksError::Forbidden => CrmError::Forbidden,
        TasksError::Invalid(errors) => CrmError::Invalid(errors),
        TasksError::Conflict(_) => CrmError::Conflict { existing: None },
        TasksError::ProjectRequired => CrmError::Project(wrapt_core::ErrorCode::ProjectRequired),
        other => unavailable(other),
    }
}

fn default_title(kind: NextActionKind, company: &str) -> String {
    match kind {
        NextActionKind::FollowUp => format!("Follow-up: {company}"),
        NextActionKind::Meeting => format!("Meeting: {company}"),
    }
}

fn is_default_title(title: &str) -> bool {
    title.starts_with("Follow-up: ") || title.starts_with("Meeting: ")
}

fn check_input(input: &SetNextAction) -> Result<(String, Option<String>), CrmError> {
    let request_id = input.request_id.trim();
    if request_id.is_empty()
        || request_id.len() > 64
        || !request_id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':'))
    {
        return Err(invalid(
            "/request_id",
            "The request id must be 1 to 64 letters, digits, '-', '_', '.' or ':'.",
        ));
    }
    let title = match input.title.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(t) if t.chars().count() <= 255 => Some(t.to_owned()),
        Some(_) => {
            return Err(invalid(
                "/title",
                "The title must be at most 255 characters.",
            ));
        }
    };
    Ok((request_id.to_owned(), title))
}

impl Service {
    /// The Tasks service, or `Unavailable` (503, ADR-0086) while Tasks is not enabled: a next
    /// action is a task, so nothing is written without it.
    fn tasks(&self) -> Result<std::sync::Arc<dyn wrapt_tasks_api::TasksService>, Failure> {
        self.deps.tasks.get().ok_or_else(|| {
            tracing::info!("crm next action refused: the tasks module is not enabled");
            CrmError::Unavailable.into()
        })
    }

    pub(crate) async fn set_next_action_in(
        &self,
        cx: &Ctx,
        key: &str,
        input: SetNextAction,
    ) -> Result<Deal, Failure> {
        self.module_access(cx, Action::Write)?;
        let which = repo::parse_key(DEAL, key).ok_or(CrmError::NotFound)?;
        // The registry is asked before the transactions open, not inside them.
        let hint = self.deal_hint(cx, which).await;
        super::project::hinted(
            hint,
            Box::pin(self.set_next_action_hinted(cx, which, input)),
        )
        .await
    }

    async fn set_next_action_hinted(
        &self,
        cx: &Ctx,
        which: repo::Which,
        input: SetNextAction,
    ) -> Result<Deal, Failure> {
        let (request_id, title) = check_input(&input)?;
        // Before any read or write: without Tasks the request changes nothing.
        self.tasks()?;
        // Authorize and gather the facts first; nothing is held across the Tasks call.
        let mut tx = self.begin(cx).await?;
        let deal = repo::read_deal(&mut tx, cx.principal(), which, false, false).await?;
        self.require_write(cx, &deal.guard()).await?;
        if deal.status != "open" {
            return Err(invalid("/status", "A closed deal has no next action.").into());
        }
        let facts = self.facts(&mut tx, &deal).await?;
        let current = if is_agent(cx) {
            None
        } else {
            current_task(&mut tx, deal.id).await?
        };
        tx.rollback().await?;
        let kind = input.kind;
        let task = match current {
            Some(task_key) => {
                self.update_task(cx, &task_key, &deal, kind, &input, title.as_deref())
                    .await?
            }
            None => None,
        };
        let task = match task {
            Some(task) => task,
            None => {
                self.create_task(cx, &deal, &facts, kind, &input, title, &request_id)
                    .await?
            }
        };
        let (s, caller, id) = (self.clone(), cx.clone(), deal.id);
        in_tx(&self.deps.db, cx, move |tx| {
            let (s, cx, task) = (s.clone(), caller.clone(), task.clone());
            Box::pin(async move {
                s.apply_task(tx, &cx, task.id.as_uuid(), Some(&task))
                    .await?;
                let fresh =
                    repo::read_deal(tx, cx.principal(), Which::Id(id), false, false).await?;
                view::deal(tx, &s.currencies(), cx.principal(), &fresh).await
            })
        })
        .await
    }

    /// Updates the current next-action task in place. `None` when the caller cannot read it or
    /// Tasks already completed or canceled it (CRM's projection may not have seen that yet), so
    /// the caller creates a new one. The write is guarded by the version just read: a task
    /// finished in between conflicts, and the read is repeated.
    async fn update_task(
        &self,
        cx: &Ctx,
        task_key: &str,
        deal: &DealRow,
        kind: NextActionKind,
        input: &SetNextAction,
        title: Option<&str>,
    ) -> Result<Option<Task>, Failure> {
        let tasks = self.tasks()?;
        for _ in 0..3 {
            let current = match tasks.get(cx, task_key).await {
                Ok(task) => task,
                Err(TasksError::NotFound) => return Ok(None),
                Err(e) => return Err(from_tasks(e).into()),
            };
            if matches!(current.status, TaskStatus::Done | TaskStatus::Canceled) {
                return Ok(None);
            }
            let new_title = match title {
                Some(t) => Some(t.to_owned()),
                None if is_default_title(&current.title) => {
                    Some(default_title(kind, &deal.company_name))
                }
                None => None,
            };
            let mut patch = serde_json::Map::new();
            if let Some(t) = new_title {
                patch.insert("title".into(), json!(t));
            }
            patch.insert("due_date".into(), json!(input.due));
            patch.insert("custom".into(), json!({"next_action_kind": kind.as_str()}));
            let patch: TaskPatch =
                serde_json::from_value(serde_json::Value::Object(patch)).map_err(unavailable)?;
            match tasks
                .update(cx, task_key, patch, Some(current.version))
                .await
            {
                Ok(task) => {
                    return match input.description.as_deref() {
                        Some(text) if !text.trim().is_empty() => {
                            self.append_description(cx, task, text).await
                        }
                        _ => Ok(Some(task)),
                    };
                }
                Err(TasksError::NotFound) => return Ok(None),
                Err(TasksError::VersionConflict { .. }) => {}
                Err(e) => return Err(from_tasks(e).into()),
            }
        }
        Err(CrmError::Conflict { existing: None }.into())
    }

    /// Adds `text` as a new paragraph to the task's description, keeping what is there. A text
    /// already in the description is not added again, so a repeated request changes nothing.
    /// The edit is guarded by the revision just read and repeated when
    /// someone edited meanwhile.
    async fn append_description(
        &self,
        cx: &Ctx,
        mut task: Task,
        text: &str,
    ) -> Result<Option<Task>, Failure> {
        let text = text.trim();
        let tasks = self.tasks()?;
        for _ in 0..3 {
            if task.description_md.contains(text) {
                return Ok(Some(task));
            }
            let markdown = if task.description_md.trim().is_empty() {
                text.to_owned()
            } else {
                format!("{}\n\n{text}", task.description_md.trim_end())
            };
            let edit = EditDescription {
                base_rev: task.description_rev,
                markdown,
            };
            match tasks.edit_description(cx, &task.key, edit, None).await {
                Ok(done) => return Ok(Some(done)),
                Err(TasksError::NotFound) => return Ok(None),
                Err(e) => {
                    // A concurrent edit: read the task again and retry; the last error surfaces.
                    task = match tasks.get(cx, &task.key).await {
                        Ok(t) => t,
                        Err(TasksError::NotFound) => return Ok(None),
                        Err(_) => return Err(from_tasks(e).into()),
                    };
                }
            }
        }
        Err(CrmError::Conflict { existing: None }.into())
    }

    #[allow(clippy::too_many_arguments)]
    async fn create_task(
        &self,
        cx: &Ctx,
        deal: &DealRow,
        facts: &Facts,
        kind: NextActionKind,
        input: &SetNextAction,
        title: Option<String>,
        request_id: &str,
    ) -> Result<Task, Failure> {
        let agent = is_agent(cx);
        let assignee = facts.assignee(cx, deal);
        let mut custom = json!({"company": format!("C-{}", deal.company_number), "next_action_kind": kind.as_str()});
        if let Some(contact) = &facts.contact {
            custom["contact"] = json!(contact);
        }
        let mut body = json!({
            "mode": if agent { "suggest" } else { "create" },
            "title": title.unwrap_or_else(|| default_title(kind, &deal.company_name)),
            "type": "sales",
            "project": crate::repo::project_of(deal.project_id).to_string(),
            "due_date": input.due,
            "custom": custom,
            "source": {"ref": deal.key(), "meta": {"next_action": kind.as_str()}, "owner": deal.owner_id},
            "idempotency_key": format!("crm:next_action:{}:{request_id}", deal.id),
        });
        if let Some(description) = &input.description {
            body["description_md"] = json!(description);
        }
        if let Some(user) = assignee {
            body[if agent {
                "assignee_hint"
            } else {
                "assignee_id"
            }] = json!(user);
        }
        let create: CreateTask = serde_json::from_value(body).map_err(unavailable)?;
        self.tasks()?
            .create(cx, create)
            .await
            .map_err(|e| Failure::from(from_tasks(e)))
    }

    /// What the deal's company and pipeline contribute to a new next-action task.
    async fn facts(&self, tx: &mut Tx, deal: &DealRow) -> Result<Facts, Failure> {
        let company_owner: Option<Uuid> =
            sqlx::query_scalar("SELECT owner_id FROM crm.company WHERE id = $1")
                .bind(deal.company_id)
                .fetch_one(&mut **tx)
                .await?;
        let lead: Option<Uuid> =
            sqlx::query_scalar("SELECT lead_user_id FROM crm.pipeline WHERE id = $1")
                .bind(deal.pipeline_id)
                .fetch_one(&mut **tx)
                .await?;
        let contact: Option<i64> = sqlx::query_scalar(
            "SELECT p.number FROM crm.affiliation a JOIN crm.person p ON p.id = a.person_id \
             WHERE a.company_id = $1 AND a.is_primary_contact AND a.is_current \
             AND p.deleted_at IS NULL AND p.status = 'active'",
        )
        .bind(deal.company_id)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(Facts {
            company_owner,
            lead,
            contact: contact.map(|n| format!("P-{n}")),
        })
    }

    /// Enqueues a `crm.complete_task` job for each open, accepted next-action task of the deal,
    /// in the caller's transaction. The job runs as the deciding actor.
    pub(crate) async fn enqueue_completions(
        &self,
        tx: &mut Tx,
        deal_id: Uuid,
        reason: &str,
    ) -> Result<usize, Failure> {
        self.enqueue_completion_jobs(tx, deal_id, reason, None, None)
            .await
    }

    /// As [`enqueue_completions`](Self::enqueue_completions), narrowed for a held meeting: only
    /// the current accepted next action of `kind` (earliest due first), and only when it was set
    /// before the meeting started.
    pub(crate) async fn enqueue_meeting_completion(
        &self,
        tx: &mut Tx,
        deal_id: Uuid,
        reason: &str,
        started_at: wrapt_core::Timestamp,
    ) -> Result<usize, Failure> {
        self.enqueue_completion_jobs(
            tx,
            deal_id,
            reason,
            Some(NextActionKind::Meeting),
            Some(started_at),
        )
        .await
    }

    async fn enqueue_completion_jobs(
        &self,
        tx: &mut Tx,
        deal_id: Uuid,
        reason: &str,
        kind: Option<NextActionKind>,
        set_before: Option<wrapt_core::Timestamp>,
    ) -> Result<usize, Failure> {
        let rows = sqlx::query(
            "SELECT task_id, task_key FROM crm.linked_task WHERE deal_id = $1 \
             AND next_action_kind IS NOT NULL AND NOT suggested \
             AND status NOT IN ('done', 'canceled') \
             AND ($2::text IS NULL OR next_action_kind = $2) \
             AND ($3::timestamptz IS NULL OR set_at < $3) \
             ORDER BY due_date NULLS LAST, set_at, task_id \
             LIMIT CASE WHEN $2::text IS NULL THEN NULL ELSE 1 END",
        )
        .bind(deal_id)
        .bind(kind.map(NextActionKind::as_str))
        .bind(set_before)
        .fetch_all(&mut **tx)
        .await?;
        if rows.is_empty() {
            return Ok(0);
        }
        let jobs = self
            .deps
            .jobs
            .get()
            .ok_or_else(|| Failure::Error(unavailable("jobs")))?;
        for row in &rows {
            let task_id: Uuid = row.try_get("task_id")?;
            let task_key: String = row.try_get("task_key")?;
            jobs.enqueue(
                tx,
                JobDraft::new(
                    COMPLETE_TASK,
                    &json!({
                        "task_id": task_id,
                        "task_key": task_key,
                        "reason": reason,
                        "kind": kind.map(NextActionKind::as_str),
                    }),
                )
                .unique_key(&format!(
                    "complete:{task_id}:{}",
                    kind.map_or("any", NextActionKind::as_str)
                )),
            )
            .await
            .map_err(|e| Failure::Error(unavailable(e)))?;
        }
        Ok(rows.len())
    }
}

/// The key of the deal's current accepted next-action task.
async fn current_task(tx: &mut Tx, deal: Uuid) -> Result<Option<String>, Failure> {
    Ok(sqlx::query_scalar(
        "SELECT task_key FROM crm.linked_task WHERE deal_id = $1 AND next_action_kind IS NOT NULL \
         AND status NOT IN ('done', 'canceled') AND NOT suggested \
         ORDER BY due_date NULLS LAST, set_at, task_id LIMIT 1",
    )
    .bind(deal)
    .fetch_optional(&mut **tx)
    .await?)
}

struct Facts {
    company_owner: Option<Uuid>,
    lead: Option<Uuid>,
    contact: Option<String>,
}

impl Facts {
    /// The assignee (or, for an agent, the suggestion's recipient hint): the deal owner, else the
    /// company owner, else the caller when it is a person, else the pipeline lead (CRM-FR-16).
    fn assignee(&self, cx: &Ctx, deal: &DealRow) -> Option<Uuid> {
        deal.owner_id
            .or(self.company_owner)
            .or_else(|| {
                (cx.actor().kind() == ActorKind::User).then(|| cx.actor().user_id().as_uuid())
            })
            .or(self.lead)
    }
}
