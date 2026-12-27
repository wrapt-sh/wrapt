//! `compile_unit_values` and evaluate (plan DT4 D7, D10, D11, D13; ADR-0065 "In-process
//! primitive for the stats engine"; ADR-0072 "Implementation notes"): per exposed unit, the value
//! of a metric in a window anchored at the unit's first exposure, in one SELECT that the stats
//! engine wraps in its snapshot query, and the per-arm sums of that snapshot.
//!
//! # Output
//!
//! One row per exposed unit, zeros included: `namespace, unit_id, arm, value, numerator,
//! denominator, pre_value, pre_numerator, pre_denominator`.
//!
//! * `count`, `unique`, `sum`, `mean`: `value` = `numerator` (events, 0/1, Σ property in the
//!   window) and `denominator` = 1. `mean` aggregates as Σ value / units, like `sum`.
//! * `ratio`: `numerator` and `denominator` are the two measures over the window and `value` =
//!   `numerator`.
//! * `conversion`, `retention`: `value` = `numerator` = 1 if the outcome happens in
//!   `[anchor + offset, anchor + offset + length)`, else 0; `denominator` = 1. The population
//!   anchor of the metric is not used: the exposure is the anchor.
//! * `pre_*` are the same three over `[anchor - pre_window, anchor)`. Without a `pre_window`
//!   all three are 0 (also `pre_denominator`, which is 1 with a pre-period for non-ratio
//!   metrics).
//!
//! # Units (D13)
//!
//! * `account` and `company` exposures join events on `(namespace, account)` or the company of
//!   the event's account.
//! * `user` and `visitor` exposures take the exposure event's ingest-time `person_id` from the raw
//!   exposure table (`argMin(person_id, timestamp)` per `(namespace, unit_id)` of the source's
//!   experiment, phase and unit type), resolve it through the merge overrides (ADR-0062) and join
//!   outcome events by resolved person. Two exposed units whose resolved persons coincide while
//!   their arms differ are crossovers: they are left out and counted in the diagnostics. This
//!   also applies to `user` units (two user ids merged into one person). Two units of one person
//!   in the *same* arm both keep the person's events (open question for ADR-0072).
//! * Staging and internal exposures never take part: the raw source and the person
//!   and property lookups filter `environment = 'production' AND is_internal = 0` before any
//!   first-exposure or crossover aggregation.

use std::collections::{BTreeMap, BTreeSet};

use wrapt_analytics_api::{
    ArmDayCount, ArmSums, ArmUnits, Cap, CompiledUnitValues, Diagnostics, ExposureSource,
    ExposureWindow, MetricSource, MetricSpec, MetricType, Outcome, SpecDuration, SqlParam,
    SqlValue, UNIT_VALUE_COLUMNS, UnitType,
};
use wrapt_core::{FieldError, Timestamp};

use super::metric::{MeasureSql, Stat, filters_at, measures_of, millis, required};
use super::sql::{Compiled, Dbs, SqlBuilder};
use super::units::{ZERO_UUID, company_of, resolved_person};
use super::{CompileResult, FilterAt, Scan, Scope, scan_sql};

const NIL_UUID: &str = "toUUID('00000000-0000-0000-0000-000000000000')";

fn fail(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

// ---------------------------------------------------------------------------------------------
// The exposure source.

/// The source over F's raw exposure table until DT10's `exposures_first` exists: first exposure
/// and arm per unit, units that saw more than one variation dropped, staging and internal
/// exposures removed before the aggregation. Exposures at or after `as_of` (the evaluation's
/// floored `as_of`) are removed there too, so the first exposure, the arm and the crossover rule
/// of a historical evaluation do not depend on what happened later. Its parameters are named
/// `ex_*`; `ex_as_of` carries the cutoff for [`exposure_properties_sql`] and the person lookup.
#[must_use]
pub fn raw_exposure_source(
    dbs: &Dbs,
    experiment_key: &str,
    phase: u16,
    unit_type: UnitType,
    as_of: Timestamp,
) -> ExposureSource {
    ExposureSource {
        experiment_key: experiment_key.to_owned(),
        phase,
        unit_type,
        sql: format!(
            "SELECT namespace, unit_id, argMin(variation_key, timestamp) AS arm, \
             min(timestamp) AS anchor_ts FROM {}.experiment_exposures \
             WHERE experiment_key = {{ex_key:String}} AND phase = {{ex_phase:UInt16}} \
             AND unit_type = {{ex_unit:String}} AND environment = 'production' AND is_internal = 0 \
             AND timestamp < {{ex_as_of:DateTime64(3, 'UTC')}} \
             GROUP BY namespace, unit_id HAVING uniqExact(variation_key) = 1",
            dbs.analytics
        ),
        params: vec![
            SqlParam {
                name: "ex_key".to_owned(),
                value: SqlValue::String(experiment_key.to_owned()),
            },
            SqlParam {
                name: "ex_phase".to_owned(),
                value: SqlValue::UInt16(phase),
            },
            SqlParam {
                name: "ex_unit".to_owned(),
                value: SqlValue::String(unit_type.as_str().to_owned()),
            },
            SqlParam {
                name: "ex_as_of".to_owned(),
                value: SqlValue::DateTime64(millis(as_of)),
            },
        ],
    }
}

/// A row of [`exposure_properties_sql`].
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct PropertyRow {
    /// A property that supplied production exposures.
    pub property_id: u16,
}

/// The properties that supplied the source's exposures (production, not internal), for
/// `data_through`.
#[must_use]
pub fn exposure_properties_sql(dbs: &Dbs, source: &ExposureSource) -> Compiled {
    let mut b = SqlBuilder::new();
    let sql = format!(
        "SELECT DISTINCT property_id FROM {}.experiment_exposures {} ORDER BY property_id",
        dbs.analytics,
        raw_where(&mut b, source)
    );
    b.finish_with(sql)
}

/// The raw-table filter of a source, with its `ex_as_of` (or `abx_as_of`) cutoff when it has one (a source must
/// exclude exposures at or after the evaluation's `as_of`).
fn raw_where(b: &mut SqlBuilder, source: &ExposureSource) -> String {
    let mut sql = format!(
        "WHERE experiment_key = {} AND phase = {} AND unit_type = {} \
         AND environment = 'production' AND is_internal = 0",
        b.param(SqlValue::String(source.experiment_key.clone())),
        b.param(SqlValue::UInt16(source.phase)),
        b.param(SqlValue::String(source.unit_type.as_str().to_owned())),
    );
    // The raw source cuts before `as_of`; the A/B service's `exposures_first` source names its
    // cutoff `abx_as_of` and keeps units first exposed at or before it.
    if let Some(p) = source.params.iter().find(|p| p.name == "ex_as_of") {
        sql.push_str(&format!(" AND timestamp < {}", b.param(p.value.clone())));
    } else if let Some(p) = source.params.iter().find(|p| p.name == "abx_as_of") {
        sql.push_str(&format!(" AND timestamp <= {}", b.param(p.value.clone())));
    }
    sql
}

/// The `data_through` of an evaluation: the minimum of the per-property watermarks over the
/// metric's properties and the properties that supplied the exposures. `None` when no property
/// is named or one of them has no watermark yet (nothing has been received for it).
#[must_use]
pub fn data_through_of(
    watermarks: &[(u16, Timestamp)],
    metric_properties: &[u16],
    exposure_properties: &[u16],
) -> Option<Timestamp> {
    let needed: BTreeSet<u16> = metric_properties
        .iter()
        .chain(exposure_properties)
        .copied()
        .collect();
    let mut min: Option<Timestamp> = None;
    for property in needed {
        let (_, at) = watermarks.iter().find(|(id, _)| *id == property)?;
        min = Some(min.map_or(*at, |m| m.min(*at)));
    }
    min
}

// ---------------------------------------------------------------------------------------------
// Per-unit values.

/// What `compile_unit_values` needs. The metric is the pinned version's definition.
#[derive(Debug, Clone)]
pub struct UnitValuesInput<'a> {
    /// The pinned definition.
    pub spec: &'a MetricSpec,
    /// The database names.
    pub dbs: &'a Dbs,
    /// What the experiment randomised on.
    pub unit_type: UnitType,
    /// The exposures. Its parameter names must not look like `p<N>`.
    pub exposures: &'a ExposureSource,
    /// The metric's exposure-anchored window (`experiment.window`).
    pub window: ExposureWindow,
    /// The CUPED covariate period before the anchor.
    pub pre_window: Option<SpecDuration>,
    /// The earliest watermark behind the numbers (the service computes it). It is at most the
    /// evaluation's `as_of`, and `exposures` must have been built for that same `as_of` (outcomes
    /// are capped here, exposures in the source).
    pub data_through: Timestamp,
    /// The properties of the metric's namespace.
    pub property_ids: Vec<u16>,
    /// Property slug to id, for `property` filters.
    pub property_slugs: BTreeMap<String, u16>,
}

/// One row of the unit values query.
#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
pub struct UnitValueRow {
    /// The exposure's namespace.
    pub namespace: String,
    /// The exposed unit.
    pub unit_id: String,
    /// The arm of its first exposure.
    pub arm: String,
    /// `y`.
    pub value: f64,
    /// Numerator measure (equals `value`).
    pub numerator: f64,
    /// Denominator measure (1 for non-ratio metrics).
    pub denominator: f64,
    /// `y` over the pre-period.
    pub pre_value: f64,
    /// Numerator over the pre-period.
    pub pre_numerator: f64,
    /// Denominator over the pre-period.
    pub pre_denominator: f64,
}

/// The CTEs shared by the values query and the diagnostics.
pub(crate) struct Core {
    pub(crate) ctes: Vec<String>,
    pub(crate) ratio: bool,
    /// The CTEs hold the per-account attribution (`acct`): revenue over `visitor` and `user`.
    pub(crate) mixed_arm: bool,
}

pub(crate) fn minutes(d: SpecDuration) -> u64 {
    d.as_minutes()
}

pub(crate) fn stat_expr(stat: Stat, array: &str, lo: &str, hi: &str) -> String {
    let inside = format!("arrayFilter(t -> t.1 >= {lo} AND t.1 < {hi}, {array})");
    match stat {
        Stat::Count => format!("toFloat64(length({inside}))"),
        Stat::Unique => format!("toFloat64(notEmpty({inside}))"),
        Stat::Sum => format!("toFloat64(arraySum(arrayMap(t -> t.2, {inside})))"),
    }
}

/// The measures of the metric in an experiment: the outcome for cohort metrics.
fn experiment_measures(spec: &MetricSpec) -> CompileResult<Vec<MeasureSql<'_>>> {
    match spec.metric_type {
        MetricType::Conversion | MetricType::Retention => {
            let outcome = match required(spec.outcome.as_ref(), "/outcome")? {
                Outcome::Event(outcome) => outcome,
                Outcome::RevenueFact { .. } => {
                    return Err(fail(
                        "/outcome",
                        "revenue_unavailable",
                        "revenue outcomes are evaluated with the revenue build",
                    ));
                }
            };
            let mut filters = filters_at(&spec.filters, "/filters");
            filters.extend(filters_at(&outcome.filters, "/outcome/filters"));
            Ok(vec![MeasureSql {
                stat: Stat::Unique,
                events: super::metric::event_names(&outcome.event),
                events_pointer: "/outcome/event".to_owned(),
                filters,
                amount: None,
            }])
        }
        _ => {
            let mut measures = measures_of(spec)?;
            for m in &mut measures {
                let mut filters = filters_at(&spec.filters, "/filters");
                filters.append(&mut m.filters);
                m.filters = filters;
            }
            Ok(measures)
        }
    }
}

fn core(b: &mut SqlBuilder, input: &UnitValuesInput<'_>) -> CompileResult<Core> {
    let spec = input.spec;
    let dbs = input.dbs;
    if spec.source == MetricSource::Revenue {
        return super::revenue::unit_values_core(b, input);
    }
    let measures = experiment_measures(spec)?;
    let ratio = spec.metric_type == MetricType::Ratio;
    let person_unit = matches!(input.unit_type, UnitType::User | UnitType::Visitor);

    let (key, valid): (String, Option<String>) = match input.unit_type {
        UnitType::Account => ("account_id".to_owned(), Some("account_id != ''".to_owned())),
        UnitType::Company => {
            let company = company_of(dbs, "property_id", "account_id", "company_id");
            (
                format!("toString({company})"),
                Some(format!("{company} != {ZERO_UUID}")),
            )
        }
        UnitType::User | UnitType::Visitor => (
            "person_id".to_owned(),
            Some(format!("person_id != {NIL_UUID}")),
        ),
    };

    // Exposures.
    let analytics = &dbs.analytics;
    let mut ctes = vec![format!("exposed AS ({})", input.exposures.sql)];
    if person_unit {
        let raw_filter = raw_where(b, input.exposures);
        ctes.push(format!(
            "up AS (SELECT namespace AS up_ns, unit_id AS up_unit, argMin(person_id, timestamp) AS p0 \
             FROM {analytics}.experiment_exposures {raw_filter} GROUP BY up_ns, up_unit)"
        ));
        ctes.push(format!(
            "ex0 AS (SELECT toString(x.namespace) AS namespace, x.unit_id AS unit_id, \
             toString(x.arm) AS arm, toDateTime64(x.anchor_ts, 3, 'UTC') AS anchor_ts, \
             {} AS jk FROM exposed AS x LEFT JOIN up ON x.namespace = up.up_ns \
             AND x.unit_id = up.up_unit)",
            resolved_person(dbs, "up.p0")
        ));
        ctes.push(format!(
            "crossed AS (SELECT jk FROM ex0 WHERE jk != {NIL_UUID} GROUP BY jk \
             HAVING uniqExact(arm) > 1)"
        ));
    } else {
        ctes.push(
            "ex0 AS (SELECT toString(x.namespace) AS namespace, x.unit_id AS unit_id, \
             toString(x.arm) AS arm, toDateTime64(x.anchor_ts, 3, 'UTC') AS anchor_ts, \
             x.unit_id AS jk FROM exposed AS x)"
                .to_owned(),
        );
        ctes.push("crossed AS (SELECT jk FROM ex0 WHERE 0)".to_owned());
    }
    ctes.push(
        "exk AS (SELECT namespace, unit_id, arm, anchor_ts, jk FROM ex0 \
         WHERE jk NOT IN (SELECT jk FROM crossed))"
            .to_owned(),
    );
    let offset = minutes_or_zero(input.window.window.offset);
    let length = minutes(input.window.window.length);
    let off = b.param(SqlValue::UInt64(offset));
    let len = b.param(SqlValue::UInt64(length));
    let late = if input.window.require_full_window {
        let dt = b.param(SqlValue::DateTime64(millis(input.data_through)));
        format!(" WHERE anchor_ts + toIntervalMinute({off}) + toIntervalMinute({len}) <= {dt}")
    } else {
        String::new()
    };
    ctes.push(format!(
        "ex AS (SELECT namespace, unit_id, arm, anchor_ts, jk FROM exk{late})"
    ));

    // Events: every measure's filtered, deduplicated, person-level scan.
    let scope = Scope::series(
        dbs.clone(),
        &spec.namespace,
        input.property_ids.clone(),
        input.property_slugs.clone(),
        true,
    );
    let to = jiff::Timestamp::from_millisecond(millis(input.data_through).saturating_add(1))
        .map(Timestamp::from)
        .map_err(|_| {
            fail(
                "/data_through",
                "invalid_range",
                "data_through is out of range",
            )
        })?;
    let mut scans = Vec::new();
    for (k, m) in measures.iter().enumerate() {
        let mut extra: Vec<String> = valid.iter().cloned().collect();
        let value = match &m.amount {
            Some(expr) => {
                extra.push(format!("{expr} IS NOT NULL"));
                format!("ifNull({expr}, 0)")
            }
            None => "toFloat64(0)".to_owned(),
        };
        let filters: Vec<FilterAt<'_>> = m.filters.clone();
        scans.push(scan_sql(
            b,
            &scope,
            &Scan {
                select: vec![
                    ("k".to_owned(), format!("toUInt8({k})")),
                    ("u".to_owned(), key.clone()),
                    ("ts".to_owned(), "timestamp".to_owned()),
                    ("v".to_owned(), value),
                ],
                events: &m.events,
                events_pointer: m.events_pointer.clone(),
                filters,
                from: None,
                to,
                extra,
                joins: Vec::new(),
            },
        )?);
    }
    ctes.push(format!("ev AS ({})", scans.join(" UNION ALL ")));
    ctes.push(
        "raw AS (SELECT u, groupArrayIf((ts, v), k = 0) AS q0, groupArrayIf((ts, v), k = 1) AS q1 \
         FROM ev GROUP BY u)"
            .to_owned(),
    );
    let ns = b.param(SqlValue::String(spec.namespace.clone()));
    if person_unit {
        // Pre-aggregated by raw person, then resolved once per distinct person.
        ctes.push(format!(
            "ev_m AS (SELECT {} AS ek, {ns} AS ens, arrayFlatten(groupArray(q0)) AS a0, \
             arrayFlatten(groupArray(q1)) AS a1 FROM raw GROUP BY ek)",
            resolved_person(dbs, "u")
        ));
    } else {
        ctes.push(format!(
            "ev_m AS (SELECT u AS ek, {ns} AS ens, q0 AS a0, q1 AS a1 FROM raw)"
        ));
    }

    // The windows.
    let pre = input
        .pre_window
        .map(|d| b.param(SqlValue::UInt64(minutes(d))));
    let plo = pre.as_ref().map_or_else(
        || "ex.anchor_ts".to_owned(),
        |p| format!("ex.anchor_ts - toIntervalMinute({p})"),
    );
    ctes.push(format!(
        "j AS (SELECT ex.namespace AS namespace, ex.unit_id AS unit_id, ex.arm AS arm, \
         ex.anchor_ts AS anc, ex.anchor_ts + toIntervalMinute({off}) AS lo, \
         ex.anchor_ts + toIntervalMinute({off}) + toIntervalMinute({len}) AS hi, \
         {plo} AS plo, ev_m.a0 AS m0, ev_m.a1 AS m1 \
         FROM ex LEFT JOIN ev_m ON ex.namespace = ev_m.ens AND ex.jk = ev_m.ek)"
    ));
    let stat0 = measures[0].stat;
    let stat1 = measures.get(1).map(|m| m.stat);
    let num = stat_expr(stat0, "m0", "lo", "hi");
    let den = match stat1 {
        Some(s) if ratio => stat_expr(s, "m1", "lo", "hi"),
        _ => "toFloat64(1)".to_owned(),
    };
    let (pre_num, pre_den) = if pre.is_some() {
        (
            stat_expr(stat0, "m0", "plo", "anc"),
            match stat1 {
                Some(s) if ratio => stat_expr(s, "m1", "plo", "anc"),
                _ => "toFloat64(1)".to_owned(),
            },
        )
    } else {
        ("toFloat64(0)".to_owned(), "toFloat64(0)".to_owned())
    };
    let count_in =
        |array: &str| format!("length(arrayFilter(t -> t.1 >= lo AND t.1 < hi, {array}))");
    ctes.push(format!(
        "uvx AS (SELECT namespace, unit_id, arm, {num} AS value, {num} AS numerator, \
         {den} AS denominator, {pre_num} AS pre_value, {pre_num} AS pre_numerator, \
         {pre_den} AS pre_denominator, toUInt64({} + {}) AS n_events FROM j)",
        count_in("m0"),
        count_in("m1")
    ));
    Ok(Core {
        ctes,
        ratio,
        mixed_arm: false,
    })
}

fn minutes_or_zero(d: Option<SpecDuration>) -> u64 {
    d.map_or(0, minutes)
}

fn all_params(source: &ExposureSource, b: &SqlBuilder) -> CompileResult<Vec<SqlParam>> {
    let mut params = source.params.clone();
    for own in b.params() {
        if params.iter().any(|p| p.name == own.name) {
            return Err(fail(
                "/exposures/params",
                "parameter_clash",
                "an exposure source parameter must not be named p<N> or cap_value",
            ));
        }
        params.push(own.clone());
    }
    Ok(params)
}

fn with(ctes: &[String]) -> String {
    format!("WITH {}", ctes.join(", "))
}

/// Compiles the per-unit values of one metric version for one experiment phase.
///
/// # Errors
/// An unsupported type, an invalid event name, filter, property or revenue fact, or a source
/// parameter that collides with the compiler's names.
pub fn compile_unit_values(input: &UnitValuesInput<'_>) -> CompileResult<CompiledUnitValues> {
    let mut b = SqlBuilder::new();
    let core = core(&mut b, input)?;
    let columns = UNIT_VALUE_COLUMNS.join(", ");
    let sql = format!("{} SELECT {columns} FROM uvx", with(&core.ctes));
    let params = all_params(input.exposures, &b)?;
    Ok(CompiledUnitValues {
        sql,
        params,
        data_through: input.data_through,
        columns: UNIT_VALUE_COLUMNS.iter().map(|c| (*c).to_owned()).collect(),
    })
}

// ---------------------------------------------------------------------------------------------
// Evaluate.

/// What `compile_evaluate` needs: the unit values, with `pre_window` as the CUPED covariate
/// period, and the cap.
#[derive(Debug, Clone)]
pub struct EvaluateInput<'a> {
    /// The per-unit values of the metric.
    pub values: UnitValuesInput<'a>,
    /// Capping of `y` before summing.
    pub cap: Option<Cap>,
}

/// The statements of one metric's evaluation.
#[derive(Debug, Clone)]
pub struct CompiledEvaluate {
    /// Per arm: `arm` and the sums of [`ArmSumsRow`].
    pub arms: Compiled,
    /// Exposures per arm per day ([`ArmDayRow`]).
    pub exposures_per_day: Compiled,
    /// One row: crossover units ([`CountRow`]).
    pub crossovers: Compiled,
    /// Exposed units with no event in their window, per arm ([`ArmUnitsRow`]).
    pub units_without_data: Compiled,
    /// The metric is a ratio: shape the ratio sums.
    pub ratio: bool,
    /// A covariate period was given: shape the CUPED sums.
    pub cuped: bool,
    /// Revenue metrics over `visitor` and `user` units: the accounts linked to exposed units and
    /// those whose units span arms ([`MixedArmRow`]); `None` for other metrics and units.
    pub mixed_arm: Option<Compiled>,
    /// The earliest watermark behind the numbers.
    pub data_through: Timestamp,
}

/// Converting accounts (revenue attributed in the window) and, of those, the ones whose linked
/// exposed units span more than one arm (ADR-0075 section 6).
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct MixedArmRow {
    /// Accounts with units in more than one arm.
    pub mixed_accounts: u64,
    /// Converting accounts: the denominator of the share.
    pub accounts: u64,
}

/// One arm's sums, every column present (see [`shape_arms`]).
#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
#[allow(clippy::struct_field_names)]
pub struct ArmSumsRow {
    /// The arm.
    pub arm: String,
    /// Units.
    pub n: u64,
    /// Σ y.
    pub sum: f64,
    /// Σ y².
    pub sum_sq: f64,
    /// Σ numerator.
    pub sum_num: f64,
    /// Σ denominator.
    pub sum_den: f64,
    /// Σ numerator².
    pub sum_num_sq: f64,
    /// Σ denominator².
    pub sum_den_sq: f64,
    /// Σ numerator · denominator.
    pub sum_num_den: f64,
    /// Σ x.
    pub sum_x: f64,
    /// Σ x².
    pub sum_x_sq: f64,
    /// Σ x · y.
    pub sum_xy: f64,
    /// Σ z.
    pub sum_z: f64,
    /// Σ z².
    pub sum_z_sq: f64,
    /// Σ x · z.
    pub sum_xz: f64,
    /// Σ y · z.
    pub sum_yz: f64,
    /// Σ d · x.
    pub sum_dx: f64,
    /// Σ d · z.
    pub sum_dz: f64,
}

/// Exposures of one arm on one day.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct ArmDayRow {
    /// The arm.
    pub arm: String,
    /// `YYYY-MM-DD` (UTC).
    pub date: String,
    /// New exposures.
    pub exposures: u64,
}

/// Units of one arm.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct ArmUnitsRow {
    /// The arm.
    pub arm: String,
    /// Units.
    pub units: u64,
}

/// A single count.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct CountRow {
    /// The count.
    pub units: u64,
}

/// Compiles the arm sums and the diagnostics of one metric.
///
/// # Errors
/// As [`compile_unit_values`]; a percentile cap outside `(0, 100]`.
pub fn compile_evaluate(input: &EvaluateInput<'_>) -> CompileResult<CompiledEvaluate> {
    let values = &input.values;
    let mut b = SqlBuilder::new();
    let core = core(&mut b, values)?;
    let analytics = &values.dbs.analytics;
    let ctes = with(&core.ctes);

    // The snapshot of ADR-0072: cap y, then form the sums per arm.
    let (cap_cte, cap_join, yc) = match input.cap {
        None => (String::new(), String::new(), "value".to_owned()),
        Some(Cap::Value(v)) => {
            if !v.is_finite() {
                return Err(fail(
                    "/cap/value",
                    "invalid_cap",
                    "a cap is a finite number",
                ));
            }
            let p = b.param(SqlValue::Float64(v));
            (String::new(), String::new(), format!("least(value, {p})"))
        }
        Some(Cap::Percentile(p)) => {
            if !(p > 0.0 && p <= 100.0) {
                return Err(fail(
                    "/cap/percentile",
                    "invalid_cap",
                    "a percentile cap is above 0 and at most 100",
                ));
            }
            (
                format!(
                    ", cap AS (SELECT quantileExactIf({:?})(value, value > 0) AS c FROM uv)",
                    p / 100.0
                ),
                " CROSS JOIN cap".to_owned(),
                "if(isFinite(c), least(value, c), value)".to_owned(),
            )
        }
    };
    let arms_sql = format!(
        "{ctes}, uv AS (SELECT namespace, unit_id, arm, value, numerator, denominator, pre_value, \
         pre_numerator, pre_denominator FROM uvx){cap_cte} \
         SELECT arm, t_n AS n, t_sum AS sum, t_sum_sq AS sum_sq, t_sum_num AS sum_num, \
         t_sum_den AS sum_den, t_sum_num_sq AS sum_num_sq, t_sum_den_sq AS sum_den_sq, \
         t_sum_num_den AS sum_num_den, t_sum_x AS sum_x, t_sum_x_sq AS sum_x_sq, \
         t_sum_xy AS sum_xy, t_sum_z AS sum_z, t_sum_z_sq AS sum_z_sq, t_sum_xz AS sum_xz, \
         t_sum_yz AS sum_yz, t_sum_dx AS sum_dx, t_sum_dz AS sum_dz FROM (\
         SELECT arm, toUInt64(count()) AS t_n, sum(yc) AS t_sum, sum(yc * yc) AS t_sum_sq, \
         sum(yc) AS t_sum_num, sum(d) AS t_sum_den, sum(yc * yc) AS t_sum_num_sq, \
         sum(d * d) AS t_sum_den_sq, sum(yc * d) AS t_sum_num_den, sum(x) AS t_sum_x, \
         sum(x * x) AS t_sum_x_sq, sum(x * yc) AS t_sum_xy, sum(z) AS t_sum_z, \
         sum(z * z) AS t_sum_z_sq, sum(x * z) AS t_sum_xz, sum(yc * z) AS t_sum_yz, \
         sum(d * x) AS t_sum_dx, sum(d * z) AS t_sum_dz FROM (\
         SELECT arm, {yc} AS yc, denominator AS d, pre_value AS x, pre_denominator AS z \
         FROM uv{cap_join}) GROUP BY arm) ORDER BY arm"
    );

    // Diagnostics: new exposures per arm per day (units that stay in the analysis), crossovers
    // (variation crossovers of the raw table plus person crossovers) and units without events.
    let days_sql = format!(
        "{ctes} SELECT arm, toString(toDate(anchor_ts, 'UTC')) AS date, \
         toUInt64(count()) AS exposures FROM exk GROUP BY arm, date ORDER BY arm, date"
    );
    let raw_filter = raw_where(&mut b, values.exposures);
    let cross_sql = format!(
        "{ctes} SELECT toUInt64(ifNull((SELECT count() FROM (SELECT 1 FROM {analytics}.experiment_exposures \
         {raw_filter} GROUP BY namespace, unit_id HAVING uniqExact(variation_key) > 1)), 0) \
         + ifNull((SELECT countIf(jk IN (SELECT jk FROM crossed)) FROM ex0), 0)) AS units"
    );
    let without_sql = format!(
        "{ctes} SELECT arm, toUInt64(count()) AS units FROM uvx WHERE n_events = 0 \
         GROUP BY arm ORDER BY arm"
    );
    let params = all_params(values.exposures, &b)?;
    let compiled = |sql: String| Compiled {
        sql,
        params: params.clone(),
    };
    let mixed_arm = core
        .mixed_arm
        .then(|| compiled(format!("{ctes} {}", super::revenue::MIXED_ARM_SELECT)));
    Ok(CompiledEvaluate {
        arms: compiled(arms_sql),
        exposures_per_day: compiled(days_sql),
        crossovers: compiled(cross_sql),
        units_without_data: compiled(without_sql),
        ratio: core.ratio,
        cuped: values.pre_window.is_some(),
        mixed_arm,
        data_through: values.data_through,
    })
}

/// Keeps the sums a metric needs: ratio metrics add the numerator and denominator sums, a
/// covariate adds the CUPED sums, and ratio CUPED the pre-period denominator sums.
#[must_use]
pub fn shape_arms(rows: &[ArmSumsRow], ratio: bool, cuped: bool) -> Vec<ArmSums> {
    rows.iter()
        .map(|r| {
            let mut out = ArmSums::plain(r.arm.clone(), r.n, r.sum, r.sum_sq);
            if ratio {
                out.sum_num = Some(r.sum_num);
                out.sum_den = Some(r.sum_den);
                out.sum_num_sq = Some(r.sum_num_sq);
                out.sum_den_sq = Some(r.sum_den_sq);
                out.sum_num_den = Some(r.sum_num_den);
            }
            if cuped {
                out.sum_x = Some(r.sum_x);
                out.sum_x_sq = Some(r.sum_x_sq);
                out.sum_xy = Some(r.sum_xy);
                if ratio {
                    out.sum_z = Some(r.sum_z);
                    out.sum_z_sq = Some(r.sum_z_sq);
                    out.sum_xz = Some(r.sum_xz);
                    out.sum_yz = Some(r.sum_yz);
                    out.sum_dx = Some(r.sum_dx);
                    out.sum_dz = Some(r.sum_dz);
                }
            }
            out
        })
        .collect()
}

/// The experiment-level diagnostics of an evaluation from its exposure and crossover result
/// sets.
#[must_use]
pub fn shape_diagnostics(days: &[ArmDayRow], crossover_units: u64) -> Diagnostics {
    Diagnostics {
        exposures_per_day: days
            .iter()
            .map(|d| ArmDayCount {
                arm: d.arm.clone(),
                date: d.date.clone(),
                exposures: d.exposures,
            })
            .collect(),
        crossover_units,
        mixed_arm_accounts: None,
        mixed_arm_share: None,
    }
}

/// Adds the mixed-arm diagnostics of a revenue evaluation (ADR-0075 section 6): accounts whose
/// linked exposed units span arms are counted, never excluded.
#[must_use]
pub fn shape_mixed_arm(mut diagnostics: Diagnostics, row: Option<&MixedArmRow>) -> Diagnostics {
    let mixed = row.map_or(0, |r| r.mixed_accounts);
    let accounts = row.map_or(0, |r| r.accounts);
    diagnostics.mixed_arm_accounts = Some(mixed);
    #[allow(clippy::cast_precision_loss)]
    let share = if accounts == 0 {
        0.0
    } else {
        mixed as f64 / accounts as f64
    };
    diagnostics.mixed_arm_share = Some(share);
    diagnostics
}

/// One metric's exposed units without events, per arm.
#[must_use]
pub fn shape_units_without_data(without_data: &[ArmUnitsRow]) -> Vec<ArmUnits> {
    without_data
        .iter()
        .map(|a| ArmUnits {
            arm: a.arm.clone(),
            units: a.units,
        })
        .collect()
}
