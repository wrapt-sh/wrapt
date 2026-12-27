//! Reader DTOs of the registry. Later groups extend [`Experiment`] with phases, health and
//! results. Names are for display; ids are for addressing.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{Timestamp, Version};

use crate::{
    AnalysisMode, AudienceId, ChecklistState, DecisionOutcome, Delivery, ExperimentId,
    ExperimentStatus, ExperimentUnit, FlagId, MetricDirection, MetricRole, PropertyAaStatus,
    ResultGrade, ResultsMode, ReviewState, StopReason, Surface, VariantId,
};

/// A person shown by name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PersonRef {
    /// The user id.
    pub id: UserId,
    /// The display name.
    pub name: String,
}

/// A task chip: the origin task of an experiment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TaskChip {
    /// The task key, `T-n`.
    pub key: String,
    /// The task title as the viewer may read it.
    pub title: String,
    /// The task status, when the viewer may read it.
    pub status: Option<String>,
}

/// The analytics property an experiment runs on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PropertyRef {
    /// The numeric property id.
    pub id: i64,
    /// The property slug.
    pub slug: String,
    /// The property name, when known.
    pub name: Option<String>,
}

/// One arm of an experiment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Variant {
    /// The UUIDv7 id.
    pub id: VariantId,
    /// `A` to `D`; `A` is the control.
    pub key: String,
    /// The arm name.
    pub name: String,
    /// What the arm shows.
    pub description: String,
    /// Share of the covered units, 0 to 1; the weights sum to 1.
    pub weight: f64,
    /// Whether this is the control arm.
    pub is_control: bool,
    /// When a person checked the arm in QA, if they did.
    pub qa_checked_at: Option<Timestamp>,
    /// The preview link query that forces this arm, `?hx_force=AB-n:K` (ABT-FR-35).
    pub preview_url: String,
    /// The value the bound flag serves to this arm, of the flag's type.
    pub flag_value: Option<Value>,
}

/// A per-metric override of how outliers are capped before the sums are formed (ABT-FR-19;
/// ADR-0072 section 4). Stored and serialized as `{"percentile":95}`, `{"value":500}` or
/// `"none"`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum MetricCapping {
    /// Cap at this percentile (greater than 0, at most 100) of the positive per-unit values.
    Percentile(f64),
    /// Cap at this fixed value (finite, greater than 0).
    Value(f64),
    /// Do not cap.
    None,
}

/// A metric attached to an experiment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExperimentMetric {
    /// The row id.
    pub id: Uuid,
    /// The catalog key (C3); absent for a free-text metric.
    pub key: Option<String>,
    /// The pinned catalog version; absent for a free-text metric.
    pub version: Option<i64>,
    /// The metric name (copied from the catalog, or free text).
    pub name: String,
    /// The unit the catalog metric is measured per.
    pub unit: Option<String>,
    /// The catalog metric type, such as `proportion`, `mean` or `ratio`.
    pub metric_type: Option<String>,
    /// Primary, secondary or guardrail.
    pub role: MetricRole,
    /// Which direction is better.
    pub direction: MetricDirection,
    /// Whether the name is free text (manual results only).
    pub free_text: bool,
    /// A newer catalog version of the pinned metric exists (set when the catalog announces it);
    /// results stay on the pinned version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub newer_version: Option<i64>,
    /// Guardrails only: the non-inferiority margin the metric is judged against, relative.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ni_margin: Option<f64>,
    /// The capping override; absent means the default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capping: Option<MetricCapping>,
}

/// A link of the experiment in the graph, shown on its page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExperimentLink {
    /// The link kind, such as `proposed_in`.
    pub kind: String,
    /// `out` when the experiment is the source, `in` when it is the target.
    pub direction: String,
    /// The other end's key.
    pub key: String,
    /// The other end's title.
    pub title: String,
}

/// The project a row belongs to (ADR-0112): id, slug and name. Shown only while projects are
/// isolated; while isolation is off the field is absent and nothing else changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[schema(as = AbProjectRef)]
pub struct ProjectRef {
    /// The project's id.
    pub id: uuid::Uuid,
    /// The project's slug.
    pub slug: String,
    /// The project's name.
    pub name: String,
}

/// One experiment of the registry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Experiment {
    /// The UUIDv7 id.
    pub id: ExperimentId,
    /// The human key, `AB-n`.
    pub key: String,
    /// The home project (ADR-0112); absent while project isolation is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
    /// The home project's id for in-process callers; never serialized, so the API does not
    /// change while project isolation is off. `None` for a row with no project.
    #[serde(skip)]
    pub project_id: Option<uuid::Uuid>,
    /// Number in the key.
    pub number: i64,
    /// Optimistic-concurrency version.
    pub version: Version,
    /// Creation instant.
    pub created_at: Timestamp,
    /// Last row change.
    pub updated_at: Timestamp,
    /// Archive instant, if archived.
    pub archived_at: Option<Timestamp>,
    /// Canonical application path, `/ab/AB-n`.
    pub url: String,
    /// The title, 1 to 200 characters.
    pub title: String,
    /// "If ... then ... because ..." hypothesis.
    pub hypothesis: String,
    /// Lifecycle status.
    pub status: ExperimentStatus,
    /// Where it runs.
    pub surface: Surface,
    /// The randomization unit.
    pub unit_type: ExperimentUnit,
    /// How variants reach users.
    pub delivery: Option<Delivery>,
    /// The accountable owner.
    pub owner: PersonRef,
    /// Review state while in `review`.
    pub review_state: Option<ReviewState>,
    /// Why it stopped, once stopped.
    pub stop_reason: Option<StopReason>,
    /// The task that proposed it.
    pub origin_task: TaskChip,
    /// Drafted by an agent and not yet edited by a person.
    pub ai_drafted: bool,
    /// The current phase number (0 before start).
    pub phase: i64,
    /// The analytics property.
    pub property: Option<PropertyRef>,
    /// Where results come from.
    pub results_mode: ResultsMode,
    /// How the primary metric is analysed.
    pub analysis_mode: AnalysisMode,
    /// Variants, control first.
    pub variants: Vec<Variant>,
    /// Metrics in display order.
    pub metrics: Vec<ExperimentMetric>,
    /// A pinned catalog metric has a newer version: the page shows a "metric version changed"
    /// banner, and the results stay on the pinned version.
    #[serde(default)]
    pub metric_version_changed: bool,
    /// A saved audience, when targeting uses one.
    pub audience_id: Option<AudienceId>,
    /// An inline targeting condition, when targeting uses one.
    pub condition: Option<Value>,
    /// Share of eligible units that enter the experiment, 0 to 1.
    pub coverage: f64,
    /// Planned units per arm.
    pub planned_units_per_arm: Option<i64>,
    /// Minimum detectable relative effect.
    pub mde_rel: Option<f64>,
    /// Significance level.
    pub alpha: f64,
    /// Statistical power.
    pub power: f64,
    /// Longest run in days.
    pub max_duration_days: i64,
    /// Whether CUPED variance reduction applies.
    pub cuped: bool,
    /// Whether a guardrail breach stops the test through the kill switch.
    pub auto_stop_on_breach: bool,
    /// Whether assignment is sticky across targeting changes.
    pub sticky_bucketing: bool,
    /// Links in the graph, newest first.
    pub links: Vec<ExperimentLink>,
    /// When the experiment starts after approval, if scheduled.
    pub start_at: Option<Timestamp>,
    /// The planned end.
    pub end_at: Option<Timestamp>,
    /// When assignment started.
    pub started_at: Option<Timestamp>,
    /// When it stopped.
    pub stopped_at: Option<Timestamp>,
    /// The free text given at stop.
    pub stopped_reason_text: Option<String>,
    /// Why a reviewer sent it back.
    pub rejection_reason: Option<String>,
    /// Who approved it (a person).
    #[schema(value_type = Option<String>)]
    pub approved_by: Option<UserId>,
    /// When it was approved.
    pub approved_at: Option<Timestamp>,
    /// Why a scheduled start did not happen, while it waits.
    pub start_blocked_reason: Option<String>,
    /// Another running test on the same property and surface is accepted.
    pub overlap_ok: bool,
    /// The test changes prices.
    pub price_change: bool,
    /// When the price change was signed off.
    pub price_signoff_at: Option<Timestamp>,
    /// The bound feature flag, once there is one.
    pub flag_id: Option<FlagId>,
    /// The bound flag's key, `FF-n`.
    pub flag: Option<String>,
    /// The environment the experiment runs in; its flag rule lives there.
    pub environment: String,
    /// The layer slot, when the experiment shares units exclusively with others.
    pub layer: Option<crate::LayerSlot>,
    /// Keys of the experiments this one starts after.
    pub starts_after: Vec<String>,
    /// The key of the origin task after it was deleted (running and later experiments keep it).
    pub tombstone_origin_ref: Option<String>,
    /// The decision, once made.
    pub decision: Option<crate::Decision>,
    /// The key of the task that removes the flag, once a decision created it.
    pub removal_task: Option<String>,
}

/// One line of the launch checklist (ABT-FR-05), computed and never stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ChecklistItem {
    /// A stable key, such as `hypothesis` or `flag`.
    pub key: String,
    /// The label shown to people.
    pub label: String,
    /// Done, missing or warning.
    pub state: ChecklistState,
    /// What is missing, or what was found.
    pub detail: String,
}

/// The launch checklist of one experiment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Checklist {
    /// The items in display order.
    pub items: Vec<ChecklistItem>,
    /// No item is missing; submission and launch are open.
    pub ready: bool,
}

/// The A/A test state of a property (O2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct PropertyAa {
    /// The property slug.
    pub property: String,
    /// The status; `none` when nothing was recorded.
    pub status: PropertyAaStatus,
    /// Why the check was waived.
    pub waiver_reason: Option<String>,
    /// Who recorded it.
    #[schema(value_type = Option<String>)]
    pub by: Option<UserId>,
    /// When it was recorded.
    pub at: Option<Timestamp>,
}

/// The primary metric's result as the registry shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PrimarySummary {
    /// Relative lift of the best non-control arm over control.
    pub lift: f64,
    /// Lower end of the 95% interval.
    pub ci_low: f64,
    /// Upper end of the 95% interval.
    pub ci_high: f64,
    /// Whether the number is interim or decision-grade.
    pub grade: ResultGrade,
}

/// A registry row, also the per-task summary (C2 follow-up).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExperimentSummary {
    /// The UUIDv7 id.
    pub id: ExperimentId,
    /// The human key, `AB-n`.
    pub key: String,
    /// The home project (ADR-0112); absent while project isolation is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project: Option<ProjectRef>,
    /// The home project's id for in-process callers; never serialized, so the API does not
    /// change while project isolation is off. `None` for a row with no project.
    #[serde(skip)]
    pub project_id: Option<uuid::Uuid>,
    /// Optimistic-concurrency version.
    pub version: Version,
    /// Canonical application path.
    pub url: String,
    /// The title.
    pub title: String,
    /// Lifecycle status.
    pub status: ExperimentStatus,
    /// Where it runs.
    pub surface: Surface,
    /// The owner.
    pub owner: PersonRef,
    /// The task that proposed it.
    pub origin_task: TaskChip,
    /// The primary result, null until a snapshot exists.
    pub primary_result: Option<PrimarySummary>,
    /// The planned or actual end.
    pub end_date: Option<Timestamp>,
    /// The decision, once made.
    pub decision: Option<DecisionOutcome>,
    /// Whether an alert is open.
    pub has_alert: bool,
    /// Last row change.
    pub updated_at: Timestamp,
}
