//! Ports to modules the A/B tests module reads but does not own (ADR-0002): the metric catalog
//! (C3, plan D13) and the analytics property directory. The composition root implements them.

use std::sync::Arc;

use async_trait::async_trait;
use wrapt_ab_api::{AbError, MetricDirection};
use wrapt_ab_stats::ArmStats;
use wrapt_core::Ctx;

/// A metric of the catalog as an experiment pins it (plan D13).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MetricInfo {
    /// The catalog key.
    pub key: String,
    /// The pinned version.
    pub version: i64,
    /// The metric name at that version.
    pub name: String,
    /// The unit it is measured per: `visitor`, `user` or `account`.
    pub unit: String,
    /// `proportion`, `mean`, `ratio` and so on.
    pub metric_type: String,
    /// Which direction is better.
    pub direction: MetricDirection,
}

/// A typed query parameter value, as ClickHouse binds it (`{name:Type}`). Mirrors C3's
/// `SqlValue`, so the A/B tests module needs no dependency on the analytics API; the composition
/// root converts both ways.
#[derive(Debug, Clone, PartialEq)]
pub enum QueryValue {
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

/// A named query parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct QueryParam {
    /// The placeholder name.
    pub name: String,
    /// The value.
    pub value: QueryValue,
}

/// The exposed units of one experiment phase as the `exposed` CTE of ADR-0072: `sql` selects
/// exactly `namespace, unit_id, arm, anchor_ts` (crossovers dropped, exposures after the
/// cutoff excluded). Mirrors C3's `ExposureSource` (plan D13).
#[derive(Debug, Clone, PartialEq)]
pub struct ExposureSpec {
    /// The experiment key.
    pub experiment_key: String,
    /// The phase.
    pub phase: i64,
    /// The unit exposures are keyed by.
    pub unit_type: wrapt_ab_api::ExperimentUnit,
    /// A SELECT of `(namespace, unit_id, arm, anchor_ts)`.
    pub sql: String,
    /// Parameters of `sql`.
    pub params: Vec<QueryParam>,
}

/// The exposure-anchored window a metric is measured in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnitWindow {
    /// How long the window is, written as the catalog does: `7d`, `48h`, `2w`.
    pub length: String,
    /// Shifts the window's start from the exposure, written the same way.
    pub offset: Option<String>,
    /// Units whose window ends after `data_through` are excluded.
    pub require_full_window: bool,
}

/// The per-unit values query of one metric (C3's `compile_unit_values`): one row per exposed
/// unit, zeros included.
#[derive(Debug, Clone, PartialEq)]
pub struct UnitValuesSql {
    /// ClickHouse SQL with `{name:Type}` placeholders, reading the `exposed` CTE it embeds.
    pub sql: String,
    /// Its parameters.
    pub params: Vec<QueryParam>,
    /// The minimum of the watermarks of the data it reads.
    pub data_through: wrapt_core::Timestamp,
    /// The result columns, in order: `namespace, unit_id, arm, value, numerator, denominator,
    /// pre_value, pre_numerator, pre_denominator`.
    pub columns: Vec<String>,
}

/// How outliers of a metric are capped before the sums are formed (ADR-0072 section 4).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Capping {
    /// At this percentile (0 to 100, exclusive of 0) of the pooled **positive** per-unit values,
    /// computed in the snapshot query and applied identically to every arm.
    Percentile(f64),
    /// At a fixed value.
    Value(f64),
}

/// The default cap of a non-binary metric: the 99th percentile of the positive values.
pub const DEFAULT_CAPPING: Capping = Capping::Percentile(99.0);

/// The sufficient statistics of one arm as the snapshot query returns them.
#[derive(Debug, Clone, PartialEq)]
pub struct ArmSums {
    /// The arm: the variant key `A` to `D`.
    pub arm: String,
    /// `n`, `Σy`, `Σy²` and, as asked for, the denominator and covariate sums. For a ratio
    /// metric `sum` and `sum_sq` are the numerator's.
    pub stats: ArmStats,
    /// The cap value applied to `y` (a number, `None` when nothing was capped).
    pub cap: Option<f64>,
}

/// What an audience did in the days before a test: the baseline of the planner (ABT-FR-17).
#[derive(Debug, Clone, PartialEq)]
pub struct Baseline {
    /// The mean per unit.
    pub mean: f64,
    /// The variance per unit.
    pub variance: f64,
    /// Units observed.
    pub units: u64,
    /// Eligible units arriving per day: the units the metric's population gained per day over
    /// the period. Only measurable traffic counts: units in consent-required regions without
    /// consent are never stored, so C3 does not see them (O5 option a).
    pub eligible_units_per_day: f64,
    /// Whether the audience's targeting condition narrowed the figures.
    pub audience_applied: bool,
}

/// The metric catalog (C3) as the A/B tests module reads it.
#[async_trait]
pub trait MetricSource: Send + Sync {
    /// The metric `key` at `version`.
    ///
    /// # Errors
    /// `NotFound` when the catalog has no such metric or version, `MetricsUnavailable` while the
    /// catalog is not wired, `Unavailable` on a dependency failure.
    async fn metric(&self, cx: &Ctx, key: &str, version: i64) -> Result<MetricInfo, AbError>;

    /// The SQL that returns the value of `metric` for every unit in `exposures`, over the
    /// metric's own experiment window when `window` is `None` (plan D13, D20).
    ///
    /// # Errors
    /// `NotFound` for an unknown metric or version, `Invalid` with the catalog's field errors
    /// (a unit the metric cannot be computed for, a missing experiment window),
    /// `MetricsUnavailable` while the store or catalog is not available.
    async fn unit_values(
        &self,
        cx: &Ctx,
        metric: &MetricInfo,
        unit_type: wrapt_ab_api::ExperimentUnit,
        exposures: ExposureSpec,
        window: Option<UnitWindow>,
        pre_window: Option<String>,
    ) -> Result<UnitValuesSql, AbError> {
        let _ = (cx, metric, unit_type, exposures, window, pre_window);
        Err(AbError::MetricsUnavailable)
    }

    /// The name of the ClickHouse database that holds `exposures_first`; the exposure SQL of
    /// [`crate::exposed_units`] is written against it (the runner may prefix it in tests).
    fn experiments_database(&self) -> String {
        "experiments".to_owned()
    }

    /// The snapshot query of ADR-0072 section 11: wraps `values` (the per-unit rows), caps `y`
    /// as `cap` says and returns the sums of every arm. `ratio` asks for the numerator and
    /// denominator sums, `cuped` for the covariate sums (and, with `ratio`, the pre-period
    /// denominator sums and every cross product).
    ///
    /// # Errors
    /// `MetricsUnavailable` while the store is not wired, `Unavailable` on a failure.
    async fn arm_sums(
        &self,
        cx: &Ctx,
        values: &UnitValuesSql,
        cap: Option<Capping>,
        ratio: bool,
        cuped: bool,
    ) -> Result<Vec<ArmSums>, AbError> {
        let _ = (cx, values, cap, ratio, cuped);
        Err(AbError::MetricsUnavailable)
    }

    /// The baseline of `metric` over the last `days` days, for the planner (ABT-FR-17).
    ///
    /// # Errors
    /// `MetricsUnavailable` until the baseline query is built.
    async fn baseline(
        &self,
        cx: &Ctx,
        metric: &MetricInfo,
        audience: Option<&str>,
        days: u32,
    ) -> Result<Baseline, AbError> {
        let _ = (cx, metric, audience, days);
        Err(AbError::MetricsUnavailable)
    }
}

struct Unavailable;

#[async_trait]
impl MetricSource for Unavailable {
    async fn metric(&self, _: &Ctx, _: &str, _: i64) -> Result<MetricInfo, AbError> {
        Err(AbError::MetricsUnavailable)
    }
}

impl dyn MetricSource {
    /// The catalog before it is wired: every lookup is `MetricsUnavailable`.
    #[must_use]
    pub fn unavailable() -> Arc<dyn MetricSource> {
        Arc::new(Unavailable)
    }
}

/// An analytics property as an experiment references it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PropertyInfo {
    /// The numeric id.
    pub id: i64,
    /// The slug.
    pub slug: String,
    /// The name.
    pub name: String,
    /// The ClickHouse namespace.
    pub namespace: String,
    /// The home project (ADR-0112); `None` for a property with no project yet.
    pub project_id: Option<uuid::Uuid>,
}

/// The analytics properties (DT3a) as the A/B tests module reads them.
#[async_trait]
pub trait PropertyDirectory: Send + Sync {
    /// The property with this slug or numeric id, `None` when there is none or the caller may
    /// not read it.
    ///
    /// # Errors
    /// `Unavailable` on a dependency failure.
    async fn get(&self, cx: &Ctx, slug_or_id: &str) -> Result<Option<PropertyInfo>, AbError>;
}

struct NoProperties;

#[async_trait]
impl PropertyDirectory for NoProperties {
    async fn get(&self, _: &Ctx, _: &str) -> Result<Option<PropertyInfo>, AbError> {
        Ok(None)
    }
}

impl dyn PropertyDirectory {
    /// A directory without properties: every reference is unknown.
    #[must_use]
    pub fn none() -> Arc<dyn PropertyDirectory> {
        Arc::new(NoProperties)
    }
}

/// Exposed units of one arm on one UTC day (the day of each unit's first exposure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DailyUnits {
    /// Days since 1970-01-01, UTC.
    pub day: i64,
    /// The variant key.
    pub variant_key: String,
    /// Units whose first exposure fell on that day, crossovers dropped.
    pub units: u64,
}

/// What an experiment's exposures look like at a cutoff (plan D14, D15).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExposureCounts {
    /// Units per variant key, crossovers dropped. Every arm of the experiment may be absent when
    /// it has no units.
    pub units_per_arm: std::collections::BTreeMap<String, u64>,
    /// Units seen in more than one arm.
    pub crossover_units: u64,
    /// Daily new units per arm, crossovers dropped.
    pub daily: Vec<DailyUnits>,
    /// The first exposure of any unit, crossovers included.
    pub first_exposure_at: Option<wrapt_core::Timestamp>,
    /// The last exposure at or before the cutoff, crossovers included.
    pub last_exposure_at: Option<wrapt_core::Timestamp>,
}

/// Reads exposure counts (ADR-0071 section 6). Group 7 implements it over ClickHouse's
/// `exposures_first`; until then the composition root wires [`ExposureReader::unavailable`].
#[async_trait]
pub trait ExposureReader: Send + Sync {
    /// The exposures of `experiment_key` in `phase` for `unit_type` **up to and including
    /// `as_of`**: an implementation must exclude every exposure after `as_of`, because the final
    /// run at stop reads with `as_of = stopped_at` and must not see later traffic.
    ///
    /// # Errors
    /// `MetricsUnavailable` while the exposure store is not wired, `Unavailable` on a failure.
    async fn read(
        &self,
        experiment_key: &str,
        phase: i64,
        unit_type: wrapt_ab_api::ExperimentUnit,
        as_of: wrapt_core::Timestamp,
    ) -> Result<ExposureCounts, AbError>;
}

struct NoExposures;

#[async_trait]
impl ExposureReader for NoExposures {
    async fn read(
        &self,
        _: &str,
        _: i64,
        _: wrapt_ab_api::ExperimentUnit,
        _: wrapt_core::Timestamp,
    ) -> Result<ExposureCounts, AbError> {
        Err(AbError::MetricsUnavailable)
    }
}

impl dyn ExposureReader {
    /// The reader before it is wired: every read is `MetricsUnavailable`, and health runs the
    /// date-based checks only.
    #[must_use]
    pub fn unavailable() -> Arc<dyn ExposureReader> {
        Arc::new(NoExposures)
    }
}
