//! Commands of the registry: create and merge-patch update.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use wrapt_core::id::UserId;

use wrapt_core::Timestamp;

use crate::{
    AnalysisMode, AudienceId, Delivery, ExperimentUnit, ListView, MetricCapping, MetricDirection,
    MetricRole, PropertyAaStatus, ResultsMode, StopReason, Surface,
};

/// A supplied nullable member becomes `Some(None)` for null; serde's default handles absence.
fn nullable<'de, D, T>(d: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d).map(Some)
}

/// A supplied non-nullable member must decode as its value type, including when it is null.
fn present<'de, D, T>(d: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(d).map(Some)
}

/// An arm to create. The control is always `A`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewVariant {
    /// `A` to `D`, unique in the experiment; `A` must be present.
    pub key: String,
    /// The arm name, 1 to 100 characters.
    pub name: String,
    /// What the arm shows.
    #[serde(default)]
    pub description: String,
    /// Share of the covered units; the weights sum to 1.
    pub weight: f64,
}

/// A metric to attach: a pinned catalog metric (`key` and `version`) or free text (`name`, for
/// manual results only).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct NewMetric {
    /// The catalog metric key (C3).
    #[serde(default)]
    pub key: Option<String>,
    /// The catalog version to pin.
    #[serde(default)]
    pub version: Option<i64>,
    /// Free-text name, when there is no catalog key.
    #[serde(default)]
    pub name: Option<String>,
    /// Primary (at most one), secondary or guardrail.
    pub role: MetricRole,
    /// Which direction is better; the catalog's direction when absent.
    #[serde(default)]
    pub direction: Option<MetricDirection>,
    /// Guardrails only: the non-inferiority margin, relative, `0 <= m < 1`. The `ab.defaults`
    /// setting at write time when absent (ABT-FR-15).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ni_margin: Option<f64>,
    /// How outliers of a catalog metric are capped; absent means the default (99th percentile
    /// of the positive values, never for binary metrics) (ABT-FR-19).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capping: Option<MetricCapping>,
}

/// `POST /ab`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateExperiment {
    /// The title, 1 to 200 characters.
    pub title: String,
    /// "If ... then ... because ...".
    #[serde(default)]
    pub hypothesis: String,
    /// The task that proposes the test (C2); required, answered with `422` on `/origin_task`.
    #[serde(default)]
    pub origin_task: Option<String>,
    /// Where it runs.
    pub surface: Option<Surface>,
    /// The randomization unit; `visitor` for web and `user` for product when absent.
    #[serde(default)]
    pub unit_type: Option<ExperimentUnit>,
    /// How variants reach users.
    #[serde(default)]
    pub delivery: Option<Delivery>,
    /// The owner; the caller when absent.
    #[serde(default)]
    #[schema(value_type = Option<String>)]
    pub owner_id: Option<UserId>,
    /// The analytics property, by slug or numeric id.
    #[serde(default)]
    pub property: Option<String>,
    /// 2 to 4 arms; A (control) and B at 50/50 when absent.
    #[serde(default)]
    pub variants: Option<Vec<NewVariant>>,
    /// Metrics in display order.
    #[serde(default)]
    pub metrics: Vec<NewMetric>,
    /// A saved audience.
    #[serde(default)]
    pub audience_id: Option<AudienceId>,
    /// An inline targeting condition (a JSON object); not with an audience.
    #[serde(default)]
    pub condition: Option<Value>,
    /// Share of eligible units that enter; 1 when absent.
    #[serde(default)]
    pub coverage: Option<f64>,
    /// Where results come from; `automatic` when absent.
    #[serde(default)]
    pub results_mode: Option<ResultsMode>,
    /// How the primary metric is analysed; `fixed` when absent.
    #[serde(default)]
    pub analysis_mode: Option<AnalysisMode>,
    /// Planned units per arm.
    #[serde(default)]
    pub planned_units_per_arm: Option<i64>,
    /// Minimum detectable relative effect.
    #[serde(default)]
    pub mde_rel: Option<f64>,
    /// Significance level.
    #[serde(default)]
    pub alpha: Option<f64>,
    /// Statistical power.
    #[serde(default)]
    pub power: Option<f64>,
    /// Longest run in days.
    #[serde(default)]
    pub max_duration_days: Option<i64>,
    /// CUPED variance reduction.
    #[serde(default)]
    pub cuped: Option<bool>,
    /// Stop the test through the kill switch when a guardrail is breached (ABT-FR-25).
    #[serde(default)]
    pub auto_stop_on_breach: Option<bool>,
    /// Sticky bucketing.
    #[serde(default)]
    pub sticky_bucketing: Option<bool>,
    /// Drafted by an agent; set by the service for an agent caller.
    #[serde(default)]
    pub ai_drafted: bool,
    /// The environment it runs in (a name from `ab.environments`); `production` when absent.
    #[serde(default)]
    pub environment: Option<String>,
}

/// `PATCH /ab/{key}`: a merge patch. Structure (surface, unit, targeting, variants, metrics,
/// plan) changes only while the experiment is a draft or in review.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateExperiment {
    /// The title.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub title: Option<String>,
    /// The hypothesis.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub hypothesis: Option<String>,
    /// The owner.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    #[schema(value_type = Option<String>)]
    pub owner_id: Option<UserId>,
    /// Where it runs.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub surface: Option<Surface>,
    /// The randomization unit.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub unit_type: Option<ExperimentUnit>,
    /// How variants reach users, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub delivery: Option<Option<Delivery>>,
    /// The analytics property, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub property: Option<Option<String>>,
    /// Replaces all arms.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub variants: Option<Vec<NewVariant>>,
    /// Replaces all metrics.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub metrics: Option<Vec<NewMetric>>,
    /// A saved audience, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub audience_id: Option<Option<AudienceId>>,
    /// An inline targeting condition, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub condition: Option<Option<Value>>,
    /// Share of eligible units that enter.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub coverage: Option<f64>,
    /// Where results come from.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub results_mode: Option<ResultsMode>,
    /// How the primary metric is analysed; draft or review only.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub analysis_mode: Option<AnalysisMode>,
    /// Planned units per arm, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub planned_units_per_arm: Option<Option<i64>>,
    /// Minimum detectable relative effect, clearable.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub mde_rel: Option<Option<f64>>,
    /// Significance level.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub alpha: Option<f64>,
    /// Statistical power.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub power: Option<f64>,
    /// Longest run in days.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub max_duration_days: Option<i64>,
    /// CUPED variance reduction.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub cuped: Option<bool>,
    /// Stop the test through the kill switch when a guardrail is breached (ABT-FR-25).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub auto_stop_on_breach: Option<bool>,
    /// Sticky bucketing.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub sticky_bucketing: Option<bool>,
    /// When the experiment starts after approval, clearable; draft or review only.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    #[schema(value_type = Option<String>)]
    pub start_at: Option<Option<Timestamp>>,
    /// The planned end, clearable; draft or review only (a running test uses `:extend`).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    #[schema(value_type = Option<String>)]
    pub end_at: Option<Option<Timestamp>>,
    /// Another running test on the same property and surface is accepted.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub overlap_ok: Option<bool>,
    /// The test changes prices (needs a sign-off).
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub price_change: Option<bool>,
    /// Records or clears the price sign-off; reviewers and admins only.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub price_signoff: Option<bool>,
    /// Keys (`AB-n`) of the experiments this one starts after; replaces the list.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub starts_after: Option<Vec<String>>,
    /// Why the targeting, weights, coverage or unit of a RUNNING experiment change; required
    /// when the change starts a new phase.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub phase_reason: Option<String>,
    /// Binds the feature flag that delivers the variants, by `FF-n` or flag key; null unbinds.
    /// Draft or review only. Rebinding clears the arms' flag values.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub flag: Option<Option<String>>,
    /// Creates a flag and binds it in the same step; not with `flag`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub new_flag: Option<crate::CreateFlag>,
    /// The value each arm serves, by variant key; each must be of the bound flag's type.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub flag_values: Option<std::collections::BTreeMap<String, Value>>,
    /// The environment it runs in; draft or review only.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub environment: Option<String>,
    /// The layer slot (a layer key and a range), or null to leave the layer.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "nullable"
    )]
    pub layer: Option<Option<crate::LayerSlot>>,
}

/// `:reject`: the reason the experiment goes back to draft.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct RejectExperiment {
    /// Why it was sent back; required.
    pub reason: String,
}

/// `:stop`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct StopExperiment {
    /// The PRD's reason.
    pub reason: StopReason,
    /// Free text.
    #[serde(default)]
    pub text: Option<String>,
}

/// `:extend`: moves the planned end date, nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ExtendExperiment {
    /// The new end.
    #[schema(value_type = String)]
    pub end_at: Timestamp,
    /// Why.
    pub reason: String,
}

/// `:replan`: a new planned sample size per arm, on the record.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ReplanExperiment {
    /// The new planned units per arm.
    pub planned_units_per_arm: i64,
    /// Why.
    pub reason: String,
}

/// `:archive`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct ArchiveExperiment {
    /// Why the flag-removal task is waived, when it is not closed.
    #[serde(default)]
    pub waive_reason: Option<String>,
}

/// `:qa`: marks one arm checked, or clears the mark.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct QaCheck {
    /// `A` to `D`.
    pub variant_key: String,
    /// Checked or not.
    pub checked: bool,
}

/// `PATCH /ab/properties/{property}/aa`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct SetPropertyAa {
    /// The new status.
    pub status: PropertyAaStatus,
    /// Required for a waiver.
    #[serde(default)]
    pub reason: Option<String>,
}

/// The registry list request: a view and the platform query (filters, text, sort, cursor).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ListExperiments {
    /// The view; `all` when absent.
    pub view: ListView,
    /// The structured query: filter tree, text search, sort, limit, cursor.
    pub query: wrapt_core::query::QueryRequest,
}
