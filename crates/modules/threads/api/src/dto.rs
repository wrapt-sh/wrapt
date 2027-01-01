//! REST DTOs of the Threads module (plan AG6a D20). Input objects refuse unknown members
//! (ADR-0004); readers carry what the mockup's Threads screens show.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::principal::DataClass;
use wrapt_core::{Timestamp, Version};

use crate::{
    AgentCheck, Autonomy, CapacityPreview, Effort, FailureClass, HandoverId, HandoverPhase,
    ImageChannel, MemberRole, PrState, PrStatus, SandboxDesiredState, SandboxSize, SandboxState,
    StepState, SubagentStatus, ThreadAgent, ThreadId, ThreadKind, ThreadPill, ThreadStatus,
    WaitingReason,
};

/// The default sandbox size (PRD-04 section 16).
pub const DEFAULT_SIZE: SandboxSize = SandboxSize::S4x16;

/// `true`, the serde default of flags that older documents lack and that default to on.
const fn yes() -> bool {
    true
}

/// A chip for an entity a thread refers to (a task, a context ref, the loop run).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct EntityChip {
    /// The canonical key, such as `T-205`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// The title; absent when the viewer cannot read the entity's content.
    pub title: Option<String>,
    /// The owning module's state label.
    pub chip_state: Option<String>,
    /// `active`, `archived`, `deleted`, `restricted` or `unavailable`.
    pub state: String,
}

/// Why a thread failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FailureInfo {
    /// The failure class (THR-FR-13).
    pub class: FailureClass,
    /// A short reason; never agent content.
    pub detail: Option<String>,
}

/// One provisioning step with its timings (THR-FR-10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct StepView {
    /// The step key.
    pub key: String,
    /// The label shown in the checklist.
    pub label: String,
    /// Where the step stands.
    pub state: StepState,
    /// When it started.
    pub started_at: Option<Timestamp>,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// A short note, such as why a step failed.
    pub detail: Option<String>,
}

/// The machine of a thread's sandbox (the context pane).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MachineView {
    /// A short machine label, such as `vm-7f2c`.
    pub label: Option<String>,
    /// The zone or region.
    pub zone: Option<String>,
    /// The requested size.
    pub size: SandboxSize,
    /// The image the machine booted.
    pub image: Option<String>,
    /// When the machine started.
    pub started_at: Option<Timestamp>,
}

/// The seat bucket a thread uses, with its window meters where reported.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct BucketView {
    /// The bucket label, such as `claude-pool-02`.
    pub label: String,
    /// The plan, such as `Claude Max`.
    pub plan: String,
    /// Five-hour window use in percent, where reported.
    pub five_hour_pct: Option<f64>,
    /// Weekly use in percent, where reported.
    pub weekly_pct: Option<f64>,
}

/// A repository of a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RepoView {
    /// The repository name.
    pub repo: String,
    /// The branch the thread works on.
    pub branch: String,
    /// The branch it was created from.
    pub base_branch: String,
    /// Whether the thread creates the branch.
    pub created_branch: bool,
}

/// A member of a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MemberView {
    /// The person.
    pub user_id: UserId,
    /// Their role.
    pub role: MemberRole,
    /// When they were added.
    pub added_at: Timestamp,
}

/// An entity attached to a thread's context.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ContextRefView {
    /// The context ref id.
    pub id: Uuid,
    /// The entity chip, as the viewer sees it.
    pub entity: EntityChip,
    /// A note, at most 1,000 characters.
    pub note: String,
    /// Who attached it.
    pub added_by: UserId,
    /// When it was attached.
    pub added_at: Timestamp,
}

/// A pull request linked to a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PrLinkView {
    /// The link id.
    pub id: Uuid,
    /// The repository.
    pub repo: String,
    /// The pull request number.
    pub number: i64,
    /// Its URL.
    pub url: String,
    /// The head branch.
    pub head_branch: Option<String>,
    /// The branch it merges into, as GitHub last reported it; `null` until GitHub was read.
    #[serde(default)]
    pub base_ref: Option<String>,
    /// Its state.
    pub state: PrState,
    /// Whether the pull request is a draft.
    pub draft: bool,
    /// What the chip shows: the state, then the check suites of the head (TC9b, plan D6).
    pub status: PrStatus,
    /// The check suites with runs on the head commit (TC9b).
    pub checks: PrChecks,
}

/// The check suites with runs on a pull request's head commit, as Threads last heard of them
/// (TC9b). A suite GitHub marked `stale` is not counted.
#[derive(
    Debug,
    Clone,
    Copy,
    Default,
    PartialEq,
    Eq,
    Serialize,
    Deserialize,
    ToSchema,
    schemars::JsonSchema,
)]
pub struct PrChecks {
    /// The suites counted.
    pub total: u32,
    /// Those that failed: `failure`, `timed_out`, `cancelled`, `action_required` or
    /// `startup_failure`.
    pub failed: u32,
    /// Those not finished yet.
    pub pending: u32,
}

/// How a file differs from `HEAD`.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum GitFileStatus {
    /// A new file added to the index.
    Added,
    /// A tracked file with changes.
    Modified,
    /// A tracked file that was removed.
    Deleted,
    /// A tracked file that was renamed.
    Renamed,
    /// A file git does not track yet.
    Untracked,
    /// A file with an unresolved merge conflict.
    Conflicted,
}

/// One changed file of a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema)]
pub struct GitFileChange {
    /// The path, relative to the repository root.
    pub path: String,
    /// Added lines (untracked files count as additions).
    pub additions: i64,
    /// Removed lines.
    pub deletions: i64,
    /// How the file differs from `HEAD`.
    pub status: GitFileStatus,
}

/// The git state of one repository of a thread's workspace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema, schemars::JsonSchema)]
pub struct GitRepoStatus {
    /// The repository (`acme/app`).
    pub repo: String,
    /// The checked-out branch; `null` on a detached `HEAD`.
    pub branch: Option<String>,
    /// Commits not yet pushed to the upstream.
    pub ahead: i64,
    /// Changed files in all, including the ones beyond `files`.
    pub files_changed: i64,
    /// Added lines in all.
    pub additions: i64,
    /// Removed lines in all.
    pub deletions: i64,
    /// The first changed files, at most 200.
    pub files: Vec<GitFileChange>,
    /// How many changed files are not listed in `files`.
    pub more: i64,
}

/// The latest git status of a thread's repositories (TC8).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ThreadGit {
    /// One entry per repository.
    pub repos: Vec<GitRepoStatus>,
    /// When threadd read the status.
    pub reported_at: Timestamp,
}

/// How full the agent's context is (TC10, THR-FR-174): the size of the last main-loop request of
/// the agent's latest reported turn, against the model's context window. Not the usage totals
/// (`Thread.usage`), which add up every call and every subagent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ContextUsage {
    /// Tokens in the context: the input, cache-read and cache-write tokens of that request.
    pub used: u64,
    /// The model's context window in tokens: as the agent reported it, else the model table's
    /// (`ModelOption.context_window`).
    pub window: u64,
}

/// Links a pull request to a thread (`POST /threads/{key}/prs`, MCP `threads.link_pr`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LinkPr {
    /// The repository: one of the thread's, or of the configured `[threads] repos` (`acme/app`).
    pub repo: String,
    /// The pull request number.
    pub number: i64,
    /// Its URL (`https://...`, at most 2,000 characters).
    pub url: String,
    /// The head branch.
    #[serde(default)]
    pub head_branch: Option<String>,
}

/// Token use of one model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ModelUsage {
    /// The model.
    pub model: String,
    /// Input tokens.
    pub input: i64,
    /// Cache-read tokens.
    pub cache_read: i64,
    /// Cache-write tokens.
    pub cache_write: i64,
    /// Output tokens.
    pub output: i64,
}

/// Usage of a thread (THR-FR-110): tokens by type and machine time. No dollar figures.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct UsageView {
    /// Tokens per model.
    pub models: Vec<ModelUsage>,
    /// Seconds the machine ran.
    pub machine_seconds: i64,
}

/// The sandbox record of a thread, as people see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SandboxView {
    /// The sandbox id, `th-<n>`.
    pub id: String,
    /// What the core wants.
    pub desired_state: SandboxDesiredState,
    /// What the control plane last reported.
    pub state: SandboxState,
    /// The generation of the desired state.
    pub generation: i64,
    /// The attempt counter.
    pub attempt: i64,
    /// Whether the workspace has uncommitted changes, as last reported.
    pub dirty: bool,
    /// The guest capabilities the current machine announced (`attachments_v1`, ...); absent until
    /// its guest has announced them (a claimed or booting machine is reported without them). The
    /// web disables *Attach files* when it is present and lacks `attachments_v1`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<Vec<String>>,
}

/// What the image gives the agent beyond the repositories: the company skills and the tools on
/// its path (the "Wrapt" section of the thread screen, THR-FR-81). Reported by the control
/// plane with the machine info and served in the thread detail.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = HarnessInfo)]
pub struct WraptInfo {
    /// Skill names.
    pub skills: Vec<String>,
    /// Tool names.
    pub tools: Vec<String>,
}

/// A thread in a list.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ThreadSummary {
    /// The id.
    pub id: ThreadId,
    /// The key, `TH-<n>`.
    pub key: String,
    /// The entity version (also the ETag).
    pub version: Version,
    /// Where the thread comes from.
    pub kind: ThreadKind,
    /// The title.
    pub title: String,
    /// The status.
    pub status: ThreadStatus,
    /// The pill the screens show.
    pub pill: ThreadPill,
    /// Why the thread waits, if it does.
    pub waiting_reason: Option<WaitingReason>,
    /// The tool approvals and questions of the current sandbox generation that wait for an
    /// answer. Above zero the pill is `waiting_for_you` (threads-composer D3). Additive.
    #[serde(default)]
    pub pending_approvals: u32,
    /// While `waiting_reason` is `capacity`: when the seat the thread holds is usable again
    /// (the bucket's `cooling_until`), so the screen can say "resumes at 14:20" (THR-FR-123).
    #[serde(default)]
    pub capacity_resumes_at: Option<Timestamp>,
    /// Label of the account (bucket) the thread currently holds; null without an active lease.
    #[serde(default)]
    pub bucket_label: Option<String>,
    /// Position in the queue, from 1, while queued.
    pub queue_position: Option<u32>,
    /// The earliest time capacity may free up, if known.
    pub queue_estimate: Option<Timestamp>,
    /// The agent.
    pub agent: ThreadAgent,
    /// The owner.
    pub owner_id: UserId,
    /// The task the thread works on.
    pub task: Option<EntityChip>,
    /// The loop run that started it (`L-3/run-212`).
    pub loop_run: Option<EntityChip>,
    /// The result line, once finished.
    pub result: Option<String>,
    /// Why it failed.
    pub failure: Option<FailureInfo>,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change.
    pub updated_at: Timestamp,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// The platform project of the thread (ADR-0112), so a list across projects names each row's.
    /// The detail ([`Thread`]) flattens this summary, so it carries the one `project` key too.
    #[serde(default)]
    pub project: Option<crate::ThreadProjectRef>,
    /// The thread's subagents (TC7): at most [`SUBAGENTS_IN_SUMMARY`], waiting and running ones
    /// first, then the most recently started. The detail flattens this summary, so this is also
    /// `Thread.subagents`. Additive.
    #[serde(default)]
    pub subagents: Vec<SubagentView>,
    /// How many subagents the thread has started in all. Additive.
    #[serde(default)]
    pub subagent_count: u32,
}

/// The most subagents a [`ThreadSummary`] carries.
pub const SUBAGENTS_IN_SUMMARY: usize = 20;

/// A subagent of a thread (TC7): one subagent-family tool call of the main agent (Claude's
/// `Agent` or `Task`), read from the `threads.subagent` projection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SubagentView {
    /// The tool-use id of the call that started it: the `parent` of the events it produced and
    /// the `subagent` of `GET /threads/{key}/events?subagent=`.
    pub id: String,
    /// Its type, such as `Explore` or `general-purpose`; the tool name when the call names none.
    pub kind: String,
    /// What it was asked to do: the call's description.
    pub title: String,
    /// Running, waiting, done, failed or stopped.
    pub status: SubagentStatus,
    /// When it started.
    pub started_at: Timestamp,
    /// When it ended, once it has.
    pub finished_at: Option<Timestamp>,
}

/// One page of threads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ThreadPage {
    /// The threads, newest first.
    pub items: Vec<ThreadSummary>,
    /// The cursor of the next page, if there is one.
    pub next_cursor: Option<String>,
}

/// The runner a queued thread waits for (OV4a). Names and counts only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct QueueRunner {
    /// The profile name.
    pub name: String,
    /// Threads running on it now.
    pub running: i64,
    /// The `max_running` it announced; `null` for no cap.
    pub max_running: Option<u32>,
    /// When its lease was last renewed; `null` when it never was.
    pub last_seen: Option<Timestamp>,
    /// Set while the runner's computer runs again and waits until no call of before can still
    /// run: when it takes its threads back. `state` is `offline` until then. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_until: Option<Timestamp>,
    /// The runner's state now (OV4e); always set by the server. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<crate::RunnerState>,
}

/// A thread with everything the detail screens show.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Thread {
    /// The list fields.
    #[serde(flatten)]
    pub summary: ThreadSummary,
    /// While the thread is `queued`: why it has not been admitted. `null` otherwise.
    #[serde(default)]
    pub queue_reason: Option<crate::QueueReason>,
    /// While `queue_reason` is `runner_busy`, `runner_offline` or `runner_not_allowed`: the
    /// runner it waits for. `null` otherwise. Additive.
    #[serde(default)]
    pub queue_runner: Option<QueueRunner>,
    /// The goal the thread was started with.
    pub goal: String,
    /// The model.
    pub model: String,
    /// The effort the thread chose; `null`: the model's default (`ModelOption.default_effort`).
    /// Additive (TC4).
    #[serde(default)]
    pub effort: Option<Effort>,
    /// Whether fast mode is on. Additive (TC4).
    #[serde(default)]
    pub fast: bool,
    /// Whether the model, effort, fast mode and *Approve for me* can be changed on this thread
    /// now: `false` when its machine runs an image or a control plane without
    /// `model_controls_v1`, where `PATCH` answers `409 guest_outdated`. `true` before the thread
    /// has a machine. Additive (TC4).
    #[serde(default = "yes")]
    pub model_controls: bool,
    /// Whether a message can ask for a plan first on this thread now (`PostMessage.plan`):
    /// `false` when its machine runs an image or a control plane without `plan_mode_v1`, where
    /// such a message answers `409 guest_outdated`. `true` before the thread has a machine.
    /// Whether the model offers plan mode is `ModelOption.plan_mode`. Additive (TC5).
    #[serde(default = "yes")]
    pub plan_mode: bool,
    /// Whether the agent runs commands without asking.
    pub autonomy: Autonomy,
    /// Who drives the agent now.
    pub driver: crate::DriverMode,
    /// The sandbox size.
    pub size: SandboxSize,
    /// The image channel.
    pub image_channel: ImageChannel,
    /// The thread stays awake until then (at most eight hours).
    pub keep_awake_until: Option<Timestamp>,
    /// Whether the owner made the thread private.
    pub private: bool,
    /// The restricted data classes the thread's grants have carried; never lowered. Members who
    /// hold every one of them see the thread (THR-FR-61).
    #[serde(default)]
    #[schema(value_type = Vec<String>)]
    pub classes: Vec<DataClass>,
    /// The members.
    pub members: Vec<MemberView>,
    /// The provisioning steps of the current generation.
    pub steps: Vec<StepView>,
    /// The machine, once there is one.
    pub machine: Option<MachineView>,
    /// The skills and tools the image gave the agent, once the machine reported them.
    #[serde(default, rename = "harness", alias = "workplace")]
    pub wrapt: Option<WraptInfo>,
    /// The seat bucket in use.
    pub bucket: Option<BucketView>,
    /// The skills of the thread by name: the library skills with their pinned versions, then
    /// (when the thread lists them) the built-in image skills.
    #[serde(default)]
    pub skills: Vec<crate::ThreadSkillView>,
    /// The repositories.
    pub repos: Vec<RepoView>,
    /// The context refs.
    pub context: Vec<ContextRefView>,
    /// Linked pull requests.
    pub pull_requests: Vec<PrLinkView>,
    /// The latest git status of the thread's repositories, as threadd last reported it (TC8);
    /// `null` before the first report or when the machine image cannot report it (no
    /// `git_status_v1`).
    #[serde(default)]
    pub git: Option<ThreadGit>,
    /// How full the agent's context is (TC10); `null` before the agent's first report, when
    /// neither the agent nor the model table knows the window, for an agent with no supported
    /// measure (Codex), or when the machine image cannot report it (no `context_v1`). Additive.
    #[serde(default)]
    pub context_usage: Option<ContextUsage>,
    /// Usage.
    pub usage: UsageView,
    /// The sandbox record.
    pub sandbox: Option<SandboxView>,
    /// A pending handover, if any.
    pub handover: Option<HandoverView>,
    /// Who created the thread.
    pub created_by: UserId,
    /// The last activity in the thread.
    pub last_activity_at: Option<Timestamp>,
    /// The credentials the thread's harnesses
    /// declare that the viewer, being the owner, has no connection for, with the label to show.
    /// Empty for every other viewer, for a loop run that does not declare the provider, and
    /// whenever a lookup failed (absent is not known to be missing). Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials_missing: Vec<CredentialMissing>,
    /// The capability facts of the runner the sandbox is pinned to (OS4b-3). Absent until the
    /// thread has a sandbox. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<crate::ThreadRunner>,
}

/// One credential a thread runs without, for want of a connection (OS7d-1).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CredentialMissing {
    /// The harness-qualified credential id (`<plugin>.<id>`).
    pub id: String,
    /// The label the harness declared.
    pub label: String,
}

/// A handover of a thread to another person (THR-FR-62).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HandoverView {
    /// The handover id.
    pub id: HandoverId,
    /// The current owner.
    pub from_user: UserId,
    /// The proposed owner.
    pub to_user: UserId,
    /// Where the sequence stands.
    pub phase: HandoverPhase,
    /// When it was requested.
    pub requested_at: Timestamp,
}

/// Starts a thread (THR-FR-01, 02).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateThread {
    /// The first message (threads-composer E3): stored as the thread's first chat message, by
    /// the owner, and sent to the agent as its first turn when the thread is admitted. 1 to
    /// 20,000 characters; `[[T-205]]` tokens travel as its refs. The goal and the title come
    /// from it. Not with `goal`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// What the agent should work on, for clients that predate `message`: it reaches the agent
    /// only as context (`CONTEXT.md`), never as a turn. Not with `message`.
    #[serde(default)]
    pub goal: Option<String>,
    /// A title; defaults to the task title or the first line of the message (or goal).
    #[serde(default)]
    pub title: Option<String>,
    /// A task key (`T-205`) to start from; its direct links become context.
    #[serde(default)]
    pub task: Option<String>,
    /// The agent; `claude` when absent.
    #[serde(default)]
    pub agent: Option<ThreadAgent>,
    /// The model; the agent's default when absent. One of the agent's `model_options`.
    #[serde(default)]
    pub model: Option<String>,
    /// The effort, one of the model's `efforts`; the model's default when absent (TC4).
    #[serde(default)]
    pub effort: Option<Effort>,
    /// Fast mode, only for a model whose option has `fast` (TC4).
    #[serde(default)]
    pub fast: bool,
    /// `autonomous` (default), `ask` or `auto`, as the agent's `autonomy` list allows.
    #[serde(default)]
    pub autonomy: Option<Autonomy>,
    /// *Plan first* (threads-composer TC5): the first message runs in the agent's plan mode,
    /// and the agent asks for approval of its plan before it changes anything. Needs `message`
    /// and a model whose option has `plan_mode`; not for a loop run.
    #[serde(default)]
    pub plan_first: bool,
    /// The sandbox size; `4x16` when absent. `16x64` is for administrators.
    #[serde(default)]
    pub size: Option<SandboxSize>,
    /// The image channel; `stable` when absent.
    #[serde(default)]
    pub image_channel: Option<ImageChannel>,
    /// Keep the thread awake this many hours (1 to 8).
    #[serde(default)]
    pub keep_awake_hours: Option<u8>,
    /// The platform project to start in, by slug or id (ADR-0112): the thread checks out every
    /// repo the project binds, each at the binding's base branch. A legacy Threads project id or
    /// name also resolves, to the first project. Absent: the caller's only project (the first
    /// project while project isolation is off), else `422 project.required`.
    #[serde(default)]
    pub project: Option<String>,
    /// An existing branch to use in every repository of the project; absent creates
    /// `<task-key>/<slug>` or `th-<n>/<slug>`.
    #[serde(default)]
    pub branch: Option<String>,
    /// The branch the thread's new branch starts from (threads-composer TC3): in every
    /// repository that has it upstream; elsewhere that repository's base branch. Not with
    /// `branch`. Refused with `422` at `/base_branch` when the runner's guests lack
    /// `start_from_v1`; when no repository has it, the start fails (`repo_access`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_branch: Option<String>,
    /// Hold the first message until `POST /threads/{key}/first-input` releases it with its
    /// attachments (threads-composer TC6). Only with `message` (`422` at `/hold_first_input`
    /// otherwise), and refused with `422` at `/hold_first_input` when the runner's guests lack
    /// `attachments_v1`. The thread stores the message as a draft and does not send it; a draft
    /// nobody releases is sent without attachments after 15 minutes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hold_first_input: bool,
    /// Refused with `422`: a thread has no repo choice, it checks out the project's repos.
    #[serde(default, skip_serializing)]
    #[schema(ignore)]
    pub repos: Option<serde_json::Value>,
    /// Refused with `422`: repo groups no longer exist.
    #[serde(default, skip_serializing)]
    #[schema(ignore)]
    pub repo_group: Option<serde_json::Value>,
    /// Extra context refs (`M-40`, `N-9`); only entities the owner can read.
    #[serde(default)]
    pub context: Vec<String>,
    /// Make the thread private to its members.
    #[serde(default)]
    pub private: bool,
    /// Library skill names for the thread (live, at most 20, no duplicates). Absent: the
    /// project's set; present (also empty): replaces it. Each resolves to its latest version.
    #[serde(default)]
    pub skills: Option<Vec<String>>,
    /// Whether the thread lists the built-in skills; the project's flag (default true) when absent.
    #[serde(default)]
    pub include_builtins: Option<bool>,
    /// The runner profile to start in (OS4b, ADR-0117 section 5), checked against the profile's
    /// `allowed_for`. Absent: the project's default, else the instance default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<String>,
}

/// `GET /threads/branches`: branch names for the composer's *Branch from* picker
/// (threads-composer TC3). Names only; at most 50 together.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
pub struct ThreadBranches {
    /// Each repository's base branch in the project, once each, in the project's repository
    /// order.
    pub bases: Vec<String>,
    /// The branches of the project's threads the caller can read, newest thread first, once
    /// each, without the bases.
    pub branches: Vec<String>,
}

/// A merge patch of a thread's editable fields (owner or administrator).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ThreadPatch {
    /// A new title.
    #[serde(default)]
    pub title: Option<String>,
    /// A new autonomy setting.
    #[serde(default)]
    pub autonomy: Option<Autonomy>,
    /// A new model of the thread's agent, applied from the next turn (TC4). Not on a loop run
    /// or an ended thread (`409`), nor on an outdated machine (`409 guest_outdated`).
    #[serde(default)]
    pub model: Option<String>,
    /// A new effort, one of the model's `efforts`, applied from the next turn (TC4); `null`
    /// returns to the model's default.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    #[schema(value_type = Option<Effort>)]
    pub effort: Option<Option<Effort>>,
    /// Fast mode on or off, applied from the next turn; on only for a model with `fast` (TC4).
    #[serde(default)]
    pub fast: Option<bool>,
    /// Keep awake for this many hours (1 to 8); 0 clears it.
    #[serde(default)]
    pub keep_awake_hours: Option<u8>,
    /// Whether the thread is private to its members.
    #[serde(default)]
    pub private: Option<bool>,
    /// Alternative to the `If-Match` header.
    #[serde(default)]
    pub expected_version: Option<Version>,
}

/// Finishes a thread (THR-FR-103).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FinishThread {
    /// A result line, at most 2,000 characters.
    #[serde(default)]
    pub result: Option<String>,
    /// Finish although the workspace has uncommitted changes.
    #[serde(default)]
    pub force: bool,
}

/// A confirmed paired runner and the way it is linked to Wrapt (OV4g): what the move's checks
/// list as "runners that follow". Names only, never ids or keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PairedRunnerLink {
    /// The runner profile's name.
    pub name: String,
    /// `runner_dials` or `wrapt_dials` (empty for a pairing that has no link direction yet).
    pub direction: String,
}

/// Where a paired runner stands after a move (OV4g): the state the moved-server page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunnerFollowState {
    /// The link is up.
    Connected,
    /// Waiting for the runner to dial in, or to learn the new address.
    Waiting,
    /// The link is down and nothing more is known.
    Unreachable,
    /// The runner's computer cannot reach the new server on its own: it needs a relay.
    NeedsRelay,
}

/// A confirmed paired runner with its follow state (OV4g). Names only, never ids or keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RunnerFollow {
    /// The runner profile's name.
    pub name: String,
    /// `runner_dials` or `wrapt_dials` (empty for a pairing that has no link direction yet).
    pub direction: String,
    /// Where it stands.
    pub state: RunnerFollowState,
    /// Wrapt runs on this runner's machine: its pairing is reserved as Wrapt's home.
    #[serde(default)]
    pub this_machine: bool,
}

/// One open thread on a host runner: what the move's worktree-runner check lists and asks the
/// administrator to decide on (OV4f plan D13). The screens show the title and the owner's name,
/// never ids.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HostThreadOpen {
    /// The key, `TH-<n>`.
    pub key: String,
    /// The title.
    pub title: String,
    /// The owner.
    pub owner_id: UserId,
    /// The owner's display name.
    pub owner_name: String,
    /// The status (never terminal).
    pub status: ThreadStatus,
    /// The host runner profile the thread runs on or asked for.
    pub runner: String,
}

/// Continues a thread that waits for its runner on another runner (OV4e, ADR-0125 section 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ContinueOnRunner {
    /// The runner to continue on: open and permitted for the owner, and not the one the thread
    /// waits for.
    pub runner: String,
    /// Alternative to the `If-Match` header.
    #[serde(default)]
    pub expected_version: Option<Version>,
}

/// What [`ContinueOnRunner`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ContinueOutcome {
    /// The thread had not started: it was moved to the picked runner.
    Moved,
    /// The thread is pinned to its runner: a new thread was started on the picked runner from the
    /// old one's work branch, linked to it.
    Continued,
}

/// The answer to [`ContinueOnRunner`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ContinueOnRunnerResult {
    /// Whether the thread was moved or a new one continues it.
    pub outcome: ContinueOutcome,
    /// The thread that will run on the picked runner (the same thread when moved).
    pub thread: ThreadSummary,
}

/// Adds a member to a thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddMember {
    /// The person.
    pub user_id: UserId,
    /// `collaborator` or `viewer`.
    pub role: MemberRole,
}

/// Attaches an entity to a thread's context (THR-FR-05).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AddContext {
    /// The entity key (`M-40`, `N-9`, `C-northwind`).
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// A note, at most 1,000 characters.
    #[serde(default)]
    pub note: Option<String>,
}

/// Proposes a handover to another person.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RequestHandover {
    /// The proposed owner.
    pub to: UserId,
}

/// Filters of the thread list.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ListThreads {
    /// `open` (not done or failed) or `finished`; absent lists both.
    pub group: Option<ThreadGroup>,
    /// Only threads owned by this person.
    pub owner: Option<UserId>,
    /// Only threads working on this task key.
    pub task: Option<String>,
    /// A title search.
    pub q: Option<String>,
    /// Page size, 1 to 200; 50 when absent.
    pub limit: Option<u16>,
    /// The cursor of the previous page.
    pub cursor: Option<String>,
    /// The platform project by slug or id, or `all` for every project the caller can see;
    /// absent is the caller's only project (the first project while isolation is off).
    pub project: Option<String>,
    /// Only threads of these agents (an include-list); empty lists every agent.
    pub agent: Vec<ThreadAgent>,
}

/// Filters of `GET /threads/counts`: the list's, without the group, the title search and the page.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CountThreads {
    /// Only threads owned by this person.
    pub owner: Option<UserId>,
    /// Only threads working on this task key.
    pub task: Option<String>,
    /// The platform project by slug or id, or `all`.
    pub project: Option<String>,
    /// Only threads of these agents; empty counts every agent.
    pub agent: Vec<ThreadAgent>,
}

/// `GET /threads/counts`: the tab counts of the Threads screen, over the threads the caller can
/// see (the visibility and the `owner`, `task`, `project` and `agent` filters of the list).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ThreadCounts {
    /// Threads that are not done or failed.
    pub open: i64,
    /// Done or failed threads.
    pub finished: i64,
    /// Threads with an agent or a machine at work (running, provisioning or resuming).
    pub running: i64,
    /// Of the counted threads, those the caller owns (the list filter's *Mine*). Additive.
    pub mine: i64,
    /// The counted threads by agent id, every agent of the instance's vocabulary listed (zero
    /// included), for the list filter's agent rows. Additive.
    pub by_agent: std::collections::BTreeMap<String, i64>,
}

/// The list groups of the Threads screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ThreadGroup {
    /// Queued, starting, running, waiting or suspended.
    Open,
    /// Done or failed.
    Finished,
}

/// An agent choice in the start dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AgentOption {
    /// The agent.
    pub agent: ThreadAgent,
    /// The label.
    pub label: String,
    /// The default model.
    pub default_model: String,
    /// Models that may be chosen: the ids of `model_options`, in the same order.
    pub models: Vec<String>,
    /// The models with what each offers (TC4, beside `models`, which stays for older clients).
    #[serde(default)]
    pub model_options: Vec<ModelOption>,
    /// Autonomy settings the agent supports.
    pub autonomy: Vec<Autonomy>,
    /// Why the agent cannot be chosen, if it cannot: `unavailable.detail` whenever
    /// `unavailable` is set (kept for older clients, which disable the agent).
    pub disabled_reason: Option<String>,
    /// Why the viewer cannot start a thread with the agent wherever it runs (OS5b-1): not enabled,
    /// restricted data, no account, or only accounts whose sign-in the provider refused. `null`
    /// when they can. It governs starting a thread, never managing one that runs. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<AgentUnavailable>,
    /// The agent's version the top-level models were listed from: the thread image's pinned
    /// agent (`models`, `model_options` and `default_model` are the image catalog, OS5b-1).
    /// Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_version: Option<String>,
    /// The agent on this computer, for a thread on a host runner (a `RunnerOption` of kind
    /// `host`; the managed one is `local`): present when the options list a host runner and this
    /// computer has listed the agent or failed to (OS5b-1). Absent otherwise: a thread on a host
    /// runner then uses the image catalog above. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<AgentHostOption>,
}

/// Why the viewer cannot start a thread with an agent (OS5b-1). The picker shows "Could not load
/// models for <agent>." and `reason`, a link to `href` when there is one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AgentUnavailable {
    /// What is missing.
    pub code: AgentUnavailableCode,
    /// The short reason, the link's text: `Not connected`, `CLI not found`.
    pub reason: String,
    /// One sentence on what to do, for this viewer.
    pub detail: String,
    /// Where an administrator fixes it (an admin page path); absent when the viewer cannot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub href: Option<String>,
}

/// What stops the viewer from starting a thread with an agent (OS5b-1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentUnavailableCode {
    /// An administrator turned the agent off (`threads.codex_enabled`, `threads.opencode_enabled`).
    NotEnabled,
    /// The agent's accounts are API keys, which may not receive the viewer's restricted data.
    RestrictedData,
    /// No account of the agent's provider that the viewer may use.
    NotConnected,
    /// The viewer's accounts of the provider all had their sign-in refused by the provider.
    SignInExpired,
    /// The agent's CLI is not installed on this computer (the host runner only).
    CliNotFound,
}

/// The agent on this computer, for threads on the host runner (OS5b-1): the live listing of its
/// own CLI, or why it cannot run here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AgentHostOption {
    /// Why the viewer cannot start a thread with the agent on this computer; `null` when they can.
    /// The whole answer for this computer (OS5d-1): what holds everywhere is repeated here, and
    /// OpenCode needs no account when it lists a local model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<AgentUnavailable>,
    /// How the last look at the agent's models on this computer ended (OS5d-1). Additive.
    #[serde(default = "check_done")]
    pub check: AgentCheck,
    /// The default model on this computer.
    pub default_model: String,
    /// The ids of `model_options`, in the same order.
    pub models: Vec<String>,
    /// The models the agent's CLI on this computer lists.
    pub model_options: Vec<ModelOption>,
    /// When the CLI on this computer last listed them; `null` when it never has (the image
    /// catalog is then used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_listed_at: Option<Timestamp>,
    /// The version of the CLI that listed them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub models_version: Option<String>,
}

/// What an older server's answer means: it names no check, so none is running.
const fn check_done() -> AgentCheck {
    AgentCheck::Done
}

/// One model an agent can run, with the controls it offers (threads-composer E2), as the agent's
/// own CLI or SDK lists it (OS5b-1, ADR-0052 amendment 2026-12-10): efforts outside Wrapt's set
/// are left out, and fast mode only where Wrapt can apply it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ModelOption {
    /// The model id, as `models` lists it and `CreateThread.model` takes it.
    pub id: String,
    /// The label, such as `Opus 5.5`.
    pub label: String,
    /// The efforts that may be chosen, lowest first; empty when the model offers no choice.
    pub efforts: Vec<Effort>,
    /// The effort the model runs at when the thread chose none; `null` when not known.
    pub default_effort: Option<Effort>,
    /// Whether fast mode can be turned on.
    pub fast: bool,
    /// Whether a turn can run in plan mode (*Plan first*, TC5): `PostMessage.plan` and
    /// `CreateThread.plan_first` are refused for a model without it.
    pub plan_mode: bool,
    /// The context window in tokens; `null` when not known.
    pub context_window: Option<u32>,
    /// The capacity line for this model, when its seats differ from the agent's default model's
    /// (OpenCode: each vendor's models run on that vendor's API-key accounts, ADR-0118 OS5c-1).
    /// Absent otherwise: the dialog shows `ThreadOptions.capacity[agent]`. Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<crate::CapacityPreview>,
    /// Why the viewer cannot start a thread on this model (OpenCode: no account of its vendor),
    /// for the new-thread picker; a started thread's controls ignore it (OS5b-1). Additive.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unavailable_reason: Option<String>,
}

/// A size choice in the start dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SizeOption {
    /// The size.
    pub size: SandboxSize,
    /// The label, such as `4 vCPU - 16 GB`.
    pub label: String,
    /// Whether it is the default.
    pub default: bool,
    /// Why the caller cannot choose it, if so.
    pub disabled_reason: Option<String>,
}

/// What the start dialog needs (D3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ThreadOptions {
    /// The agents, those the viewer can use first, each group in the built-in order (OS5b-1).
    pub agents: Vec<AgentOption>,
    /// The agent a thread on a remote runner gets when the request names none: the first of
    /// `threads.default_agent`, Claude Code, Codex and OpenCode the viewer can use (no
    /// `unavailable`), else `threads.default_agent` (OS5b-1). On the host runner the composer
    /// also skips an agent with `host.unavailable`, as create does.
    pub default_agent: ThreadAgent,
    /// The sizes.
    pub sizes: Vec<SizeOption>,
    /// The image channels.
    pub image_channels: Vec<ImageChannel>,
    /// The live projects to start in.
    pub projects: Vec<crate::ProjectOption>,
    /// The runners the viewer may name (OV4e): enabled, not retired, permitted by `allowed_for`
    /// (draining ones included, with `state: draining`). Empty for a guest.
    #[serde(default)]
    pub runners: Vec<crate::RunnerOption>,
    /// The instance default runner as the viewer sees it, whatever its state; `null` when none.
    #[serde(default)]
    pub default_runner: Option<crate::RunnerRef>,
    /// The live library skills a thread can start with.
    #[serde(default)]
    pub skills: Vec<crate::SkillOption>,
    /// A note when interactive capacity is reserved for loop runs.
    pub capacity_note: Option<String>,
    /// The capacity line of the dialog per agent (THR-FR-124), keyed by the agent's wire name
    /// (`{"claude": {...}, "codex": {...}}`): the seat bucket that would be used and the
    /// headroom, or that the thread will queue. Every agent in `agents` has an entry, also one
    /// that is not enabled (`would_queue` true, message "<Agent> is not available."). Empty
    /// when the seat provider cannot say (no pool).
    #[serde(default)]
    pub capacity: std::collections::BTreeMap<ThreadAgent, CapacityPreview>,
}

/// One event of a thread's chat as `GET /threads/{key}/events` serves it: schema v1 of
/// ADR-0052 section 7, with `kind` an open string and `data` as stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EventView {
    /// The schema version, 1.
    pub v: u8,
    /// The thread key.
    pub thread: String,
    /// The dense per-thread position.
    pub seq: u64,
    /// When it happened.
    pub at: Timestamp,
    /// The turn it belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn: Option<String>,
    /// Chat, console or system.
    pub origin: crate::EventOrigin,
    /// The kind (open string).
    pub kind: String,
    /// The payload; large fields are `*_ref = "blob:<id>"`.
    pub data: serde_json::Value,
    /// The tool-use id of the subagent that produced the event (ADR-0052, TC7); absent for the
    /// main agent's events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
}

/// A page of events, oldest first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EventPage {
    /// The events with `seq >= from`.
    pub events: Vec<EventView>,
    /// The `seq` to ask for next; absent when this page reached the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_from: Option<u64>,
    /// The highest `seq` of the thread now.
    pub head: u64,
}

/// A large event field stored apart (`blob:<id>`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobContent {
    /// The bytes, UTF-8 text in practice.
    pub bytes: Vec<u8>,
}

/// Sends a message to the agent (THR-FR-20, 21).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PostMessage {
    /// The text, 1 to 20,000 characters.
    pub text: String,
    /// Entity references (`T-205`) attached to the message.
    #[serde(default)]
    pub refs: Vec<String>,
    /// Interrupt the running turn first.
    #[serde(default)]
    pub interrupt: bool,
    /// *Plan first* (threads-composer TC5): the agent plans this turn in its plan mode and asks
    /// for approval of its plan before it changes anything. Only where the thread's model option
    /// has `plan_mode`.
    #[serde(default)]
    pub plan: bool,
    /// Files to attach (threads-composer TC6): ids of files uploaded through the files API for
    /// this thread (`owner_ref` `TH-<n>`, purpose `attachment`), at most 10, each ready and not
    /// named by an earlier message. Any failure is `422` at `/attachments`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Uuid>,
}

/// Releases the first message a thread was created holding (`CreateThread.hold_first_input`).
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReleaseFirstInput {
    /// Files to attach, as for [`PostMessage::attachments`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Uuid>,
}

/// What posting a message did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct MessagePosted {
    /// The `seq` of the stored `message.user` event.
    pub seq: u64,
    /// Whether the message waits because the console has the agent (THR-FR-52).
    pub queued: bool,
}

/// Hands the session to the chat driver or the console (THR-FR-50).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SwitchDriver {
    /// The driver that takes over: `chat` or `console`.
    pub to: crate::DriverMode,
    /// Interrupt the running turn instead of waiting for it.
    #[serde(default)]
    pub interrupt: bool,
}

/// A presence signal (THR-FR-101): the person is at the keyboard. The SPA sends one on keys,
/// messages and console scrolls, never for an open tab.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PresenceSignal {
    /// What the person did.
    pub kind: crate::PresenceKind,
}

/// An approval request as people see it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ApprovalView {
    /// The id.
    pub id: Uuid,
    /// Tool permission, a question or a plan.
    pub kind: crate::ApprovalKind,
    /// The tool, for a tool permission.
    pub tool: Option<String>,
    /// What is asked.
    pub request: serde_json::Value,
    /// Pending, resolved or expired.
    pub status: crate::ApprovalStatus,
    /// The decision, once decided.
    pub decision: Option<crate::ApprovalDecision>,
    /// Who decided.
    pub decided_by: Option<UserId>,
    /// An optional message to the agent.
    pub message: Option<String>,
    /// When it was raised.
    pub requested_at: Timestamp,
    /// When it was decided.
    pub decided_at: Option<Timestamp>,
    /// The subagent that asked, by its tool-use id; null when the main agent asked (TC7).
    /// Additive.
    #[serde(default)]
    pub subagent: Option<String>,
}

/// Decides an approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ResolveApproval {
    /// The decision.
    pub decision: crate::ApprovalDecision,
    /// An optional message to the agent, at most 2,000 characters.
    #[serde(default)]
    pub message: Option<String>,
}

/// Reads a merge-patch field: absent is `None`, `null` is `Some(None)` (ADR-0004).
fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}
