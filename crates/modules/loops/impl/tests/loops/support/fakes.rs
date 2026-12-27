//! Stand-ins for the services a run writes through: Tasks (C1) and the proposal gate (C8). They
//! record what they were called with and answer as scripted; Loops never sees the real modules.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_core::refs::HumanKey;
use wrapt_core::{Ctx, Version};
use wrapt_notes_api::{
    AddMember, AgentEditRecord, AttachNote, ChangedSince as NoteSince, ContentFormat, ContentRead,
    ContentRequest, CreateNote, CreateSpace, EditOutcome, EditRequest, MemberPatch, MoveNote, Note,
    NoteChange, NoteContent, NoteExport, NotePatch, NotesError, NotesService, RevertOutcome, Space,
    SpaceId, SpaceMember, SpacePatch, TrashedNote, TreeNode,
};
use wrapt_shell_api::{
    GateOutcome, Proposal, ProposalDraft, ProposalService, ProposalState, ShellError, Submitted,
};
use wrapt_tasks_api::{
    AcceptSuggestion, BatchUpdate, BatchUpdateResult, ChangedSince, CreateTask, DismissSuggestion,
    EditDescription, MoveTask, NewRelation, OriginTask, Relation, RelationId, SetVisibility,
    SuggestionPatch, Task, TaskChange, TaskPatch, TasksError, TasksService,
};

fn nope<T>() -> Result<T, TasksError> {
    Err(TasksError::NotFound)
}

/// A Tasks service that creates fictional tasks, once per idempotency key.
#[derive(Default)]
pub struct FakeTasks {
    /// Every `create` call, in order (replays included).
    pub calls: Mutex<Vec<CreateTask>>,
    /// Task keys by idempotency key.
    by_key: Mutex<BTreeMap<String, String>>,
    next: AtomicUsize,
    /// Errors to answer the next creates with, one each.
    pub errors: Mutex<VecDeque<TasksError>>,
    /// The contexts of the calls (the actor of each).
    pub agents: Mutex<Vec<String>>,
    /// Changed tasks the digest reads, each with the user who may see it (`None`: everyone).
    pub changes: Mutex<Vec<(TaskChange, Option<wrapt_core::id::UserId>)>>,
    /// Runs before each `changed_since` answers, with the 1-based index of the call.
    pub on_changed_since: Mutex<Option<ChangedHook>>,
    /// How many `changed_since` calls were made.
    pub changed_calls: AtomicUsize,
}

/// A side effect a test runs inside a `changed_since` call, given the 1-based call index and the
/// grant of the calling agent.
pub type ChangedHook = std::sync::Arc<
    dyn Fn(usize, wrapt_core::id::GrantId) -> futures_core::future::BoxFuture<'static, ()>
        + Send
        + Sync,
>;

impl FakeTasks {
    /// Scripts one changed task for `changed_since`.
    pub fn script_change(&self, change: TaskChange, only_for: Option<wrapt_core::id::UserId>) {
        self.changes.lock().unwrap().push((change, only_for));
    }

    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            next: AtomicUsize::new(100),
            ..Self::default()
        })
    }

    /// The tasks created, by distinct key.
    pub fn created(&self) -> usize {
        self.by_key.lock().unwrap().len()
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    pub fn fail_next(&self, error: TasksError) {
        self.errors.lock().unwrap().push_back(error);
    }
}

fn task(key: &str, input: &CreateTask) -> Task {
    let actor = json!({"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"fixture"});
    let attribution = json!({"user_id":"00000000-0000-7000-8000-000000000001","via":actor});
    let number: i64 = key.trim_start_matches("T-").parse().unwrap();
    serde_json::from_value(json!({
        "id": uuid::Uuid::now_v7(),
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

#[async_trait]
impl TasksService for FakeTasks {
    async fn get(&self, _cx: &Ctx, _key: &str) -> Result<Task, TasksError> {
        nope()
    }

    async fn create(&self, cx: &Ctx, input: CreateTask) -> Result<Task, TasksError> {
        self.calls.lock().unwrap().push(input.clone());
        self.agents
            .lock()
            .unwrap()
            .push(format!("{:?}", cx.actor().kind()));
        if let Some(error) = self.errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        let idem = input.idempotency_key.clone().unwrap_or_default();
        let key = {
            let mut by_key = self.by_key.lock().unwrap();
            by_key
                .entry(idem)
                .or_insert_with(|| format!("T-{}", self.next.fetch_add(1, Ordering::SeqCst)))
                .clone()
        };
        Ok(task(&key, &input))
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

    async fn code_links(
        &self,
        _: &Ctx,
        _: &str,
    ) -> Result<Vec<wrapt_tasks_api::CodeLink>, TasksError> {
        nope()
    }

    async fn link_pull_request(
        &self,
        _: &Ctx,
        _: &str,
        _: wrapt_tasks_api::LinkPullRequest,
        _: Option<Version>,
    ) -> Result<wrapt_tasks_api::CodeLink, TasksError> {
        nope()
    }

    async fn unlink_code(
        &self,
        _: &Ctx,
        _: &str,
        _: uuid::Uuid,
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

    async fn changed_since(
        &self,
        cx: &Ctx,
        q: ChangedSince,
    ) -> Result<Vec<TaskChange>, TasksError> {
        let n = self.changed_calls.fetch_add(1, Ordering::SeqCst) + 1;
        let hook = self.on_changed_since.lock().unwrap().clone();
        if let (Some(hook), Some(agent)) = (hook, cx.principal().agent.as_ref()) {
            hook(n, agent.grant_id).await;
        }
        let me = cx.principal().user_id;
        let mut rows: Vec<TaskChange> = self
            .changes
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, only)| c.updated_at >= q.since && only.is_none_or(|u| u == me))
            .map(|(c, _)| c.clone())
            .collect();
        rows.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        rows.truncate(q.limit as usize);
        Ok(rows)
    }
}

/// A proposal gate that answers as scripted and serves `get` from a table the test fills.
#[derive(Default)]
pub struct FakeProposals {
    /// Every draft the gate was called with.
    pub drafts: Mutex<Vec<ProposalDraft>>,
    /// The answers for the next gate calls; after them, `Proposed(PC-<n>)`.
    pub answers: Mutex<VecDeque<Result<GateOutcome, ShellError>>>,
    /// Proposals `get` finds, by key.
    pub table: Mutex<BTreeMap<String, Proposal>>,
    /// Keys `get` answers `NotFound` for (the reader cannot see them).
    pub hidden: Mutex<Vec<String>>,
    next: AtomicUsize,
    by_idem: Mutex<BTreeMap<String, String>>,
}

impl FakeProposals {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            next: AtomicUsize::new(1),
            ..Self::default()
        })
    }

    pub fn answer(&self, outcome: Result<GateOutcome, ShellError>) {
        self.answers.lock().unwrap().push_back(outcome);
    }

    pub fn call_count(&self) -> usize {
        self.drafts.lock().unwrap().len()
    }

    /// Makes `get` find a pending proposal `key` from `source_ref`.
    pub fn put(&self, key: &str, source_ref: &str, state: &str) {
        let actor = json!({"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"fixture"});
        let proposal: Proposal = serde_json::from_value(json!({
            "id": uuid::Uuid::now_v7(), "key": key, "ref": key, "kind": "notes.edit",
            "class": "entity_patch", "state": state, "target_ref": null, "base_version": null,
            "stale_at": null, "rationale_md": null, "sources": null, "confidence": null,
            "redacted": false, "source_ref": source_ref, "proposer": actor,
            "created_by": "00000000-0000-7000-8000-000000000001", "reviewers": [],
            "decided_by": null, "decision": null, "policy_outcome": null, "applied": null,
            "error": null, "op": null, "test": false, "expires_at": "2026-11-08T12:00:00Z",
            "version": 1, "created_at": "2026-10-25T12:00:00Z", "updated_at": "2026-10-25T12:00:00Z"
        }))
        .unwrap();
        self.table.lock().unwrap().insert(key.to_owned(), proposal);
    }

    pub fn hide(&self, key: &str) {
        self.hidden.lock().unwrap().push(key.to_owned());
    }
}

#[async_trait]
impl ProposalService for FakeProposals {
    async fn submit(&self, _cx: &Ctx, _draft: ProposalDraft) -> Result<Submitted, ShellError> {
        Err(ShellError::Forbidden)
    }

    async fn gate(&self, _cx: &Ctx, draft: ProposalDraft) -> Result<GateOutcome, ShellError> {
        self.drafts.lock().unwrap().push(draft.clone());
        if let Some(answer) = self.answers.lock().unwrap().pop_front() {
            return answer;
        }
        let key = {
            let mut by = self.by_idem.lock().unwrap();
            by.entry(draft.idempotency_key.clone())
                .or_insert_with(|| format!("PC-{}", self.next.fetch_add(1, Ordering::SeqCst)))
                .clone()
        };
        Ok(GateOutcome::Proposed(key.parse::<HumanKey>().unwrap()))
    }

    async fn get(&self, _cx: &Ctx, key: &HumanKey) -> Result<Proposal, ShellError> {
        let key = key.to_string();
        if self.hidden.lock().unwrap().contains(&key) {
            return Err(ShellError::NotFound);
        }
        self.table
            .lock()
            .unwrap()
            .get(&key)
            .cloned()
            .ok_or(ShellError::NotFound)
    }
}

/// A pending-state helper for readability.
pub const PENDING: ProposalState = ProposalState::Pending;

/// The JSON of a fixture value, for assertions.
pub fn j<T: serde::Serialize>(v: &T) -> Value {
    serde_json::to_value(v).unwrap()
}

fn unbuilt<T>() -> Result<T, NotesError> {
    Err(NotesError::NotFound)
}

/// A Notes service that creates fictional pages, once per idempotency key (as the real one
/// does), and serves `changed_since` from a table the test fills.
#[derive(Default)]
pub struct FakeNotes {
    /// Every `create` call, with the run reference of the agent that made it (or the actor kind),
    /// in order (replays included).
    pub calls: Mutex<Vec<(CreateNote, String)>>,
    /// Page keys by idempotency key.
    by_key: Mutex<BTreeMap<String, String>>,
    next: AtomicUsize,
    /// Errors to answer the next creates with, one each (nothing is created).
    pub errors: Mutex<VecDeque<NotesError>>,
    /// How many next creates succeed and then lose their answer (`Unavailable`).
    lose: AtomicUsize,
    /// Changed pages the digest reads, each with the user who may see it (`None`: everyone).
    pub changes: Mutex<Vec<(NoteChange, Option<wrapt_core::id::UserId>)>>,
    /// How many `changed_since` calls were made.
    pub changed_calls: AtomicUsize,
}

impl FakeNotes {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            next: AtomicUsize::new(300),
            ..Self::default()
        })
    }

    /// The pages created, by distinct key.
    pub fn created(&self) -> usize {
        self.by_key.lock().unwrap().len()
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().unwrap().len()
    }

    pub fn fail_next(&self, error: NotesError) {
        self.errors.lock().unwrap().push_back(error);
    }

    /// The next create commits and then answers `Unavailable`, as a lost response would.
    pub fn lose_next_answer(&self) {
        self.lose.fetch_add(1, Ordering::SeqCst);
    }

    pub fn script_change(&self, change: NoteChange, only_for: Option<wrapt_core::id::UserId>) {
        self.changes.lock().unwrap().push((change, only_for));
    }
}

fn page(key: &str, input: &CreateNote) -> Note {
    let actor = json!({"type":"system","user_id":"00000000-0000-7000-8000-000000000001","component":"fixture"});
    let attribution = json!({"user_id":"00000000-0000-7000-8000-000000000001","via":actor});
    let number: i64 = key.trim_start_matches("N-").parse().unwrap();
    serde_json::from_value(json!({
        "id": uuid::Uuid::now_v7(), "key": key, "ref": key, "version": 1,
        "created_at": "2026-10-25T12:00:00Z", "updated_at": "2026-10-25T12:00:00Z",
        "created_by": attribution, "updated_by": attribution,
        "archived_at": null, "deleted_at": null, "url": format!("/notes/{key}"),
        "number": number,
        "space": {"id": input.space_id, "name": "Fictional space", "kind": "workspace"},
        "parent": input.parent, "breadcrumbs": [], "title": input.title,
        "icon": null, "owner_id": "00000000-0000-7000-8000-000000000001",
        "agent_policy": null, "effective_agent_policy": "direct", "doc_version": 1,
        "attached": [], "created_by_agent": true,
        "role": "editor", "space_role": "editor", "share_count": 0
    }))
    .unwrap()
}

#[async_trait]
impl NotesService for FakeNotes {
    async fn list_spaces(&self, _: &Ctx) -> Result<Vec<Space>, NotesError> {
        unbuilt()
    }
    async fn create_space(&self, _: &Ctx, _: CreateSpace) -> Result<Space, NotesError> {
        unbuilt()
    }
    async fn update_space(
        &self,
        _: &Ctx,
        _: SpaceId,
        _: SpacePatch,
        _: Option<Version>,
    ) -> Result<Space, NotesError> {
        unbuilt()
    }
    async fn archive_space(
        &self,
        _: &Ctx,
        _: SpaceId,
        _: Option<Version>,
    ) -> Result<Space, NotesError> {
        unbuilt()
    }
    async fn list_members(&self, _: &Ctx, _: SpaceId) -> Result<Vec<SpaceMember>, NotesError> {
        unbuilt()
    }
    async fn add_member(
        &self,
        _: &Ctx,
        _: SpaceId,
        _: AddMember,
    ) -> Result<SpaceMember, NotesError> {
        unbuilt()
    }
    async fn update_member(
        &self,
        _: &Ctx,
        _: SpaceId,
        _: wrapt_core::id::UserId,
        _: MemberPatch,
    ) -> Result<SpaceMember, NotesError> {
        unbuilt()
    }
    async fn remove_member(
        &self,
        _: &Ctx,
        _: SpaceId,
        _: wrapt_core::id::UserId,
    ) -> Result<(), NotesError> {
        unbuilt()
    }
    async fn get(&self, _: &Ctx, _: &str) -> Result<Note, NotesError> {
        unbuilt()
    }

    async fn create(&self, cx: &Ctx, input: CreateNote) -> Result<Note, NotesError> {
        let who = match cx.actor() {
            wrapt_core::Actor::Agent { agent, .. } => agent.reference.to_string(),
            other => format!("{:?}", other.kind()),
        };
        self.calls.lock().unwrap().push((input.clone(), who));
        if let Some(error) = self.errors.lock().unwrap().pop_front() {
            return Err(error);
        }
        let idem = input.idempotency_key.clone().unwrap_or_default();
        let key = {
            let mut by_key = self.by_key.lock().unwrap();
            by_key
                .entry(idem)
                .or_insert_with(|| format!("N-{}", self.next.fetch_add(1, Ordering::SeqCst)))
                .clone()
        };
        let lost = self
            .lose
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok();
        if lost {
            return Err(NotesError::Unavailable);
        }
        Ok(page(&key, &input))
    }

    async fn update(
        &self,
        _: &Ctx,
        _: &str,
        _: NotePatch,
        _: Option<Version>,
    ) -> Result<Note, NotesError> {
        unbuilt()
    }
    async fn move_note(&self, _: &Ctx, _: &str, _: MoveNote) -> Result<Note, NotesError> {
        unbuilt()
    }
    async fn trash(&self, _: &Ctx, _: &str) -> Result<(), NotesError> {
        unbuilt()
    }
    async fn restore(&self, _: &Ctx, _: &str) -> Result<Note, NotesError> {
        unbuilt()
    }
    async fn attach(&self, _: &Ctx, _: &str, _: AttachNote) -> Result<Note, NotesError> {
        unbuilt()
    }
    async fn detach(&self, _: &Ctx, _: &str, _: AttachNote) -> Result<Note, NotesError> {
        unbuilt()
    }
    async fn tree(&self, _: &Ctx, _: SpaceId) -> Result<Vec<TreeNode>, NotesError> {
        unbuilt()
    }
    async fn list_attached(&self, _: &Ctx, _: &str) -> Result<Vec<Note>, NotesError> {
        unbuilt()
    }
    async fn trash_list(&self, _: &Ctx) -> Result<Vec<TrashedNote>, NotesError> {
        unbuilt()
    }
    async fn content(&self, _: &Ctx, _: &str, _: ContentFormat) -> Result<NoteContent, NotesError> {
        unbuilt()
    }
    async fn read_content(
        &self,
        _: &Ctx,
        _: &str,
        _: ContentRequest,
    ) -> Result<ContentRead, NotesError> {
        unbuilt()
    }
    async fn export(&self, _: &Ctx, _: &str) -> Result<NoteExport, NotesError> {
        unbuilt()
    }
    async fn edit(&self, _: &Ctx, _: &str, _: EditRequest) -> Result<EditOutcome, NotesError> {
        unbuilt()
    }
    async fn edits(&self, _: &Ctx, _: &str) -> Result<Vec<AgentEditRecord>, NotesError> {
        unbuilt()
    }
    async fn revert_edit(
        &self,
        _: &Ctx,
        _: &str,
        _: uuid::Uuid,
    ) -> Result<RevertOutcome, NotesError> {
        unbuilt()
    }

    async fn changed_since(&self, cx: &Ctx, q: NoteSince) -> Result<Vec<NoteChange>, NotesError> {
        self.changed_calls.fetch_add(1, Ordering::SeqCst);
        let me = cx.principal().user_id;
        let mut rows: Vec<NoteChange> = self
            .changes
            .lock()
            .unwrap()
            .iter()
            .filter(|(c, only)| c.updated_at >= q.since && only.is_none_or(|u| u == me))
            .map(|(c, _)| c.clone())
            .collect();
        rows.sort_by_key(|a| std::cmp::Reverse(a.updated_at));
        rows.truncate(q.limit as usize);
        Ok(rows)
    }
}

/// A plugin tool catalog a test fills and breaks (PL8-4).
#[derive(Default)]
pub struct FakeCatalog {
    pub tools: Mutex<Vec<wrapt_loops::CatalogTool>>,
    pub fail: std::sync::atomic::AtomicBool,
}

impl FakeCatalog {
    pub fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    /// Offers a tool of the fictional plugin `acme-sync`.
    pub fn offer(
        &self,
        tool: &str,
        access: wrapt_loops_api::PluginToolAccess,
        scopes: &[&str],
        classes: &[wrapt_core::principal::DataClass],
    ) {
        self.tools.lock().unwrap().push(wrapt_loops::CatalogTool {
            name: format!("acme-sync.{tool}"),
            plugin: "acme-sync".to_owned(),
            plugin_name: "Acme Sync".to_owned(),
            title: tool.to_owned(),
            description: format!("The fictional tool {tool}."),
            access,
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            data_classes: classes.to_vec(),
        });
    }

    pub fn clear(&self) {
        self.tools.lock().unwrap().clear();
    }

    pub fn set_failing(&self, failing: bool) {
        self.fail.store(failing, Ordering::SeqCst);
    }
}

#[async_trait]
impl wrapt_loops::PluginToolCatalog for FakeCatalog {
    async fn tools(
        &self,
        _: &Ctx,
    ) -> Result<Vec<wrapt_loops::CatalogTool>, wrapt_loops::CatalogError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(wrapt_loops::CatalogError("the database is down".to_owned()));
        }
        Ok(self.tools.lock().unwrap().clone())
    }
}
