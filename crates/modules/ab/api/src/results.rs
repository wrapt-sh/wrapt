//! Planning, manual results, decisions, alerts and import (PRD-08 ABT-FR-17, 23, 28 to 30, plan
//! D12, D22, D23).

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::id::UserId;
use wrapt_core::{FieldError, Timestamp};

use crate::{
    AlertId, AlertKind, DecisionId, DecisionOutcome, Experiment, MetricRole, PersonRef, SnapshotId,
    SnapshotKind, TaskChip,
};

// ---- the planner (D12) ---------------------------------------------------------------------

/// The kind of metric a plan is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PlanMetricType {
    /// A conversion rate; `baseline` is the control rate in (0, 1).
    Conversion,
    /// A per-unit number; `baseline` is the control mean and `variance` the per-unit variance.
    Mean,
}

/// A catalog metric to take the baseline from (group 7; answered with `503` until then).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanMetricRef {
    /// The catalog key.
    pub key: String,
    /// The catalog version.
    pub version: i64,
}

/// `POST /ab:plan`: explicit inputs for the power calculator.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct PlanSample {
    /// Conversion or mean; required without `metric`.
    #[serde(default)]
    pub metric_type: Option<PlanMetricType>,
    /// The control conversion rate, or the control mean.
    #[serde(default)]
    pub baseline: Option<f64>,
    /// The per-unit variance (mean metrics).
    #[serde(default)]
    pub variance: Option<f64>,
    /// The smallest relative lift to detect; give this or `units_per_arm`.
    #[serde(default)]
    pub mde_rel: Option<f64>,
    /// A units-per-arm budget; the plan answers with the detectable lift.
    #[serde(default)]
    pub units_per_arm: Option<u64>,
    /// Significance level; `ab.defaults` when absent.
    #[serde(default)]
    pub alpha: Option<f64>,
    /// Power; `ab.defaults` when absent.
    #[serde(default)]
    pub power: Option<f64>,
    /// Allocation weights, control first; equal across `arms` when absent.
    #[serde(default)]
    pub weights: Option<Vec<f64>>,
    /// The number of arms, 2 to 4; 2 when absent and without weights.
    #[serde(default)]
    pub arms: Option<u8>,
    /// Eligible units arriving per day.
    #[serde(default)]
    pub eligible_units_per_day: Option<f64>,
    /// CUPED correlation, when the metric has a pre-period covariate.
    #[serde(default)]
    pub cuped_correlation: Option<f64>,
    /// A catalog metric instead of `baseline` and `variance` (group 7).
    #[serde(default)]
    pub metric: Option<PlanMetricRef>,
    /// An audience for the eligible traffic (group 7).
    #[serde(default)]
    pub audience: Option<String>,
    /// A draft (or experiment in review) to write the plan to: planned units per arm, the
    /// detectable lift, alpha, power and the end date.
    #[serde(default)]
    pub experiment: Option<String>,
}

/// The answer of the power calculator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PlanResult {
    /// Units per arm, in the order of the weights.
    pub units_per_arm: Vec<u64>,
    /// Total units over all arms.
    pub total_units: u64,
    /// Calendar estimate in days: whole weeks, at least 7. Empty when the plan was made without
    /// `eligible_units_per_day`; `warning` then says so.
    pub duration_days: Option<u32>,
    /// `duration_days` in weeks; empty with it.
    pub weeks: Option<u32>,
    /// The relative lift detectable at `units_per_arm`.
    pub mde_relative: Option<f64>,
    /// The duration exceeds `max_duration_days`.
    pub exceeds_max_duration: bool,
    /// The limit used (`ab.defaults`, or the experiment's own).
    pub max_duration_days: u32,
    /// The significance level asked for.
    pub alpha: f64,
    /// The level each treatment is tested at, `alpha / (arms - 1)`.
    pub alpha_adjusted: f64,
    /// The power used.
    pub power: f64,
    /// A sentence to show next to the numbers, such as the duration warning.
    pub warning: Option<String>,
    /// The experiment the plan was written to.
    pub applied_to: Option<String>,
    /// What the catalog gave for a plan made from a `metric`; absent for explicit inputs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<PlanBaseline>,
}

/// The baseline of a catalog metric over the last days, as the planner used it (ADR-0072
/// section 9).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PlanBaseline {
    /// The control baseline: the conversion rate, or the mean.
    pub mean: f64,
    /// The per-unit variance (`p(1 - p)` for a conversion).
    pub variance: f64,
    /// Units the baseline covers.
    pub units: u64,
    /// Eligible units arriving per day: units the metric's population gains per day, counting
    /// only traffic the property's consent policy allows to be measured.
    pub eligible_units_per_day: f64,
    /// The days looked back.
    pub days: u32,
    /// Whether the named audience's targeting condition narrowed the traffic. The catalog
    /// cannot filter by a saved audience yet, so this is false: the figures cover the
    /// metric's whole population.
    pub audience_applied: bool,
}

// ---- results (D23) -------------------------------------------------------------------------

/// One arm of a manual metric.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ManualArm {
    /// `A` to `D`.
    pub variant_key: String,
    /// Units in the arm.
    pub units: u64,
    /// Converting units (a conversion metric).
    #[serde(default)]
    pub conversions: Option<u64>,
    /// The sum of the per-unit values (a mean metric).
    #[serde(default)]
    pub sum: Option<f64>,
    /// The sum of squares of the per-unit values (a mean metric).
    #[serde(default)]
    pub sum_sq: Option<f64>,
}

/// One metric of a manual entry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ManualMetric {
    /// Free text or the key of an attached metric.
    pub metric: String,
    /// Primary (exactly one), secondary or guardrail.
    pub role: MetricRole,
    /// Every arm of the experiment.
    pub arms: Vec<ManualArm>,
}

/// `PATCH /ab/{key}/manual-results`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ManualResults {
    /// The metrics entered.
    pub metrics: Vec<ManualMetric>,
}

/// An arm as analysed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArmResult {
    /// `A` to `D`.
    pub variant_key: String,
    /// Units in the arm.
    pub units: u64,
    /// The mean (the conversion rate for a conversion metric).
    pub mean: f64,
}

/// One treatment arm against the control.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ComparisonResult {
    /// The treatment arm.
    pub variant_key: String,
    /// `ok`, `insufficient_data` or `not_estimable`.
    pub status: String,
    /// Relative lift over control.
    pub lift: Option<f64>,
    /// Lower end of the 95% interval of the relative lift.
    pub ci_low: Option<f64>,
    /// Upper end of the 95% interval of the relative lift.
    pub ci_high: Option<f64>,
    /// The p-value of the relative effect.
    pub p_value: Option<f64>,
    /// The Holm-adjusted p-value (more than one treatment arm).
    pub p_adjusted: Option<f64>,
    /// The absolute difference of the means.
    pub absolute: Option<f64>,
    /// `significant_positive`, `significant_negative` or `inconclusive`; absent on an interim
    /// snapshot, because only the decision-grade snapshot carries a verdict (ADR-0072 section 6).
    pub verdict: Option<String>,
    /// The Benjamini-Hochberg q-value within the family of secondary metrics (exploratory).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub q_value: Option<f64>,
    /// Guardrail metrics: `pass`, `at_risk` or `breached` against the non-inferiority margin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guardrail: Option<String>,
    /// "One-sided" probability that the treatment beats control; only when the owner turned
    /// setting `ab.show_chance_to_beat` on (O4).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chance_to_beat: Option<f64>,
    /// A capped revenue-like metric with fewer than 5,000 units per arm: its relative p-value
    /// is slightly liberal (ADR-0072 as-built note, DT8).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub small_sample_caveat: bool,
}

/// One metric of a snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MetricResult {
    /// The metric name.
    pub metric: String,
    /// Its role.
    pub role: MetricRole,
    /// Arms as analysed, control first.
    pub arms: Vec<ArmResult>,
    /// Each treatment arm against the control.
    pub comparisons: Vec<ComparisonResult>,
}

/// The primary metric's best treatment arm, the shape the registry list reads.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PrimaryStat {
    /// The metric name.
    pub metric: String,
    /// The treatment arm shown.
    pub variant_key: String,
    /// Relative lift.
    pub lift: f64,
    /// Lower end of the 95% interval.
    pub ci_low: f64,
    /// Upper end of the 95% interval.
    pub ci_high: f64,
    /// The p-value.
    pub p_value: f64,
    /// `significant_positive`, `significant_negative` or `inconclusive` on the decision-grade
    /// snapshot (and the later ones, which repeat it); `interim` before.
    pub verdict: String,
}

/// The stored statistics of a snapshot (`result_snapshot.stats`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ResultStats {
    /// How people see the snapshot: "Manual results" and so on.
    pub label: String,
    /// The primary metric, absent when it could not be compared.
    pub primary: Option<PrimaryStat>,
    /// Every metric.
    pub metrics: Vec<MetricResult>,
}

/// A result snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ResultSnapshot {
    /// The snapshot id.
    pub id: SnapshotId,
    /// How it was made.
    pub kind: SnapshotKind,
    /// The phase it covers.
    pub phase: i64,
    /// When it was computed or entered.
    pub computed_at: Timestamp,
    /// Fit for a decision.
    pub decision_grade: bool,
    /// The sample ratio mismatch p-value over the first metric's arm counts.
    pub srm_p: Option<f64>,
    /// The numbers.
    pub stats: ResultStats,
}

// ---- decisions (D22) -----------------------------------------------------------------------

/// `POST /ab/{key}:decide`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct DecideExperiment {
    /// Ship a variant, roll back to control, or iterate.
    pub outcome: DecisionOutcome,
    /// The variant to ship (`B` to `D`); required for a ship.
    #[serde(default)]
    pub variant_key: Option<String>,
    /// Why; required.
    pub rationale: String,
    /// A meeting (`M-n`) the decision was made in.
    #[serde(default)]
    pub meeting_ref: Option<String>,
    /// A readout note (`N-n`).
    #[serde(default)]
    pub note_ref: Option<String>,
    /// Required while no decision-grade result exists.
    #[serde(default)]
    pub early_decision_reason: Option<String>,
}

/// A recorded decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Decision {
    /// The decision id.
    pub id: DecisionId,
    /// What was decided.
    pub outcome: DecisionOutcome,
    /// The shipped variant.
    pub variant_key: Option<String>,
    /// Why.
    pub rationale: String,
    /// Who decided.
    pub decided_by: PersonRef,
    /// When.
    pub decided_at: Timestamp,
    /// The meeting, `M-n`.
    pub meeting_ref: Option<String>,
    /// The readout note, `N-n`.
    pub note_ref: Option<String>,
    /// The frozen decision-grade snapshot, when there was one: the authoritative result.
    pub decision_grade_snapshot_id: Option<SnapshotId>,
    /// The latest snapshot at decision time.
    pub latest_snapshot_id: Option<SnapshotId>,
    /// The reason given for deciding before a decision-grade result.
    pub early_decision_reason: Option<String>,
    /// A person had viewed an interim result before the plan was changed.
    pub replanned_after_view: bool,
    /// The verdict of the authoritative snapshot's primary metric (`significant_positive`,
    /// `significant_negative` or `inconclusive`).
    pub verdict: Option<String>,
}

/// The answer of `:decide`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct DecideResult {
    /// The decided experiment.
    pub experiment: Experiment,
    /// The decision.
    pub decision: Decision,
    /// The follow-up tasks created for a ship or a rollback.
    pub tasks: Vec<TaskChip>,
}

/// `POST /ab/{key}:iterate`: a prefilled draft for the follow-up test.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct IterateExperiment {
    /// The new title; "<old title> (iteration)" when absent.
    #[serde(default)]
    pub title: Option<String>,
}

// ---- alerts --------------------------------------------------------------------------------

/// `POST /ab/{key}/alerts/{id}:acknowledge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AcknowledgeAlert {
    /// Why the alert is acknowledged; required for sample ratio mismatch and guardrail alerts.
    #[serde(default)]
    pub reason: Option<String>,
}

/// An alert of an experiment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Alert {
    /// The alert id.
    pub id: AlertId,
    /// The kind.
    pub kind: AlertKind,
    /// When it opened.
    pub opened_at: Timestamp,
    /// When it resolved.
    pub resolved_at: Option<Timestamp>,
    /// Who acknowledged it.
    #[schema(value_type = Option<String>)]
    pub ack_by: Option<UserId>,
    /// When.
    pub ack_at: Option<Timestamp>,
    /// Why.
    pub ack_reason: Option<String>,
}

// ---- import (D23) --------------------------------------------------------------------------

/// `POST /ab:import`: the CSV text. ADR-0009 requires a JSON body for cookie sessions, so the file
/// travels as a string.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ImportCsv {
    /// The file's text, with the header row.
    pub csv: String,
}

/// One row of an import.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ImportRow {
    /// The row number in the file, the header being row 1.
    pub row: u32,
    /// The title read.
    pub title: String,
    /// Problems with `/rows/<row>/<column>` pointers; the row is not imported while any remain.
    pub errors: Vec<FieldError>,
    /// The experiment created (a commit only).
    pub experiment: Option<String>,
    /// The origin task: the one given, or the placeholder created (a commit only).
    pub task: Option<String>,
    /// The lift the numbers give, so a dry run shows what would be stored.
    pub lift: Option<f64>,
}

/// The report of `POST /ab:import`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ImportReport {
    /// Whether anything was written.
    pub committed: bool,
    /// Every row.
    pub rows: Vec<ImportRow>,
    /// Rows without problems.
    pub valid: u32,
    /// Rows with problems.
    pub invalid: u32,
}

// ---- health, alerts and the results read (D15, D21) -----------------------------------------

/// Whether the exposure counts behind a health check could be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ExposureAvailability {
    /// Counts were read.
    Ok,
    /// The exposure store is not wired or failed; only date-based checks ran.
    Unavailable,
}

/// The sample ratio mismatch checks of a health run.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SrmHealth {
    /// The fixed-sample chi-squared p-value, for display.
    pub p: f64,
    /// The smallest p seen over the experiment's runs.
    pub p_min: f64,
    /// The sequential test (alpha 0.001) calls for an alert.
    pub alert: bool,
}

/// One arm's exposed units.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArmExposedUnits {
    /// The variant key.
    pub variant_key: String,
    /// Units exposed to this arm, crossovers dropped.
    pub units: u64,
}

/// The latest health of a running experiment (ABT-FR-24 to 27), stored on the experiment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExperimentHealth {
    /// The cutoff the counts were read at: now for a running experiment, `stopped_at` for the
    /// final run.
    pub as_of: Timestamp,
    /// This was the final run at stop.
    #[serde(default)]
    pub is_final: bool,
    /// Whether exposure counts were available.
    pub exposures: ExposureAvailability,
    /// Units per arm, crossovers dropped.
    pub arms: Vec<ArmExposedUnits>,
    /// Units seen in more than one arm.
    pub crossover_units: u64,
    /// Crossover units over all exposed units.
    pub crossover_rate: Option<f64>,
    /// The planned units per arm.
    pub planned_units_per_arm: Option<i64>,
    /// The smallest arm over the plan, 1.0 when reached.
    pub progress: Option<f64>,
    /// Every arm has reached the plan.
    pub plan_reached: bool,
    /// When the plan is forecast to be reached (linear on the last 7 days).
    pub forecast_at: Option<Timestamp>,
    /// The planned end date.
    pub end_at: Option<Timestamp>,
    /// The end date has passed.
    pub end_date_passed: bool,
    /// The first exposure.
    pub first_exposure_at: Option<Timestamp>,
    /// The latest exposure at or before `as_of`.
    pub last_exposure_at: Option<Timestamp>,
    /// No exposure in the 24 hours before `as_of` although the experiment ran that long.
    pub exposure_gap: bool,
    /// Sample ratio mismatch, absent without exposures.
    pub srm: Option<SrmHealth>,
}

/// One day of exposures in one arm, the chart series.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExposurePoint {
    /// The UTC day, `YYYY-MM-DD`.
    pub date: String,
    /// New units exposed that day.
    pub units: u64,
}

/// The daily exposures of one arm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExposureSeries {
    /// The variant key.
    pub variant_key: String,
    /// One point per day with exposures, oldest first.
    pub points: Vec<ExposurePoint>,
}

/// `GET /ab/{key}/results`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExperimentResults {
    /// The newest snapshot of each metric of the current phase, newest first.
    pub snapshots: Vec<ResultSnapshot>,
    /// The latest health, absent before the first refresh.
    pub health: Option<ExperimentHealth>,
    /// When the health was computed.
    pub health_at: Option<Timestamp>,
    /// Open alerts and those resolved in the last 30 days, newest first.
    pub alerts: Vec<Alert>,
    /// Daily exposures per arm.
    pub series: Vec<ExposureSeries>,
}
