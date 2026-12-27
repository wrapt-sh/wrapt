//! `source: revenue` metrics against fixture `revenue_api` tables shaped as ADR-0075 section 4
//! (plan DT4 B2, D3, D20): new MRR as a series and per unit, `paid conversion within 45 days`,
//! the earliest-exposed linked-unit attribution of ADR-0075 section 6 and its diagnostics. Each
//! result is checked against a plain-Rust reference computed from the same rows and written from
//! the ADR, not from the SQL. Needs `WRAPT_TEST_CLICKHOUSE_*` (those tests skip without it and
//! fail under `CI`).

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use crate::fixture;
use crate::revenue_fixture;

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics::compile::metric::{
    MetricInput, MetricRow, bucket_start, compile_metric, shape_series,
};
use wrapt_analytics::compile::unit_values::{
    ArmSumsRow, EvaluateInput, MixedArmRow, UnitValueRow, UnitValuesInput, compile_evaluate,
    compile_unit_values, raw_exposure_source, shape_diagnostics, shape_mixed_arm,
};
use wrapt_analytics::compile::{Compiled, Dbs, exec_rows};
use wrapt_analytics_api::{
    ExposureWindow, Grain, MetricSpec, SpecDuration, UnitType, Window, WindowFrom,
};
use wrapt_core::Timestamp;

use fixture::{
    BASE_MS, DAY_MS, Env, Ev, Fixture, Link, NS_TOUCAN, PROP_TOUCAN, Person, exposure_props, pid,
};
use revenue_fixture::{Fact, Summary, fact, summary};

const HOUR: i64 = 3_600_000;
const NIL: Uuid = Uuid::nil();

fn at(day: i64, hour: i64) -> i64 {
    BASE_MS + day * DAY_MS + hour * HOUR
}

fn ts_ms(ms: i64) -> Timestamp {
    Timestamp::from(jiff::Timestamp::from_millisecond(ms).unwrap())
}

fn duration(minutes: u64) -> SpecDuration {
    serde_json::from_value(json!(format!("{minutes}m"))).unwrap()
}

fn window(length_days: u64) -> ExposureWindow {
    ExposureWindow {
        window: Window {
            from: WindowFrom::Exposure,
            offset: None,
            length: duration(length_days * 24 * 60),
        },
        require_full_window: false,
    }
}

fn aref(account: &str) -> String {
    format!("{NS_TOUCAN}:{account}")
}

fn spec(metric_type: &str, extra: Value) -> MetricSpec {
    let mut v = json!({
        "slug": "rev_test", "name": "Revenue test", "source": "revenue", "namespace": NS_TOUCAN,
        "type": metric_type, "unit": "account", "grain": "week",
    });
    let Value::Object(map) = extra else { panic!() };
    for (k, x) in map {
        v[k] = x;
    }
    serde_json::from_value(v).unwrap()
}

fn new_mrr() -> MetricSpec {
    spec(
        "sum",
        json!({"fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                        "filters": [{"field": "kind", "op": "eq", "value": "new"}]}}),
    )
}

fn new_count() -> MetricSpec {
    spec(
        "count",
        json!({"fact": {"view": "facts", "column": "", "time": "event_ts",
                        "filters": [{"field": "kind", "op": "eq", "value": "new"}]}}),
    )
}

fn paid_conversion_45d() -> MetricSpec {
    spec(
        "conversion",
        json!({
            "population": {"anchor": {"event": "workspace_created"}},
            "outcome": {"revenue_fact": "first_paid_at"},
            "window": {"from": "anchor", "length": "45d"},
        }),
    )
}

// ---------------------------------------------------------------------------------------------
// The world: events, exposures, identity and the revenue tables.

struct Gen(u128);

impl Gen {
    fn ev(&mut self, event: &str, ts: i64) -> Ev {
        self.0 += 1;
        Env::bare_event(self.0, NS_TOUCAN, PROP_TOUCAN, event, ts)
    }

    fn exposure(
        &mut self,
        key: &str,
        variation: (&str, u8),
        unit_type: &str,
        unit_id: &str,
        person: Uuid,
        ts: i64,
    ) -> Ev {
        let mut e = self.ev("experiment_exposure", ts);
        if unit_type == "visitor" {
            e.anonymous_id = unit_id.to_owned();
            e.source_web = true;
        }
        e.person_id = person;
        e.raw_props = Some(exposure_props(
            key,
            "0190a5c0-0000-7000-8000-0000000000a3",
            variation,
            (unit_type, unit_id),
            "browser",
        ));
        e
    }

    fn created(&mut self, account: &str, ts: i64) -> Ev {
        let mut e = self.ev("workspace_created", ts);
        e.account_id = account.to_owned();
        e
    }
}

fn person(n: u128, user: &str) -> Person {
    Person {
        namespace: NS_TOUCAN.to_owned(),
        id: pid(n),
        user_id: user.to_owned(),
        first_touch_channel: "search".to_owned(),
        email_domain: "example.test".to_owned(),
        deleted: false,
    }
}

struct Exposure {
    unit_type: &'static str,
    unit_id: &'static str,
    arm: &'static str,
    ts: i64,
}

struct W {
    env: Env,
    dbs: Dbs,
    facts: Vec<Fact>,
    summaries: Vec<Summary>,
    exposures: Vec<Exposure>,
    /// `(unit_type, unit_id, account_id)`.
    links: Vec<(&'static str, &'static str, &'static str)>,
    data_through_ms: i64,
}

/// Account units AB-10 (`ra-*`), user units AB-11 (`rb-*`) and visitor units AB-12 (`rc-*`).
async fn world(name: &str) -> Option<W> {
    let env = Env::new(name).await?;
    let mut g = Gen(300_000);
    let mut fx = Fixture {
        events: Vec::new(),
        persons: Vec::new(),
        accounts: Vec::new(),
        members: Vec::new(),
        links: Vec::new(),
        overrides: Vec::new(),
        company_links: Vec::new(),
        companies: Vec::new(),
        data_through_ms: at(120, 0),
    };
    let mut exposures = Vec::new();
    let mut facts = Vec::new();
    let mut summaries = Vec::new();
    let mut links = Vec::new();

    // ---- AB-10, account units, a 30-day window from exposure on day 10, 09:00.
    for (account, arm, variation) in [
        ("ra-1", "control", ("control", 0)),
        ("ra-2", "treatment", ("treatment", 1)),
        ("ra-3", "control", ("control", 0)),
        ("ra-4", "treatment", ("treatment", 1)),
        ("ra-5", "control", ("control", 0)),
    ] {
        fx.events
            .push(g.exposure("AB-10", variation, "account", account, NIL, at(10, 9)));
        exposures.push(Exposure {
            unit_type: "account",
            unit_id: account,
            arm,
            ts: at(10, 9),
        });
    }
    // ra-1: pays inside the window (day 15).
    facts.push(fact(&aref("ra-1"), at(15, 12), "new", 5000, 5000));
    summaries.push(summary(&aref("ra-1"), at(15, 12), 5000));
    // ra-2: pays after the window (day 45).
    facts.push(fact(&aref("ra-2"), at(45, 12), "new", 7000, 7000));
    summaries.push(summary(&aref("ra-2"), at(45, 12), 7000));
    // ra-3: was paying before the exposure; an expansion inside the window is not a new fact.
    facts.push(fact(&aref("ra-3"), at(5, 12), "new", 3000, 3000));
    facts.push(fact(&aref("ra-3"), at(12, 12), "expansion", 1000, 4000));
    summaries.push(summary(&aref("ra-3"), at(5, 12), 3000));
    // ra-4: pays on day 11 and churns on day 20.
    facts.push(fact(&aref("ra-4"), at(11, 12), "new", 9000, 9000));
    facts.push(fact(&aref("ra-4"), at(20, 12), "churn", -9000, 0));
    summaries.push(summary(&aref("ra-4"), at(11, 12), 9000));
    // ra-5: the last second of the window is in, the window end itself is out: the new fact is
    // exactly 30 days after the exposure.
    facts.push(fact(&aref("ra-5"), at(40, 9), "new", 2000, 2000));
    summaries.push(summary(&aref("ra-5"), at(40, 9), 2000));

    // ---- AB-11, user units. Accounts rb-1 .. rb-7, exposures on day 10.
    type UserUnit = (
        u128,
        &'static str,
        &'static str,
        &'static str,
        (&'static str, u8),
        i64,
    );
    let user_units: [UserUnit; 12] = [
        // (person, user id, account, arm, variation, exposure time)
        (
            201,
            "usr-201",
            "rb-1",
            "control",
            ("control", 0),
            at(10, 10),
        ),
        (202, "usr-202", "rb-1", "control", ("control", 0), at(10, 8)),
        (
            203,
            "usr-203",
            "rb-2",
            "treatment",
            ("treatment", 1),
            at(10, 9),
        ),
        (204, "usr-204", "rb-2", "control", ("control", 0), at(11, 9)),
        (205, "usr-205", "rb-3", "control", ("control", 0), at(10, 9)),
        (
            206,
            "usr-206",
            "rb-4",
            "treatment",
            ("treatment", 1),
            at(10, 9),
        ),
        (208, "usr-208", "rb-6", "control", ("control", 0), at(10, 9)),
        (
            209,
            "usr-209",
            "rb-7",
            "treatment",
            ("treatment", 1),
            at(10, 9),
        ),
        (
            210,
            "usr-210",
            "rb-7",
            "treatment",
            ("treatment", 1),
            at(10, 9),
        ),
        (
            211,
            "usr-211",
            "rb-8",
            "treatment",
            ("treatment", 1),
            at(10, 9),
        ),
        // rb-9: a mixed account that never converts.
        (212, "usr-212", "rb-9", "control", ("control", 0), at(10, 9)),
        (
            213,
            "usr-213",
            "rb-9",
            "treatment",
            ("treatment", 1),
            at(10, 9),
        ),
    ];
    for (n, user, account, arm, variation, ts) in user_units {
        fx.persons.push(person(n, user));
        fx.members
            .push((NS_TOUCAN.to_owned(), account.to_owned(), pid(n)));
        fx.events
            .push(g.exposure("AB-11", variation, "user", user, pid(n), ts));
        exposures.push(Exposure {
            unit_type: "user",
            unit_id: Box::leak(user.to_owned().into_boxed_str()),
            arm: Box::leak(arm.to_owned().into_boxed_str()),
            ts,
        });
        links.push((
            "user",
            &*Box::leak(user.to_owned().into_boxed_str()),
            &*Box::leak(account.to_owned().into_boxed_str()),
        ));
    }
    // usr-207 is a member of rb-5 but never exposed: rb-5's revenue goes to nobody.
    fx.persons.push(person(207, "usr-207"));
    fx.members
        .push((NS_TOUCAN.to_owned(), "rb-5".to_owned(), pid(207)));
    // rb-1: two exposed units in one arm; the earlier one (usr-202) gets the 4000.
    facts.push(fact(&aref("rb-1"), at(14, 12), "new", 4000, 4000));
    summaries.push(summary(&aref("rb-1"), at(14, 12), 4000));
    // rb-2: units in two arms; the earlier (usr-203, treatment) gets the 6000.
    facts.push(fact(&aref("rb-2"), at(12, 12), "new", 6000, 6000));
    summaries.push(summary(&aref("rb-2"), at(12, 12), 6000));
    // rb-3: exposed, never pays.
    // rb-4: pays after the window.
    facts.push(fact(&aref("rb-4"), at(50, 12), "new", 5500, 5500));
    summaries.push(summary(&aref("rb-4"), at(50, 12), 5500));
    // rb-5: pays, its only exposed-eligible member was never exposed.
    facts.push(fact(&aref("rb-5"), at(14, 12), "new", 8000, 8000));
    summaries.push(summary(&aref("rb-5"), at(14, 12), 8000));
    // rb-6: paying before the exposure.
    facts.push(fact(&aref("rb-6"), at(2, 12), "new", 1500, 1500));
    summaries.push(summary(&aref("rb-6"), at(2, 12), 1500));
    // rb-7: two units exposed at the same instant: the smaller unit id (usr-209) gets the 1000.
    facts.push(fact(&aref("rb-7"), at(13, 12), "new", 1000, 1000));
    summaries.push(summary(&aref("rb-7"), at(13, 12), 1000));
    // rb-9: units in two arms, no revenue: a mixed account that never converts (ADR-0075).
    // rb-8: units in one arm, revenue in the window; two facts of the account (new and a second
    // `new`, as a reactivation would be) both go to the same unit.
    facts.push(fact(&aref("rb-8"), at(11, 12), "new", 2500, 2500));
    facts.push(fact(&aref("rb-8"), at(20, 12), "new", 500, 3000));
    summaries.push(summary(&aref("rb-8"), at(11, 12), 2500));

    // ---- AB-12, visitor units: rc-1 has two visitor ids of one person; rc-2 has one visitor.
    for (n, account, ids) in [
        (301_u128, "rc-1", ["anon-301", "anon-301b"]),
        (302, "rc-2", ["anon-302", ""]),
    ] {
        fx.persons.push(person(n, &format!("usr-{n}")));
        fx.members
            .push((NS_TOUCAN.to_owned(), account.to_owned(), pid(n)));
        for id in ids.iter().filter(|i| !i.is_empty()) {
            fx.links.push(Link {
                namespace: NS_TOUCAN.to_owned(),
                anonymous_id: (*id).to_owned(),
                anon_person_id: pid(n + 1000),
                person_id: pid(n),
            });
            links.push(("visitor", *id, account));
        }
    }
    // anon-301b is exposed first (08:00, treatment) and anon-301 later (09:00, control): a mixed
    // account whose revenue goes to anon-301b, in treatment.
    for (id, arm, variation, ts) in [
        ("anon-301b", "treatment", ("treatment", 1), at(10, 8)),
        ("anon-301", "control", ("control", 0), at(10, 9)),
        ("anon-302", "control", ("control", 0), at(10, 9)),
    ] {
        fx.events
            .push(g.exposure("AB-12", variation, "visitor", id, pid(1000), ts));
        exposures.push(Exposure {
            unit_type: "visitor",
            unit_id: id,
            arm,
            ts,
        });
    }
    facts.push(fact(&aref("rc-1"), at(12, 12), "new", 12000, 12000));
    summaries.push(summary(&aref("rc-1"), at(12, 12), 12000));
    facts.push(fact(&aref("rc-2"), at(12, 12), "new", 3500, 3500));
    summaries.push(summary(&aref("rc-2"), at(12, 12), 3500));

    // ---- Workspace creations for the series metrics (accounts wa-*): the anchors.
    for (account, created, paid) in [
        ("wa-1", at(3, 9), Some(at(20, 9))),
        ("wa-2", at(3, 10), Some(at(3 + 60, 9))),
        ("wa-3", at(4, 9), None),
        ("wa-4", at(10, 9), Some(at(10 + 45, 9) - 1000)),
        ("wa-5", at(10, 10), Some(at(10 + 45, 10))),
        ("wa-6", at(17, 9), Some(at(18, 9))),
    ] {
        fx.events.push(g.created(account, created));
        // A second creation event later does not move the anchor.
        fx.events.push(g.created(account, created + 2 * DAY_MS));
        if let Some(paid) = paid {
            facts.push(fact(&aref(account), paid, "new", 1000, 1000));
            summaries.push(summary(&aref(account), paid, 1000));
        }
    }
    // Facts of other kinds and an internal-looking inferred churn, for the series.
    let mut inferred = fact(&aref("wa-1"), at(30, 9), "churn", -1000, 0);
    inferred.inferred = true;
    facts.push(inferred);

    env.load(&fx).await;
    env.load_revenue(&facts, &summaries).await;
    env.insert_events(&[]).await;
    let handle = env.handle.clone();
    let dbs = Dbs::from_handle(&handle).unwrap();
    Some(W {
        env,
        dbs,
        facts,
        summaries,
        exposures,
        links,
        data_through_ms: at(120, 0),
    })
}

// ---------------------------------------------------------------------------------------------
// Running the compilers.

fn source(w: &W, key: &str, unit: UnitType) -> wrapt_analytics_api::ExposureSource {
    raw_exposure_source(&w.dbs, key, 1, unit, ts_ms(w.data_through_ms))
}

fn input<'a>(
    w: &'a W,
    spec: &'a MetricSpec,
    src: &'a wrapt_analytics_api::ExposureSource,
    unit: UnitType,
    win: ExposureWindow,
    pre: Option<SpecDuration>,
) -> UnitValuesInput<'a> {
    UnitValuesInput {
        spec,
        dbs: &w.dbs,
        unit_type: unit,
        exposures: src,
        window: win,
        pre_window: pre,
        data_through: ts_ms(w.data_through_ms),
        property_ids: vec![PROP_TOUCAN],
        property_slugs: BTreeMap::new(),
    }
}

async fn run_uv(w: &W, input: &UnitValuesInput<'_>) -> Vec<UnitValueRow> {
    let c = compile_unit_values(input).unwrap();
    let compiled = Compiled {
        sql: c.sql,
        params: c.params,
    };
    let mut rows: Vec<UnitValueRow> = exec_rows(&w.env.handle, &compiled, &[]).await.unwrap();
    rows.sort_by(|a, b| a.unit_id.cmp(&b.unit_id));
    rows
}

// ---------------------------------------------------------------------------------------------
// The reference: ADR-0075 sections 5 and 6 as plain loops.

#[derive(Clone, Copy)]
enum RefMetric {
    /// Σ `mrr_delta_cents` of facts of `kind` in the window.
    Sum(&'static str),
    /// The number of facts of `kind` in the window.
    Count(&'static str),
    /// 1 if the account's first payment is in the window.
    Conversion,
}

fn ref_value(w: &W, metric: RefMetric, account: &str, lo: i64, hi: i64) -> f64 {
    let acc = aref(account);
    let in_window = |ts: i64| ts >= lo && ts < hi;
    match metric {
        RefMetric::Sum(kind) => w
            .facts
            .iter()
            .filter(|f| f.account_ref == acc && f.kind == kind && in_window(f.ts))
            .map(|f| f.delta as f64)
            .sum(),
        RefMetric::Count(kind) => w
            .facts
            .iter()
            .filter(|f| f.account_ref == acc && f.kind == kind && in_window(f.ts))
            .count() as f64,
        RefMetric::Conversion => f64::from(u8::from(
            w.summaries
                .iter()
                .any(|s| s.account_ref == acc && in_window(s.first_paid_at)),
        )),
    }
}

/// `unit_id -> (arm, value)` of the exposed units of `unit_type`, windows of `days` days.
fn ref_units(
    w: &W,
    unit_type: &str,
    metric: RefMetric,
    days: i64,
) -> BTreeMap<String, (String, f64)> {
    let exposed: Vec<&Exposure> = w
        .exposures
        .iter()
        .filter(|e| e.unit_type == unit_type)
        .collect();
    let mut out: BTreeMap<String, (String, f64)> = exposed
        .iter()
        .map(|e| (e.unit_id.to_owned(), (e.arm.to_owned(), 0.0)))
        .collect();
    if unit_type == "account" {
        for e in &exposed {
            let v = ref_value(w, metric, e.unit_id, e.ts, e.ts + days * DAY_MS);
            out.get_mut(e.unit_id).unwrap().1 = v;
        }
        return out;
    }
    let accounts: BTreeSet<&str> = w
        .links
        .iter()
        .filter(|(t, u, _)| *t == unit_type && exposed.iter().any(|e| e.unit_id == *u))
        .map(|(_, _, a)| *a)
        .collect();
    for account in accounts {
        let mut linked: Vec<&Exposure> = exposed
            .iter()
            .copied()
            .filter(|e| {
                w.links
                    .iter()
                    .any(|(t, u, a)| *t == unit_type && *u == e.unit_id && *a == account)
            })
            .collect();
        linked.sort_by_key(|e| (e.ts, e.unit_id));
        let first = linked[0];
        let v = ref_value(w, metric, account, first.ts, first.ts + days * DAY_MS);
        out.get_mut(first.unit_id).unwrap().1 += v;
    }
    out
}

/// `(mixed accounts, converting accounts)` of the exposed units of `unit_type`: an account
/// converts when the unit its revenue is attributed to has a metric fact in its window.
fn ref_mixed(w: &W, unit_type: &str) -> (u64, u64) {
    let values = ref_units(w, unit_type, RefMetric::Sum("new"), 30);
    let mut by_account: BTreeMap<&str, (BTreeSet<&str>, bool)> = BTreeMap::new();
    for e in w.exposures.iter().filter(|e| e.unit_type == unit_type) {
        for (t, u, a) in &w.links {
            if *t == unit_type && *u == e.unit_id {
                let entry = by_account.entry(*a).or_default();
                entry.0.insert(e.arm);
                entry.1 |= values.get(e.unit_id).is_some_and(|(_, v)| *v != 0.0);
            }
        }
    }
    (
        by_account
            .values()
            .filter(|(arms, converts)| *converts && arms.len() > 1)
            .count() as u64,
        by_account.values().filter(|(_, c)| *c).count() as u64,
    )
}

fn assert_values(rows: &[UnitValueRow], expected: &BTreeMap<String, (String, f64)>) {
    let got: BTreeMap<String, (String, f64)> = rows
        .iter()
        .map(|r| (r.unit_id.clone(), (r.arm.clone(), r.value)))
        .collect();
    assert_eq!(&got, expected);
    for r in rows {
        assert!((r.numerator - r.value).abs() < 1e-9, "{r:?}");
        assert!((r.denominator - 1.0).abs() < 1e-9, "{r:?}");
    }
}

// ---------------------------------------------------------------------------------------------
// Tests: per-unit values.

#[tokio::test]
async fn new_mrr_per_account_unit_counts_new_facts_inside_the_window_only() {
    let Some(w) = world("rev_acct_sum").await else {
        return;
    };
    let src = source(&w, "AB-10", UnitType::Account);
    let m = new_mrr();
    let rows = run_uv(
        &w,
        &input(&w, &m, &src, UnitType::Account, window(30), None),
    )
    .await;
    let expected = ref_units(&w, "account", RefMetric::Sum("new"), 30);
    // Pinned: ra-1 5000, ra-2 after the window, ra-3 paid before, ra-4 9000 (the churn is not
    // new), ra-5 exactly 30 days after the exposure: the window end is out.
    let pinned: BTreeMap<&str, f64> = [
        ("ra-1", 5000.0),
        ("ra-2", 0.0),
        ("ra-3", 0.0),
        ("ra-4", 9000.0),
        ("ra-5", 0.0),
    ]
    .into();
    for (unit, v) in &pinned {
        assert_eq!(expected[*unit].1, *v, "reference {unit}");
    }
    assert_values(&rows, &expected);
}

#[tokio::test]
async fn paid_conversion_within_a_window_per_account_unit() {
    let Some(w) = world("rev_acct_conv").await else {
        return;
    };
    let src = source(&w, "AB-10", UnitType::Account);
    let m = paid_conversion_45d();
    let rows = run_uv(
        &w,
        &input(&w, &m, &src, UnitType::Account, window(45), None),
    )
    .await;
    let expected = ref_units(&w, "account", RefMetric::Conversion, 45);
    // ra-1, ra-2 (day 45 is 35 days after the exposure), ra-4 and ra-5 convert inside 45 days;
    // ra-3 paid before the exposure.
    let converted: Vec<&str> = expected
        .iter()
        .filter(|(_, (_, v))| *v > 0.5)
        .map(|(u, _)| u.as_str())
        .collect();
    assert_eq!(converted, ["ra-1", "ra-2", "ra-4", "ra-5"]);
    assert_values(&rows, &expected);
}

#[tokio::test]
async fn fact_count_and_the_pre_period_of_account_units() {
    let Some(w) = world("rev_acct_count").await else {
        return;
    };
    let src = source(&w, "AB-10", UnitType::Account);
    let m = new_count();
    // A 10-day pre-period: ra-3's new fact on day 5 is 5 days before the exposure.
    let pre = Some(duration(10 * 24 * 60));
    let rows = run_uv(&w, &input(&w, &m, &src, UnitType::Account, window(30), pre)).await;
    assert_values(
        &rows,
        &ref_units(&w, "account", RefMetric::Count("new"), 30),
    );
    let pre_values: BTreeMap<&str, f64> = rows
        .iter()
        .map(|r| (r.unit_id.as_str(), r.pre_value))
        .collect();
    assert_eq!(pre_values["ra-3"], 1.0);
    assert_eq!(pre_values["ra-1"], 0.0);
}

#[tokio::test]
async fn earliest_exposed_linked_user_gets_the_accounts_revenue_once() {
    let Some(w) = world("rev_user_attr").await else {
        return;
    };
    let src = source(&w, "AB-11", UnitType::User);
    let m = new_mrr();
    let rows = run_uv(&w, &input(&w, &m, &src, UnitType::User, window(30), None)).await;
    let expected = ref_units(&w, "user", RefMetric::Sum("new"), 30);
    // Pinned from ADR-0075 section 6: usr-202 (earlier than usr-201) 4000; usr-203 (earlier than
    // usr-204, treatment) 6000; usr-209 (tie on time, smaller id) 1000; usr-211 2500 + 500.
    let pinned: BTreeMap<&str, f64> = [
        ("usr-201", 0.0),
        ("usr-202", 4000.0),
        ("usr-203", 6000.0),
        ("usr-204", 0.0),
        ("usr-205", 0.0),
        ("usr-206", 0.0),
        ("usr-208", 0.0),
        ("usr-209", 1000.0),
        ("usr-210", 0.0),
        ("usr-211", 3000.0),
    ]
    .into();
    for (unit, v) in &pinned {
        assert_eq!(expected[*unit].1, *v, "reference {unit}");
    }
    assert_values(&rows, &expected);
    // The mixed account's revenue is in the earliest unit's arm, not excluded.
    let arm = |u: &str| rows.iter().find(|r| r.unit_id == u).unwrap().arm.clone();
    assert_eq!(arm("usr-203"), "treatment");
}

#[tokio::test]
async fn no_account_is_attributed_twice_and_attribution_stays_within_linked_converters() {
    let Some(w) = world("rev_user_inv").await else {
        return;
    };
    for (unit, key, unit_type) in [
        ("user", "AB-11", UnitType::User),
        ("visitor", "AB-12", UnitType::Visitor),
    ] {
        let src = source(&w, key, unit_type);
        let m = new_mrr();
        let rows = run_uv(&w, &input(&w, &m, &src, unit_type, window(30), None)).await;
        // Per account: at most one linked unit has a non-zero value.
        let mut by_account: BTreeMap<&str, Vec<f64>> = BTreeMap::new();
        for (t, u, a) in &w.links {
            if *t != unit {
                continue;
            }
            if let Some(r) = rows.iter().find(|r| r.unit_id == *u) {
                by_account.entry(*a).or_default().push(r.value);
            }
        }
        for (account, values) in &by_account {
            let nonzero = values.iter().filter(|v| **v != 0.0).count();
            assert!(nonzero <= 1, "{account} is attributed to {nonzero} units");
        }
        // Σ attributed ≤ Σ new MRR of the accounts linked to exposed units.
        let attributed: f64 = rows.iter().map(|r| r.value).sum();
        let linked_total: f64 = by_account
            .keys()
            .map(|a| {
                w.facts
                    .iter()
                    .filter(|f| f.account_ref == aref(a) && f.kind == "new")
                    .map(|f| f.delta as f64)
                    .sum::<f64>()
            })
            .sum();
        assert!(
            attributed <= linked_total + 1e-9,
            "{unit}: {attributed} > {linked_total}"
        );
        assert!(attributed > 0.0);
    }
}

#[tokio::test]
async fn visitor_units_are_attributed_through_identity_links() {
    let Some(w) = world("rev_visitor_attr").await else {
        return;
    };
    let src = source(&w, "AB-12", UnitType::Visitor);
    let m = new_mrr();
    let rows = run_uv(
        &w,
        &input(&w, &m, &src, UnitType::Visitor, window(30), None),
    )
    .await;
    let expected = ref_units(&w, "visitor", RefMetric::Sum("new"), 30);
    assert_eq!(expected["anon-301b"].1, 12000.0);
    assert_eq!(expected["anon-301"].1, 0.0);
    assert_eq!(expected["anon-302"].1, 3500.0);
    assert_values(&rows, &expected);
}

#[tokio::test]
async fn conversion_for_user_units_follows_the_same_attribution() {
    let Some(w) = world("rev_user_conv").await else {
        return;
    };
    let src = source(&w, "AB-11", UnitType::User);
    let m = paid_conversion_45d();
    let rows = run_uv(&w, &input(&w, &m, &src, UnitType::User, window(45), None)).await;
    assert_values(&rows, &ref_units(&w, "user", RefMetric::Conversion, 45));
}

// ---------------------------------------------------------------------------------------------
// Tests: diagnostics.

#[tokio::test]
async fn mixed_arm_diagnostics_count_accounts_across_arms_without_excluding_them() {
    let Some(w) = world("rev_mixed").await else {
        return;
    };
    for (unit_type, key, label) in [
        (UnitType::User, "AB-11", "user"),
        (UnitType::Visitor, "AB-12", "visitor"),
    ] {
        let src = source(&w, key, unit_type);
        let m = new_mrr();
        let compiled = compile_evaluate(&EvaluateInput {
            values: input(&w, &m, &src, unit_type, window(30), None),
            cap: None,
        })
        .unwrap();
        let mixed_sql = compiled
            .mixed_arm
            .expect("person units get a mixed-arm query");
        let rows: Vec<MixedArmRow> = exec_rows(&w.env.handle, &mixed_sql, &[]).await.unwrap();
        let (mixed, accounts) = ref_mixed(&w, label);
        assert_eq!(rows.len(), 1);
        assert_eq!(
            (rows[0].mixed_accounts, rows[0].accounts),
            (mixed, accounts),
            "{label}"
        );
        let diagnostics = shape_mixed_arm(shape_diagnostics(&[], 0), rows.first());
        assert_eq!(diagnostics.mixed_arm_accounts, Some(mixed));
        let share = diagnostics.mixed_arm_share.unwrap();
        assert!((share - mixed as f64 / accounts as f64).abs() < 1e-12);
        // The arm sums still include the mixed account's revenue (rb-2 / rc-1).
        let arms: Vec<ArmSumsRow> = exec_rows(&w.env.handle, &compiled.arms, &[]).await.unwrap();
        let treatment = arms.iter().find(|a| a.arm == "treatment").unwrap();
        let expected: f64 = ref_units(&w, label, RefMetric::Sum("new"), 30)
            .values()
            .filter(|(arm, _)| arm == "treatment")
            .map(|(_, v)| v)
            .sum();
        assert!((treatment.sum - expected).abs() < 1e-9, "{label}");
    }
    // Pinned: rb-2 and rc-1 are the mixed accounts.
    assert_eq!(ref_mixed(&w, "user"), (1, 4));
    assert_eq!(ref_mixed(&w, "visitor"), (1, 2));
}

#[tokio::test]
async fn account_units_have_no_attribution_step_and_no_mixed_arm_query() {
    let Some(w) = world("rev_acct_nomix").await else {
        return;
    };
    let src = source(&w, "AB-10", UnitType::Account);
    let m = new_mrr();
    let compiled = compile_evaluate(&EvaluateInput {
        values: input(&w, &m, &src, UnitType::Account, window(30), None),
        cap: None,
    })
    .unwrap();
    assert!(compiled.mixed_arm.is_none());
    let arms: Vec<ArmSumsRow> = exec_rows(&w.env.handle, &compiled.arms, &[]).await.unwrap();
    let control = arms.iter().find(|a| a.arm == "control").unwrap();
    assert_eq!(control.n, 3);
    assert!((control.sum - 5000.0).abs() < 1e-9);
    let treatment = arms.iter().find(|a| a.arm == "treatment").unwrap();
    assert!((treatment.sum - 9000.0).abs() < 1e-9);
}

// ---------------------------------------------------------------------------------------------
// Tests: series.

fn series_range() -> (i64, i64) {
    (at(0, 0), at(77, 0))
}

fn grain_bucket(ms: i64) -> u32 {
    let start = bucket_start(ts_ms(ms), Grain::Week, "UTC").unwrap();
    u32::try_from(start.as_jiff().as_second()).unwrap()
}

async fn run_series(
    w: &W,
    spec: &MetricSpec,
    extra_filters: &[wrapt_analytics_api::Filter],
) -> Vec<MetricRow> {
    let (from, to) = series_range();
    let c = compile_metric(&MetricInput {
        spec,
        dbs: &w.dbs,
        property_ids: vec![PROP_TOUCAN],
        property_slugs: BTreeMap::new(),
        segments: &[],
        filters: extra_filters,
        grain: Grain::Week,
        timezone: "UTC",
        from: ts_ms(from),
        to: ts_ms(to),
    })
    .unwrap();
    let mut rows: Vec<MetricRow> = exec_rows(&w.env.handle, &c.compiled, &[]).await.unwrap();
    rows.sort_by_key(|r| r.bucket);
    // Shaping gives every bucket a point.
    let shaped = shape_series(&c.shape, &rows, ts_ms(w.data_through_ms));
    assert_eq!(shaped.series.len(), 1);
    rows
}

/// `bucket -> (numerator, units)` of facts of `kind` over the whole range.
fn ref_series(w: &W, kind: &str, count: bool) -> BTreeMap<u32, (f64, u64)> {
    let (from, to) = series_range();
    let mut out: BTreeMap<u32, (f64, BTreeSet<&str>)> = BTreeMap::new();
    for f in w
        .facts
        .iter()
        .filter(|f| f.kind == kind && f.ts >= from && f.ts < to)
    {
        let e = out.entry(grain_bucket(f.ts)).or_default();
        e.0 += if count { 1.0 } else { f.delta as f64 };
        e.1.insert(f.account_ref.as_str());
    }
    out.into_iter()
        .map(|(b, (n, accounts))| (b, (n, accounts.len() as u64)))
        .collect()
}

#[tokio::test]
async fn new_mrr_series_buckets_facts_by_their_time_column() {
    let Some(w) = world("rev_series_sum").await else {
        return;
    };
    let rows = run_series(&w, &new_mrr(), &[]).await;
    let got: BTreeMap<u32, (f64, u64)> = rows
        .iter()
        .map(|r| (r.bucket, (r.numerator, r.units)))
        .collect();
    assert_eq!(got, ref_series(&w, "new", false));
    assert!(got.len() > 5, "{got:?}");
    // Only the `new` filter: churn and expansion are not in the sum.
    let total: f64 = got.values().map(|(n, _)| n).sum();
    let expected: f64 = w
        .facts
        .iter()
        .filter(|f| f.kind == "new" && f.ts < series_range().1)
        .map(|f| f.delta as f64)
        .sum();
    assert!((total - expected).abs() < 1e-9);
}

#[tokio::test]
async fn fact_count_and_mean_series() {
    let Some(w) = world("rev_series_count").await else {
        return;
    };
    let rows = run_series(&w, &new_count(), &[]).await;
    let got: BTreeMap<u32, (f64, u64)> = rows
        .iter()
        .map(|r| (r.bucket, (r.numerator, r.units)))
        .collect();
    assert_eq!(got, ref_series(&w, "new", true));
    // A mean: Σ delta per account that had a fact in the bucket.
    let mean = spec(
        "mean",
        json!({"fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts",
                        "filters": [{"field": "kind", "op": "eq", "value": "new"}]}}),
    );
    let rows = run_series(&w, &mean, &[]).await;
    let sums = ref_series(&w, "new", false);
    for r in &rows {
        let (sum, accounts) = sums[&r.bucket];
        assert!((r.numerator - sum).abs() < 1e-9);
        assert!((r.denominator - accounts as f64).abs() < 1e-9);
    }
}

#[tokio::test]
async fn request_filters_apply_to_the_views_filter_columns() {
    let Some(w) = world("rev_series_filter").await else {
        return;
    };
    let only_inferred = vec![wrapt_analytics_api::Filter {
        field: "inferred".to_owned(),
        op: wrapt_analytics_api::FilterOp::Eq,
        value: Some(json!(true)),
    }];
    let churn = spec(
        "sum",
        json!({"fact": {"view": "facts", "column": "mrr_delta_cents", "time": "event_ts"}}),
    );
    let rows = run_series(&w, &churn, &only_inferred).await;
    assert_eq!(rows.len(), 1);
    assert!((rows[0].numerator + 1000.0).abs() < 1e-9);
}

#[tokio::test]
async fn paid_conversion_within_45_days_series() {
    let Some(w) = world("rev_series_conv").await else {
        return;
    };
    let rows = run_series(&w, &paid_conversion_45d(), &[]).await;
    // Reference: the first `workspace_created` of each account anchors it; it converts if its
    // first payment is in [anchor, anchor + 45d).
    let anchors = [
        ("wa-1", at(3, 9)),
        ("wa-2", at(3, 10)),
        ("wa-3", at(4, 9)),
        ("wa-4", at(10, 9)),
        ("wa-5", at(10, 10)),
        ("wa-6", at(17, 9)),
    ];
    let mut expected: BTreeMap<u32, (f64, f64)> = BTreeMap::new();
    for (account, anchor) in anchors {
        let converted = w.summaries.iter().any(|s| {
            s.account_ref == aref(account)
                && s.first_paid_at >= anchor
                && s.first_paid_at < anchor + 45 * DAY_MS
        });
        let e = expected.entry(grain_bucket(anchor)).or_default();
        e.0 += f64::from(u8::from(converted));
        e.1 += 1.0;
    }
    let got: BTreeMap<u32, (f64, f64)> = rows
        .iter()
        .map(|r| (r.bucket, (r.numerator, r.denominator)))
        .collect();
    assert_eq!(got, expected);
    // Pinned: wa-1 converts; wa-2 pays 60 days after; wa-3 never; wa-4 pays one second before the
    // window end (in); wa-5 exactly at the end (out); wa-6 converts.
    let converted: f64 = got.values().map(|(n, _)| n).sum();
    assert_eq!(converted, 3.0);
}

// ---------------------------------------------------------------------------------------------
// DT4b review fixes: small worlds of their own.

struct Mini {
    /// `(person, user id, arm, exposure time)` of the user units of AB-11.
    users: Vec<(u128, &'static str, &'static str, i64)>,
    /// `(account, person)`.
    members: Vec<(&'static str, u128)>,
    /// `(account, arm)` of the account units of AB-10, exposed on day 10, 09:00.
    account_units: Vec<(&'static str, &'static str)>,
    /// `(account, plan)` of the accounts dimension.
    plans: Vec<(&'static str, &'static str)>,
    facts: Vec<Fact>,
    summaries: Vec<Summary>,
}

fn variation(arm: &str) -> (&'static str, u8) {
    if arm == "control" {
        ("control", 0)
    } else {
        ("treatment", 1)
    }
}

async fn mini(name: &str, m: Mini) -> Option<W> {
    let env = Env::new(name).await?;
    let mut g = Gen(400_000);
    let mut fx = Fixture {
        events: Vec::new(),
        persons: Vec::new(),
        accounts: Vec::new(),
        members: Vec::new(),
        links: Vec::new(),
        overrides: Vec::new(),
        company_links: Vec::new(),
        companies: Vec::new(),
        data_through_ms: at(120, 0),
    };
    let mut exposures = Vec::new();
    let mut links = Vec::new();
    for (account, arm) in &m.account_units {
        fx.events
            .push(g.exposure("AB-10", variation(arm), "account", account, NIL, at(10, 9)));
        exposures.push(Exposure {
            unit_type: "account",
            unit_id: account,
            arm,
            ts: at(10, 9),
        });
    }
    let mut persons: BTreeSet<u128> = BTreeSet::new();
    for (n, user, arm, ts) in &m.users {
        persons.insert(*n);
        fx.persons.push(person(*n, user));
        fx.events
            .push(g.exposure("AB-11", variation(arm), "user", user, pid(*n), *ts));
        exposures.push(Exposure {
            unit_type: "user",
            unit_id: user,
            arm,
            ts: *ts,
        });
    }
    for (account, n) in &m.members {
        fx.members
            .push((NS_TOUCAN.to_owned(), (*account).to_owned(), pid(*n)));
        if let Some((_, user, _, _)) = m.users.iter().find(|u| u.0 == *n) {
            links.push(("user", *user, *account));
        }
    }
    for (id, plan) in &m.plans {
        fx.accounts.push(fixture::Account {
            namespace: NS_TOUCAN.to_owned(),
            id: (*id).to_owned(),
            name: format!("Account {id}"),
            plan: (*plan).to_owned(),
            created_at: BASE_MS,
        });
    }
    env.load(&fx).await;
    env.load_revenue(&m.facts, &m.summaries).await;
    env.insert_events(&[]).await;
    let dbs = Dbs::from_handle(&env.handle.clone()).unwrap();
    Some(W {
        env,
        dbs,
        facts: m.facts,
        summaries: m.summaries,
        exposures,
        links,
        data_through_ms: at(120, 0),
    })
}

fn empty_mini() -> Mini {
    Mini {
        users: Vec::new(),
        members: Vec::new(),
        account_units: Vec::new(),
        plans: Vec::new(),
        facts: Vec::new(),
        summaries: Vec::new(),
    }
}

fn values_of(rows: &[UnitValueRow]) -> BTreeMap<String, f64> {
    rows.iter().map(|r| (r.unit_id.clone(), r.value)).collect()
}

#[tokio::test]
async fn m2_series_read_only_the_metrics_namespace() {
    let mut m = empty_mini();
    m.facts = vec![
        fact(&aref("t-1"), at(15, 12), "new", 1000, 1000),
        fact("quince:q-1", at(15, 12), "new", 7000, 7000),
        // An unmapped account: no namespace prefix.
        fact("stray", at(15, 12), "new", 500, 500),
    ];
    let Some(w) = mini("rev_m2_series", m).await else {
        return;
    };
    let sum = run_series(&w, &new_mrr(), &[]).await;
    let total: f64 = sum.iter().map(|r| r.numerator).sum();
    assert!((total - 1000.0).abs() < 1e-9, "sum {total}");
    let count = run_series(&w, &new_count(), &[]).await;
    let units: u64 = count.iter().map(|r| r.units).sum();
    let n: f64 = count.iter().map(|r| r.numerator).sum();
    assert_eq!((n, units), (1.0, 1));
}

#[tokio::test]
async fn m2_experiment_facts_read_only_the_metrics_namespace() {
    // An exposed account unit named like another namespace's account does not read its facts, and
    // the conversion summary of a foreign namespace is not an outcome.
    let mut m = empty_mini();
    m.account_units = vec![("t-1", "control")];
    m.facts = vec![
        fact(&aref("t-1"), at(15, 12), "new", 1000, 1000),
        fact("quince:t-1", at(15, 12), "new", 7000, 7000),
        fact("t-1", at(15, 12), "new", 500, 500),
    ];
    m.summaries = vec![summary("quince:t-1", at(15, 12), 7000)];
    let Some(w) = mini("rev_m2_exp", m).await else {
        return;
    };
    let src = source(&w, "AB-10", UnitType::Account);
    let sum = new_mrr();
    let rows = run_uv(
        &w,
        &input(&w, &sum, &src, UnitType::Account, window(30), None),
    )
    .await;
    assert_eq!(values_of(&rows)["t-1"], 1000.0);
    let conv = paid_conversion_45d();
    let rows = run_uv(
        &w,
        &input(&w, &conv, &src, UnitType::Account, window(45), None),
    )
    .await;
    assert_eq!(values_of(&rows)["t-1"], 0.0);
}

fn pro_filter() -> Value {
    json!([{"field": "account.plan", "op": "eq", "value": "pro"}])
}

#[tokio::test]
async fn m4_account_filters_restrict_the_attributed_accounts() {
    let mut m = empty_mini();
    m.account_units = vec![
        ("pa-1", "control"),
        ("pf-1", "control"),
        ("pa-2", "treatment"),
        ("pf-2", "treatment"),
    ];
    m.users = vec![
        (501, "usr-p", "control", at(10, 9)),
        (502, "usr-f", "treatment", at(10, 9)),
    ];
    m.members = vec![("rp", 501), ("rf", 502)];
    m.plans = vec![
        ("pa-1", "pro"),
        ("pf-1", "free"),
        ("pa-2", "pro"),
        ("pf-2", "free"),
        ("rp", "pro"),
        ("rf", "free"),
    ];
    for a in ["pa-1", "pf-1", "pa-2", "pf-2", "rp", "rf"] {
        m.summaries.push(summary(&aref(a), at(15, 12), 1000));
    }
    let Some(w) = mini("rev_m4_filter", m).await else {
        return;
    };
    let conv = spec(
        "conversion",
        json!({
            "population": {"anchor": {"event": "workspace_created"}},
            "outcome": {"revenue_fact": "first_paid_at"},
            "window": {"from": "anchor", "length": "45d"},
            "filters": pro_filter(),
        }),
    );
    let src = source(&w, "AB-10", UnitType::Account);
    let rows = run_uv(
        &w,
        &input(&w, &conv, &src, UnitType::Account, window(45), None),
    )
    .await;
    let got = values_of(&rows);
    assert_eq!(
        (got["pa-1"], got["pf-1"], got["pa-2"], got["pf-2"]),
        (1.0, 0.0, 1.0, 0.0)
    );
    let src = source(&w, "AB-11", UnitType::User);
    let rows = run_uv(
        &w,
        &input(&w, &conv, &src, UnitType::User, window(45), None),
    )
    .await;
    let got = values_of(&rows);
    assert_eq!((got["usr-p"], got["usr-f"]), (1.0, 0.0));
}

#[tokio::test]
async fn m4_other_filters_are_not_applicable_in_evaluation() {
    let mut m = empty_mini();
    m.account_units = vec![("t-1", "control")];
    let Some(w) = mini("rev_m4_reject", m).await else {
        return;
    };
    let src = source(&w, "AB-10", UnitType::Account);
    // A non-account field on a revenue conversion.
    let conv = spec(
        "conversion",
        json!({
            "population": {"anchor": {"event": "workspace_created"}},
            "outcome": {"revenue_fact": "first_paid_at"},
            "window": {"from": "anchor", "length": "45d"},
            "filters": [{"field": "account.plan", "op": "eq", "value": "pro"},
                        {"field": "country", "op": "eq", "value": "DE"}],
        }),
    );
    let err = compile_unit_values(&input(&w, &conv, &src, UnitType::Account, window(45), None))
        .unwrap_err();
    assert_eq!(
        (err.pointer.as_str(), err.code.as_str()),
        ("/filters/1/field", "not_applicable")
    );
    // Filters on a sum are rejected as the series rejects them.
    let mut sum = new_mrr();
    sum.filters = serde_json::from_value(pro_filter()).unwrap();
    let err = compile_unit_values(&input(&w, &sum, &src, UnitType::Account, window(30), None))
        .unwrap_err();
    assert_eq!(
        (err.pointer.as_str(), err.code.as_str()),
        ("/filters", "not_applicable")
    );
}

#[tokio::test]
async fn m5_conversion_sums_over_the_attributed_accounts() {
    let mut m = empty_mini();
    m.users = vec![(601, "usr-two", "control", at(10, 9))];
    m.members = vec![("c-1", 601), ("c-2", 601)];
    for a in ["c-1", "c-2"] {
        m.summaries.push(summary(&aref(a), at(15, 12), 1000));
    }
    let Some(w) = mini("rev_m5_conv", m).await else {
        return;
    };
    let src = source(&w, "AB-11", UnitType::User);
    let conv = paid_conversion_45d();
    let pre = Some(duration(10 * 24 * 60));
    let rows = run_uv(&w, &input(&w, &conv, &src, UnitType::User, window(45), pre)).await;
    assert_eq!(values_of(&rows)["usr-two"], 2.0);
    assert_eq!(rows[0].numerator, 2.0);
}

#[tokio::test]
async fn m6_mixed_arm_counts_only_converting_accounts() {
    let mut m = empty_mini();
    // usr-a (control, earlier) owns b-1 (converts, single arm) and b-2 (mixed: usr-b is in
    // treatment; never pays).
    m.users = vec![
        (701, "usr-a", "control", at(10, 8)),
        (702, "usr-b", "treatment", at(10, 9)),
    ];
    m.members = vec![("b-1", 701), ("b-2", 701), ("b-2", 702)];
    m.summaries = vec![summary(&aref("b-1"), at(15, 12), 1000)];
    m.facts = vec![fact(&aref("b-1"), at(15, 12), "new", 1000, 1000)];
    let Some(w) = mini("rev_m6_mixed", m).await else {
        return;
    };
    for metric in [new_mrr(), paid_conversion_45d()] {
        let src = source(&w, "AB-11", UnitType::User);
        let compiled = compile_evaluate(&EvaluateInput {
            values: input(&w, &metric, &src, UnitType::User, window(45), None),
            cap: None,
        })
        .unwrap();
        let sql = compiled.mixed_arm.expect("a mixed-arm query");
        let rows: Vec<MixedArmRow> = exec_rows(&w.env.handle, &sql, &[]).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!((rows[0].mixed_accounts, rows[0].accounts), (0, 1));
    }
}

#[tokio::test]
async fn m7_revenue_metrics_reject_company_units() {
    let mut m = empty_mini();
    m.account_units = vec![("t-1", "control")];
    let Some(w) = mini("rev_m7_company", m).await else {
        return;
    };
    let src = source(&w, "AB-10", UnitType::Company);
    let metric = new_mrr();
    let i = input(&w, &metric, &src, UnitType::Company, window(30), None);
    let err = compile_unit_values(&i).unwrap_err();
    assert_eq!(err.code, "unsupported_unit");
    let err = compile_evaluate(&EvaluateInput {
        values: i,
        cap: None,
    })
    .unwrap_err();
    assert_eq!(err.code, "unsupported_unit");
}
