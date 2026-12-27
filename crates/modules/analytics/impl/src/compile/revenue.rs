//! `source: revenue` metrics (plan DT4 D3, D20; ADR-0075 sections 4 to 6): the compiler reads the
//! stable views Revenue publishes in `${revenue_api}` (`account_revenue_facts` and
//! `account_revenue_summary`) as fact tables whose unit is the account (`account_ref =
//! <namespace>:<account_id>`) and whose rows are bucketed and windowed by their time column.
//!
//! * A series of `count`, `sum` or `mean` scans one view over `[from, to)` by its time column; a
//!   `conversion` anchors the unit on its first population event in `${analytics}.events` and
//!   looks up the account's `first_paid_at` in the summary.
//! * Per exposed unit (experiments) the account's fact rows become one array of `(time, value)`
//!   pairs that goes through the same window arithmetic as event metrics. For `account` units the
//!   array is the unit's own. For `visitor` and `user` units each account's array goes **once**,
//!   to its earliest-exposed linked unit (ties by unit id) through `${analytics}.unit_account_v`;
//!   the other linked units read zero. Accounts whose linked exposed units span arms are not
//!   excluded, and are counted for the `mixed_arm_*` diagnostics.
//!
//! Identifiers (relations, columns) come from the allow-list in `fields.rs`; every value is a
//! parameter.

use wrapt_analytics_api::{Filter, MetricSpec, MetricType, MetricUnit, Outcome, SqlValue};
use wrapt_core::FieldError;

use super::CompileResult;
use super::filters::{account_key_predicate, column_predicate};
use super::metric::{MetricInput, bucket_sql, millis};
use super::sql::{Dbs, SqlBuilder};
use super::unit_values::{Core, UnitValuesInput, minutes, stat_expr};
use crate::compile::metric::Stat;
use crate::fields::{REVENUE_OUTCOME_COLUMNS, REVENUE_SUMMARY, RevenueView, revenue_view};

fn fail(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// What a `count`, `sum` or `mean` metric reads, resolved against the allow-list.
struct FactRead {
    view: &'static RevenueView,
    /// The view's time column (an allow-list entry, not the spec's string).
    time: &'static str,
    /// The numeric column of a `sum` or `mean`.
    column: Option<&'static str>,
}

fn table(view: &RevenueView) -> &'static str {
    view.relation.rsplit('.').next().unwrap_or(view.relation)
}

fn pick(list: &'static [&'static str], wanted: &str) -> Option<&'static str> {
    list.iter().copied().find(|c| *c == wanted)
}

fn resolve(spec: &MetricSpec) -> CompileResult<FactRead> {
    if spec.unit != MetricUnit::Account {
        return Err(fail(
            "/unit",
            "invalid_unit",
            "revenue metrics count accounts (`unit: account`)",
        ));
    }
    let fact = spec
        .fact
        .as_ref()
        .ok_or_else(|| fail("/fact", "required", "the definition lacks this field"))?;
    let view = revenue_view(fact.view.as_str())
        .ok_or_else(|| fail("/fact/view", "unknown_view", "unknown revenue view"))?;
    let time = pick(view.time_columns, &fact.time).ok_or_else(|| {
        fail(
            "/fact/time",
            "invalid_time_column",
            "the time column is not one of the view's",
        )
    })?;
    let column = match spec.metric_type {
        MetricType::Sum | MetricType::Mean => {
            Some(pick(view.numeric_columns, &fact.column).ok_or_else(|| {
                fail(
                    "/fact/column",
                    "invalid_column",
                    "the column is not one of the view's numeric columns",
                )
            })?)
        }
        _ => None,
    };
    Ok(FactRead { view, time, column })
}

/// Rejects what revenue metrics do not compute (validated definitions never reach it).
fn check_type(spec: &MetricSpec) -> CompileResult<()> {
    match spec.metric_type {
        MetricType::Count | MetricType::Sum | MetricType::Mean | MetricType::Conversion => {
            if spec.unit == MetricUnit::Account {
                Ok(())
            } else {
                Err(fail(
                    "/unit",
                    "invalid_unit",
                    "revenue metrics count accounts (`unit: account`)",
                ))
            }
        }
        other => Err(fail(
            "/type",
            "unsupported_metric_type",
            &format!("{} revenue metrics are not computed", other.as_str()),
        )),
    }
}

/// Keeps the rows of the metric's namespace: `account_ref` is `<namespace>:<account_id>`, so a
/// metric never reads another namespace's accounts or an unmapped account (no prefix).
fn in_namespace(b: &mut SqlBuilder, namespace: &str) -> String {
    format!(
        "startsWith(account_ref, {})",
        b.param(SqlValue::String(format!("{namespace}:")))
    )
}

/// The predicates of filters over a view's filterable columns.
fn predicates(
    b: &mut SqlBuilder,
    view: &RevenueView,
    filters: &[Filter],
    pointer: &str,
) -> CompileResult<Vec<String>> {
    let mut out = Vec::new();
    for (i, filter) in filters.iter().enumerate() {
        let at = format!("{pointer}/{i}");
        let (name, ty) = view
            .filter_columns
            .iter()
            .find(|(name, _)| *name == filter.field)
            .ok_or_else(|| {
                fail(
                    &format!("{at}/field"),
                    "unknown_field",
                    "the view does not have this filterable column",
                )
            })?;
        out.push(column_predicate(b, name, *ty, filter, &at)?);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Series.

/// `count`, `sum` and `mean` revenue metrics filter through `fact.filters`, never `filters`; the
/// series and the evaluation share this rule.
fn check_metric_filters(spec: &MetricSpec) -> CompileResult<()> {
    if spec.metric_type != MetricType::Conversion && !spec.filters.is_empty() {
        return Err(fail(
            "/filters",
            "not_applicable",
            "revenue metrics filter their facts through `fact.filters`",
        ));
    }
    Ok(())
}

/// Checks a revenue metric before a series is compiled.
pub(crate) fn check_series(spec: &MetricSpec, segments: &[String]) -> CompileResult<()> {
    check_type(spec)?;
    check_metric_filters(spec)?;
    if spec.metric_type != MetricType::Conversion && !segments.is_empty() {
        return Err(fail(
            "/segments",
            "segments_unavailable",
            "revenue metrics are not split by segment",
        ));
    }
    Ok(())
}

/// The series query of a `count`, `sum` or `mean` metric: `(bucket, sa, sb, numerator,
/// denominator, units, cookieless_units)` rows.
pub(crate) fn series_sql(
    b: &mut SqlBuilder,
    input: &MetricInput<'_>,
    tz: &str,
) -> CompileResult<String> {
    let spec = input.spec;
    let read = resolve(spec)?;
    let fact = spec
        .fact
        .as_ref()
        .map(|f| f.filters.as_slice())
        .unwrap_or(&[]);
    let mut wheres = vec![
        in_namespace(b, &spec.namespace),
        format!(
            "{} >= {}",
            read.time,
            b.param(SqlValue::DateTime64(millis(input.from)))
        ),
        format!(
            "{} < {}",
            read.time,
            b.param(SqlValue::DateTime64(millis(input.to)))
        ),
    ];
    wheres.extend(predicates(b, read.view, fact, "/fact/filters")?);
    wheres.extend(predicates(b, read.view, input.filters, "/request/filters")?);
    let bucket = bucket_sql(read.time, input.grain, tz);
    let value = read
        .column
        .map_or_else(|| "toFloat64(0)".to_owned(), |c| format!("toFloat64({c})"));
    let (numerator, denominator) = match spec.metric_type {
        MetricType::Count => ("toFloat64(count())".to_owned(), "toFloat64(0)".to_owned()),
        MetricType::Sum => ("sum(v)".to_owned(), "toFloat64(0)".to_owned()),
        _ => ("sum(v)".to_owned(), "toFloat64(uniqExact(u))".to_owned()),
    };
    Ok(format!(
        "WITH scan AS (SELECT {bucket} AS b, account_ref AS u, {value} AS v FROM {}.{} WHERE {}) \
         SELECT b AS bucket, '' AS sa, '' AS sb, {numerator} AS numerator, \
         {denominator} AS denominator, toUInt64(uniqExact(u)) AS units, \
         toUInt64(0) AS cookieless_units FROM scan GROUP BY b ORDER BY bucket",
        input.dbs.revenue_api,
        table(read.view),
        wheres.join(" AND ")
    ))
}

/// The key of a population event's account in the summary: `<namespace>:<account_id>`.
pub(crate) const ANCHOR_KEY: &str = "concat(namespace, ':', account_id)";

/// The outcomes of a revenue `conversion`: `(u, ts)` rows, one per paying account, from the
/// summary's `first_paid_at` inside `[from, upper)`.
pub(crate) fn conversion_outcomes(
    b: &mut SqlBuilder,
    dbs: &Dbs,
    spec: &MetricSpec,
    from: i64,
    upper: i64,
) -> CompileResult<String> {
    let in_ns = in_namespace(b, &spec.namespace);
    let Some(Outcome::RevenueFact { revenue_fact }) = spec.outcome.as_ref() else {
        return Err(fail(
            "/outcome",
            "required",
            "a revenue outcome (`revenue_fact`) is required",
        ));
    };
    let column = pick(REVENUE_OUTCOME_COLUMNS, revenue_fact).ok_or_else(|| {
        fail(
            "/outcome/revenue_fact",
            "invalid_column",
            "the revenue outcome column is not one of the view's",
        )
    })?;
    Ok(format!(
        "SELECT account_ref AS u, toDateTime64({column}, 3, 'UTC') AS ts FROM {}.{} \
         WHERE {in_ns} AND {column} >= {} AND {column} < {}",
        dbs.revenue_api,
        table(&REVENUE_SUMMARY),
        b.param(SqlValue::DateTime64(from)),
        b.param(SqlValue::DateTime64(upper)),
    ))
}

// ---------------------------------------------------------------------------------------------
// Per-unit values.

/// The CTEs of `compile_unit_values` for a revenue metric: `exposed`, `ex0`, `crossed`, `exk`,
/// `ex`, the account arrays, the attribution and `uvx` (the same names the event metrics use).
pub(crate) fn unit_values_core(
    b: &mut SqlBuilder,
    input: &UnitValuesInput<'_>,
) -> CompileResult<Core> {
    use wrapt_analytics_api::UnitType;
    let spec = input.spec;
    check_type(spec)?;
    if !matches!(
        input.unit_type,
        UnitType::Account | UnitType::User | UnitType::Visitor
    ) {
        return Err(fail(
            "/unit_type",
            "unsupported_unit",
            "revenue metrics are attributed to account, user or visitor units",
        ));
    }
    check_metric_filters(spec)?;
    let dbs = input.dbs;
    let person_unit = matches!(input.unit_type, UnitType::User | UnitType::Visitor);
    // A conversion's `filters` restrict the attributed accounts (account fields only).
    let mut account_filters = Vec::new();
    for (i, filter) in spec.filters.iter().enumerate() {
        account_filters.push(account_key_predicate(
            b,
            dbs,
            filter,
            &format!("/filters/{i}"),
            "{key}",
        )?);
    }

    // Exposures: the raw source, no person crossover (units map to accounts, not to persons).
    let mut ctes = vec![
        format!("exposed AS ({})", input.exposures.sql),
        "ex0 AS (SELECT toString(x.namespace) AS namespace, x.unit_id AS unit_id, \
         toString(x.arm) AS arm, toDateTime64(x.anchor_ts, 3, 'UTC') AS anchor_ts, \
         x.unit_id AS jk FROM exposed AS x)"
            .to_owned(),
        "crossed AS (SELECT jk FROM ex0 WHERE 0)".to_owned(),
        "exk AS (SELECT namespace, unit_id, arm, anchor_ts, jk FROM ex0)".to_owned(),
    ];
    let offset = input.window.window.offset.map_or(0, minutes);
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

    // The facts of every account as `(time, value)` pairs, up to data_through.
    let through = b.param(SqlValue::DateTime64(
        millis(input.data_through).saturating_add(1),
    ));
    let in_ns = in_namespace(b, &spec.namespace);
    let (facts, stat) = if spec.metric_type == MetricType::Conversion {
        let Some(Outcome::RevenueFact { revenue_fact }) = spec.outcome.as_ref() else {
            return Err(fail(
                "/outcome",
                "required",
                "a revenue outcome (`revenue_fact`) is required",
            ));
        };
        let column = pick(REVENUE_OUTCOME_COLUMNS, revenue_fact).ok_or_else(|| {
            fail(
                "/outcome/revenue_fact",
                "invalid_column",
                "the revenue outcome column is not one of the view's",
            )
        })?;
        (
            format!(
                "SELECT account_ref AS acc, toDateTime64({column}, 3, 'UTC') AS ts, \
                 toFloat64(0) AS v FROM {}.{} \
                 WHERE {in_ns} AND toDateTime64({column}, 3, 'UTC') < {through}",
                dbs.revenue_api,
                table(&REVENUE_SUMMARY)
            ),
            Stat::Unique,
        )
    } else {
        let read = resolve(spec)?;
        let fact_filters = spec
            .fact
            .as_ref()
            .map(|f| f.filters.as_slice())
            .unwrap_or(&[]);
        let mut wheres = vec![
            in_ns,
            format!("toDateTime64({}, 3, 'UTC') < {through}", read.time),
        ];
        wheres.extend(predicates(b, read.view, fact_filters, "/fact/filters")?);
        let value = read
            .column
            .map_or_else(|| "toFloat64(0)".to_owned(), |c| format!("toFloat64({c})"));
        let stat = if spec.metric_type == MetricType::Count {
            Stat::Count
        } else {
            Stat::Sum
        };
        (
            format!(
                "SELECT account_ref AS acc, toDateTime64({}, 3, 'UTC') AS ts, {value} AS v \
                 FROM {}.{} WHERE {}",
                read.time,
                dbs.revenue_api,
                table(read.view),
                wheres.join(" AND ")
            ),
            stat,
        )
    };
    ctes.push(format!("facts AS ({facts})"));
    ctes.push("raw AS (SELECT acc, groupArray((ts, v)) AS a0 FROM facts GROUP BY acc)".to_owned());

    // Which account's array each exposed unit reads.
    if person_unit {
        let unit = b.param(SqlValue::String(input.unit_type.as_str().to_owned()));
        let keep = keep_accounts(&account_filters, "concat(x.namespace, ':', v.account_id)");
        ctes.push(format!(
            "lk AS (SELECT x.namespace AS ns, x.unit_id AS uid, x.arm AS arm, \
             x.anchor_ts AS anc, v.account_id AS aid FROM ex AS x \
             INNER JOIN {}.unit_account_v AS v ON v.namespace = x.namespace \
             AND v.unit_type = {unit} AND v.unit_id = x.unit_id{keep})",
            dbs.analytics
        ));
        ctes.push(
            "acct AS (SELECT ns, aid, argMin(uid, (anc, uid)) AS att_unit, \
             uniqExact(arm) AS arms FROM lk GROUP BY ns, aid)"
                .to_owned(),
        );
        ctes.push(
            "att AS (SELECT ns AS namespace, att_unit AS unit_id, concat(ns, ':', aid) AS acc, \
             arms FROM acct)"
                .to_owned(),
        );
    } else {
        let keep = keep_accounts(&account_filters, "concat(namespace, ':', unit_id)");
        let keep = keep.replacen(" AND ", " WHERE ", 1);
        ctes.push(format!(
            "att AS (SELECT namespace, unit_id, concat(namespace, ':', unit_id) AS acc, \
             toUInt64(1) AS arms FROM ex{keep})"
        ));
    }

    // The windows: the same arithmetic as the event metrics. Every attributed account gets its
    // own value inside its attributed unit's window (ADR-0075 section 6.5); a unit's value is the
    // sum over its accounts. For count and sum that equals the flattened facts; a conversion is
    // 1 per converting account, not 1 per unit.
    let pre = input
        .pre_window
        .map(|d| b.param(SqlValue::UInt64(minutes(d))));
    let plo = pre.as_ref().map_or_else(
        || "ex.anchor_ts".to_owned(),
        |p| format!("ex.anchor_ts - toIntervalMinute({p})"),
    );
    ctes.push(format!(
        "pj AS (SELECT att.namespace AS namespace, att.unit_id AS unit_id, att.acc AS acc, \
         att.arms AS arms, ex.anchor_ts AS anc, ex.anchor_ts + toIntervalMinute({off}) AS lo, \
         ex.anchor_ts + toIntervalMinute({off}) + toIntervalMinute({len}) AS hi, \
         {plo} AS plo, raw.a0 AS a0 FROM att \
         INNER JOIN ex ON ex.namespace = att.namespace AND ex.unit_id = att.unit_id \
         INNER JOIN raw ON raw.acc = att.acc)"
    ));
    let num = stat_expr(stat, "a0", "lo", "hi");
    let pre_num = if pre.is_some() {
        stat_expr(stat, "a0", "plo", "anc")
    } else {
        "toFloat64(0)".to_owned()
    };
    let pre_den = if pre.is_some() {
        "toFloat64(1)"
    } else {
        "toFloat64(0)"
    };
    // One row per attributed account: its value, covariate and number of facts in the window.
    ctes.push(format!(
        "pa AS (SELECT namespace, unit_id, acc, arms, {num} AS v, {pre_num} AS pv, \
         toUInt64(length(arrayFilter(t -> t.1 >= lo AND t.1 < hi, a0))) AS n FROM pj)"
    ));
    ctes.push(
        "agg AS (SELECT namespace AS g_ns, unit_id AS g_uid, sum(v) AS v, sum(pv) AS pv, \
         sum(n) AS n FROM pa GROUP BY g_ns, g_uid)"
            .to_owned(),
    );
    ctes.push(format!(
        "uvx AS (SELECT ex.namespace AS namespace, ex.unit_id AS unit_id, ex.arm AS arm, \
         ifNull(agg.v, 0) AS value, ifNull(agg.v, 0) AS numerator, toFloat64(1) AS denominator, \
         ifNull(agg.pv, 0) AS pre_value, ifNull(agg.pv, 0) AS pre_numerator, \
         {pre_den} AS pre_denominator, toUInt64(ifNull(agg.n, 0)) AS n_events \
         FROM ex LEFT JOIN agg ON ex.namespace = agg.g_ns AND ex.unit_id = agg.g_uid)"
    ));
    Ok(Core {
        ctes,
        ratio: false,
        mixed_arm: person_unit,
    })
}

/// ` AND <filter>` for every account filter over `key`; an account that fails them is dropped
/// before attribution.
fn keep_accounts(filters: &[String], key: &str) -> String {
    filters
        .iter()
        .map(|f| format!(" AND {}", f.replace("{key}", key)))
        .collect()
}

/// The statement of the mixed-arm diagnostics over a core built for a person unit.
///
/// The denominator is the converting accounts (ADR-0075 section 6.3): an account converts when it
/// has at least one revenue fact of the metric inside the window of the unit it is attributed to
/// (`pa.n`, per account, up to `data_through`). The mixed accounts are counted among those same
/// accounts.
pub(crate) const MIXED_ARM_SELECT: &str = "SELECT toUInt64(countIf(arms > 1)) AS mixed_accounts, \
     toUInt64(count()) AS accounts FROM pa WHERE n > 0";
