//! Version-one payloads of the Threads domain events (ADR-0006, plan D18). They carry ids,
//! statuses and counts, never chat content, goals or results. Every event is emitted with the
//! thread's ACL snapshot (plan D9). New fields added later must be optional.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{DataSource, FailureClass, ThreadAgent, ThreadKind, ThreadStatus, WaitingReason};

/// One changed field: the value before and after.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FieldChange {
    /// The previous value.
    pub from: Value,
    /// The new value.
    pub to: Value,
}

// The data sources the v1 `threads.thread.created` payload can name, frozen: a source added to
// `DataSource` later (Boards, Campaigns, Outreach) is not a v1 value, so `EventDataSource::of` leaves it out of the
// v1 payload instead of changing the published schema (ADR-0006); a v2 of the event would carry
// it. The doc comment below is the schema description and stays as published.
/// A company data source a thread can switch on (plan D8).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "DataSource")]
pub enum EventDataSource {
    /// Meetings.
    #[serde(rename = "meetings")]
    Meetings,
    /// Notes.
    #[serde(rename = "notes")]
    Notes,
    /// Tasks.
    #[serde(rename = "tasks")]
    Tasks,
    /// CRM.
    #[serde(rename = "crm")]
    Crm,
    /// A/B tests.
    #[serde(rename = "ab")]
    Ab,
    /// Web analytics.
    #[serde(rename = "web")]
    Web,
    /// Product analytics.
    #[serde(rename = "product")]
    Product,
    /// Revenue analytics (data class `revenue`).
    #[serde(rename = "revenue")]
    Revenue,
}

impl EventDataSource {
    /// The v1 value of `source`, or `None` for a source v1 does not know.
    #[must_use]
    pub const fn from_source(source: DataSource) -> Option<Self> {
        Some(match source {
            DataSource::Meetings => Self::Meetings,
            DataSource::Notes => Self::Notes,
            DataSource::Tasks => Self::Tasks,
            DataSource::Crm => Self::Crm,
            DataSource::Ab => Self::Ab,
            DataSource::Web => Self::Web,
            DataSource::Product => Self::Product,
            DataSource::Revenue => Self::Revenue,
            DataSource::Boards | DataSource::Campaigns | DataSource::Outreach => return None,
        })
    }

    /// The v1 values among `sources`, in order.
    #[must_use]
    pub fn of(sources: &[DataSource]) -> Vec<Self> {
        sources
            .iter()
            .filter_map(|s| Self::from_source(*s))
            .collect()
    }
}

// The agents the v1 `threads.thread.created` and `threads.bucket.removed` payloads can name,
// frozen: `opencode` (ADR-0118 OS5c-1) is not a v1 value, so v2 carries it and the v1 published
// schemas stay as they were (ADR-0006). The doc comments are the schema descriptions and stay as
// published.
/// The agent CLI that works in the thread.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "ThreadAgent")]
pub enum ThreadAgentV1 {
    /// Claude Code.
    #[serde(rename = "claude")]
    Claude,
    /// Codex (configured off until `threads.codex_enabled`, plan D14).
    #[serde(rename = "codex")]
    Codex,
}

impl From<ThreadAgentV1> for ThreadAgent {
    fn from(agent: ThreadAgentV1) -> Self {
        match agent {
            ThreadAgentV1::Claude => Self::Claude,
            ThreadAgentV1::Codex => Self::Codex,
        }
    }
}

impl From<ThreadCreatedV1> for ThreadCreatedV2 {
    fn from(v1: ThreadCreatedV1) -> Self {
        Self {
            number: v1.number,
            title: v1.title,
            kind: v1.kind,
            agent: v1.agent.into(),
            model: v1.model,
            owner_id: v1.owner_id,
            task: v1.task,
            status: v1.status,
            private: v1.private,
            sources: v1.sources,
            project_id: v1.project_id,
        }
    }
}

/// `threads.thread.created`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadCreatedV1 {
    /// The number in the key `TH-n`.
    pub number: i64,
    /// The title.
    #[schemars(length(min = 1, max = 255))]
    pub title: String,
    /// Where the thread comes from.
    pub kind: ThreadKind,
    /// The agent.
    pub agent: ThreadAgentV1,
    /// The model.
    pub model: String,
    /// The owner.
    #[schemars(with = "String")]
    pub owner_id: Uuid,
    /// The key of the task the thread works on, if any.
    #[serde(default)]
    pub task: Option<String>,
    /// The status after admission (`provisioning` or `queued`).
    pub status: ThreadStatus,
    /// Whether the owner made the thread private.
    pub private: bool,
    /// The company modules the agent can use: every installed module, none for a guest
    /// (threads-ux-v2 D4). Kept at v1 until a v2 drops it with the contract step.
    pub sources: Vec<EventDataSource>,
    /// The project the thread started in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub project_id: Option<Uuid>,
}

/// `threads.thread.created`, version 2: as version 1, and `agent` can be `opencode` (ADR-0118
/// OS5c-1). Version 1 events are upcast unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadCreatedV2 {
    /// The number in the key `TH-n`.
    pub number: i64,
    /// The title.
    #[schemars(length(min = 1, max = 255))]
    pub title: String,
    /// Where the thread comes from.
    pub kind: ThreadKind,
    /// The agent.
    pub agent: ThreadAgent,
    /// The model.
    pub model: String,
    /// The owner.
    #[schemars(with = "String")]
    pub owner_id: Uuid,
    /// The key of the task the thread works on, if any.
    #[serde(default)]
    pub task: Option<String>,
    /// The status after admission (`provisioning` or `queued`).
    pub status: ThreadStatus,
    /// Whether the owner made the thread private.
    pub private: bool,
    /// The company modules the agent can use: every installed module, none for a guest
    /// (threads-ux-v2 D4). Kept at v1 until a v2 drops it with the contract step.
    pub sources: Vec<EventDataSource>,
    /// The project the thread started in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(with = "Option<String>")]
    pub project_id: Option<Uuid>,
}

/// `threads.thread.queued`: the thread waits for capacity.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadQueuedV1 {
    /// Position in the queue, from 1.
    pub position: u32,
}

/// `threads.thread.status_changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadStatusChangedV1 {
    /// The previous status.
    pub from: ThreadStatus,
    /// The new status.
    pub to: ThreadStatus,
    /// Why the thread waits, if it does.
    #[serde(default)]
    pub waiting_reason: Option<WaitingReason>,
    /// The failure class, for `failed`.
    #[serde(default)]
    pub failure_class: Option<FailureClass>,
}

/// `threads.thread.suspended`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadSuspendedV1 {
    /// Who asked, absent for a rule such as the idle timer.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub by: Option<Uuid>,
    /// `requested`, `idle`, `stopped`, `contained`, `loop_run_ended` (the thread of a loop run
    /// was stopped because the run is over or its time is up) or `release_unconfirmed` (the
    /// sandbox was suspended because its seat release went unconfirmed for ten minutes).
    pub reason: String,
    /// The administrators to alert (only for `release_unconfirmed`; the Inbox item
    /// `threads.release_unconfirmed` goes to each).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub admins: Vec<Uuid>,
    /// The thread's title for the Inbox line; absent when the thread carries a restricted data
    /// class (the line is then neutral).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// `threads.thread.resumed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadResumedV1 {
    /// Who asked.
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// `threads.thread.failed`: the sandbox side reported a fatal failure and the thread ended
/// `failed` (plan D2, THR-FR-13). The Inbox item for the owner is raised by a consumer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadFailedV1 {
    /// Why it failed.
    pub failure_class: FailureClass,
    /// A short explanation without content, as the control plane reported it.
    #[serde(default)]
    pub detail: Option<String>,
    /// The thread's title for the Inbox line; absent when the thread carries a restricted data
    /// class (the line is then neutral).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// `threads.thread.finished`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadFinishedV1 {
    /// Who finished the thread, absent for the 14-day rule.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub by: Option<Uuid>,
    /// Whether a result line was recorded (the text is not copied).
    pub has_result: bool,
    /// Whether uncommitted changes were abandoned (`force`).
    pub forced: bool,
}

/// `threads.thread.updated`: field changes of the thread, including its ACL inputs. A
/// subscriber re-authorizes on every one of these.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadUpdatedV1 {
    /// The changed fields.
    pub changes: BTreeMap<String, FieldChange>,
}

/// `threads.thread.handover_requested`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadHandoverRequestedV1 {
    /// The handover id.
    #[schemars(with = "String")]
    pub handover_id: Uuid,
    /// The current owner.
    #[schemars(with = "String")]
    pub from_user: Uuid,
    /// The proposed owner, who is asked to accept.
    #[schemars(with = "String")]
    pub to_user: Uuid,
    /// The thread's title for the Inbox line; absent when the thread carries a restricted data
    /// class (the line is then neutral).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// `threads.thread.handover_declined`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadHandoverDeclinedV1 {
    /// The handover id.
    #[schemars(with = "String")]
    pub handover_id: Uuid,
    /// The person who declined.
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// `threads.thread.handed_over`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadHandedOverV1 {
    /// The handover id.
    #[schemars(with = "String")]
    pub handover_id: Uuid,
    /// The previous owner, now a collaborator.
    #[schemars(with = "String")]
    pub from_user: Uuid,
    /// The new owner.
    #[schemars(with = "String")]
    pub to_user: Uuid,
}

/// `threads.pr.linked`: a pull request was linked to a thread (by a person or by the agent).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrLinkedV1 {
    /// The link's id.
    #[schemars(with = "String")]
    pub pr_id: Uuid,
    /// The repository.
    pub repo: String,
    /// The pull request number.
    pub number: i64,
    /// Its URL.
    pub url: String,
    /// The head branch.
    #[serde(default)]
    pub head_branch: Option<String>,
    /// Its state when linked.
    pub state: crate::PrState,
    /// Who linked it: the person, or the owner the agent acts for.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub by: Option<Uuid>,
}

/// `threads.pr.state_changed`: GitHub reported a new state or draft flag for a pull request linked
/// to a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrStateChangedV1 {
    /// The link's id.
    #[schemars(with = "String")]
    pub pr_id: Uuid,
    /// The repository.
    pub repo: String,
    /// The pull request number.
    pub number: i64,
    /// Its URL.
    pub url: String,
    /// Its state now.
    pub state: crate::PrState,
    /// Whether it is a draft now.
    pub draft: bool,
    /// Its state before.
    pub previous_state: crate::PrState,
    /// Whether it was a draft before.
    pub previous_draft: bool,
}

/// `threads.pr.checks_changed`: the check suites of a linked pull request's head changed what its
/// chip shows, its status or its counts (TC9b). Open screens refetch on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct PrChecksChangedV1 {
    /// The link's id.
    #[schemars(with = "String")]
    pub pr_id: Uuid,
    /// The repository.
    pub repo: String,
    /// The pull request number.
    pub number: i64,
    /// Its URL.
    pub url: String,
    /// The head commit the checks are of; absent when GitHub has not named it yet.
    pub head_sha: Option<String>,
    /// Its status now.
    pub status: crate::PrStatus,
    /// Its status before.
    pub previous_status: crate::PrStatus,
    /// The check suites counted now.
    pub checks: crate::PrChecks,
}

/// `threads.lease.acquired`: a thread holds a seat. Carries the thread's ACL snapshot and no
/// secret; the bucket is named by label.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LeaseAcquiredV1 {
    /// The lease id.
    #[schemars(with = "String")]
    pub lease_id: Uuid,
    /// The bucket id.
    #[schemars(with = "String")]
    pub bucket_id: Uuid,
    /// The bucket label.
    pub bucket: String,
    /// The lease fence (monotonic, never reused).
    pub fence: i64,
}

/// `threads.lease.rotated`: the thread moved to another bucket (a limit hit, or a handover).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LeaseRotatedV1 {
    /// The new lease id.
    #[schemars(with = "String")]
    pub lease_id: Uuid,
    /// The lease it replaced.
    #[schemars(with = "String")]
    pub previous_lease_id: Uuid,
    /// The bucket now in use.
    pub bucket: String,
    /// The bucket left.
    pub previous_bucket: String,
    /// The new fence.
    pub fence: i64,
    /// Why: `limit_hit` or `handover`.
    pub reason: String,
}

/// `threads.lease.released`: the slot is free again (the holder's sandbox confirmed that the
/// credential is gone).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct LeaseReleasedV1 {
    /// The lease id.
    #[schemars(with = "String")]
    pub lease_id: Uuid,
    /// The bucket label.
    pub bucket: String,
    /// Why the lease ended (`suspended`, `finished`, `failed`, `stopped`, `handover`, ...).
    pub reason: String,
}

/// `threads.bucket.status_changed`: a bucket cooled down, recovered, was refused by its provider
/// or was switched by an administrator. Organisation-visible; no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BucketStatusChangedV1 {
    /// The bucket id.
    #[schemars(with = "String")]
    pub bucket_id: Uuid,
    /// The bucket label.
    pub label: String,
    /// The status before.
    pub from: crate::BucketStatus,
    /// The status after.
    pub to: crate::BucketStatus,
    /// When a cooling bucket is usable again.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub cooling_until: Option<wrapt_core::Timestamp>,
    /// The administrators to alert; the Inbox item goes to each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub admins: Vec<Uuid>,
}

/// `threads.bucket.removed`: an administrator removed a seat bucket. Organisation-visible like
/// `threads.bucket.status_changed`; no secret.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BucketRemovedV1 {
    /// The bucket id.
    #[schemars(with = "String")]
    pub bucket_id: Uuid,
    /// The bucket label.
    pub label: String,
    /// The provider's agent: `claude` for an Anthropic bucket, `codex` for an OpenAI one.
    pub agent: ThreadAgentV1,
    /// The administrator who removed it.
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// `threads.bucket.removed`, version 2: as version 1, and `agent` can be `opencode` (an API-key
/// bucket, ADR-0118 OS5c-1). Version 1 events are upcast unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct BucketRemovedV2 {
    /// The bucket id.
    #[schemars(with = "String")]
    pub bucket_id: Uuid,
    /// The bucket label.
    pub label: String,
    /// The provider's agent: `claude` for an Anthropic bucket, `codex` for an OpenAI one,
    /// `opencode` for an API-key bucket.
    pub agent: crate::ThreadAgent,
    /// The administrator who removed it.
    #[schemars(with = "String")]
    pub by: Uuid,
}

impl From<BucketRemovedV1> for BucketRemovedV2 {
    fn from(v1: BucketRemovedV1) -> Self {
        Self {
            bucket_id: v1.bucket_id,
            label: v1.label,
            agent: v1.agent.into(),
            by: v1.by,
        }
    }
}

/// `threads.runner.changed`: an administrator created, changed, enabled or disabled a runner
/// profile, or set a default. Organisation-visible; carries names only, never a secret or a
/// config value.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RunnerChangedV1 {
    /// `created`, `updated`, `enabled`, `disabled` or `default_set`.
    pub action: String,
    /// The profile; for `default_set` the profile chosen, `null` for "none".
    pub name: Option<String>,
    /// For `default_set`: `instance`, or the project id the default belongs to.
    pub scope: Option<String>,
    /// The profile's version after the change (absent for `default_set`).
    pub version: Option<i64>,
    /// The administrator.
    #[schemars(with = "String")]
    pub by: Uuid,
}

/// Who wrote a chat message (`threads.message.posted`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    /// A person.
    User,
    /// The agent.
    Agent,
}

/// `threads.message.posted`: a complete message was added to the chat (a person's, or the
/// agent's). It carries the position in the stream and who wrote it, never the text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct MessagePostedV1 {
    /// The `seq` of the `message.*` event in `channel:thread:TH-n/output`.
    pub seq: u64,
    /// A person or the agent.
    pub role: MessageRole,
    /// Where it came from.
    pub origin: crate::EventOrigin,
    /// The person, for a person's message.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub by: Option<Uuid>,
}

/// `threads.subagent.started` (TC7): the main agent started a subagent (a subagent-family tool
/// call). It carries ids and the call's own short label, never the prompt or the transcript.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubagentStartedV1 {
    /// The tool-use id of the call: the `parent` of the events the subagent produced.
    pub tool_use_id: String,
    /// Its type, such as `Explore`; the tool name when the call names none.
    pub kind: String,
    /// What it was asked to do: the first line of the call's description.
    pub title: String,
    /// The `seq` of the `tool.started` event in `channel:thread:TH-n/output`.
    pub seq: u64,
}

/// `threads.subagent.finished` (TC7): a subagent ended. `stopped` means its turn or its sandbox
/// generation ended before it reported back.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SubagentFinishedV1 {
    /// The tool-use id of the call that started it.
    pub tool_use_id: String,
    /// `done`, `failed` or `stopped`.
    pub status: crate::SubagentEnd,
    /// The `seq` of the event that ended it: the `tool.completed`, or for `stopped` the
    /// `turn.completed`, or the thread's last event when a new sandbox generation stopped it.
    pub seq: u64,
}

// The approval kinds the v1 `threads.approval.requested` payload can name, frozen: `plan`
// (threads-composer TC5) is not a v1 value, so v2 carries it and v1's published schema stays as it
// was (ADR-0006). The doc comments are the schema descriptions and stay as published.
/// What an approval asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "ApprovalKind")]
pub enum ApprovalKindV1 {
    /// Permission to run a tool.
    #[serde(rename = "tool")]
    Tool,
    /// A question to the person.
    #[serde(rename = "question")]
    Question,
}

/// `threads.approval.requested`: the agent waits for a decision. Carries what an Inbox item
/// needs; the owner is in the event's `owner_id` facet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalRequestedV1 {
    /// The approval's id.
    #[schemars(with = "String")]
    pub approval_id: Uuid,
    /// Tool permission or a question.
    pub kind: ApprovalKindV1,
    /// The tool, for a tool permission.
    #[serde(default)]
    pub tool: Option<String>,
    /// The `seq` of the `approval.requested` event in the stream.
    pub seq: u64,
    /// The sandbox generation it was raised in.
    pub generation: u64,
    /// The people who can decide it (the owner and the collaborators); the Inbox item goes to
    /// each. Empty on events from before this field: the owner is told.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub approvers: Vec<Uuid>,
    /// The thread's title for the Inbox line; absent when the thread carries a restricted data
    /// class (the line is then neutral).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// `threads.approval.requested`, version 2: as version 1, and `kind` can be `plan` (the agent's
/// plan, threads-composer TC5). Version 1 events are upcast unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalRequestedV2 {
    /// The approval's id.
    #[schemars(with = "String")]
    pub approval_id: Uuid,
    /// Tool permission, a question or a plan.
    pub kind: crate::ApprovalKind,
    /// The tool, for a tool permission.
    #[serde(default)]
    pub tool: Option<String>,
    /// The `seq` of the `approval.requested` event in the stream.
    pub seq: u64,
    /// The sandbox generation it was raised in.
    pub generation: u64,
    /// The people who can decide it (the owner and the collaborators); the Inbox item goes to
    /// each. Empty on events from before this field: the owner is told.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub approvers: Vec<Uuid>,
    /// The thread's title for the Inbox line; absent when the thread carries a restricted data
    /// class (the line is then neutral).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

/// `threads.approval.resolved`: somebody decided (or the driver reported a decision made in the
/// console).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ApprovalResolvedV1 {
    /// The approval's id.
    #[schemars(with = "String")]
    pub approval_id: Uuid,
    /// The decision.
    pub decision: crate::ApprovalDecision,
    /// Who decided; absent when the console decided and the driver did not say who.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub by: Option<Uuid>,
}

/// `threads.thread.driver_changed`: the driver in charge of the agent changed (reported by the
/// driver, never assumed from a request).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadDriverChangedV1 {
    /// The driver before.
    pub from: crate::DriverMode,
    /// The driver now.
    pub to: crate::DriverMode,
}

/// `threads.thread.contained`: the Wrapt stopped a thread on its own because its sandbox or
/// agent credential looked compromised (ADR-0057 control 14). Administrators get an Inbox item;
/// the owner sees a note in the thread. The grant is revoked, the sandbox is suspended and the
/// seat released before this event is emitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadContainedV1 {
    /// The rule that fired.
    pub trigger: crate::ContainTrigger,
    /// A short, factual line such as "21 denied requests in 5 minutes". Holds no host name, URL
    /// or content.
    pub detail: String,
    /// The thread's owner, who is told in the thread.
    #[schemars(with = "String")]
    pub owner_id: Uuid,
    /// The thread's title, for the Inbox line.
    pub title: String,
    /// The administrators to alert; the Inbox item goes to each.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[schemars(with = "Vec<String>")]
    pub admins: Vec<Uuid>,
}

/// A thread has been idle with the agent's turn ended for five minutes and nobody is present
/// (PRD-04 "Waiting"). Emitted once per wait; the Inbox item `threads.waiting_for_reply` goes
/// to the owner.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadWaitingForReplyV1 {
    /// The thread's owner, who is told.
    #[schemars(with = "String")]
    pub owner_id: Uuid,
    /// The thread's title for the Inbox line; absent when the thread carries a restricted data
    /// class (the line is then neutral).
    #[serde(default)]
    pub title: Option<String>,
    /// How long the thread has been waiting, in minutes.
    pub waiting_minutes: u32,
}

/// A suspended thread reached 12 days: it is finished automatically at 14 (THR-FR-104).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadTtlWarningV1 {
    /// The thread's owner, who is told.
    #[schemars(with = "String")]
    pub owner_id: Uuid,
    /// The thread's title for the Inbox line; absent for restricted-class threads.
    #[serde(default)]
    pub title: Option<String>,
    /// How many days it has been suspended.
    pub suspended_days: u32,
    /// When it will be finished if nobody resumes it.
    #[schemars(with = "String")]
    pub finishes_at: wrapt_core::Timestamp,
}

/// The control plane first reported a generation's machine `ready` (once per generation).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ThreadProvisionedV1 {
    /// The sandbox generation.
    pub generation: u64,
    /// The provider's machine id.
    pub machine_id: String,
    /// The image reference the machine booted.
    #[serde(default)]
    pub image: Option<String>,
    /// The zone it runs in.
    #[serde(default)]
    pub zone: Option<String>,
    /// When the machine started.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub started_at: Option<wrapt_core::Timestamp>,
}
