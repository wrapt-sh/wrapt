//! Version-one event payloads (ADR-0006, plan D24). No payload carries personal data beyond user
//! ids. `ab.experiment.decided` carries the origin task, outcome, variant, a rationale excerpt and
//! the primary result so Tasks and CRM can consume it.
//!
//! New fields added to a published version must be optional or `#[serde(default)]`.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::Timestamp;

use crate::{
    AlertKind, DecisionOutcome, ExperimentUnit, FlagType, SnapshotKind, StopReason, Surface,
};

/// One changed field: `{from, to}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FieldChange {
    /// The old value.
    pub from: Value,
    /// The new value.
    pub to: Value,
}

/// Bounded snapshot of an experiment in `ab.experiment.created`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentCreatedV1 {
    /// Number in the key.
    pub number: i64,
    /// The title.
    #[schemars(length(min = 1, max = 200))]
    pub title: String,
    /// Where it runs.
    pub surface: Surface,
    /// The randomization unit.
    pub unit_type: ExperimentUnit,
    /// The owner.
    #[schemars(with = "String")]
    pub owner_id: Uuid,
    /// The task that proposed it, `T-n`.
    #[serde(default)]
    pub origin_task: Option<String>,
    /// Drafted by an agent.
    #[serde(default)]
    pub ai_drafted: bool,
}

/// Payload of `ab.experiment.updated`: changed fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentUpdatedV1 {
    /// Changed fields.
    pub changes: BTreeMap<String, FieldChange>,
}

/// Payload of `ab.experiment.submitted`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentSubmittedV1 {
    /// An agent submitted it on the owner's behalf.
    #[serde(default)]
    pub by_agent: bool,
    /// The reviewer group the review request goes to (empty when the submission approved it).
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub reviewers: Vec<Uuid>,
}

/// Payload of `ab.experiment.approved`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentApprovedV1 {
    /// The approving person.
    #[schemars(with = "String")]
    pub approved_by: Uuid,
}

/// Payload of `ab.experiment.rejected`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentRejectedV1 {
    /// Why it was sent back.
    pub reason: String,
}

/// Payload of `ab.experiment.started`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentStartedV1 {
    /// The first phase number.
    pub phase: i64,
    /// When assignment started.
    #[schemars(with = "String")]
    pub started_at: Timestamp,
    /// The planned end.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub end_at: Option<Timestamp>,
}

/// Payload of `ab.experiment.extended`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentExtendedV1 {
    /// The previous end.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub from_end_at: Option<Timestamp>,
    /// The new end.
    #[schemars(with = "String")]
    pub to_end_at: Timestamp,
    /// Why.
    pub reason: String,
}

/// Payload of `ab.experiment.replanned`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentReplannedV1 {
    /// The previous planned units per arm.
    #[serde(default)]
    pub from_units_per_arm: Option<i64>,
    /// The new planned units per arm.
    pub to_units_per_arm: i64,
    /// Why.
    pub reason: String,
    /// A person had viewed an interim result before the re-plan.
    #[serde(default)]
    pub after_view: bool,
}

/// Payload of `ab.experiment.phase_started`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentPhaseStartedV1 {
    /// The new phase number.
    pub phase: i64,
    /// What changed: weights, targeting or unit.
    pub reason: String,
}

/// Payload of `ab.experiment.stopped`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentStoppedV1 {
    /// The stop reason.
    pub reason: StopReason,
    /// Free text.
    #[serde(default)]
    pub reason_text: Option<String>,
    /// The task that proposed it, `T-n`.
    #[serde(default)]
    pub origin_task: Option<String>,
}

/// The primary result carried by a decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PrimaryResult {
    /// The metric name.
    pub metric: String,
    /// Relative lift of the decided variant against control.
    #[serde(default)]
    pub lift: Option<f64>,
    /// Lower bound of the 95% interval.
    #[serde(default)]
    pub ci_low: Option<f64>,
    /// Upper bound of the 95% interval.
    #[serde(default)]
    pub ci_high: Option<f64>,
    /// The snapshot was decision-grade.
    pub decision_grade: bool,
}

/// Payload of `ab.experiment.decided`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentDecidedV1 {
    /// The task that proposed it, `T-n`.
    #[serde(default)]
    pub origin_task: Option<String>,
    /// What was decided.
    pub outcome: DecisionOutcome,
    /// The variant key (`A` to `D`) for a ship.
    #[serde(default)]
    pub variant_key: Option<String>,
    /// The first 280 characters of the rationale.
    pub rationale_excerpt: String,
    /// The primary result at decision time.
    #[serde(default)]
    pub primary_result: Option<PrimaryResult>,
}

/// Payload of `ab.experiment.archived`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExperimentArchivedV1 {}

/// Payload of `ab.result.refreshed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ResultRefreshedV1 {
    /// Which snapshot kind was written.
    pub kind: SnapshotKind,
    /// The phase it covers.
    pub phase: i64,
    /// The snapshot is decision-grade.
    pub decision_grade: bool,
}

/// Payload of `ab.alert.opened`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AlertOpenedV1 {
    /// The alert kind.
    pub kind: AlertKind,
    /// The alert id.
    #[schemars(with = "String")]
    pub alert_id: Uuid,
    /// Who should hear about it: the owner, or the owner and the reviewers; empty for kinds
    /// that raise no Inbox item.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub recipients: Vec<Uuid>,
    /// When the plan is forecast to be reached, for the end-date alert.
    #[serde(default)]
    #[schemars(with = "Option<String>")]
    pub forecast_at: Option<Timestamp>,
}

/// Payload of `ab.alert.resolved`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AlertResolvedV1 {
    /// The alert kind.
    pub kind: AlertKind,
    /// The alert id.
    #[schemars(with = "String")]
    pub alert_id: Uuid,
    /// Resolved by a person's acknowledgement rather than by the condition clearing.
    #[serde(default)]
    pub acknowledged: bool,
}

/// Payload of `ab.flag.created`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlagCreatedV1 {
    /// Number in the key.
    pub number: i64,
    /// The unique slug.
    pub key: String,
    /// The value type.
    pub flag_type: FlagType,
}

/// Payload of `ab.flag.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlagChangedV1 {
    /// The environment whose rules changed, when one did.
    #[serde(default)]
    pub environment: Option<String>,
    /// Changed fields.
    pub changes: BTreeMap<String, FieldChange>,
}

/// Payload of `ab.flag.killed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlagKilledV1 {
    /// The environment that was killed.
    pub environment: String,
    /// Why.
    pub reason: String,
    /// Keys of the experiments stopped by it.
    #[serde(default)]
    pub stopped_experiments: Vec<String>,
}

/// Payload of `ab.flag.archived`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlagArchivedV1 {}

/// Payload of `ab.flag.stale`: the daily check found a flag that looks finished. It is a signal
/// for the Inbox ("remove the flag"), raised once until the flag changes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FlagStaleV1 {
    /// `at_100_percent` or `untouched_30_days`.
    pub reason: String,
    /// The environment that serves everyone, for `at_100_percent`.
    #[serde(default)]
    pub environment: Option<String>,
    /// Who should hear about it: the owner, or the reviewers.
    #[serde(default)]
    #[schemars(with = "Vec<String>")]
    pub recipients: Vec<Uuid>,
}

/// Payload type of `ab.exposure.company_seen` (plan D24). Specified only: emitting it needs the
/// account to company mapping and a CRM intake, which are outside DT10a.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ExposureCompanySeenV1 {
    /// The experiment key.
    pub experiment: String,
    /// The company key, `C-n`.
    pub company: String,
    /// The variant key.
    pub variant_key: String,
    /// First exposure.
    #[schemars(with = "String")]
    pub first_seen_at: Timestamp,
}
