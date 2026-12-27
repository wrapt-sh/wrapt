//! Reader DTOs and commands. Input objects refuse unknown members (ADR-0004).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;
use wrapt_core::id::UserId;
use wrapt_core::principal::DataClass;
use wrapt_core::{Actor, Timestamp, Version};

use crate::{
    CatchUp, ConcurrencyMode, ErrorClass, LoopAgent, LoopClass, LoopId, LoopStatus, LoopVersionId,
    OutputKind, OutputPolicyMode, OutputState, PauseCause, RunId, RunMode, RunStatus, TaskMode,
    TriggerKind, VersionState,
};

/// Who changed an entity and through which actor (ADR-0004: `{"user_id", "via"}`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Attribution {
    /// The accountable user.
    pub user_id: UserId,
    /// The actor that acted.
    pub via: Actor,
}

// ---------------------------------------------------------------------------------------------
// The definition of a version
// ---------------------------------------------------------------------------------------------

/// One trigger of a version (LOOP-FR-10, LOOP-FR-11). The manual trigger is implicit and needs
/// no entry; an entry of kind `manual` is accepted and ignored by the scheduler.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct TriggerDef {
    /// `cron`, `manual` or `event`.
    pub kind: TriggerKind,
    /// A 5-field cron pattern; required for `cron`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cron: Option<String>,
    /// An IANA time zone; `UTC` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Missed-fire handling; `none` when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catch_up: Option<CatchUp>,
    /// A template-coded precondition name (LOOP-FR-14).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precondition: Option<String>,
    /// The event types an `event` trigger listens to (1 to 10); empty for the other kinds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub event_types: Vec<String>,
    /// An `event` trigger's equality filter: dotted payload paths (`kind`, `window.id`) and the
    /// scalar each must equal. A missing path does not match. Empty matches every event of the
    /// types.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub event_filter: BTreeMap<String, Value>,
}

/// The `internet` read scope (LOOP-FR-26): search and fetch are declared independently.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct InternetDecl {
    /// `internet.search`.
    #[serde(default)]
    pub search: bool,
    /// `internet.fetch`.
    #[serde(default)]
    pub fetch: bool,
}

/// Declared data access beyond the company's modules (LOOP-FR-05): a run reads every company
/// module its owner can, so only integrations and the `internet` scope are declared. The legacy
/// `modules` and `data_classes` members are refused in requests.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadsDecl {
    /// Integration scopes (`github`).
    #[serde(default)]
    pub integrations: Vec<String>,
    /// The `internet` scope.
    #[serde(default)]
    pub internet: InternetDecl,
    /// Read tools of installed service plugins, by the gateway's doc name
    /// `<plugin id>.<tool>` (PL8-4). Plugin write tools are named in `writes`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugin_tools: Vec<String>,
}

/// How a stored version's `reads` is read: leniently, so versions saved by an earlier release
/// (with `modules` and `data_classes`) still load; the legacy members are ignored.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct StoredReads {
    /// Integration scopes.
    #[serde(default)]
    pub integrations: Vec<String>,
    /// The `internet` scope.
    #[serde(default)]
    pub internet: InternetDecl,
    /// Read tools of service plugins (PL8-4).
    #[serde(default)]
    pub plugin_tools: Vec<String>,
}

impl From<StoredReads> for ReadsDecl {
    fn from(stored: StoredReads) -> Self {
        Self {
            integrations: stored.integrations,
            internet: stored.internet,
            plugin_tools: stored.plugin_tools,
        }
    }
}

/// The output policy a person picks (LOOP-FR-31).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct OutputDecl {
    /// `direct`, `direct_above` or `review`.
    pub policy: OutputPolicyMode,
    /// The confidence threshold of `direct_above`, between 0 and 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_confidence: Option<f64>,
    /// ADR-0012 guards, passed through to the write policy.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guards: Option<Value>,
}

impl Default for OutputDecl {
    fn default() -> Self {
        Self {
            policy: OutputPolicyMode::Review,
            min_confidence: None,
            guards: None,
        }
    }
}

/// Per-run limits (LOOP-FR-50, LOOP-FR-52); an absent member takes the class default.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LimitsDecl {
    /// The wall clock in minutes: `workflow` 10, `agent` 30, `sandbox` 60 (at most 240).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wall_clock_minutes: Option<u32>,
    /// Tool calls; 200 by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_calls: Option<u32>,
    /// Proposals; 200 by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposals: Option<u32>,
    /// Task creations; 20 by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_creates: Option<u32>,
    /// Agent iterations (turns); 40 by default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iterations: Option<u32>,
}

/// How runs of a loop overlap (LOOP-FR-16).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ConcurrencyDecl {
    /// `skip_if_running`, `queue` or `parallel`.
    pub mode: ConcurrencyMode,
    /// The number of parallel runs, 2 to 5; only for `parallel`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel: Option<u32>,
}

/// A definition of a loop version: what the caller writes and what a version holds
/// (LOOP-FR-02). Fields a template binds (class, reads, writes, output, task mode) are
/// replaced by the template's; the service fills defaults, so a stored version is complete.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct LoopDefinition {
    /// Markdown instructions, at most 20,000 characters.
    #[serde(default)]
    pub instructions: String,
    /// The class; `workflow` needs a template. Defaults to the template's, else `sandbox`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub class: Option<LoopClass>,
    /// A template id, `weekly_digest` or `weekly_digest@1`. Stored as `id@rev`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    /// The coding agent of `agent` and `sandbox` loops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<LoopAgent>,
    /// The model, when not the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning effort.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// Template inputs.
    #[serde(default)]
    pub inputs: Map<String, Value>,
    /// Triggers; a template's default trigger when absent.
    #[serde(default)]
    pub triggers: Vec<TriggerDef>,
    /// Declared reads.
    #[serde(default)]
    pub reads: ReadsDecl,
    /// Declared write tools, `<module>.verb_noun`.
    #[serde(default)]
    pub writes: Vec<String>,
    /// The output policy.
    #[serde(default)]
    pub output: OutputDecl,
    /// Task mode; `create` only when an admin sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_mode: Option<TaskMode>,
    /// Outbound channels; empty in v0.
    #[serde(default)]
    pub outbound: Vec<Value>,
    /// Run limits.
    #[serde(default)]
    pub limits: LimitsDecl,
    /// Concurrency; `skip_if_running` for cron loops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub concurrency: Option<ConcurrencyDecl>,
    /// Users who get failure alerts besides the owner.
    #[serde(default)]
    pub alert_recipients: Vec<UserId>,
    /// The machine spec of `sandbox` loops (repos, size).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub machine: Option<Value>,
    /// Skills of `sandbox` loops.
    #[serde(default)]
    pub skills: Vec<String>,
}

// ---------------------------------------------------------------------------------------------
// Loops and versions
// ---------------------------------------------------------------------------------------------

/// A version of a loop as the API returns it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LoopVersion {
    /// The version's id.
    pub id: LoopVersionId,
    /// The loop's key.
    pub loop_key: String,
    /// The version number, from 1.
    pub version: u32,
    /// `draft`, `published` or `superseded`.
    pub state: VersionState,
    /// The complete definition with defaults filled.
    pub definition: LoopDefinition,
    /// The exact tools a run may call (`toolset:<id>`, `tool:<name>`), frozen with the version.
    pub allowed_tools: Vec<String>,
    /// The write policies in ADR-0012's form.
    pub policies: Value,
    /// When the version was created.
    pub created_at: Timestamp,
    /// Who created it.
    pub created_by: UserId,
    /// When it was published.
    pub published_at: Option<Timestamp>,
    /// Who published it.
    pub published_by: Option<UserId>,
}

/// One line of the version list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VersionSummary {
    /// The version number.
    pub version: u32,
    /// Its state.
    pub state: VersionState,
    /// The class.
    pub class: LoopClass,
    /// The template, `id@rev`.
    pub template: Option<String>,
    /// When it was created.
    pub created_at: Timestamp,
    /// When it was published.
    pub published_at: Option<Timestamp>,
}

/// Why a loop is paused.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PauseInfo {
    /// The reason a person gave, or the engine's.
    pub reason: Option<String>,
    /// The cause.
    pub cause: PauseCause,
    /// When it was paused.
    pub paused_at: Option<Timestamp>,
    /// Whether the current run is cancelled with the pause.
    pub cancel_running: bool,
}

/// The newest run of a loop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LastRun {
    /// Its status.
    pub status: RunStatus,
    /// When it was queued.
    pub at: Timestamp,
}

/// A loop, as the API returns it (ADR-0004 entity fields, ADR-0021 `ref`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Loop {
    /// The id (UUIDv7).
    pub id: LoopId,
    /// The human key, `L-<n>`.
    pub key: String,
    /// The reference, the same string as `key`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// The optimistic-concurrency version (the `ETag`).
    pub version: Version,
    /// When the loop was created.
    pub created_at: Timestamp,
    /// When it last changed.
    pub updated_at: Timestamp,
    /// Who created it.
    pub created_by: Attribution,
    /// Who last changed it.
    pub updated_by: Attribution,
    /// When it was archived.
    pub archived_at: Option<Timestamp>,
    /// The canonical application path, `/loops/L-1`.
    pub url: String,
    /// The number in the key.
    pub number: i64,
    /// The name, 1 to 200 characters.
    pub name: String,
    /// The owner.
    pub owner_id: UserId,
    /// The linked task's key.
    pub task_ref: Option<String>,
    /// The status.
    pub status: LoopStatus,
    /// The data class the loop declares, if any.
    pub data_class: Option<String>,
    /// Present while paused.
    pub paused: Option<PauseInfo>,
    /// The current (published) version number.
    pub current_version: Option<u32>,
    /// The draft version number.
    pub draft_version: Option<u32>,
    /// The platform project the loop belongs to (ADR-0112); a loop the backfill has not reached
    /// reads as the first project.
    #[serde(default)]
    pub project_id: Option<uuid::Uuid>,
    /// The class of the newest version (the draft, else the current one).
    pub class: Option<LoopClass>,
    /// Failed runs in a row.
    pub consecutive_failures: u32,
    /// The newest run.
    pub last_run: Option<LastRun>,
}

/// A loop with its versions and next fires (`GET /loops/{key}`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LoopDetail {
    /// The loop.
    #[serde(rename = "loop")]
    #[schema(rename = "loop")]
    pub loop_: Loop,
    /// The current version.
    pub current: Option<LoopVersion>,
    /// The draft version.
    pub draft: Option<LoopVersion>,
    /// The next five fire instants of the current version's first cron trigger, while active.
    pub next_fires: Vec<Timestamp>,
    /// Run figures over the last 7 days.
    pub stats: LoopStats,
}

/// Run figures of a loop over its normal runs that started in the last 7 days (skipped and
/// test runs are not counted). Run metadata: every reader of the loop sees them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct LoopStats {
    /// Runs started in the last 7 days.
    pub runs: u32,
    /// Of those, runs in a final state (`succeeded`, `needs_review`, `failed`, `timed_out`,
    /// `cancelled`).
    pub finished: u32,
    /// Of those, runs that `succeeded` or reached `needs_review`.
    pub succeeded: u32,
    /// The median of `finished_at - started_at` over finished runs, in milliseconds; null when
    /// no run has finished.
    pub median_duration_ms: Option<u64>,
    /// The sum of `usage.input_tokens + usage.output_tokens` over those runs.
    pub tokens: u64,
}

/// A page of loops.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct LoopPage {
    /// The loops, newest first.
    pub items: Vec<Loop>,
    /// The cursor of the next page, if any.
    pub next_cursor: Option<String>,
}

/// Parameters of a simple list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListLoops {
    /// Only this status.
    #[serde(default)]
    pub status: Option<LoopStatus>,
    /// Only this owner.
    #[serde(default)]
    pub owner_id: Option<UserId>,
    /// Page size, 1 to 100; 50 when absent.
    #[serde(default)]
    pub limit: Option<u32>,
    /// A cursor from a previous page.
    #[serde(default)]
    pub cursor: Option<String>,
    /// The platform project, by slug or id, or `all` for every project the caller can see;
    /// absent is the caller's only project (the first project while isolation is off, where it
    /// is no filter at all).
    #[serde(default)]
    pub project: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

/// The body of `POST /api/v1/loops`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateLoop {
    /// The name, 1 to 200 characters.
    pub name: String,
    /// The linked task's key.
    #[serde(default)]
    pub task_ref: Option<String>,
    /// The first (draft) version.
    pub definition: LoopDefinition,
    /// The platform project to create the loop in, by slug or id (ADR-0112). Absent is the
    /// caller's only project (the first project while isolation is off), else
    /// `422 project.required`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    /// Store plugin tool references whose plugin is not available here (an import from another
    /// wrapt). They are refused at publish and fail a run until the plugin returns (PL8-4 D8).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_unavailable_plugin_tools: bool,
}

/// The body of `PATCH /api/v1/loops/{key}` (JSON merge patch).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateLoop {
    /// A new name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// A new linked task; `Some(None)` clears it.
    #[serde(
        default,
        deserialize_with = "double_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub task_ref: Option<Option<String>>,
    /// A new owner (admin only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_id: Option<UserId>,
}

fn double_option<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// The body of `POST /api/v1/loops/{key}:saveDraft`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SaveDraft {
    /// The complete new draft definition.
    pub definition: LoopDefinition,
    /// As on [`CreateLoop`]: keep plugin tool references that are not available here.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_unavailable_plugin_tools: bool,
}

/// The body of `POST /api/v1/loops/{key}:publish` (LOOP-FR-06): the digest of the effective
/// access the person confirmed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PublishLoop {
    /// `EffectiveAccess::digest` of the draft as the client saw it.
    pub access_digest: String,
}

/// The body of `POST /api/v1/loops/{key}:pause`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PauseLoop {
    /// Why; 1 to 500 characters, shown as a banner (LOOP-FR-60).
    pub reason: String,
    /// Also cancel the current run.
    #[serde(default)]
    pub cancel_running: bool,
}

/// The body of `POST /api/v1/loops:freeze`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct FreezeLoops {
    /// An optional note, at most 500 characters.
    #[serde(default)]
    pub reason: Option<String>,
}

/// What a freeze or an unfreeze changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct FreezeResult {
    /// How many loops changed state.
    pub changed: u32,
}

/// The body of `POST /api/v1/loops:previewSchedule` (LOOP-FR-10).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PreviewSchedule {
    /// A 5-field cron pattern.
    pub cron: String,
    /// An IANA zone; `UTC` when absent.
    #[serde(default)]
    pub timezone: Option<String>,
}

/// The effective access of a version (LOOP-FR-06): what the publish confirmation shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EffectiveAccess {
    /// The version it describes (the draft, else the current one).
    pub version: u32,
    /// The class.
    pub class: LoopClass,
    /// The template, `id@rev`.
    pub template: Option<String>,
    /// Declared reads (integrations and internet).
    pub reads: ReadsDecl,
    /// The data classes a run of this loop's owner would hold now: the owner's classes without
    /// `secrets`, and none when the loop declares `internet`. The digest does not cover it: it describes the owner, not the version.
    #[schema(value_type = Vec<String>)]
    pub classes: Vec<DataClass>,
    /// Declared write tools.
    pub writes: Vec<String>,
    /// The exact tool list a run may call.
    pub allowed_tools: Vec<String>,
    /// The write policies (ADR-0012 form).
    pub policies: Value,
    /// The task mode.
    pub task_mode: TaskMode,
    /// Outbound channels (empty in v0).
    pub outbound: Vec<Value>,
    /// SHA-256 over a canonical JSON of the members above, lowercase hex.
    pub digest: String,
}

// ---------------------------------------------------------------------------------------------
// Templates
// ---------------------------------------------------------------------------------------------

/// One input a template asks for.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TemplateInput {
    /// The input's name.
    pub name: String,
    /// `string`, `integer` or `boolean`.
    #[serde(rename = "type")]
    #[schema(rename = "type")]
    pub kind: String,
    /// Whether it must be given.
    pub required: bool,
    /// The default.
    pub default: Option<Value>,
    /// A smallest integer.
    pub min: Option<i64>,
    /// A largest integer.
    pub max: Option<i64>,
    /// What it is for.
    pub description: String,
}

/// A template with its availability (LOOP-FR-80).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TemplateInfo {
    /// The template id, `weekly_digest`.
    pub id: String,
    /// The template revision.
    pub rev: u32,
    /// The display name.
    pub name: String,
    /// What it does.
    pub description: String,
    /// The template's standing instructions: what the dialog starts a new loop with.
    pub instructions: String,
    /// The class.
    pub class: LoopClass,
    /// Whether a loop can be published from it now.
    pub available: bool,
    /// The phase it becomes available in, when not available.
    pub available_in: Option<String>,
    /// What is missing, when not available.
    pub missing: Vec<String>,
    /// The default trigger.
    pub trigger: Option<TriggerDef>,
    /// The reads the template binds.
    pub reads: ReadsDecl,
    /// The write tools the template binds.
    pub writes: Vec<String>,
    /// The output policy the template binds.
    pub output: OutputDecl,
    /// The task mode the template binds.
    pub task_mode: TaskMode,
    /// The inputs.
    pub inputs: Vec<TemplateInput>,
}

// ---------------------------------------------------------------------------------------------
// Runs (declared now; implemented with the run engine)
// ---------------------------------------------------------------------------------------------

/// A run, as the API returns it. Content fields are omitted when the reader may not see the
/// run's content (`content_restricted`, D15).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Run {
    /// The id.
    pub id: RunId,
    /// The reference, `L-3/run-42`.
    #[serde(rename = "ref")]
    #[schema(rename = "ref")]
    pub reference: String,
    /// The loop's key.
    pub loop_key: String,
    /// The run number within the loop.
    pub number: i64,
    /// The pinned version number.
    pub version: u32,
    /// What started it.
    pub trigger_kind: TriggerKind,
    /// The idempotency key of the trigger.
    pub trigger_key: String,
    /// `normal` or `test`.
    pub mode: RunMode,
    /// The status.
    pub status: RunStatus,
    /// Why it was skipped.
    pub skip_reason: Option<String>,
    /// When it was queued.
    pub queued_at: Timestamp,
    /// When it started.
    pub started_at: Option<Timestamp>,
    /// When it finished.
    pub finished_at: Option<Timestamp>,
    /// The one-line summary (content).
    pub summary: Option<String>,
    /// The structured result (content).
    pub result: Option<Value>,
    /// The error class.
    pub error_class: Option<ErrorClass>,
    /// The error message (content).
    pub error_message: Option<String>,
    /// The `loop_run` thread of a sandbox run.
    pub thread_ref: Option<String>,
    /// Attempts made.
    pub attempt: u32,
    /// Counters: tool calls.
    pub tool_calls: u32,
    /// Counters: proposals.
    pub proposals: u32,
    /// Counters: task creations.
    pub task_creates: u32,
    /// Counters: writes.
    pub writes: u32,
    /// Counters: agent turns.
    pub turns: u32,
    /// Usage figures (tokens by kind, sandbox seconds).
    pub usage: Value,
    /// True when content fields were left out for this reader.
    pub content_restricted: bool,
}

/// An output of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Output {
    /// The output's id.
    pub id: uuid::Uuid,
    /// Its kind.
    pub kind: OutputKind,
    /// The tool that wrote it.
    pub tool: Option<String>,
    /// The entity written.
    pub target_ref: Option<String>,
    /// The proposal, while pending.
    pub proposal_ref: Option<String>,
    /// The review state.
    pub state: OutputState,
    /// The confidence, when given.
    pub confidence: Option<f64>,
    /// A test run's bounded preview (content).
    pub preview: Option<Value>,
    /// When it was recorded.
    pub created_at: Timestamp,
}

/// A run with its outputs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunDetail {
    /// The run.
    pub run: Run,
    /// Its outputs.
    pub outputs: Vec<Output>,
}

/// A page of runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunPage {
    /// The runs, newest first.
    pub items: Vec<Run>,
    /// The cursor of the next page.
    pub next_cursor: Option<String>,
}

/// Parameters of the run list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ListRuns {
    /// Only this status.
    #[serde(default)]
    pub status: Option<RunStatus>,
    /// Page size, 1 to 100.
    #[serde(default)]
    pub limit: Option<u32>,
    /// A cursor from a previous page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// Which version a manual run uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunVersion {
    /// The published version.
    Current,
    /// The draft (test runs only).
    Draft,
}

/// The body of `POST /api/v1/loops/{key}:run`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RunLoop {
    /// `normal` or `test`.
    pub mode: RunMode,
    /// `current` or `draft`.
    pub version: RunVersion,
}

/// One entry of a run's log.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RunLogEntry {
    /// The sequence number within the run.
    pub seq: i64,
    /// When it happened.
    pub at: Timestamp,
    /// The kind (`tool_call`, `write`, `egress.denied`, ...).
    pub kind: String,
    /// The bounded payload.
    pub payload: Value,
}

/// An item waiting for review (D16).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ReviewItem {
    /// The proposal key, `PC-n`.
    pub proposal_ref: String,
    /// The run that produced it.
    pub run_ref: String,
    /// The output kind.
    pub kind: OutputKind,
}

/// The body of `loops.report_run` (a run agent, own run only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReportRun {
    /// The summary line, at most 500 characters.
    pub summary: String,
    /// A structured result, at most 16 KB.
    #[serde(default)]
    pub result: Option<Value>,
}

/// How a sandbox run ended, as the host reports it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SandboxOutcome {
    /// Whether the session completed its work.
    pub succeeded: bool,
    /// The summary line.
    #[serde(default)]
    pub summary: Option<String>,
    /// A structured result.
    #[serde(default)]
    pub result: Option<Value>,
    /// The error class when it did not succeed.
    #[serde(default)]
    pub error_class: Option<ErrorClass>,
    /// What went wrong, in a sentence, when it did not succeed (at most 500 characters).
    #[serde(default)]
    pub error_message: Option<String>,
    /// Usage figures (sandbox seconds, tokens).
    #[serde(default)]
    pub usage: Option<Value>,
}

// ---------------------------------------------------------------------------------------------
// Plugin tools (PL8-4)
// ---------------------------------------------------------------------------------------------

/// Whether a plugin tool reads or writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PluginToolAccess {
    /// Forwarded at once.
    Read,
    /// Held for review.
    Write,
}

/// One tool of an enabled service plugin a loop may declare.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PluginToolInfo {
    /// The doc name `<plugin id>.<tool>`.
    pub name: String,
    /// A short title.
    pub title: String,
    /// What the tool does.
    pub description: String,
    /// `read` (a read reference) or `write` (a `writes` entry).
    pub access: PluginToolAccess,
    /// The scopes a caller must hold.
    pub scopes: Vec<String>,
    /// The data classes a caller must hold.
    pub data_classes: Vec<String>,
}

/// The tools of one plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PluginToolGroup {
    /// The plugin id.
    pub plugin: String,
    /// The plugin's display name.
    pub name: String,
    /// Its tools, by name.
    pub tools: Vec<PluginToolInfo>,
}

/// The answer of `GET /api/v1/loops/plugin-tools`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PluginToolListing {
    /// The caller's data classes without `secrets`: what a run of the caller's loop would hold.
    pub held_classes: Vec<String>,
    /// Enabled service plugins that offer tools.
    pub groups: Vec<PluginToolGroup>,
}
