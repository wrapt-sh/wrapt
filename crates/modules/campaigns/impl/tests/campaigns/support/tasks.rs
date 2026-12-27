//! A fake Tasks service for the Campaigns tests: it records what Campaigns asks of it, applies
//! `set_source_acl` and `cancel_by_source` to its own little store, and can be told to fail.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Ctx, FieldError, Version};
use wrapt_tasks_api::{
    AcceptSuggestion, BatchUpdate, BatchUpdateResult, CancelBySource, ChangedSince, CodeLink,
    CreateTask, DismissSuggestion, EditDescription, LinkPullRequest, MoveTask, NewRelation,
    OriginTask, Relation, RelationId, SetVisibility, SourceAcl, SuggestionPatch, Task, TaskChange,
    TaskPatch, TaskVisibility, TasksError, TasksService,
};

/// One task of the fake store.
#[derive(Debug, Clone)]
pub struct FakeTask {
    pub key: String,
    pub number: u32,
    pub id: Uuid,
    pub title: String,
    pub status: String,
    pub source: Option<String>,
    pub custom: Value,
    pub visibility: String,
    pub principals: Vec<Uuid>,
    pub version: i64,
    pub archived: bool,
}

/// What the next `cancel_by_source` does.
#[derive(Debug, Clone, Copy)]
pub enum CancelScript {
    /// Fails as a dependency would.
    Fail,
    /// Cancels the tasks, but reports one as still open.
    Partial,
}

#[derive(Default)]
struct State {
    next: u32,
    tasks: BTreeMap<String, FakeTask>,
    created: Vec<Value>,
    acl_calls: Vec<(String, String, SourceAcl)>,
    fail_acl: BTreeSet<String>,
    reject_acl: BTreeSet<String>,
    cancel_calls: Vec<(String, UserId)>,
    cancel_script: VecDeque<CancelScript>,
    fail_create: bool,
    /// Creates after which `create` fails: `Some(n)` lets n more succeed.
    fail_after: Option<usize>,
    /// The next `create` stops here until released.
    hold: Option<Arc<Hold>>,
    by_idempotency: BTreeMap<String, String>,
}

/// A paused `create`: `entered` says it arrived, `release` lets it go on.
#[derive(Default)]
pub struct Hold {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl Hold {
    /// Waits until a create is paused here.
    pub async fn entered(&self) {
        self.entered.notified().await;
    }

    /// Lets the paused create go on.
    pub fn release(&self) {
        self.release.notify_one();
    }
}

/// See the module documentation.
#[derive(Default)]
pub struct FakeTasks {
    state: Mutex<State>,
}

fn nope<T>() -> Result<T, TasksError> {
    Err(TasksError::Unavailable)
}

impl FakeTasks {
    fn st(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The `CreateTask` bodies received, as JSON, oldest first.
    pub fn created(&self) -> Vec<Value> {
        self.st().created.clone()
    }

    /// The fake task `key`.
    pub fn task(&self, key: &str) -> Option<FakeTask> {
        self.st().tasks.get(key).cloned()
    }

    /// Every task of the fake store.
    pub fn all(&self) -> Vec<FakeTask> {
        self.st().tasks.values().cloned().collect()
    }

    /// Adds a task that points at `source`.
    pub fn add(&self, source: &str, title: &str, status: &str) -> String {
        let mut st = self.st();
        st.next += 1;
        let number = st.next;
        let key = format!("T-{number}");
        st.tasks.insert(
            key.clone(),
            FakeTask {
                key: key.clone(),
                number,
                id: Uuid::now_v7(),
                title: title.to_owned(),
                status: status.to_owned(),
                source: Some(source.to_owned()),
                custom: json!({}),
                visibility: "org".into(),
                principals: vec![],
                version: 1,
                archived: false,
            },
        );
        key
    }

    /// Archives `key`: the task stays in the store (and keeps its access) but leaves the index.
    pub fn archive_task(&self, key: &str) {
        if let Some(t) = self.st().tasks.get_mut(key) {
            t.archived = true;
            t.version += 1;
        }
    }

    /// Makes `set_source_acl` fail for `key`.
    pub fn fail_acl_for(&self, key: &str) {
        self.st().fail_acl.insert(key.to_owned());
    }

    /// Makes `set_source_acl` refuse the access of `key` as Tasks does a list it does not accept.
    pub fn reject_acl_for(&self, key: &str) {
        self.st().reject_acl.insert(key.to_owned());
    }

    /// Points `key` at another source, as if it had been moved away from the campaign.
    pub fn detach(&self, key: &str) {
        if let Some(t) = self.st().tasks.get_mut(key) {
            t.source = Some("MC-9999".to_owned());
        }
    }

    /// Stops failing `set_source_acl`.
    pub fn heal_acl(&self) {
        self.st().fail_acl.clear();
    }

    /// The `(task, source, acl)` of every `set_source_acl` call.
    pub fn acl_calls(&self) -> Vec<(String, String, SourceAcl)> {
        self.st().acl_calls.clone()
    }

    /// Queues what the next `cancel_by_source` calls do; afterwards they succeed.
    pub fn script_cancel(&self, steps: &[CancelScript]) {
        self.st().cancel_script.extend(steps.iter().copied());
    }

    /// The `(source, actor)` of every `cancel_by_source` call.
    pub fn cancel_calls(&self) -> Vec<(String, UserId)> {
        self.st().cancel_calls.clone()
    }

    /// Lets `n` more creates succeed, then fails every one.
    pub fn fail_create_after(&self, n: usize) {
        self.st().fail_after = Some(n);
    }

    /// Pauses the next `create` (before it makes anything) until the returned hold is released.
    pub fn hold_next_create(&self) -> Arc<Hold> {
        let hold = Arc::new(Hold::default());
        self.st().hold = Some(hold.clone());
        hold
    }

    /// Stops failing after `fail_create_after`.
    pub fn heal_create(&self) {
        self.st().fail_after = None;
    }

    /// Makes `create` fail.
    pub fn fail_create(&self, on: bool) {
        self.st().fail_create = on;
    }

    fn dto(t: &FakeTask) -> Task {
        let actor = json!({"user_id": "00000000-0000-7000-8000-000000000001", "via": {"type": "system", "user_id": "00000000-0000-7000-8000-000000000001", "component": "campaigns.tests"}});
        let category = match t.status.as_str() {
            "suggested" => "triage",
            "backlog" => "backlog",
            "in_progress" | "in_review" => "started",
            "done" => "completed",
            "canceled" => "canceled",
            _ => "unstarted",
        };
        serde_json::from_value(json!({
            "id": t.id, "key": t.key, "ref": t.key, "number": t.number, "version": t.version,
            "created_at": "2026-11-01T12:00:00Z", "updated_at": "2026-11-01T12:00:00Z",
            "created_by": actor, "updated_by": actor, "archived_at": if t.archived { json!("2026-11-01T12:00:00Z") } else { Value::Null }, "deleted_at": null,
            "url": format!("/tasks/{}", t.key), "type": "mkt", "title": t.title,
            "description_md": "", "description_rev": 1,
            "status": t.status, "status_category": category,
            "priority": "none", "assignee_id": null, "rank": "a",
            "due_date": null, "started_at": null, "completed_at": null,
            "canceled_at": null, "cancel_reason": null, "custom": t.custom,
            "visibility": t.visibility, "principals": t.principals, "data_class": null,
            "origin_channel": "api", "ai_provenance": null, "idempotency_key": null, "labels": [],
            "attachments": null, "children": {"total": 0, "done": 0}, "blocked": false,
            "subscribed": false, "parent": null,
            "source": t.source.as_ref().map(|s| json!({"ref": s, "anchor": null, "meta": null, "excerpt": null})),
            "suggestion": null
        }))
        .unwrap()
    }
}

#[async_trait]
impl TasksService for FakeTasks {
    async fn get(&self, cx: &Ctx, key: &str) -> Result<Task, TasksError> {
        let st = self.st();
        let t = st.tasks.get(key).ok_or(TasksError::NotFound)?;
        let me = cx.principal().user_id.as_uuid();
        if t.visibility == "restricted"
            && !t.principals.contains(&me)
            && !cx.principal().is_system()
        {
            return Err(TasksError::NotFound);
        }
        Ok(Self::dto(t))
    }

    async fn create(&self, _: &Ctx, input: CreateTask) -> Result<Task, TasksError> {
        let hold = self.st().hold.take();
        if let Some(hold) = hold {
            hold.entered.notify_one();
            hold.release.notified().await;
        }
        let mut st = self.st();
        if st.fail_create {
            return nope();
        }
        match st.fail_after {
            Some(0) => return nope(),
            Some(n) => st.fail_after = Some(n - 1),
            None => {}
        }
        if let Some(known) = input
            .idempotency_key
            .as_ref()
            .and_then(|k| st.by_idempotency.get(k))
            .cloned()
        {
            let t = st.tasks.get(&known).cloned().unwrap();
            return Ok(Self::dto(&t));
        }
        let body = serde_json::to_value(&input).unwrap();
        st.created.push(body);
        st.next += 1;
        let number = st.next;
        let key = format!("T-{number}");
        let status = if input.mode == Some(wrapt_tasks_api::Mode::Suggest) {
            "suggested"
        } else {
            "todo"
        };
        let t = FakeTask {
            key: key.clone(),
            number,
            id: Uuid::now_v7(),
            title: input.title.clone(),
            status: status.to_owned(),
            source: input.source.as_ref().map(|s| s.reference.clone()),
            custom: Value::Object(input.custom.clone()),
            visibility: "org".into(),
            principals: vec![],
            version: 1,
            archived: false,
        };
        let dto = Self::dto(&t);
        if let Some(k) = &input.idempotency_key {
            st.by_idempotency.insert(k.clone(), key.clone());
        }
        st.tasks.insert(key, t);
        Ok(dto)
    }

    async fn set_source_acl(
        &self,
        _: &Ctx,
        key: &str,
        source_ref: &str,
        acl: SourceAcl,
    ) -> Result<Task, TasksError> {
        let mut st = self.st();
        st.acl_calls
            .push((key.to_owned(), source_ref.to_owned(), acl.clone()));
        if st.fail_acl.contains(key) {
            return nope();
        }
        if st.reject_acl.contains(key) || acl.principals.len() > 100 {
            return Err(TasksError::Invalid(vec![FieldError::new(
                "/principals",
                "invalid_value",
                "A task may have at most 100 principals.",
            )]));
        }
        let t = st.tasks.get_mut(key).ok_or(TasksError::NotFound)?;
        if t.source.as_deref() != Some(source_ref) {
            return Err(TasksError::Invalid(vec![FieldError::new(
                "/source",
                "invalid_value",
                "The task does not belong to this source.",
            )]));
        }
        let (visibility, principals) = match acl.visibility {
            TaskVisibility::Org => ("org".to_owned(), Vec::new()),
            TaskVisibility::Restricted => ("restricted".to_owned(), acl.principals),
        };
        if t.visibility != visibility || t.principals != principals {
            t.visibility = visibility;
            t.principals = principals;
            t.version += 1;
        }
        Ok(Self::dto(t))
    }

    async fn cancel_by_source(
        &self,
        _: &Ctx,
        source_ref: &str,
        actor: UserId,
    ) -> Result<CancelBySource, TasksError> {
        let mut st = self.st();
        st.cancel_calls.push((source_ref.to_owned(), actor));
        let step = st.cancel_script.pop_front();
        if matches!(step, Some(CancelScript::Fail)) {
            return nope();
        }
        let mut out = CancelBySource::default();
        for t in st.tasks.values_mut() {
            if t.source.as_deref() == Some(source_ref)
                && !matches!(t.status.as_str(), "done" | "canceled")
            {
                if matches!(step, Some(CancelScript::Partial)) && out.open == 0 {
                    out.open += 1;
                    continue;
                }
                t.status = "canceled".to_owned();
                t.version += 1;
                out.canceled += 1;
            }
        }
        Ok(out)
    }

    async fn source_task_keys(&self, _: &Ctx, source_ref: &str) -> Result<Vec<String>, TasksError> {
        let st = self.st();
        Ok(st
            .tasks
            .values()
            .filter(|t| t.source.as_deref() == Some(source_ref))
            .map(|t| t.key.clone())
            .collect())
    }

    async fn update(
        &self,
        _: &Ctx,
        _: &str,
        _: TaskPatch,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn update_suggestion(
        &self,
        _: &Ctx,
        _: &str,
        _: SuggestionPatch,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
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
        _: &Ctx,
        _: &str,
        _: AcceptSuggestion,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn dismiss(
        &self,
        _: &Ctx,
        _: &str,
        _: DismissSuggestion,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn set_visibility(
        &self,
        _: &Ctx,
        _: &str,
        _: SetVisibility,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
    }
    async fn clear_source_excerpt(
        &self,
        _: &Ctx,
        _: &str,
        _: Option<Version>,
    ) -> Result<Task, TasksError> {
        nope()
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
        nope()
    }
    async fn code_links(&self, _: &Ctx, _: &str) -> Result<Vec<CodeLink>, TasksError> {
        nope()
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
}
