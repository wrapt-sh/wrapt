//! A stand-in for Tasks (C1): records what Meetings sends and answers as scripted.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;

use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;
use wrapt_core::{Ctx, Version};
use wrapt_tasks_api::{
    AcceptSuggestion, BatchUpdate, BatchUpdateResult, ChangedSince, CodeLink, CreateTask,
    DismissSuggestion, EditDescription, LinkPullRequest, MoveTask, NewRelation, OriginTask,
    Relation, RelationId, SetVisibility, SuggestionPatch, Task, TaskChange, TaskPatch, TaskStatus,
    TasksError, TasksService,
};

/// One recorded call: the task key, the actor kind and the payload.
#[derive(Debug, Clone)]
pub struct Call<T> {
    pub key: String,
    pub actor: String,
    pub input: T,
}

type Hook = futures_core::future::BoxFuture<'static, ()>;

#[derive(Default)]
pub struct FakeTasks {
    /// Runs once, after the next `create` made its task and before it answers.
    after_create: Mutex<Option<Box<dyn FnOnce() -> Hook + Send>>>,
    pub creates: Mutex<Vec<CreateTask>>,
    pub actors: Mutex<Vec<String>>,
    pub updates: Mutex<Vec<Call<SuggestionPatch>>>,
    pub dismissals: Mutex<Vec<Call<DismissSuggestion>>>,
    pub visibility: Mutex<Vec<Call<SetVisibility>>>,
    pub cleared: Mutex<Vec<String>>,
    /// A person's own edits of a task (`TasksService::update`).
    pub human_updates: Mutex<Vec<Call<TaskPatch>>>,
    /// A person's acceptances (`TasksService::accept`).
    pub accepts: Mutex<Vec<Call<AcceptSuggestion>>>,
    pub human_update_errors: Mutex<VecDeque<TasksError>>,
    /// Task key and id by idempotency key.
    by_key: Mutex<BTreeMap<String, (String, Uuid)>>,
    next: Mutex<u32>,
    /// Answers for the next `update_suggestion` calls, one each.
    pub update_errors: Mutex<VecDeque<TasksError>>,
    pub dismiss_errors: Mutex<VecDeque<TasksError>>,
    pub clear_errors: Mutex<VecDeque<TasksError>>,
    pub visibility_errors: Mutex<VecDeque<TasksError>>,
    pub create_errors: Mutex<VecDeque<TasksError>>,
    /// The status and version `get` answers for a task key (unknown keys: not found).
    pub known: Mutex<BTreeMap<String, (TaskStatus, i64)>>,
}

impl FakeTasks {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    /// Pauses the next `create` after it made the task: `hook` runs first, then `create` answers.
    pub fn after_next_create(&self, hook: impl FnOnce() -> Hook + Send + 'static) {
        *self.after_create.lock().unwrap() = Some(Box::new(hook));
    }

    pub fn create_count(&self) -> usize {
        self.creates.lock().unwrap().len()
    }

    /// Distinct tasks created.
    pub fn tasks(&self) -> usize {
        self.by_key.lock().unwrap().len()
    }

    pub fn created(&self) -> Vec<CreateTask> {
        self.creates.lock().unwrap().clone()
    }

    pub fn created_titled(&self, title: &str) -> CreateTask {
        self.created()
            .into_iter()
            .find(|c| c.title == title)
            .unwrap_or_else(|| panic!("no create titled {title}"))
    }

    pub fn id_of(&self, idempotency_key: &str) -> Uuid {
        self.by_key.lock().unwrap()[idempotency_key].1
    }

    pub fn key_of(&self, idempotency_key: &str) -> String {
        self.by_key.lock().unwrap()[idempotency_key].0.clone()
    }

    pub fn update_count(&self) -> usize {
        self.updates.lock().unwrap().len()
    }
}

fn task(key: &str, id: Uuid, input: &CreateTask) -> Task {
    let actor = json!({"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"fixture"});
    let attribution = json!({"user_id":"00000000-0000-7000-8000-000000000001","via":actor});
    let number: i64 = key.trim_start_matches("T-").parse().unwrap();
    serde_json::from_value(json!({
        "id": id,
        "key": key, "ref": key, "number": number, "version": 1,
        "created_at": "2026-10-25T12:00:00Z", "updated_at": "2026-10-25T12:00:00Z",
        "created_by": attribution, "updated_by": attribution,
        "archived_at": null, "deleted_at": null, "url": format!("/tasks/{key}"),
        "type": input.type_key, "title": input.title, "description_md": "", "description_rev": 1,
        "status": "suggested", "status_category": "triage", "priority": "none",
        "assignee_id": null, "rank": "a", "due_date": null, "started_at": null,
        "completed_at": null, "canceled_at": null, "cancel_reason": null, "custom": {},
        "visibility": "org", "principals": [], "data_class": null, "origin_channel": "mcp",
        "ai_provenance": null, "idempotency_key": input.idempotency_key, "labels": [],
        "attachments": null, "children": {"total": 0, "done": 0}, "blocked": false,
        "subscribed": false, "parent": null, "source": null, "suggestion": null
    }))
    .unwrap()
}

fn nope<T>() -> Result<T, TasksError> {
    Err(TasksError::NotFound)
}

fn blank(key: &str) -> Task {
    task(
        key,
        Uuid::now_v7(),
        &serde_json::from_value(json!({"title": "x"})).unwrap(),
    )
}

#[async_trait]
impl TasksService for FakeTasks {
    async fn get(&self, _: &Ctx, key: &str) -> Result<Task, TasksError> {
        let Some((status, version)) = self.known.lock().unwrap().get(key).copied() else {
            return nope();
        };
        let mut task = blank(key);
        task.status = status;
        task.status_category = status.category();
        task.version = Version::try_from(version).unwrap();
        Ok(task)
    }

    async fn create(&self, cx: &Ctx, input: CreateTask) -> Result<Task, TasksError> {
        self.creates.lock().unwrap().push(input.clone());
        self.actors
            .lock()
            .unwrap()
            .push(format!("{:?}", cx.actor().kind()));
        if let Some(error) = self.create_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        let idem = input.idempotency_key.clone().unwrap_or_default();
        let (key, id) = {
            let mut by_key = self.by_key.lock().unwrap();
            let mut next = self.next.lock().unwrap();
            by_key
                .entry(idem)
                .or_insert_with(|| {
                    *next += 1;
                    (format!("T-{}", 100 + *next), Uuid::now_v7())
                })
                .clone()
        };
        let made = task(&key, id, &input);
        let hook = self.after_create.lock().unwrap().take();
        if let Some(hook) = hook {
            hook().await;
        }
        Ok(made)
    }

    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: TaskPatch,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.human_updates.lock().unwrap().push(Call {
            key: key.to_owned(),
            actor: format!("{:?}", cx.actor().kind()),
            input: patch,
        });
        if let Some(error) = self.human_update_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        Ok(blank(key))
    }

    async fn update_suggestion(
        &self,
        cx: &Ctx,
        key: &str,
        patch: SuggestionPatch,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.updates.lock().unwrap().push(Call {
            key: key.to_owned(),
            actor: format!("{:?}", cx.actor().kind()),
            input: patch,
        });
        if let Some(error) = self.update_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        Ok(blank(key))
    }

    async fn delete(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<(), TasksError> {
        nope()
    }

    async fn restore(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<Task, TasksError> {
        nope()
    }

    async fn archive(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<Task, TasksError> {
        nope()
    }

    async fn unarchive(&self, _: &Ctx, _: &str, _: Option<Version>) -> Result<Task, TasksError> {
        nope()
    }

    async fn move_task(
        &self,
        _: &Ctx,
        _: &str,
        _: MoveTask,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }

    async fn accept(
        &self,
        cx: &Ctx,
        key: &str,
        input: AcceptSuggestion,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.accepts.lock().unwrap().push(Call {
            key: key.to_owned(),
            actor: format!("{:?}", cx.actor().kind()),
            input,
        });
        Ok(blank(key))
    }

    async fn dismiss(
        &self,
        cx: &Ctx,
        key: &str,
        input: DismissSuggestion,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.dismissals.lock().unwrap().push(Call {
            key: key.to_owned(),
            actor: format!("{:?}", cx.actor().kind()),
            input,
        });
        if let Some(error) = self.dismiss_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        Ok(blank(key))
    }

    async fn set_visibility(
        &self,
        cx: &Ctx,
        key: &str,
        input: SetVisibility,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        self.visibility.lock().unwrap().push(Call {
            key: key.to_owned(),
            actor: format!("{:?}", cx.actor().kind()),
            input,
        });
        if let Some(error) = self.visibility_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        Ok(blank(key))
    }

    async fn clear_source_excerpt(
        &self,
        _: &Ctx,
        key: &str,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        if let Some(error) = self.clear_errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        self.cleared.lock().unwrap().push(key.to_owned());
        Ok(blank(key))
    }

    async fn edit_description(
        &self,
        _: &Ctx,
        _: &str,
        _: EditDescription,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }

    async fn add_relation(
        &self,
        _: &Ctx,
        _: &str,
        _: NewRelation,
        _: Option<Version>,
    ) -> Result<Relation, TasksError> {
        nope()
    }

    async fn remove_relation(
        &self,
        _: &Ctx,
        _: &str,
        _: RelationId,
        _: Option<Version>,
    ) -> Result<(), TasksError> {
        nope()
    }

    async fn subscribe(&self, _: &Ctx, _: &str) -> Result<(), TasksError> {
        nope()
    }

    async fn unsubscribe(&self, _: &Ctx, _: &str) -> Result<(), TasksError> {
        nope()
    }

    async fn batch_update(
        &self,
        _: &Ctx,
        _: BatchUpdate,
    ) -> Result<Vec<BatchUpdateResult>, TasksError> {
        nope()
    }

    async fn validate_origin(&self, _: &Ctx, _: &str) -> Result<OriginTask, TasksError> {
        nope()
    }

    async fn changed_since(&self, _: &Ctx, _: ChangedSince) -> Result<Vec<TaskChange>, TasksError> {
        Ok(Vec::new())
    }

    async fn code_links(&self, _: &Ctx, _: &str) -> Result<Vec<CodeLink>, TasksError> {
        Ok(Vec::new())
    }

    async fn link_pull_request(
        &self,
        _: &Ctx,
        _: &str,
        _: LinkPullRequest,
        _: Option<Version>,
    ) -> Result<CodeLink, TasksError> {
        nope()
    }

    async fn unlink_code(
        &self,
        _: &Ctx,
        _: &str,
        _: Uuid,
        _: Option<Version>,
    ) -> Result<(), TasksError> {
        nope()
    }
    async fn set_source_acl(
        &self,
        _: &Ctx,
        _: &str,
        _: &str,
        _: wrapt_tasks_api::SourceAcl,
    ) -> Result<wrapt_tasks_api::Task, TasksError> {
        nope()
    }
    async fn cancel_by_source(
        &self,
        _: &Ctx,
        _: &str,
        _: wrapt_core::id::UserId,
    ) -> Result<wrapt_tasks_api::CancelBySource, TasksError> {
        nope()
    }
}
