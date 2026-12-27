//! A naive reference evaluator (plan DT4 D18): plain Rust loops over the fixture rows that
//! implement D7 (metric semantics), D8 (units), D10 (default exclusions) and D11 (dedupe). It is
//! written without looking at the SQL: it shares only the contract types and the calendar helper
//! with the compiler.

#![allow(
    dead_code,
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::too_many_arguments,
    clippy::needless_pass_by_value
)]

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;
use uuid::Uuid;
use wrapt_analytics::compile::metric::bucket_start;
use wrapt_analytics_api::{
    EventSelector, Filter, FilterOp, Grain, Measure, MeasureKind, MetricSpec, MetricType,
    MetricUnit, Outcome,
};

use crate::fixture::{Account, Ev, Fixture, Person};

/// One row of the compiler's result.
#[derive(Debug, Clone, PartialEq)]
pub struct RefRow {
    pub bucket: u32,
    pub sa: String,
    pub sb: String,
    pub numerator: f64,
    pub denominator: f64,
    pub units: u64,
    pub cookieless_units: u64,
}

pub struct RefQuery<'a> {
    pub spec: &'a MetricSpec,
    pub segments: &'a [String],
    pub filters: &'a [Filter],
    pub tz: &'a str,
    pub grain: Grain,
    pub from_ms: i64,
    pub to_ms: i64,
}

// ---------------------------------------------------------------------------------------------
// Field values.

#[derive(Debug, Clone, PartialEq)]
enum V {
    Missing,
    Text(String),
    Num(f64),
    Bool(bool),
}

struct World<'a> {
    fx: &'a Fixture,
    overrides: BTreeMap<Uuid, Uuid>,
}

impl<'a> World<'a> {
    fn new(fx: &'a Fixture) -> Self {
        Self {
            fx,
            overrides: fx.overrides.iter().copied().collect(),
        }
    }

    fn resolve(&self, person: Uuid) -> Uuid {
        self.overrides.get(&person).copied().unwrap_or(person)
    }

    fn account(&self, ev: &Ev) -> Option<&Account> {
        self.fx
            .accounts
            .iter()
            .find(|a| a.namespace == ev.namespace && a.id == ev.account_id)
    }

    fn person(&self, ev: &Ev) -> Option<&Person> {
        let id = self.resolve(ev.person_id);
        self.fx
            .persons
            .iter()
            .find(|p| p.namespace == ev.namespace && p.id == id && !p.deleted)
    }

    fn company_link(&self, ev: &Ev) -> Option<&crate::fixture::CompanyLink> {
        self.fx
            .company_links
            .iter()
            .find(|l| l.property_id == ev.property_id && l.account_id == ev.account_id)
    }

    fn field(&self, ev: &Ev, name: &str) -> V {
        let text = |s: &str| {
            if s.is_empty() {
                V::Missing
            } else {
                V::Text(s.to_owned())
            }
        };
        match name {
            "country" => text(&ev.country),
            "device_type" => text(&ev.device_type),
            "path" => text(&ev.path),
            "event" => text(&ev.event),
            "namespace" => text(&ev.namespace),
            "is_internal" => V::Bool(ev.is_internal),
            "is_bot" => V::Bool(ev.is_bot),
            "properties.source" => ev
                .prop_source
                .as_deref()
                .map_or(V::Missing, |s| V::Text(s.into())),
            "properties.amount" => ev.amount.map_or(V::Missing, V::Num),
            "account.plan" | "account.properties.plan" => self
                .account(ev)
                .map_or(V::Missing, |a| V::Text(a.plan.clone())),
            "account.name" => self
                .account(ev)
                .map_or(V::Missing, |a| V::Text(a.name.clone())),
            "person.first_touch_channel" => self
                .person(ev)
                .map_or(V::Missing, |p| V::Text(p.first_touch_channel.clone())),
            "person.email_domain" => self
                .person(ev)
                .map_or(V::Missing, |p| V::Text(p.email_domain.clone())),
            "company.industry" => self.company_link(ev).map_or(V::Missing, |l| {
                self.fx
                    .companies
                    .iter()
                    .find(|c| c.id == l.company_id)
                    .map_or(V::Missing, |c| V::Text(c.industry.clone()))
            }),
            "company.key" => self
                .company_link(ev)
                .map_or(V::Missing, |l| V::Text(l.company_key.clone())),
            other => panic!("the reference does not know the field {other}"),
        }
    }

    fn matches(&self, ev: &Ev, f: &Filter) -> bool {
        let value = self.field(ev, &f.field);
        let operand = f.value.as_ref();
        let positive = |op: FilterOp| -> bool {
            match op {
                FilterOp::IsSet | FilterOp::IsNotSet => value != V::Missing,
                FilterOp::Eq | FilterOp::Neq => match (&value, operand) {
                    (V::Text(t), Some(Value::String(s))) => t == s,
                    (V::Num(n), Some(Value::Number(m))) => (*n - m.as_f64().unwrap()).abs() < 1e-12,
                    (V::Bool(b), Some(Value::Bool(c))) => b == c,
                    _ => false,
                },
                FilterOp::In | FilterOp::NotIn => {
                    let Some(Value::Array(list)) = operand else {
                        return false;
                    };
                    list.iter().any(|item| match (&value, item) {
                        (V::Text(t), Value::String(s)) => t == s,
                        (V::Num(n), Value::Number(m)) => (*n - m.as_f64().unwrap()).abs() < 1e-12,
                        _ => false,
                    })
                }
                FilterOp::Gt | FilterOp::Gte | FilterOp::Lt | FilterOp::Lte => {
                    let (V::Num(n), Some(Value::Number(m))) = (&value, operand) else {
                        return false;
                    };
                    let m = m.as_f64().unwrap();
                    match op {
                        FilterOp::Gt => *n > m,
                        FilterOp::Gte => *n >= m,
                        FilterOp::Lt => *n < m,
                        _ => *n <= m,
                    }
                }
                FilterOp::StartsWith => {
                    let (V::Text(t), Some(Value::String(s))) = (&value, operand) else {
                        return false;
                    };
                    t.starts_with(s.as_str())
                }
                FilterOp::Contains | FilterOp::NotContains => {
                    let (V::Text(t), Some(Value::String(s))) = (&value, operand) else {
                        return false;
                    };
                    t.to_lowercase().contains(&s.to_lowercase())
                }
            }
        };
        let negative = matches!(
            f.op,
            FilterOp::Neq | FilterOp::NotIn | FilterOp::NotContains | FilterOp::IsNotSet
        );
        positive(f.op) != negative
    }

    fn segment(&self, ev: &Ev, name: &str) -> String {
        match self.field(ev, name) {
            V::Text(t) if !t.is_empty() => t,
            V::Num(n) => n.to_string(),
            V::Bool(b) => u8::from(b).to_string(),
            _ => "(none)".to_owned(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Units.

fn unit_key(world: &World<'_>, ev: &Ev, unit: MetricUnit) -> Option<String> {
    match unit {
        MetricUnit::Account => (!ev.account_id.is_empty()).then(|| ev.account_id.clone()),
        MetricUnit::Company => world.company_link(ev).map(|l| l.company_id.to_string()),
        MetricUnit::User => Some(world.resolve(ev.person_id).to_string()),
        MetricUnit::Session => (!ev.session_id.is_empty()).then(|| ev.session_id.clone()),
        MetricUnit::Visitor => Some(if ev.anonymous_id.is_empty() {
            if ev.cookieless {
                format!("h:{}:{}", ev.visitor_hash, ev.person_id)
            } else {
                format!("p:{}", ev.person_id)
            }
        } else {
            format!("a:{}", ev.anonymous_id)
        }),
    }
}

/// D10: the events a metric of `namespace` may read at all.
fn eligible(fx: &Fixture, ev: &Ev, namespace: &str, person_level: bool) -> bool {
    use crate::fixture::Consent;
    ev.namespace == namespace
        && fx.property_ids(namespace).contains(&ev.property_id)
        && !ev.is_bot
        && !ev.is_internal
        && ev.environment == "production"
        && ev.consent != Consent::Denied
        && !(person_level && ev.consent == Consent::Exempt)
}

fn names(selector: &EventSelector) -> Vec<String> {
    selector.names().iter().map(|s| (*s).to_owned()).collect()
}

/// D11: the first row of each `uuid`.
fn first_of_each_uuid<'a>(events: impl Iterator<Item = &'a Ev>) -> Vec<&'a Ev> {
    let mut seen = BTreeSet::new();
    events.filter(|e| seen.insert(e.uuid)).collect()
}

struct Scan<'a> {
    names: Vec<String>,
    filters: Vec<&'a Filter>,
    /// The sum/mean property (`amount` only): events without it do not count.
    needs_amount: bool,
    /// Cohort metrics are person-level by use (D10): `exempt` is out whatever the unit.
    person_level: bool,
    lower: Option<i64>,
    upper: i64,
}

fn scan<'a>(
    world: &World<'a>,
    namespace: &str,
    unit: MetricUnit,
    spec_scan: &Scan<'_>,
) -> Vec<&'a Ev> {
    let person_level = spec_scan.person_level || unit == MetricUnit::User;
    let rows = world.fx.events.iter().filter(|ev| {
        spec_scan.names.contains(&ev.event)
            && spec_scan.lower.is_none_or(|l| ev.ts >= l)
            && ev.ts < spec_scan.upper
            && eligible(world.fx, ev, namespace, person_level)
            && unit_key(world, ev, unit).is_some()
            && (!spec_scan.needs_amount || ev.amount.is_some())
            && spec_scan.filters.iter().all(|f| world.matches(ev, f))
    });
    first_of_each_uuid(rows)
}

fn bucket(ts_ms: i64, q: &RefQuery<'_>) -> u32 {
    let ts = wrapt_core::Timestamp::from(jiff::Timestamp::from_millisecond(ts_ms).unwrap());
    let start = bucket_start(ts, q.grain, q.tz).unwrap();
    u32::try_from(start.as_jiff().as_second()).unwrap()
}

fn property_is_amount(property: Option<&String>) -> bool {
    match property.map(String::as_str) {
        None => false,
        Some("properties.amount") => true,
        Some(other) => panic!("the reference only knows properties.amount, not {other}"),
    }
}

// ---------------------------------------------------------------------------------------------
// The evaluator.

/// The series rows of `q`, sorted by `(bucket, sa, sb)`.
pub fn metric_rows(fx: &Fixture, q: &RefQuery<'_>) -> Vec<RefRow> {
    let world = World::new(fx);
    let mut rows = match q.spec.metric_type {
        MetricType::Conversion | MetricType::Retention => cohort_rows(&world, q),
        _ => event_rows(&world, q),
    };
    rows.sort_by(|a, b| (a.bucket, &a.sa, &a.sb).cmp(&(b.bucket, &b.sa, &b.sb)));
    rows
}

/// One event of a measure after the scan, with everything the aggregation needs.
struct Hit {
    k: usize,
    bucket: u32,
    seg: (String, String),
    unit: String,
    value: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Stat {
    Count,
    Unique,
    Sum,
}

struct MeasureDef<'a> {
    stat: Stat,
    names: Vec<String>,
    filters: Vec<&'a Filter>,
    amount: bool,
}

fn measure_def<'a>(
    kind: MeasureKind,
    event: &EventSelector,
    filters: &'a [Filter],
    property: Option<&String>,
) -> MeasureDef<'a> {
    MeasureDef {
        stat: match kind {
            MeasureKind::Count => Stat::Count,
            MeasureKind::Unique => Stat::Unique,
            MeasureKind::Sum | MeasureKind::Mean => Stat::Sum,
        },
        names: names(event),
        filters: filters.iter().collect(),
        amount: property_is_amount(property),
    }
}

fn from_measure<'a>(m: &'a Measure) -> MeasureDef<'a> {
    measure_def(m.kind, &m.event, &m.filters, m.property.as_ref())
}

fn event_rows(world: &World<'_>, q: &RefQuery<'_>) -> Vec<RefRow> {
    let spec = q.spec;
    let unit = spec.unit;
    let event = spec.event.as_ref();
    let measures: Vec<MeasureDef<'_>> = match spec.metric_type {
        MetricType::Count => vec![measure_def(MeasureKind::Count, event.unwrap(), &[], None)],
        MetricType::Unique => vec![measure_def(MeasureKind::Unique, event.unwrap(), &[], None)],
        MetricType::Sum | MetricType::Mean => vec![measure_def(
            MeasureKind::Sum,
            event.unwrap(),
            &[],
            spec.property.as_ref(),
        )],
        MetricType::Ratio => vec![
            from_measure(spec.numerator.as_ref().unwrap()),
            from_measure(spec.denominator.as_ref().unwrap()),
        ],
        other => panic!("{other:?}"),
    };
    let common: Vec<&Filter> = spec.filters.iter().chain(q.filters).collect();
    let mut hits = Vec::new();
    for (k, m) in measures.iter().enumerate() {
        let mut filters = common.clone();
        filters.extend(m.filters.iter().copied());
        let events = scan(
            world,
            &spec.namespace,
            unit,
            &Scan {
                names: m.names.clone(),
                filters,
                needs_amount: m.amount,
                person_level: false,
                lower: Some(q.from_ms),
                upper: q.to_ms,
            },
        );
        for ev in events {
            hits.push(Hit {
                k,
                bucket: bucket(ev.ts, q),
                seg: (
                    q.segments
                        .first()
                        .map_or(String::new(), |s| world.segment(ev, s)),
                    q.segments
                        .get(1)
                        .map_or(String::new(), |s| world.segment(ev, s)),
                ),
                unit: unit_key(world, ev, unit).unwrap(),
                value: if m.amount { ev.amount.unwrap() } else { 0.0 },
            });
        }
    }
    // Top 20 combinations by event count, the rest folded into `other` before aggregating.
    let folded = fold(
        hits.iter().map(|h| h.seg.clone()).collect(),
        q.segments.len(),
    );
    for (h, seg) in hits.iter_mut().zip(folded) {
        h.seg = seg;
    }
    let mut groups: BTreeMap<(u32, String, String), Vec<&Hit>> = BTreeMap::new();
    for h in &hits {
        groups
            .entry((h.bucket, h.seg.0.clone(), h.seg.1.clone()))
            .or_default()
            .push(h);
    }
    groups
        .into_iter()
        .map(|((bucket, sa, sb), hs)| {
            let units: BTreeSet<&String> = hs.iter().map(|h| &h.unit).collect();
            let cl = units.iter().filter(|u| u.starts_with("h:")).count();
            let measure_value = |k: usize| -> f64 {
                let of_k: Vec<&&Hit> = hs.iter().filter(|h| h.k == k).collect();
                match measures[k].stat {
                    Stat::Count => of_k.len() as f64,
                    Stat::Sum => of_k.iter().map(|h| h.value).sum(),
                    Stat::Unique => {
                        of_k.iter().map(|h| &h.unit).collect::<BTreeSet<_>>().len() as f64
                    }
                }
            };
            let (numerator, denominator) = match spec.metric_type {
                MetricType::Count | MetricType::Sum | MetricType::Unique => (measure_value(0), 0.0),
                MetricType::Mean => (measure_value(0), units.len() as f64),
                MetricType::Ratio => (measure_value(0), measure_value(1)),
                other => panic!("{other:?}"),
            };
            RefRow {
                bucket,
                sa,
                sb,
                numerator,
                denominator,
                units: units.len() as u64,
                cookieless_units: if unit == MetricUnit::Visitor {
                    cl as u64
                } else {
                    0
                },
            }
        })
        .collect()
}

/// Keeps the 20 most frequent segment combinations (ties by the values), folds the others.
fn fold(segs: Vec<(String, String)>, depth: usize) -> Vec<(String, String)> {
    if depth == 0 {
        return segs;
    }
    let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for s in &segs {
        *counts.entry(s.clone()).or_default() += 1;
    }
    let mut ranked: Vec<_> = counts.into_iter().collect();
    ranked.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    let top: BTreeSet<(String, String)> = ranked.into_iter().take(20).map(|(s, _)| s).collect();
    segs.into_iter()
        .map(|s| {
            if top.contains(&s) {
                s
            } else {
                (
                    "other".to_owned(),
                    if depth > 1 {
                        "other".to_owned()
                    } else {
                        String::new()
                    },
                )
            }
        })
        .collect()
}

fn cohort_rows(world: &World<'_>, q: &RefQuery<'_>) -> Vec<RefRow> {
    let spec = q.spec;
    let unit = spec.unit;
    let anchor = &spec.population.as_ref().unwrap().anchor;
    let Some(Outcome::Event(outcome)) = spec.outcome.as_ref() else {
        panic!("an event outcome");
    };
    let window = spec.window.as_ref().unwrap();
    let offset = window
        .offset
        .map_or(0, |d| i64::try_from(d.as_minutes()).unwrap() * 60_000);
    let length = i64::try_from(window.length.as_minutes()).unwrap() * 60_000;
    let common: Vec<&Filter> = spec.filters.iter().chain(q.filters).collect();
    let mut anchor_filters = common.clone();
    anchor_filters.extend(anchor.filters.iter());
    let mut outcome_filters = common;
    outcome_filters.extend(outcome.filters.iter());
    let anchors = scan(
        world,
        &spec.namespace,
        unit,
        &Scan {
            names: names(&anchor.event),
            filters: anchor_filters,
            needs_amount: false,
            person_level: true,
            lower: None,
            upper: q.to_ms,
        },
    );
    let outcomes = scan(
        world,
        &spec.namespace,
        unit,
        &Scan {
            names: names(&outcome.event),
            filters: outcome_filters,
            needs_amount: false,
            person_level: true,
            lower: Some(q.from_ms),
            upper: q.to_ms + offset + length,
        },
    );
    // Each unit's first anchor (ties by uuid) and its outcomes.
    let mut first: BTreeMap<String, &Ev> = BTreeMap::new();
    for ev in anchors {
        let key = unit_key(world, ev, unit).unwrap();
        let replace = first
            .get(&key)
            .is_none_or(|cur| (ev.ts, ev.uuid) < (cur.ts, cur.uuid));
        if replace {
            first.insert(key, ev);
        }
    }
    let mut outs: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for ev in outcomes {
        outs.entry(unit_key(world, ev, unit).unwrap())
            .or_default()
            .push(ev.ts);
    }
    let cohort: Vec<(String, &Ev)> = first
        .into_iter()
        .filter(|(_, ev)| ev.ts >= q.from_ms && ev.ts < q.to_ms)
        .collect();
    let segs: Vec<(String, String)> = cohort
        .iter()
        .map(|(_, ev)| {
            (
                q.segments
                    .first()
                    .map_or(String::new(), |s| world.segment(ev, s)),
                q.segments
                    .get(1)
                    .map_or(String::new(), |s| world.segment(ev, s)),
            )
        })
        .collect();
    let segs = fold(segs, q.segments.len());
    let mut groups: BTreeMap<(u32, String, String), (u64, u64, u64)> = BTreeMap::new();
    for ((key, ev), seg) in cohort.iter().zip(segs) {
        let converted = outs.get(key).is_some_and(|list| {
            list.iter()
                .any(|t| *t >= ev.ts + offset && *t < ev.ts + offset + length)
        });
        let entry = groups.entry((bucket(ev.ts, q), seg.0, seg.1)).or_default();
        entry.0 += 1;
        entry.1 += u64::from(converted);
        entry.2 += u64::from(unit == MetricUnit::Visitor && key.starts_with("h:"));
    }
    groups
        .into_iter()
        .map(|((bucket, sa, sb), (units, converted, cl))| RefRow {
            bucket,
            sa,
            sb,
            numerator: converted as f64,
            denominator: units as f64,
            units,
            cookieless_units: cl,
        })
        .collect()
}

// ---------------------------------------------------------------------------------------------
// The explorer: trend and breakdown (plan DT4 D10, D11, D12). No dedupe: every stored row counts;
// the aggregate consent rule (`denied` out; `exempt` out only for person-level units).

use wrapt_analytics_api::{
    BreakdownQuery, FunnelOrder, FunnelQuery, FunnelUnit, RetentionMode, RetentionPeriod,
    RetentionUnit, SeriesDef, TrendGrain, TrendQuery,
};

/// What the explorer reads beyond the defaults.
#[derive(Debug, Clone, Default)]
pub struct Explorer<'a> {
    pub include_internal: bool,
    pub environment: Option<&'a str>,
}

/// D10 for the explorer: bots, `denied` and (for person-level reads) `exempt` consent are out.
#[allow(clippy::too_many_arguments)]
fn explorer_events<'a>(
    world: &World<'a>,
    namespace: &str,
    person_level: bool,
    opts: &Explorer<'_>,
    names: &[String],
    filters: &[&Filter],
    lower: Option<i64>,
    upper: i64,
    dedupe: bool,
) -> Vec<&'a Ev> {
    use crate::fixture::Consent;
    let environment = opts.environment.unwrap_or("production");
    let rows = world.fx.events.iter().filter(|ev| {
        ev.namespace == namespace
            && world.fx.property_ids(namespace).contains(&ev.property_id)
            && (names.is_empty() || names.contains(&ev.event))
            && lower.is_none_or(|l| ev.ts >= l)
            && ev.ts < upper
            && !ev.is_bot
            && (opts.include_internal || !ev.is_internal)
            && ev.environment == environment
            && ev.consent != Consent::Denied
            && !(person_level && ev.consent == Consent::Exempt)
            && filters.iter().all(|f| world.matches(ev, f))
    });
    if dedupe {
        first_of_each_uuid(rows)
    } else {
        rows.collect()
    }
}

/// One row of a trend, as the compiler returns it.
#[derive(Debug, Clone, PartialEq)]
pub struct TrendRefRow {
    pub k: u8,
    pub bucket: u32,
    pub sa: String,
    pub sb: String,
    pub numerator: f64,
    pub denominator: f64,
    pub units: u64,
}

pub struct TrendRef<'a> {
    pub query: &'a TrendQuery,
    pub namespace: &'a str,
    pub tz: &'a str,
    pub from_ms: i64,
    pub to_ms: i64,
}

fn trend_bucket(ts_ms: i64, grain: TrendGrain, tz: &str) -> u32 {
    let ts = wrapt_core::Timestamp::from(jiff::Timestamp::from_millisecond(ts_ms).unwrap());
    let start = match grain {
        TrendGrain::Hour => {
            let z = ts.as_jiff().to_zoned(jiff::tz::TimeZone::get(tz).unwrap());
            let into = i64::from(z.minute()) * 60 + i64::from(z.second());
            ts.as_jiff().as_second() - into
        }
        TrendGrain::Day => bucket_start(ts, Grain::Day, tz)
            .unwrap()
            .as_jiff()
            .as_second(),
        TrendGrain::Week => bucket_start(ts, Grain::Week, tz)
            .unwrap()
            .as_jiff()
            .as_second(),
        TrendGrain::Month => bucket_start(ts, Grain::Month, tz)
            .unwrap()
            .as_jiff()
            .as_second(),
    };
    u32::try_from(start).unwrap()
}

fn amount_of(property: Option<&String>) -> bool {
    property_is_amount(property)
}

fn seg_pair(world: &World<'_>, ev: &Ev, fields: &[String]) -> (String, String) {
    (
        fields
            .first()
            .map_or(String::new(), |s| world.segment(ev, s)),
        fields
            .get(1)
            .map_or(String::new(), |s| world.segment(ev, s)),
    )
}

struct SeriesHit {
    k: usize,
    bucket: u32,
    seg: (String, String),
    unit: String,
    value: f64,
}

fn explorer_hits(
    world: &World<'_>,
    namespace: &str,
    opts: &Explorer<'_>,
    def: &SeriesDef,
    k: usize,
    common: &[&Filter],
    segments: &[String],
    bucket: &dyn Fn(i64) -> u32,
    range: (Option<i64>, i64),
) -> Vec<SeriesHit> {
    let unit = def.measure.unit;
    let needs_amount = matches!(def.measure.kind, MeasureKind::Sum | MeasureKind::Mean);
    let mut filters: Vec<&Filter> = common.to_vec();
    filters.extend(def.filters.iter());
    let person_level = unit == Some(MetricUnit::User);
    let mut hits = Vec::new();
    for ev in explorer_events(
        world,
        namespace,
        person_level,
        opts,
        &names(&def.event),
        &filters,
        range.0,
        range.1,
        false,
    ) {
        if needs_amount && !amount_of(def.measure.property.as_ref()) {
            panic!("the reference knows properties.amount only");
        }
        if needs_amount && ev.amount.is_none() {
            continue;
        }
        let key = match unit {
            Some(u) => match unit_key(world, ev, u) {
                Some(key) => key,
                None => continue,
            },
            None => String::new(),
        };
        hits.push(SeriesHit {
            k,
            bucket: bucket(ev.ts),
            seg: seg_pair(world, ev, segments),
            unit: key,
            value: if needs_amount {
                ev.amount.unwrap()
            } else {
                0.0
            },
        });
    }
    hits
}

/// The rows of a trend, sorted by `(k, bucket, sa, sb)`.
pub fn trend_rows(fx: &Fixture, q: &TrendRef<'_>) -> Vec<TrendRefRow> {
    let world = World::new(fx);
    let query = q.query;
    let opts = Explorer {
        include_internal: query.include_internal,
        environment: query.environment.as_deref(),
    };
    let common: Vec<&Filter> = query.filters.iter().collect();
    let bucket = |ms: i64| trend_bucket(ms, query.grain, q.tz);
    let mut hits = Vec::new();
    for (k, def) in query.series.iter().enumerate() {
        hits.extend(explorer_hits(
            &world,
            q.namespace,
            &opts,
            def,
            k,
            &common,
            &query.breakdown,
            &bucket,
            (Some(q.from_ms), q.to_ms),
        ));
    }
    let folded = fold(
        hits.iter().map(|h| h.seg.clone()).collect(),
        query.breakdown.len(),
    );
    for (h, seg) in hits.iter_mut().zip(folded) {
        h.seg = seg;
    }
    let mut groups: BTreeMap<(usize, u32, String, String), Vec<&SeriesHit>> = BTreeMap::new();
    for h in &hits {
        groups
            .entry((h.k, h.bucket, h.seg.0.clone(), h.seg.1.clone()))
            .or_default()
            .push(h);
    }
    groups
        .into_iter()
        .map(|((k, bucket, sa, sb), hs)| {
            let def = &query.series[k];
            let units: BTreeSet<&String> = hs.iter().map(|h| &h.unit).collect();
            let total: f64 = hs.iter().map(|h| h.value).sum();
            let has_unit = def.measure.unit.is_some();
            let (numerator, denominator) = match def.measure.kind {
                MeasureKind::Count => (hs.len() as f64, 0.0),
                MeasureKind::Unique => (units.len() as f64, 0.0),
                MeasureKind::Sum => (total, 0.0),
                MeasureKind::Mean => (
                    total,
                    if has_unit {
                        units.len() as f64
                    } else {
                        hs.len() as f64
                    },
                ),
            };
            TrendRefRow {
                k: u8::try_from(k).unwrap(),
                bucket,
                sa,
                sb,
                numerator,
                denominator,
                units: units.len() as u64,
            }
        })
        .collect()
}

/// A row of a breakdown: values, the measure, the units behind it.
#[derive(Debug, Clone, PartialEq)]
pub struct BreakdownRefRow {
    pub sa: String,
    pub sb: String,
    pub value: f64,
    pub units: u64,
}

/// The rows of a breakdown, sorted by value descending, then by the values.
pub fn breakdown_rows(
    fx: &Fixture,
    query: &BreakdownQuery,
    namespace: &str,
    from_ms: i64,
    to_ms: i64,
) -> Vec<BreakdownRefRow> {
    let world = World::new(fx);
    let opts = Explorer {
        include_internal: query.include_internal,
        environment: query.environment.as_deref(),
    };
    let common: Vec<&Filter> = query.filters.iter().collect();
    let hits = explorer_hits(
        &world,
        namespace,
        &opts,
        &query.measure,
        0,
        &common,
        &query.fields,
        &|_| 0,
        (Some(from_ms), to_ms),
    );
    let mut groups: BTreeMap<(String, String), Vec<&SeriesHit>> = BTreeMap::new();
    for h in &hits {
        groups
            .entry((h.seg.0.clone(), h.seg.1.clone()))
            .or_default()
            .push(h);
    }
    let mut rows: Vec<BreakdownRefRow> = groups
        .into_iter()
        .map(|((sa, sb), hs)| {
            let units: BTreeSet<&String> = hs.iter().map(|h| &h.unit).collect();
            let total: f64 = hs.iter().map(|h| h.value).sum();
            let value = match query.measure.measure.kind {
                MeasureKind::Count => hs.len() as f64,
                MeasureKind::Unique => units.len() as f64,
                MeasureKind::Sum => total,
                MeasureKind::Mean => {
                    if query.measure.measure.unit.is_some() {
                        total / units.len() as f64
                    } else {
                        total / hs.len() as f64
                    }
                }
            };
            BreakdownRefRow {
                sa,
                sb,
                value,
                units: units.len() as u64,
            }
        })
        .collect();
    rows.sort_by(|a, b| {
        b.value
            .partial_cmp(&a.value)
            .unwrap()
            .then_with(|| (&a.sa, &a.sb).cmp(&(&b.sa, &b.sb)))
    });
    rows
}

// ---------------------------------------------------------------------------------------------
// Funnels (plan DT4 D8, D10, D11, D12): written from the definitions, not from the SQL.
//
// ordered:   for every entry (a step-1 event inside the range) take the unit's later events in
//            time order and advance whenever one matches the next step inside the window
//            `[entry, entry + window)`; the best entry wins. One row may match several steps and
//            serve them in turn, and rows of one millisecond are taken in step order.
// strict:    ClickHouse's `strict_order`, written as a state machine over ALL of the unit's events:
//            before the first entry nothing counts; after it, an event that matches no step ends
//            the funnel, and so does a step reached without the step before it; a step event
//            outside the window is ignored; the levels reached so far stay.
// any_order: the unit's first entry in the range is t0; step k is reached when steps 2..k all
//            have an event in `[t0, t0 + window)`.

pub struct FunnelRef<'a> {
    pub query: &'a FunnelQuery,
    pub namespace: &'a str,
    pub from_ms: i64,
    pub to_ms: i64,
}

fn funnel_unit(world: &World<'_>, ev: &Ev, unit: FunnelUnit) -> Option<String> {
    unit_key(
        world,
        ev,
        match unit {
            FunnelUnit::User => MetricUnit::User,
            FunnelUnit::Account => MetricUnit::Account,
            FunnelUnit::Visitor => MetricUnit::Visitor,
        },
    )
}

/// The units that reached each step, per breakdown value (`""` without a breakdown): the number
/// of units with level >= k, for k = 1..=N.
pub fn funnel_counts(fx: &Fixture, q: &FunnelRef<'_>) -> BTreeMap<String, Vec<u64>> {
    let world = World::new(fx);
    let query = q.query;
    let n = query.steps.len();
    let window = i64::try_from(query.window.as_minutes()).unwrap() * 60_000;
    let common: Vec<&Filter> = query.filters.iter().collect();
    let strict = query.order == FunnelOrder::Strict;
    let step_names: Vec<Vec<String>> = query.steps.iter().map(|s| names(&s.event)).collect();
    let all_names: Vec<String> = if strict {
        Vec::new()
    } else {
        step_names.iter().flatten().cloned().collect()
    };
    let events = explorer_events(
        &world,
        q.namespace,
        true,
        &Explorer::default(),
        &all_names,
        &common,
        Some(q.from_ms),
        q.to_ms + window,
        true,
    );
    // Per unit: (ts, uuid, matched steps (1-based), event).
    type Row<'a> = (i64, Uuid, Vec<usize>, &'a Ev);
    let mut by_unit: BTreeMap<String, Vec<Row<'_>>> = BTreeMap::new();
    for ev in events {
        let Some(unit) = funnel_unit(&world, ev, query.unit) else {
            continue;
        };
        let matched: Vec<usize> = (0..n)
            .filter(|i| {
                step_names[*i].contains(&ev.event)
                    && query.steps[*i].filters.iter().all(|f| world.matches(ev, f))
                    && (*i != 0 || ev.ts < q.to_ms)
            })
            .map(|i| i + 1)
            .collect();
        by_unit
            .entry(unit)
            .or_default()
            .push((ev.ts, ev.uuid, matched, ev));
    }
    let mut out: BTreeMap<String, Vec<u64>> = BTreeMap::new();
    for rows in by_unit.values_mut() {
        rows.sort_by_key(|(ts, uuid, ..)| (*ts, *uuid));
        let entries: Vec<&Row<'_>> = rows.iter().filter(|r| r.2.contains(&1)).collect();
        let Some(first) = entries.first() else {
            continue;
        };
        let level = match query.order {
            FunnelOrder::Ordered => ordered_level(rows, n, window),
            FunnelOrder::Strict => strict_level(rows, n, window),
            FunnelOrder::AnyOrder => any_order_level(rows, n, window, first.0),
        };
        let segment = query
            .breakdown
            .as_ref()
            .map_or(String::new(), |field| world.segment(first.3, field));
        let counts = out.entry(segment).or_insert_with(|| vec![0; n]);
        for count in counts.iter_mut().take(level) {
            *count += 1;
        }
    }
    if query.breakdown.is_none() {
        out.entry(String::new()).or_insert_with(|| vec![0; n]);
    }
    out
}

fn ordered_level(rows: &[(i64, Uuid, Vec<usize>, &Ev)], n: usize, window: i64) -> usize {
    // (ts, step) entries in order; rows of one millisecond in step order.
    let mut entries: Vec<(i64, usize)> = rows
        .iter()
        .flat_map(|(ts, _, matched, _)| matched.iter().map(move |s| (*ts, *s)))
        .collect();
    entries.sort_unstable();
    let mut best = 0;
    for (i, (t0, step)) in entries.iter().enumerate() {
        if *step != 1 {
            continue;
        }
        let mut level = 1;
        for (ts, s) in &entries[i + 1..] {
            if level == n {
                break;
            }
            if *s == level + 1 && *ts < t0 + window {
                level += 1;
            }
        }
        best = best.max(level);
    }
    best
}

fn strict_level(rows: &[(i64, Uuid, Vec<usize>, &Ev)], n: usize, window: i64) -> usize {
    let mut chain: Vec<Option<i64>> = vec![None; n + 2];
    let mut started = false;
    'events: for (ts, _, matched, _) in rows {
        if matched.is_empty() {
            if started {
                break;
            }
            continue;
        }
        for step in matched {
            if *step == 1 {
                chain[1] = Some(*ts);
                started = true;
            } else if !started {
                continue;
            } else if let Some(start) = chain[step - 1] {
                if *ts < start + window {
                    chain[*step] = Some(start);
                }
            } else {
                break 'events;
            }
        }
    }
    (1..=n).rev().find(|k| chain[*k].is_some()).unwrap_or(0)
}

fn any_order_level(rows: &[(i64, Uuid, Vec<usize>, &Ev)], n: usize, window: i64, t0: i64) -> usize {
    let mut level = 1;
    for step in 2..=n {
        let present = rows
            .iter()
            .any(|(ts, _, matched, _)| matched.contains(&step) && *ts >= t0 && *ts < t0 + window);
        if !present {
            break;
        }
        level = step;
    }
    level
}

// ---------------------------------------------------------------------------------------------
// Retention (plan DT4 D8, D10, D11, D12).
//
// A unit's cohort event is its FIRST cohort event (no lower bound, ties by uuid); the unit is in
// the cohort when that event falls in `[from, to)`, and its cohort period is the calendar period
// (day, Monday week, month in the zone) of that event. A return is a return event at or after
// the cohort event; its offset is the number of calendar periods between the cohort's period and
// its own. Bounded counts a unit at offset k when it has a return in period k; unbounded when it
// has one in period k or any later period before the observation cutoff (`data_through`), however
// many periods the table shows; the table shows columns 0 to `periods`.

pub struct RetentionRef<'a> {
    pub query: &'a wrapt_analytics_api::RetentionQuery,
    /// The resolved return: `None` is any event.
    pub ret_names: Option<Vec<String>>,
    pub ret_filters: Vec<Filter>,
    pub namespace: &'a str,
    pub tz: &'a str,
    pub from_ms: i64,
    pub to_ms: i64,
    /// The observation cutoff of unbounded retention.
    pub data_through_ms: i64,
}

fn epoch_days(date: jiff::civil::Date) -> i64 {
    date.at(0, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .unwrap()
        .timestamp()
        .as_second()
        .div_euclid(86_400)
}

fn period_index(ts_ms: i64, period: RetentionPeriod, tz: &str) -> i64 {
    let zone = jiff::tz::TimeZone::get(tz).unwrap();
    let date = jiff::Timestamp::from_millisecond(ts_ms)
        .unwrap()
        .to_zoned(zone)
        .date();
    match period {
        RetentionPeriod::Day => epoch_days(date),
        RetentionPeriod::Week => {
            let monday = date
                .checked_sub(
                    jiff::Span::new().days(i64::from(date.weekday().to_monday_zero_offset())),
                )
                .unwrap();
            epoch_days(monday) / 7
        }
        RetentionPeriod::Month => i64::from(date.year()) * 12 + i64::from(date.month()),
    }
}

/// `(cohort bucket, segment)` to `(cohort size, units returned at offsets 0..=periods)`.
pub fn retention_counts(
    fx: &Fixture,
    q: &RetentionRef<'_>,
) -> BTreeMap<(u32, String), (u64, Vec<u64>)> {
    let world = World::new(fx);
    let query = q.query;
    let periods = usize::from(query.periods);
    let unit = |ev: &Ev| -> Option<String> {
        match query.unit {
            RetentionUnit::User => unit_key(&world, ev, MetricUnit::User),
            RetentionUnit::Account => unit_key(&world, ev, MetricUnit::Account),
        }
    };
    let opts = Explorer::default();
    let common: Vec<&Filter> = query.filters.iter().collect();
    let mut cohort_filters: Vec<&Filter> = common.clone();
    cohort_filters.extend(query.cohort_filters.iter());
    let cohort_events = explorer_events(
        &world,
        q.namespace,
        true,
        &opts,
        &names(&query.cohort),
        &cohort_filters,
        None,
        q.to_ms,
        true,
    );
    let mut first: BTreeMap<String, &Ev> = BTreeMap::new();
    for ev in cohort_events {
        let Some(key) = unit(ev) else { continue };
        let replace = first
            .get(&key)
            .is_none_or(|cur| (ev.ts, ev.uuid) < (cur.ts, cur.uuid));
        if replace {
            first.insert(key, ev);
        }
    }
    let mut ret_filters: Vec<&Filter> = common;
    ret_filters.extend(q.ret_filters.iter());
    let ret_events = explorer_events(
        &world,
        q.namespace,
        true,
        &opts,
        q.ret_names.as_deref().unwrap_or(&[]),
        &ret_filters,
        Some(q.from_ms),
        match query.mode {
            RetentionMode::Bounded => i64::MAX,
            RetentionMode::Unbounded => q.data_through_ms,
        },
        true,
    );
    let mut returns: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for ev in ret_events {
        if let Some(key) = unit(ev) {
            returns.entry(key).or_default().push(ev.ts);
        }
    }
    let mut out: BTreeMap<(u32, String), (u64, Vec<u64>)> = BTreeMap::new();
    for (key, ev) in first {
        if ev.ts < q.from_ms || ev.ts >= q.to_ms {
            continue;
        }
        let ts = wrapt_core::Timestamp::from(jiff::Timestamp::from_millisecond(ev.ts).unwrap());
        let grain = match query.period {
            RetentionPeriod::Day => Grain::Day,
            RetentionPeriod::Week => Grain::Week,
            RetentionPeriod::Month => Grain::Month,
        };
        let bucket =
            u32::try_from(bucket_start(ts, grain, q.tz).unwrap().as_jiff().as_second()).unwrap();
        let segment = query
            .breakdown
            .as_ref()
            .map_or(String::new(), |field| world.segment(ev, field));
        let cohort_index = period_index(ev.ts, query.period, q.tz);
        let mut offsets = BTreeSet::new();
        for t in returns.get(&key).into_iter().flatten() {
            if *t >= ev.ts {
                let offset = period_index(*t, query.period, q.tz) - cohort_index;
                offsets.insert(usize::try_from(offset).unwrap());
            }
        }
        let entry = out
            .entry((bucket, segment))
            .or_insert_with(|| (0, vec![0; periods + 1]));
        entry.0 += 1;
        let deepest = offsets.iter().next_back().copied();
        for k in 0..=periods {
            let counted = match query.mode {
                RetentionMode::Bounded => offsets.contains(&k),
                RetentionMode::Unbounded => deepest.is_some_and(|d| d >= k),
            };
            if counted {
                entry.1[k] += 1;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Experiments (plan DT4 A8, D13): per-unit values anchored at the exposure, and arm sums.

/// One exposed unit's values (the columns of `compile_unit_values`).
#[derive(Debug, Clone, PartialEq)]
pub struct UvRefRow {
    pub namespace: String,
    pub unit_id: String,
    pub arm: String,
    pub value: f64,
    pub numerator: f64,
    pub denominator: f64,
    pub pre_value: f64,
    pub pre_numerator: f64,
    pub pre_denominator: f64,
}

pub struct UvRef<'a> {
    pub spec: &'a MetricSpec,
    pub experiment_key: &'a str,
    pub phase: u16,
    /// `account`, `user` or `visitor`.
    pub unit_type: &'a str,
    pub offset_minutes: u64,
    pub length_minutes: u64,
    pub require_full_window: bool,
    pub pre_minutes: Option<u64>,
    pub data_through_ms: i64,
}

#[derive(Debug, Default)]
pub struct UvRefOut {
    pub rows: Vec<UvRefRow>,
    pub crossover_units: u64,
    /// `(arm, YYYY-MM-DD)` to new exposures.
    pub exposures_per_day: BTreeMap<(String, String), u64>,
    pub units_without_data: BTreeMap<String, u64>,
}

struct Exposed {
    namespace: String,
    unit_id: String,
    arm: String,
    anchor: i64,
    person: Uuid,
}

fn exposures_of(fx: &Fixture, q: &UvRef<'_>) -> (Vec<Exposed>, u64) {
    use crate::fixture::Consent;
    let mut seen = BTreeSet::new();
    let mut groups: BTreeMap<(String, String), Vec<(&Ev, String)>> = BTreeMap::new();
    for ev in &fx.events {
        if ev.event != "experiment_exposure" || !seen.insert(ev.uuid) {
            continue;
        }
        let Some(raw) = &ev.raw_props else { continue };
        let props: Value = serde_json::from_str(raw).unwrap();
        let text = |k: &str| props[k].as_str().unwrap_or_default().to_owned();
        if text("experiment_key") != q.experiment_key
            || text("phase").parse::<u16>().ok() != Some(q.phase)
            || text("unit_type") != q.unit_type
        {
            continue;
        }
        // The raw table's view drops bots and denied/exempt consent; the query drops staging
        // and internal exposures before any aggregation.
        if ev.is_bot
            || matches!(ev.consent, Consent::Denied | Consent::Exempt)
            || ev.environment != "production"
            || ev.is_internal
        {
            continue;
        }
        groups
            .entry((ev.namespace.clone(), text("unit_id")))
            .or_default()
            .push((ev, text("variation_key")));
    }
    let mut out = Vec::new();
    let mut variation_crossovers = 0;
    for ((namespace, unit_id), list) in groups {
        let variations: BTreeSet<&String> = list.iter().map(|(_, v)| v).collect();
        if variations.len() > 1 {
            variation_crossovers += 1;
            continue;
        }
        let first = list.iter().min_by_key(|(e, _)| (e.ts, e.uuid)).unwrap();
        out.push(Exposed {
            namespace,
            unit_id,
            arm: first.1.clone(),
            anchor: first.0.ts,
            person: first.0.person_id,
        });
    }
    (out, variation_crossovers)
}

struct UvMeasure<'a> {
    stat: Stat,
    names: Vec<String>,
    filters: Vec<&'a Filter>,
    amount: bool,
}

fn uv_measure_of<'a>(spec: &'a MetricSpec, m: &'a Measure) -> UvMeasure<'a> {
    let def = from_measure(m);
    UvMeasure {
        stat: def.stat,
        names: def.names,
        filters: spec.filters.iter().chain(m.filters.iter()).collect(),
        amount: def.amount,
    }
}

fn uv_measures(spec: &MetricSpec) -> Vec<UvMeasure<'_>> {
    let one = |stat: Stat, amount: bool| {
        vec![UvMeasure {
            stat,
            names: names(spec.event.as_ref().unwrap()),
            filters: spec.filters.iter().collect(),
            amount,
        }]
    };
    match spec.metric_type {
        MetricType::Count => one(Stat::Count, false),
        MetricType::Unique => one(Stat::Unique, false),
        MetricType::Sum | MetricType::Mean => one(Stat::Sum, true),
        MetricType::Ratio => vec![
            uv_measure_of(spec, spec.numerator.as_ref().unwrap()),
            uv_measure_of(spec, spec.denominator.as_ref().unwrap()),
        ],
        MetricType::Conversion | MetricType::Retention => {
            let Some(Outcome::Event(outcome)) = spec.outcome.as_ref() else {
                panic!("an event outcome");
            };
            vec![UvMeasure {
                stat: Stat::Unique,
                names: names(&outcome.event),
                filters: spec.filters.iter().chain(outcome.filters.iter()).collect(),
                amount: false,
            }]
        }
        other => panic!("{other:?}"),
    }
}

fn uv_stat(stat: Stat, hits: &[(i64, f64)], lo: i64, hi: i64) -> f64 {
    let inside = hits.iter().filter(|(t, _)| *t >= lo && *t < hi);
    match stat {
        Stat::Count => inside.count() as f64,
        Stat::Unique => f64::from(u8::from(inside.count() > 0)),
        Stat::Sum => inside.map(|(_, v)| v).sum(),
    }
}

/// The values of every exposed unit, by the rules of D7, D10, D11 and D13.
pub fn unit_values(fx: &Fixture, q: &UvRef<'_>) -> UvRefOut {
    let world = World::new(fx);
    let account_unit = q.unit_type == "account";
    let nil = Uuid::nil();
    let (exposed, variation_crossovers) = exposures_of(fx, q);
    let jk = |e: &Exposed| -> String {
        if account_unit {
            e.unit_id.clone()
        } else if e.person == nil {
            format!("nil:{}", e.unit_id)
        } else {
            world.resolve(e.person).to_string()
        }
    };
    // Person crossovers: one resolved person in two arms.
    let mut arms_of: BTreeMap<String, BTreeSet<&str>> = BTreeMap::new();
    if !account_unit {
        for e in &exposed {
            if e.person != nil {
                arms_of.entry(jk(e)).or_default().insert(&e.arm);
            }
        }
    }
    let mut out = UvRefOut {
        crossover_units: variation_crossovers,
        ..UvRefOut::default()
    };
    let namespace = q.spec.namespace.as_str();
    let measures = uv_measures(q.spec);
    // Hits per measure, keyed by the join key.
    let hits: Vec<BTreeMap<String, Vec<(i64, f64)>>> = measures
        .iter()
        .map(|m| {
            let rows = fx.events.iter().filter(|ev| {
                m.names.contains(&ev.event)
                    && ev.ts <= q.data_through_ms
                    && eligible(fx, ev, namespace, true)
                    && (!m.amount || ev.amount.is_some())
                    && m.filters.iter().all(|f| world.matches(ev, f))
                    && if account_unit {
                        !ev.account_id.is_empty()
                    } else {
                        ev.person_id != nil
                    }
            });
            let mut map: BTreeMap<String, Vec<(i64, f64)>> = BTreeMap::new();
            for ev in first_of_each_uuid(rows) {
                let key = if account_unit {
                    ev.account_id.clone()
                } else {
                    world.resolve(ev.person_id).to_string()
                };
                map.entry(key)
                    .or_default()
                    .push((ev.ts, ev.amount.unwrap_or(0.0)));
            }
            map
        })
        .collect();

    let ratio = q.spec.metric_type == MetricType::Ratio;
    let off = i64::try_from(q.offset_minutes).unwrap() * 60_000;
    let len = i64::try_from(q.length_minutes).unwrap() * 60_000;
    for e in &exposed {
        let key = jk(e);
        if arms_of.get(&key).is_some_and(|s| s.len() > 1) {
            out.crossover_units += 1;
            continue;
        }
        let date = jiff::Timestamp::from_millisecond(e.anchor)
            .unwrap()
            .strftime("%Y-%m-%d")
            .to_string();
        *out.exposures_per_day
            .entry((e.arm.clone(), date))
            .or_default() += 1;
        if q.require_full_window && e.anchor + off + len > q.data_through_ms {
            continue;
        }
        let empty = Vec::new();
        let list = |k: usize| hits[k].get(&key).unwrap_or(&empty);
        let lo = e.anchor + off;
        let hi = lo + len;
        let num = uv_stat(measures[0].stat, list(0), lo, hi);
        let den = if ratio {
            uv_stat(measures[1].stat, list(1), lo, hi)
        } else {
            1.0
        };
        let (pre_num, pre_den) = match q.pre_minutes {
            None => (0.0, 0.0),
            Some(p) => {
                let plo = e.anchor - i64::try_from(p).unwrap() * 60_000;
                (
                    uv_stat(measures[0].stat, list(0), plo, e.anchor),
                    if ratio {
                        uv_stat(measures[1].stat, list(1), plo, e.anchor)
                    } else {
                        1.0
                    },
                )
            }
        };
        let n_events = list(0).iter().filter(|(t, _)| *t >= lo && *t < hi).count()
            + if ratio {
                list(1).iter().filter(|(t, _)| *t >= lo && *t < hi).count()
            } else {
                0
            };
        if n_events == 0 {
            *out.units_without_data.entry(e.arm.clone()).or_default() += 1;
        }
        out.rows.push(UvRefRow {
            namespace: e.namespace.clone(),
            unit_id: e.unit_id.clone(),
            arm: e.arm.clone(),
            value: num,
            numerator: num,
            denominator: den,
            pre_value: pre_num,
            pre_numerator: pre_num,
            pre_denominator: pre_den,
        });
    }
    out.rows
        .sort_by(|a, b| (&a.namespace, &a.unit_id).cmp(&(&b.namespace, &b.unit_id)));
    out
}

/// `quantileExact(level)` of the positive values: the element at `floor(level * n)`.
#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss
)]
fn quantile_exact(mut values: Vec<f64>, level: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let index = ((level * values.len() as f64) as usize).min(values.len() - 1);
    Some(values[index])
}

/// The per-arm sums of ADR-0072's snapshot over `rows` (capped `y` first).
pub fn arm_sums(
    rows: &[UvRefRow],
    ratio: bool,
    cuped: bool,
    cap: Option<wrapt_analytics_api::Cap>,
) -> Vec<wrapt_analytics_api::ArmSums> {
    use wrapt_analytics_api::{ArmSums, Cap};
    let cap_value = match cap {
        None => None,
        Some(Cap::Value(v)) => Some(v),
        Some(Cap::Percentile(p)) => quantile_exact(
            rows.iter().map(|r| r.value).filter(|v| *v > 0.0).collect(),
            p / 100.0,
        ),
    };
    let mut arms: BTreeMap<&str, Vec<&UvRefRow>> = BTreeMap::new();
    for r in rows {
        arms.entry(&r.arm).or_default().push(r);
    }
    arms.into_iter()
        .map(|(arm, list)| {
            let y = |r: &UvRefRow| cap_value.map_or(r.value, |c| r.value.min(c));
            let sum = |f: &dyn Fn(&UvRefRow) -> f64| list.iter().map(|r| f(r)).sum::<f64>();
            let mut out = ArmSums::plain(
                arm,
                list.len() as u64,
                sum(&|r| y(r)),
                sum(&|r| y(r) * y(r)),
            );
            if ratio {
                out.sum_num = Some(sum(&|r| y(r)));
                out.sum_den = Some(sum(&|r| r.denominator));
                out.sum_num_sq = Some(sum(&|r| y(r) * y(r)));
                out.sum_den_sq = Some(sum(&|r| r.denominator * r.denominator));
                out.sum_num_den = Some(sum(&|r| y(r) * r.denominator));
            }
            if cuped {
                out.sum_x = Some(sum(&|r| r.pre_value));
                out.sum_x_sq = Some(sum(&|r| r.pre_value * r.pre_value));
                out.sum_xy = Some(sum(&|r| r.pre_value * y(r)));
                if ratio {
                    out.sum_z = Some(sum(&|r| r.pre_denominator));
                    out.sum_z_sq = Some(sum(&|r| r.pre_denominator * r.pre_denominator));
                    out.sum_xz = Some(sum(&|r| r.pre_value * r.pre_denominator));
                    out.sum_yz = Some(sum(&|r| y(r) * r.pre_denominator));
                    out.sum_dx = Some(sum(&|r| r.denominator * r.pre_value));
                    out.sum_dz = Some(sum(&|r| r.denominator * r.pre_denominator));
                }
            }
            out
        })
        .collect()
}
