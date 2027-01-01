//! C1/C2 service boundary. Lists use the platform query compiler in the implementation crate.

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::{Ctx, Version, id::UserId};

use crate::{
    AcceptSuggestion, BatchUpdate, BatchUpdateResult, CancelBySource, ChangedSince, CodeLink,
    CreateTask, DismissSuggestion, EditDescription, LinkPullRequest, MoveTask, NewRelation,
    OriginTask, Relation, RelationId, SetVisibility, SourceAcl, SuggestionPatch, Task, TaskChange,
    TaskPatch, TasksError,
};

/// The Tasks service; every method authorizes its own caller. In addition to the errors noted
/// per method, every call can return `Disabled` (kill switch) or `Unavailable` (dependency).
/// Agent writes require an expected version and a direct write policy; agents never delete
/// or share. Missing and unreadable resources have the same `NotFound` result.
#[wrapt_core::contract(remote = "tasks")]
#[async_trait]
pub trait TasksService: Send + Sync {
    /// Reads by key or id (core read path, also used by C1 producers).
    ///
    /// # Errors
    /// `NotFound` when missing, deleted or unreadable.
    async fn get(&self, cx: &Ctx, key: &str) -> Result<Task, TasksError>;

    /// C1: creates regular work or a keyed suggestion, with provenance and source inheritance.
    ///
    /// # Errors
    /// `Forbidden` for an agent's explicit create, `Invalid` for fields or an unavailable
    /// source, `Conflict` for an idempotent replay whose task the caller cannot read.
    async fn create(&self, cx: &Ctx, input: CreateTask) -> Result<Task, TasksError>;

    /// Core people's merge patch; producer updates use the separate C1 method below.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `VersionConflict` or `PreconditionRequired`.
    async fn update(
        &self,
        cx: &Ctx,
        key: &str,
        patch: TaskPatch,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// C1: producer patch of an unedited suggestion, including routing hints, never assignment.
    ///
    /// # Errors
    /// `SuggestionEdited` after another person's edit; otherwise `NotFound`, `Forbidden`,
    /// `Invalid`, `VersionConflict` or `PreconditionRequired`.
    async fn update_suggestion(
        &self,
        cx: &Ctx,
        key: &str,
        patch: SuggestionPatch,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// Core soft deletion, only for the creator or an admin; C1 withdrawal uses dismiss.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden` (always for agents) or `VersionConflict`.
    async fn delete(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<(), TasksError>;

    /// Core restore within thirty days; a dismissed C1 suggestion returns to `suggested`.
    ///
    /// # Errors
    /// `NotFound` when missing, unreadable or outside the restore window; otherwise
    /// `Forbidden`, `VersionConflict` or `PreconditionRequired`.
    async fn restore(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// Core archive, retaining the graph reference and readable history.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `VersionConflict` or `PreconditionRequired`.
    async fn archive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// Core unarchive, allocating a live rank at the top of the column.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Conflict`, `VersionConflict` or `PreconditionRequired`.
    async fn unarchive(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// Core move under the rank column lock, using the anchors' current neighbours.
    ///
    /// # Errors
    /// `Invalid` for anchors in another column or a suggestion transition; otherwise
    /// `NotFound`, `Forbidden`, `Conflict`, `VersionConflict` or `PreconditionRequired`.
    async fn move_task(
        &self,
        cx: &Ctx,
        key: &str,
        input: MoveTask,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// C1 suggestion triage: accepts into `todo` or `backlog` with an optional assignee/parent.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `Conflict`, `VersionConflict` or `PreconditionRequired`.
    async fn accept(
        &self,
        cx: &Ctx,
        key: &str,
        input: AcceptSuggestion,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// C1 dismissal and producer withdrawal (`superseded`); a merge uses conjunction-ACL links.
    ///
    /// # Errors
    /// `SuggestionEdited` for withdrawal after a person's edit; otherwise `NotFound`,
    /// `Forbidden`, `Invalid`, `Conflict`, `VersionConflict` or `PreconditionRequired`.
    async fn dismiss(
        &self,
        cx: &Ctx,
        key: &str,
        input: DismissSuggestion,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// Core sharing path (`Share`) and C1 producer privacy path (narrowing only, any status).
    /// Narrowing also removes unreadable assignees, hints and subscriptions atomically.
    ///
    /// # Errors
    /// `Forbidden` for agents/non-sharers, `Conflict` for unsafe widening, or `NotFound`,
    /// `Invalid`, `VersionConflict` or `PreconditionRequired`.
    async fn set_visibility(
        &self,
        cx: &Ctx,
        key: &str,
        input: SetVisibility,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// C1 producer privacy operation, allowed after acceptance and a person's edit.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden` for a non-producer or agent, `VersionConflict` or `PreconditionRequired`.
    async fn clear_source_excerpt(
        &self,
        cx: &Ctx,
        key: &str,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// Core description save with revision history and a three-way merge; emits revisions only.
    ///
    /// # Errors
    /// `VersionConflict` for a merge conflict or expired base, `Invalid` for oversized Markdown,
    /// `NotFound`, `Forbidden` or `PreconditionRequired`. REST attaches `DescriptionConflict`.
    async fn edit_description(
        &self,
        cx: &Ctx,
        key: &str,
        input: EditDescription,
        expected: Option<Version>,
    ) -> Result<Task, TasksError>;

    /// Core relation creation; duplicating cancels the source and copies eligible subscribers.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `Invalid`, `Conflict`, `VersionConflict` or `PreconditionRequired`.
    async fn add_relation(
        &self,
        cx: &Ctx,
        key: &str,
        input: NewRelation,
        expected: Option<Version>,
    ) -> Result<Relation, TasksError>;

    /// Core relation removal, mirrored in the graph with its endpoint conjunction ACL.
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `VersionConflict` or `PreconditionRequired`.
    async fn remove_relation(
        &self,
        cx: &Ctx,
        key: &str,
        id: RelationId,
        expected: Option<Version>,
    ) -> Result<(), TasksError>;

    /// Core opt-in subscription for the caller; producers also subscribe creators and assignees.
    ///
    /// # Errors
    /// `NotFound` for an unreadable task or `Forbidden` for an ineligible caller.
    async fn subscribe(&self, cx: &Ctx, key: &str) -> Result<(), TasksError>;

    /// Core opt-out subscription for the caller, idempotent when already absent.
    ///
    /// # Errors
    /// `NotFound` for an unreadable task or `Forbidden` for an ineligible caller.
    async fn unsubscribe(&self, cx: &Ctx, key: &str) -> Result<(), TasksError>;

    /// Applies people's patches in request order. An atomic failure rolls back every write;
    /// its other items report `409 conflict` with no committed version.
    ///
    /// # Errors
    /// `Invalid` above 200 items, `Forbidden` for an agent above 20; otherwise per-item problems.
    async fn batch_update(
        &self,
        cx: &Ctx,
        input: BatchUpdate,
    ) -> Result<Vec<BatchUpdateResult>, TasksError>;

    /// C2: validates a readable, accepted origin task for another module (for example A/B).
    ///
    /// # Errors
    /// `NotFound` for a missing/unreadable task, `Invalid` for suggested, canceled or deleted work.
    async fn validate_origin(&self, cx: &Ctx, key: &str) -> Result<OriginTask, TasksError>;

    /// Tasks changed at or after `q.since`, newest `updated_at` first, for digests and other
    /// read-only summaries. Applies the caller's visibility and skips archived, deleted and
    /// suggested (untriaged) work.
    ///
    /// # Errors
    /// `Invalid` when `limit` is 0 or above 200; `Disabled` or `Unavailable` as for any call.
    async fn changed_since(&self, cx: &Ctx, q: ChangedSince)
    -> Result<Vec<TaskChange>, TasksError>;

    /// The live code links of a task, pull requests first, then branches, newest first. Branch
    /// rows are returned too; the UI decides which to show.
    ///
    /// # Errors
    /// `NotFound` for a missing or unreadable task.
    async fn code_links(&self, cx: &Ctx, key: &str) -> Result<Vec<CodeLink>, TasksError>;

    /// Links a pull request to a task as an explicit link, reading its state from GitHub first
    /// and applying the status rules as the caller (ADR-0035 Decision 5).
    ///
    /// # Errors
    /// `NotFound`, `Forbidden`, `VersionConflict` or `PreconditionRequired` as for any write;
    /// `PullRequestNotFound` when the GitHub App cannot see it; `ProviderUnavailable`.
    async fn link_pull_request(
        &self,
        cx: &Ctx,
        key: &str,
        input: LinkPullRequest,
        expected: Option<Version>,
    ) -> Result<CodeLink, TasksError>;

    /// Unlinks a code link: the row stays as an `unlinked` tombstone that detection never revives.
    ///
    /// # Errors
    /// `NotFound` for an unknown or already removed link of the task; otherwise as any write.
    async fn unlink_code(
        &self,
        cx: &Ctx,
        key: &str,
        link_id: Uuid,
        expected: Option<Version>,
    ) -> Result<(), TasksError>;

    /// Copies a source's access onto one task that points at it: `restricted` limits the task
    /// to the source's principals (readers who lose access are unassigned and unsubscribed),
    /// `org` restores organisation visibility. Only the platform may call it; a task whose
    /// `source.ref` is not `source_ref` is refused. Repeating the call changes nothing.
    ///
    /// # Errors
    /// `Forbidden` for a caller that is not the platform, `NotFound` for a missing task,
    /// `Invalid` when the task does not point at `source_ref`.
    async fn set_source_acl(
        &self,
        cx: &Ctx,
        key: &str,
        source_ref: &str,
        acl: SourceAcl,
    ) -> Result<Task, TasksError>;

    /// Cancels the open tasks whose `source.ref` is `source_ref` on behalf of `actor`: regular
    /// work moves to `canceled` (`obsolete`), untriaged suggestions are withdrawn
    /// (`superseded`). Only the platform may call it. Idempotent per task; a task that fails is
    /// left open and counted so the caller can retry.
    ///
    /// # Errors
    /// `Forbidden` for a caller that is not the platform; `Disabled` or `Unavailable`.
    async fn cancel_by_source(
        &self,
        cx: &Ctx,
        source_ref: &str,
        actor: UserId,
    ) -> Result<CancelBySource, TasksError>;

    /// The keys of every task whose `source.ref` is `source_ref`, archived tasks included and
    /// deleted ones left out, oldest first. Only the platform may call it: a source module uses
    /// it to enumerate the tasks whose access it owes, whatever they are shown as elsewhere.
    ///
    /// # Errors
    /// `Forbidden` for a caller that is not the platform; `Disabled` or `Unavailable`. The
    /// default is `Unavailable`: only Tasks and the fakes of source modules answer it.
    async fn source_task_keys(
        &self,
        _cx: &Ctx,
        _source_ref: &str,
    ) -> Result<Vec<String>, TasksError> {
        Err(TasksError::Unavailable)
    }
}
