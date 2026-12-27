//! Funnels (plan DT4 D8, D10 to D12): 2 to 10 steps, a window, a unit, an order mode and an
//! optional breakdown by a field of the unit's entry event.
//!
//! Funnels are person-level (`exempt` consent is out) and read the deduplicated event set. The
//! entry is a step-1 event in `[from, to)`; later steps are read up to `to + window`. A window
//! is half-open: a step exactly `window` after the entry is out. ClickHouse's `windowFunnel`
//! includes that instant, so it is given `window - 1 ms`.
//!
//! - `ordered`: `windowFunnel(window)`; other events may happen between the steps.
//! - `strict`: `windowFunnel(window, 'strict_order')` over ALL of the unit's events, which is
//!   ClickHouse's rule: after the unit's first entry, an event that matches no step ends the
//!   funnel, and so does a step reached without the step before it; a step event outside the
//!   window is ignored; the levels reached so far count.
//! - `any_order`: the unit's first entry in the range is `t0`; step k counts when steps 2 to k
//!   all have an event in `[t0, t0 + window)`.

use std::collections::BTreeMap;

use wrapt_analytics_api::{
    FunnelOrder, FunnelQuery, FunnelResult, FunnelStepResult, FunnelUnit, MetricUnit, SqlValue,
};
use wrapt_core::{FieldError, Timestamp};

use super::filters::{Segment, predicate, segment};
use super::metric::{event_names, filters_at, millis};
use super::sql::{Compiled, Dbs, SqlBuilder};
use super::units::{resolved_person, unit_expr};
use super::{CompileResult, FilterAt, Scan, Scope, scan_sql, scan_sql_all_events};
use crate::fields::valid_event_name;

/// What a funnel says about same-millisecond events.
pub const SAME_MS_NOTE: &str = "Events in the same millisecond have no defined order; a step may \
    happen in the same millisecond as the step before it.";

const MIN_STEPS: usize = 2;
const MAX_STEPS: usize = 10;
const MAX_WINDOW_MINUTES: u64 = 90 * 24 * 60;
/// The most units a drop-off list has.
pub const MAX_DROPOFF: u32 = 100;

fn fail(pointer: &str, code: &str, message: &str) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// What compiling a funnel needs.
#[derive(Debug, Clone)]
pub struct FunnelInput<'a> {
    /// The query.
    pub query: &'a FunnelQuery,
    /// The database names.
    pub dbs: &'a Dbs,
    /// The identity namespace.
    pub namespace: &'a str,
    /// The properties of the namespace.
    pub property_ids: Vec<u16>,
    /// Property slug to id.
    pub property_slugs: BTreeMap<String, u16>,
    /// Entry range start, inclusive.
    pub from: Timestamp,
    /// Entry range end, exclusive.
    pub to: Timestamp,
}

/// What shaping needs to know about a funnel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunnelShape {
    /// The number of steps.
    pub steps: usize,
    /// The funnel is split by a field.
    pub breakdown: bool,
}

/// A compiled funnel.
#[derive(Debug, Clone)]
pub struct CompiledFunnel {
    /// The SQL and its parameters.
    pub compiled: Compiled,
    /// What to shape the rows with.
    pub shape: FunnelShape,
    /// The drop-off statements, when asked for.
    pub dropoff: Option<CompiledDropoff>,
}

/// The statements of a drop-off list.
#[derive(Debug, Clone)]
pub struct CompiledDropoff {
    /// The step the units reached.
    pub step: u32,
    /// The units, up to the limit; `None` for people and visitors without `analytics.pii`.
    pub units: Option<Compiled>,
    /// How many units stopped at the step.
    pub total: Compiled,
}

/// A unit of a drop-off list.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct DropoffRow {
    /// The unit key.
    pub u: String,
    /// The user id of a resolved person (empty when none).
    pub user_id: String,
}

/// The number of units that stopped at a step.
#[derive(Debug, Clone, PartialEq, Eq, clickhouse::Row, serde::Deserialize)]
pub struct DropoffTotalRow {
    /// The count.
    pub n: u64,
}

/// Shapes a drop-off list: the units the statement returned and how many stopped at the step.
#[must_use]
pub fn shape_dropoff(
    dropoff: &CompiledDropoff,
    units: &[DropoffRow],
    total: &[DropoffTotalRow],
) -> wrapt_analytics_api::Dropoff {
    wrapt_analytics_api::Dropoff {
        step: dropoff.step,
        total: total.first().map_or(0, |t| t.n),
        units: units
            .iter()
            .map(|u| wrapt_analytics_api::DropoffUnit {
                unit: u.u.clone(),
                user_id: (!u.user_id.is_empty()).then(|| u.user_id.clone()),
                name: None,
            })
            .collect(),
    }
}

/// One result row: the units whose deepest step is `level`.
#[derive(Debug, Clone, PartialEq, clickhouse::Row, serde::Deserialize)]
pub struct FunnelRow {
    /// The breakdown value (empty without a breakdown).
    pub sa: String,
    /// The deepest step reached, from 1.
    pub level: u8,
    /// The units.
    pub units: u64,
}

fn unit_of(unit: FunnelUnit) -> MetricUnit {
    match unit {
        FunnelUnit::User => MetricUnit::User,
        FunnelUnit::Account => MetricUnit::Account,
        FunnelUnit::Visitor => MetricUnit::Visitor,
    }
}

/// The funnel's unit key of an event row, as text. A user is the resolved person, looked up per
/// row because the steps need each event's own time.
fn key_expr(unit: FunnelUnit, dbs: &Dbs) -> (String, Option<String>) {
    let expr = unit_expr(unit_of(unit), dbs);
    let key = if expr.needs_resolution {
        format!("toString({})", resolved_person(dbs, "person_id"))
    } else {
        format!("toString({})", expr.key)
    };
    (key, expr.valid)
}

/// Compiles a funnel.
///
/// # Errors
/// A query that does not validate: steps, window, event names, filters, breakdown field or range.
pub fn compile_funnel(input: &FunnelInput<'_>) -> CompileResult<CompiledFunnel> {
    compile_funnel_with(input, false)
}

/// [`compile_funnel`] for a caller who may (`pii`) or may not hold `analytics.pii`: only with it
/// does the drop-off list of a person or visitor unit carry ids (plan DT4 D15).
///
/// # Errors
/// As [`compile_funnel`]; a `dropoff` whose `step` is not 1 to the number of steps minus one
/// (`/dropoff/step`) or whose `limit` is not 1 to 100 (`/dropoff/limit`).
pub fn compile_funnel_with(input: &FunnelInput<'_>, pii: bool) -> CompileResult<CompiledFunnel> {
    let query = input.query;
    if input.from >= input.to {
        return Err(fail(
            "/range",
            "invalid_range",
            "`from` must be before `to`",
        ));
    }
    let n = query.steps.len();
    if !(MIN_STEPS..=MAX_STEPS).contains(&n) {
        return Err(fail(
            "/steps",
            "invalid_steps",
            "a funnel has 2 to 10 steps",
        ));
    }
    let dropoff = match &query.dropoff {
        None => None,
        Some(d) => {
            let last = u32::try_from(n - 1).unwrap_or(u32::MAX);
            if d.step < 1 || d.step > last {
                return Err(fail(
                    "/dropoff/step",
                    "invalid_step",
                    "the step is 1 to the number of steps minus one: units that reached it but not the next",
                ));
            }
            let limit = match d.limit {
                None => MAX_DROPOFF,
                Some(l) if (1..=MAX_DROPOFF).contains(&l) => l,
                Some(_) => {
                    return Err(fail(
                        "/dropoff/limit",
                        "invalid_limit",
                        "a drop-off list has 1 to 100 units",
                    ));
                }
            };
            Some((d.step, limit))
        }
    };
    let minutes = query.window.as_minutes();
    if minutes == 0 || minutes > MAX_WINDOW_MINUTES {
        return Err(fail(
            "/window",
            "invalid_window",
            "the window is one minute to 90 days",
        ));
    }
    let window_ms = i64::try_from(minutes).unwrap_or(0) * 60_000;
    let step_names: Vec<Vec<String>> = query.steps.iter().map(|s| event_names(&s.event)).collect();
    for (i, names) in step_names.iter().enumerate() {
        for (j, name) in names.iter().enumerate() {
            if !valid_event_name(name) {
                return Err(fail(
                    &format!("/steps/{i}/event/{j}"),
                    "invalid_event",
                    "an event name is lower-case letters, digits, `_`, `.` or `$`",
                ));
            }
        }
    }
    let upper = jiff::Timestamp::from_millisecond(millis(input.to).saturating_add(window_ms))
        .map(Timestamp::from)
        .map_err(|_| fail("/range", "invalid_range", "the range is too far out"))?;

    let mut scope = Scope::series(
        input.dbs.clone(),
        input.namespace,
        input.property_ids.clone(),
        input.property_slugs.clone(),
        true,
    );
    scope.dedupe = true;
    let (key, valid) = key_expr(query.unit, input.dbs);
    let extra: Vec<String> = valid.iter().cloned().collect();
    let (seg_expr, seg_join) = match &query.breakdown {
        Some(field) => {
            let Segment { expr, join } = segment(&scope, field, 1, "/breakdown")?;
            (expr, join)
        }
        None => ("''".to_owned(), None),
    };

    let mut b = SqlBuilder::new();
    // One condition per step: the event names and the step's own filters.
    let mut conds = Vec::new();
    for (i, step) in query.steps.iter().enumerate() {
        let mut parts = vec![format!(
            "event IN {}",
            b.param(SqlValue::StringArray(step_names[i].clone()))
        )];
        if i == 0 {
            parts.push(format!(
                "timestamp < {}",
                b.param(SqlValue::DateTime64(millis(input.to)))
            ));
        }
        for (j, filter) in step.filters.iter().enumerate() {
            parts.push(format!(
                "({})",
                predicate(&mut b, &scope, filter, &format!("/steps/{i}/filters/{j}"))?
            ));
        }
        conds.push(format!("toUInt8({})", parts.join(" AND ")));
    }
    let mut select = vec![
        ("u".to_owned(), key.clone()),
        ("ts".to_owned(), "timestamp".to_owned()),
        ("id".to_owned(), "uuid".to_owned()),
        ("sa".to_owned(), seg_expr),
    ];
    for (i, cond) in conds.iter().enumerate() {
        select.push((format!("c{}", i + 1), cond.clone()));
    }
    let joins: Vec<String> = seg_join.into_iter().collect();
    let mut ctes = Vec::new();
    let scan = if query.order == FunnelOrder::Strict {
        // Only units that entered in the range; their events of any kind.
        let entry = scan_sql(
            &mut b,
            &scope,
            &Scan {
                select: vec![("u".to_owned(), key.clone())],
                events: &step_names[0],
                events_pointer: "/steps/0/event".to_owned(),
                filters: step_filters(query, 0, &query.filters),
                from: Some(input.from),
                to: input.to,
                extra: extra.clone(),
                joins: Vec::new(),
            },
        )?;
        ctes.push(format!("entry AS (SELECT u FROM ({entry}) GROUP BY u)"));
        let mut extra = extra;
        extra.push(format!("{key} IN (SELECT u FROM entry)"));
        scan_sql_all_events(
            &mut b,
            &scope,
            &Scan {
                select,
                events: &[],
                events_pointer: String::new(),
                filters: filters_at(&query.filters, "/filters"),
                from: Some(input.from),
                to: upper,
                extra,
                joins,
            },
        )?
    } else {
        let mut union: Vec<String> = Vec::new();
        for name in step_names.iter().flatten() {
            if !union.contains(name) {
                union.push(name.clone());
            }
        }
        scan_sql(
            &mut b,
            &scope,
            &Scan {
                select,
                events: &union,
                events_pointer: "/steps/0/event".to_owned(),
                filters: filters_at(&query.filters, "/filters"),
                from: Some(input.from),
                to: upper,
                extra,
                joins,
            },
        )?
    };
    ctes.push(format!("scan AS ({scan})"));
    let cond_list = (1..=n)
        .map(|i| format!("c{i}"))
        .collect::<Vec<_>>()
        .join(", ");
    // The per-unit level (the deepest step reached) for the drop-off list, from the same CTEs.
    let level_select: String;
    let sql = if query.order == FunnelOrder::AnyOrder {
        let arrays = (2..=n)
            .map(|i| format!("groupArrayIf(ts, c{i}) AS a{i}"))
            .collect::<Vec<_>>()
            .join(", ");
        ctes.push(format!(
            "per_unit AS (SELECT u, minIf(ts, c1) AS t0, argMinIf(sa, (ts, id), c1) AS seg, \
             countIf(c1) AS n1, {arrays} FROM scan GROUP BY u HAVING n1 > 0)"
        ));
        let reached = |i: usize| {
            format!(
                "arrayExists(t -> t >= t0 AND t < t0 + toIntervalMillisecond({window_ms}), a{i})"
            )
        };
        let mut levels: Vec<String> = (2..=n)
            .map(|i| format!("NOT {}, {}", reached(i), i - 1))
            .collect();
        levels.push(n.to_string());
        level_select = format!(
            "SELECT u, toUInt8(multiIf({})) AS level FROM per_unit",
            levels.join(", ")
        );
        format!(
            "WITH {} SELECT seg AS sa, toUInt8(multiIf({})) AS level, toUInt64(count()) AS units \
             FROM per_unit GROUP BY sa, level ORDER BY sa, level",
            ctes.join(", "),
            levels.join(", ")
        )
    } else {
        let mode = if query.order == FunnelOrder::Strict {
            ", 'strict_order'"
        } else {
            ""
        };
        // windowFunnel includes the instant `window` after the entry; the window here is
        // half-open.
        let funnel = format!(
            "windowFunnel({}{mode})(toUInt64(toUnixTimestamp64Milli(ts)), {cond_list})",
            window_ms - 1
        );
        level_select = format!("SELECT u, toUInt8({funnel}) AS level FROM scan GROUP BY u");
        format!(
            "WITH {} SELECT seg AS sa, level, toUInt64(count()) AS units FROM (SELECT u, \
             toUInt8({funnel}) AS level, argMinIf(sa, (ts, id), c1) AS seg FROM scan GROUP BY u) \
             WHERE level >= 1 GROUP BY seg, level ORDER BY sa, level",
            ctes.join(", "),
        )
    };
    let compiled_dropoff = dropoff.map(|(step, limit)| {
        let with = ctes.join(", ");
        let at_step = format!("SELECT u FROM ({level_select}) WHERE level = {step}");
        // Ids of people and visitors are personal data: only with `analytics.pii`. Accounts
        // carry none (plan D15).
        let may_list = query.unit == FunnelUnit::Account || pii;
        let namespace = (may_list && query.unit == FunnelUnit::User)
            .then(|| b.param(SqlValue::String(input.namespace.to_owned())));
        let units = may_list.then(|| match &namespace {
            Some(ns) => format!(
                "WITH {with} SELECT d.u AS u, p.puid AS user_id FROM (\
                     {at_step} ORDER BY u LIMIT {limit}) AS d \
                     LEFT JOIN (SELECT toString(person_id) AS pk, user_id AS puid FROM {}.persons \
                     FINAL WHERE namespace = {ns} AND is_deleted = 0) AS p ON p.pk = d.u \
                     ORDER BY d.u",
                input.dbs.analytics
            ),
            None => format!(
                "WITH {with} SELECT u, '' AS user_id FROM ({at_step}) ORDER BY u LIMIT {limit}"
            ),
        });
        let total = format!("WITH {with} SELECT toUInt64(count()) AS n FROM ({at_step})");
        (step, units, total)
    });
    let params = b.params().to_vec();
    let dropoff = compiled_dropoff.map(|(step, units, total)| CompiledDropoff {
        step,
        units: units.map(|sql| Compiled {
            sql,
            params: params.clone(),
        }),
        total: Compiled {
            sql: total,
            params: params.clone(),
        },
    });
    Ok(CompiledFunnel {
        compiled: b.finish_with(sql),
        shape: FunnelShape {
            steps: n,
            breakdown: query.breakdown.is_some(),
        },
        dropoff,
    })
}

/// The request filters and the filters of step `i`, with their pointers.
fn step_filters<'a>(
    query: &'a FunnelQuery,
    i: usize,
    request: &'a [wrapt_analytics_api::Filter],
) -> Vec<FilterAt<'a>> {
    let mut out = filters_at(request, "/filters");
    out.extend(filters_at(
        &query.steps[i].filters,
        &format!("/steps/{i}/filters"),
    ));
    out
}

#[allow(clippy::cast_precision_loss)]
fn share(count: u64, of: u64) -> Option<f64> {
    (of > 0).then(|| count as f64 / of as f64)
}

/// Shapes rows into one [`FunnelResult`] per breakdown value (one without a breakdown, zeros
/// when nobody entered). Step 1 has no conversion from a previous step; the others divide by
/// the step before and by step 1. Breakdown values come biggest entry first, then by value.
#[must_use]
pub fn shape_funnel(shape: &FunnelShape, rows: &[FunnelRow]) -> Vec<FunnelResult> {
    let mut by_segment: BTreeMap<&str, Vec<u64>> = BTreeMap::new();
    for row in rows {
        let counts = by_segment
            .entry(row.sa.as_str())
            .or_insert_with(|| vec![0; shape.steps]);
        for count in counts.iter_mut().take(usize::from(row.level)) {
            *count += row.units;
        }
    }
    if !shape.breakdown && by_segment.is_empty() {
        by_segment.insert("", vec![0; shape.steps]);
    }
    let mut segments: Vec<(&str, Vec<u64>)> = by_segment.into_iter().collect();
    segments.sort_by(|a, b| b.1[0].cmp(&a.1[0]).then_with(|| a.0.cmp(b.0)));
    segments
        .into_iter()
        .map(|(segment, counts)| FunnelResult {
            segment: shape.breakdown.then(|| segment.to_owned()),
            steps: counts
                .iter()
                .enumerate()
                .map(|(i, count)| FunnelStepResult {
                    step: u32::try_from(i + 1).unwrap_or(u32::MAX),
                    count: *count,
                    from_previous: if i == 0 {
                        None
                    } else {
                        share(*count, counts[i - 1])
                    },
                    from_first: share(*count, counts[0]),
                })
                .collect(),
        })
        .collect()
}
