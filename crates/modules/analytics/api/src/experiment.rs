//! `compile_unit_values` and evaluate (plan DT4 D13, ADR-0065, ADR-0072): the in-process
//! primitive for the stats engine and the convenience endpoint over it.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Timestamp;

use crate::metric::{SpecDuration, Window};

/// A metric pinned to a version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct MetricRef {
    /// `MET-n`.
    pub key: String,
    /// The pinned version.
    pub version: u32,
}

/// What an experiment randomises on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnitType {
    /// A visitor.
    Visitor,
    /// A person.
    User,
    /// An account.
    Account,
    /// A company.
    Company,
}

impl UnitType {
    /// The wire text, also the `unit_type` of the raw exposure table.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Visitor => "visitor",
            Self::User => "user",
            Self::Account => "account",
            Self::Company => "company",
        }
    }
}

/// A typed query parameter value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(tag = "type", content = "value")]
pub enum SqlValue {
    /// `String`.
    String(String),
    /// `Int64`.
    Int64(i64),
    /// `UInt64`.
    UInt64(u64),
    /// `UInt16`.
    UInt16(u16),
    /// `Float64`.
    Float64(f64),
    /// `DateTime64(3, 'UTC')` as milliseconds since the epoch.
    DateTime64(i64),
    /// `Array(Float64)`.
    Float64Array(Vec<f64>),
    /// `Array(String)`.
    StringArray(Vec<String>),
    /// `Array(UInt16)`.
    UInt16Array(Vec<u16>),
    /// `Array(UUID)` as text.
    UuidArray(Vec<String>),
}

impl SqlValue {
    /// The ClickHouse type of the placeholder (`{name:Type}`).
    #[must_use]
    pub fn ch_type(&self) -> &'static str {
        match self {
            Self::String(_) => "String",
            Self::Int64(_) => "Int64",
            Self::UInt64(_) => "UInt64",
            Self::UInt16(_) => "UInt16",
            Self::Float64(_) => "Float64",
            Self::DateTime64(_) => "DateTime64(3, 'UTC')",
            Self::Float64Array(_) => "Array(Float64)",
            Self::StringArray(_) => "Array(String)",
            Self::UInt16Array(_) => "Array(UInt16)",
            Self::UuidArray(_) => "Array(UUID)",
        }
    }
}

/// A named query parameter.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SqlParam {
    /// The placeholder name.
    pub name: String,
    /// The value.
    #[serde(flatten)]
    pub value: SqlValue,
}

/// The exposures of one experiment phase. `sql` returns
/// `(namespace, unit_id, arm, anchor_ts)` and is wrapped as the `exposed` CTE; the three
/// metadata fields let the compiler read the exposure-time `person_id` and the properties that
/// supplied exposures from the raw table.
///
/// A source must exclude exposures at or after the evaluation's (floored) `as_of`, before it
/// aggregates the first exposure, the arm and the crossover rule: a historical evaluation must
/// not change when later exposures arrive. The raw source does so with an `ex_as_of` parameter;
/// DT10's `exposures_first` source follows the same rule.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ExposureSource {
    /// The experiment.
    pub experiment_key: String,
    /// The phase.
    pub phase: u16,
    /// The unit exposures are keyed by.
    pub unit_type: UnitType,
    /// A SELECT of `(namespace, unit_id, arm, anchor_ts)`.
    pub sql: String,
    /// Parameters of `sql`.
    pub params: Vec<SqlParam>,
}

/// The exposure-anchored window of a metric in an experiment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ExposureWindow {
    /// The window (`from: exposure`).
    pub window: Window,
    /// Units whose window ends after `data_through` are excluded.
    pub require_full_window: bool,
}

/// The per-unit values query of `compile_unit_values`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct CompiledUnitValues {
    /// ClickHouse SQL with `{name:Type}` placeholders.
    pub sql: String,
    /// Its parameters.
    pub params: Vec<SqlParam>,
    /// The minimum of the per-property watermarks it reads.
    pub data_through: Timestamp,
    /// The result columns, in order: `namespace, unit_id, arm, value, numerator, denominator,
    /// pre_value, pre_numerator, pre_denominator`.
    pub columns: Vec<String>,
}

/// The columns of [`CompiledUnitValues`] rows.
pub const UNIT_VALUE_COLUMNS: [&str; 9] = [
    "namespace",
    "unit_id",
    "arm",
    "value",
    "numerator",
    "denominator",
    "pre_value",
    "pre_numerator",
    "pre_denominator",
];

/// Capping of outliers before summing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Cap {
    /// Cap at a percentile of the pooled values, for example `99.0`.
    Percentile(f64),
    /// Cap at a fixed value.
    Value(f64),
}

/// A CUPED covariate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct Covariate {
    /// The pre-exposure period.
    pub pre_period: SpecDuration,
}

/// `POST /analytics/experiments/{key}:evaluate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct EvaluateRequest {
    /// The metrics, pinned.
    pub metrics: Vec<MetricRef>,
    /// The phase.
    pub phase: u16,
    /// The unit exposures are keyed by.
    pub unit_type: UnitType,
    /// Results as of this time.
    pub as_of: Timestamp,
    /// Capping.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap: Option<Cap>,
    /// CUPED.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covariate: Option<Covariate>,
}

/// The sufficient statistics of one arm, named as `wrapt-ab-stats::ArmStats` (ADR-0072):
/// `n`, `sum`, `sum_sq`; ratio metrics add the numerator and denominator sums; CUPED adds the
/// covariate sums, and for ratio CUPED the pre-period denominator `z` and the cross products.
/// Only the sums a metric needs are present.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ArmSums {
    /// The arm (variation key).
    pub arm: String,
    /// Units.
    pub n: u64,
    /// Sum of `y`.
    pub sum: f64,
    /// Sum of `y` squared.
    pub sum_sq: f64,
    /// Sum of the numerator (ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_num: Option<f64>,
    /// Sum of the denominator (ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_den: Option<f64>,
    /// Sum of the numerator squared (ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_num_sq: Option<f64>,
    /// Sum of the denominator squared (ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_den_sq: Option<f64>,
    /// Sum of numerator times denominator (ratio).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_num_den: Option<f64>,
    /// Sum of the covariate `x` (CUPED).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_x: Option<f64>,
    /// Sum of `x` squared (CUPED).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_x_sq: Option<f64>,
    /// Sum of `x` times `y` (CUPED).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_xy: Option<f64>,
    /// Sum of the pre-period denominator `z` (ratio CUPED).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_z: Option<f64>,
    /// Sum of `z` squared (ratio CUPED).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_z_sq: Option<f64>,
    /// Sum of `x` times `z` (ratio CUPED).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_xz: Option<f64>,
    /// Sum of `y` times `z` (ratio CUPED).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_yz: Option<f64>,
    /// Sum of the denominator `d` times `x` (ratio CUPED).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_dx: Option<f64>,
    /// Sum of `d` times `z` (ratio CUPED).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sum_dz: Option<f64>,
}

/// The names of every sum an arm can carry, in order (ADR-0072 `ArmStats`).
pub const ARM_SUM_FIELDS: [&str; 17] = [
    "n",
    "sum",
    "sum_sq",
    "sum_num",
    "sum_den",
    "sum_num_sq",
    "sum_den_sq",
    "sum_num_den",
    "sum_x",
    "sum_x_sq",
    "sum_xy",
    "sum_z",
    "sum_z_sq",
    "sum_xz",
    "sum_yz",
    "sum_dx",
    "sum_dz",
];

impl ArmSums {
    /// An arm with only `n`, `sum` and `sum_sq`.
    #[must_use]
    pub fn plain(arm: impl Into<String>, n: u64, sum: f64, sum_sq: f64) -> Self {
        Self {
            arm: arm.into(),
            n,
            sum,
            sum_sq,
            sum_num: None,
            sum_den: None,
            sum_num_sq: None,
            sum_den_sq: None,
            sum_num_den: None,
            sum_x: None,
            sum_x_sq: None,
            sum_xy: None,
            sum_z: None,
            sum_z_sq: None,
            sum_xz: None,
            sum_yz: None,
            sum_dx: None,
            sum_dz: None,
        }
    }

    /// An arm with every sum present (zeros), for shape checks.
    #[must_use]
    pub fn all_populated(arm: impl Into<String>) -> Self {
        let z = Some(0.0);
        Self {
            sum_num: z,
            sum_den: z,
            sum_num_sq: z,
            sum_den_sq: z,
            sum_num_den: z,
            sum_x: z,
            sum_x_sq: z,
            sum_xy: z,
            sum_z: z,
            sum_z_sq: z,
            sum_xz: z,
            sum_yz: z,
            sum_dx: z,
            sum_dz: z,
            ..Self::plain(arm, 0, 0.0, 0.0)
        }
    }
}

/// Exposures of one arm on one day.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArmDayCount {
    /// The arm.
    pub arm: String,
    /// `YYYY-MM-DD` (UTC).
    pub date: String,
    /// New exposures.
    pub exposures: u64,
}

/// Units without any outcome data, per arm.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArmUnits {
    /// The arm.
    pub arm: String,
    /// Units.
    pub units: u64,
}

/// What an evaluation says about the exposures behind it (shared by every metric; units
/// without data are per metric, in [`MetricEvaluation`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Diagnostics {
    /// Exposures per arm per day.
    pub exposures_per_day: Vec<ArmDayCount>,
    /// Units excluded as crossovers (more than one arm).
    pub crossover_units: u64,
    /// Accounts whose linked units span arms (revenue metrics, DT4b).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixed_arm_accounts: Option<u64>,
    /// Their share of converting attributed accounts (ADR-0075).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mixed_arm_share: Option<f64>,
}

/// One metric's evaluation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MetricEvaluation {
    /// The metric and version.
    pub metric: MetricRef,
    /// One entry per arm.
    pub arms: Vec<ArmSums>,
    /// Exposed units with no events of this metric in their window, per arm (arms with none
    /// are left out). Per metric because each metric reads its own events; the
    /// experiment-level diagnostics stay in [`Diagnostics`].
    pub units_without_data: Vec<ArmUnits>,
}

/// The result of `:evaluate`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct EvaluateResult {
    /// The earliest watermark behind the numbers.
    pub data_through: Timestamp,
    /// Per metric.
    pub metrics: Vec<MetricEvaluation>,
    /// Shared diagnostics.
    pub diagnostics: Diagnostics,
}
