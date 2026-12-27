//! Ad hoc retention (plan DT4 A7, D8, D10 to D12, D18): the compiled SQL returns what the naive
//! reference evaluator computes over the same fixture rows, for day, week and month periods,
//! bounded and unbounded, both units, breakdowns and every kind of return event; the
//! hand-written `ret` dataset pins one number set per mode. Needs `WRAPT_TEST_CLICKHOUSE_*`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::needless_pass_by_value,
    clippy::too_many_arguments
)]

use crate::fixture;
use crate::reference;

use std::collections::BTreeMap;

use serde_json::{Value, json};
use wrapt_analytics::compile::retention::{
    RetentionInput, RetentionRow, ReturnSelector, compile_retention, return_from_metric,
    shape_retention,
};
use wrapt_analytics::compile::{Dbs, exec_rows};
use wrapt_analytics_api::{CohortRow, MetricSpec, RetentionQuery};
use wrapt_core::Timestamp;

use fixture::{DATA_THROUGH_MS, Env, Fixture, NS_RET, NS_TOUCAN, build};
use reference::{RetentionRef, retention_counts};

struct World {
    env: Env,
    fx: Fixture,
    dbs: Dbs,
}

async fn world(name: &str) -> Option<World> {
    let env = Env::new(name).await?;
    let fx = build();
    env.load(&fx).await;
    let dbs = env.compile_dbs();
    Some(World { env, fx, dbs })
}

fn ts(text: &str) -> Timestamp {
    text.parse().unwrap()
}

fn ms(text: &str) -> i64 {
    ts(text).as_jiff().as_millisecond()
}

fn with(mut q: Value, extra: Value) -> Value {
    let Value::Object(map) = extra else {
        panic!("an object")
    };
    for (key, value) in map {
        q[key] = value;
    }
    q
}

#[allow(clippy::too_many_arguments)]
fn retention(
    cohort: Value,
    ret: Value,
    period: &str,
    periods: u8,
    mode: &str,
    unit: &str,
    from: &str,
    to: &str,
) -> Value {
    json!({
        "cohort": cohort, "return": ret, "period": period, "periods": periods,
        "mode": mode, "unit": unit, "range": {"from": from, "to": to},
    })
}

struct Checked {
    cohorts: Vec<CohortRow>,
    sql: String,
}

/// Runs the query on ClickHouse and in the reference, asserts the cohort sizes and the returned
/// counts agree, and shapes the rows with `data_through`.
async fn check_through(
    w: &World,
    label: &str,
    q: &Value,
    selector: ReturnSelector,
    namespace: &str,
    tz: &str,
    data_through: i64,
) -> Checked {
    let query: RetentionQuery = serde_json::from_value(q.clone()).unwrap();
    let (from, to) = match &query.range {
        wrapt_analytics_api::TimeRange::Between { from, to } => (*from, *to),
        wrapt_analytics_api::TimeRange::Last { .. } => panic!("an absolute range"),
    };
    let (ret_names, ret_filters) = match &selector {
        ReturnSelector::Any { filters } => (None, filters.clone()),
        ReturnSelector::Events { event, filters } => (
            Some(event.names().iter().map(|n| (*n).to_owned()).collect()),
            filters.clone(),
        ),
    };
    let compiled = compile_retention(&RetentionInput {
        query: &query,
        ret: selector,
        dbs: &w.dbs,
        namespace,
        property_ids: w.fx.property_ids(namespace),
        property_slugs: w.fx.property_slugs(),
        timezone: tz,
        from,
        to,
        data_through: Timestamp::from(jiff::Timestamp::from_millisecond(data_through).unwrap()),
    })
    .unwrap_or_else(|e| panic!("{label}: compile: {e:?}"));
    assert!(
        compiled.compiled.sql.contains("LIMIT 1 BY uuid"),
        "{label}: retention reads the deduplicated set"
    );
    let rows: Vec<RetentionRow> = exec_rows(&w.env.handle, &compiled.compiled, &[])
        .await
        .unwrap_or_else(|e| panic!("{label}: {e}\n{}", compiled.compiled.sql));
    let periods = usize::from(query.periods);
    let mut got: BTreeMap<(u32, String), (u64, Vec<u64>)> = BTreeMap::new();
    for row in &rows {
        let entry = got
            .entry((row.bucket, row.sa.clone()))
            .or_insert_with(|| (0, vec![0; periods + 1]));
        if row.k < 0 {
            entry.0 = row.n;
        } else {
            entry.1[usize::try_from(row.k).unwrap()] = row.n;
        }
    }
    let want = retention_counts(
        &w.fx,
        &RetentionRef {
            query: &query,
            ret_names,
            ret_filters,
            namespace,
            tz,
            from_ms: from.as_jiff().as_millisecond(),
            to_ms: to.as_jiff().as_millisecond(),
            data_through_ms: data_through,
        },
    );
    assert_eq!(got, want, "{label}\n{}", compiled.compiled.sql);
    let through = Timestamp::from(jiff::Timestamp::from_millisecond(data_through).unwrap());
    Checked {
        cohorts: shape_retention(&compiled.shape, &rows, through),
        sql: compiled.compiled.sql,
    }
}

async fn check(
    w: &World,
    label: &str,
    q: &Value,
    selector: ReturnSelector,
    namespace: &str,
    tz: &str,
) -> Vec<CohortRow> {
    check_through(w, label, q, selector, namespace, tz, DATA_THROUGH_MS)
        .await
        .cohorts
}

fn events(names: &[&str]) -> ReturnSelector {
    ReturnSelector::Events {
        event: if names.len() == 1 {
            wrapt_analytics_api::EventSelector::Name(names[0].to_owned())
        } else {
            wrapt_analytics_api::EventSelector::List(
                names.iter().map(|n| (*n).to_owned()).collect(),
            )
        },
        filters: Vec::new(),
    }
}

fn any() -> ReturnSelector {
    ReturnSelector::Any {
        filters: Vec::new(),
    }
}

/// `(cohort start, segment, size, returned)`.
fn flat(rows: &[CohortRow]) -> Vec<(String, Option<String>, u64, Vec<u64>)> {
    rows.iter()
        .map(|r| {
            (
                r.cohort.to_string(),
                r.segment.clone(),
                r.size,
                r.returned.clone(),
            )
        })
        .collect()
}

const W0: &str = "2026-08-31T00:00:00Z";
const W2: &str = "2026-09-14T00:00:00Z";

fn ret_query(mode: &str) -> Value {
    retention(
        json!("account_created"),
        json!({"event": "login"}),
        "week",
        3,
        mode,
        "user",
        W0,
        W2,
    )
}

#[tokio::test]
async fn pinned_retention_checked_by_hand() {
    let Some(w) = world("adhoc_retention_pin").await else {
        return;
    };
    let login = || events(&["login"]);
    // The table in `fixture::retention` lists each person. Cohort W0 = persons 1, 2, 3, 9 and
    // cohort W1 = persons 4, 5, 6, 10; persons 7 (first event before the range) and 8 (denied)
    // are no members.
    let r = check(&w, "bounded", &ret_query("bounded"), login(), NS_RET, "UTC").await;
    assert_eq!(
        flat(&r),
        [
            ("2026-08-31T00:00:00Z".into(), None, 4, vec![1, 2, 2, 1]),
            ("2026-09-07T00:00:00Z".into(), None, 4, vec![1, 2, 1, 0]),
        ]
    );
    assert_eq!(r[0].share[1], Some(0.5));
    let r = check(
        &w,
        "unbounded",
        &ret_query("unbounded"),
        login(),
        NS_RET,
        "UTC",
    )
    .await;
    assert_eq!(
        flat(&r),
        [
            ("2026-08-31T00:00:00Z".into(), None, 4, vec![3, 3, 3, 1]),
            ("2026-09-07T00:00:00Z".into(), None, 4, vec![3, 3, 1, 0]),
        ]
    );
    assert_eq!(r[0].share, [Some(0.75), Some(0.75), Some(0.75), Some(0.25)]);

    // Any event: the cohort event itself is a return at offset 0.
    let r = check(
        &w,
        "any event",
        &with(ret_query("bounded"), json!({"return": {"any_event": true}})),
        any(),
        NS_RET,
        "UTC",
    )
    .await;
    assert_eq!(r[0].returned, [4, 2, 2, 1]);

    // The return event is the event of a metric.
    let spec: MetricSpec = serde_json::from_value(json!({
        "slug": "m_login", "name": "Logins", "source": "product", "namespace": "ret",
        "type": "unique", "unit": "user", "grain": "week", "event": "login",
        "filters": [{"field": "country", "op": "in", "value": ["DE", "FR"]}],
    }))
    .unwrap();
    let from_metric = return_from_metric(&spec).unwrap();
    let r = check(
        &w,
        "metric",
        &with(ret_query("bounded"), json!({"return": {"metric": "MET-1"}})),
        from_metric,
        NS_RET,
        "UTC",
    )
    .await;
    assert_eq!(r[0].returned, [1, 2, 2, 1]);
    let ratio: MetricSpec = serde_json::from_value(json!({
        "slug": "m_ratio", "name": "R", "source": "product", "namespace": "ret",
        "type": "ratio", "unit": "user", "grain": "week",
        "numerator": {"type": "count", "event": "login"},
        "denominator": {"type": "unique", "event": "login"},
    }))
    .unwrap();
    assert_eq!(
        return_from_metric(&ratio).unwrap_err().pointer,
        "/return/metric"
    );

    // A breakdown by a field of the cohort event.
    let q = with(ret_query("bounded"), json!({"breakdown": "country"}));
    let r = check(&w, "breakdown", &q, login(), NS_RET, "UTC").await;
    assert_eq!(
        flat(&r),
        [
            (
                "2026-08-31T00:00:00Z".into(),
                Some("DE".into()),
                3,
                vec![1, 1, 1, 1]
            ),
            (
                "2026-08-31T00:00:00Z".into(),
                Some("FR".into()),
                1,
                vec![0, 1, 1, 0]
            ),
            (
                "2026-09-07T00:00:00Z".into(),
                Some("DE".into()),
                2,
                vec![1, 1, 0, 0]
            ),
            (
                "2026-09-07T00:00:00Z".into(),
                Some("FR".into()),
                2,
                vec![0, 1, 1, 0]
            ),
        ]
    );

    // Days: person 1 joined Tuesday 09-01; logins on Thursday (offset 2) and the Monday after
    // (offset 6).
    let q = retention(
        json!("account_created"),
        json!({"event": "login"}),
        "day",
        7,
        "bounded",
        "user",
        W0,
        W2,
    );
    let r = check(&w, "days", &q, login(), NS_RET, "UTC").await;
    let day = r
        .iter()
        .find(|c| c.cohort.to_string() == "2026-09-01T00:00:00Z")
        .unwrap();
    assert_eq!(
        (day.size, day.returned.clone()),
        (1, vec![0, 0, 1, 0, 0, 0, 1, 0])
    );

    // Months: August holds person 9 (a login in mid September: offset 1); September holds the
    // seven others, five of whom log in during September.
    let q = retention(
        json!("account_created"),
        json!({"event": "login"}),
        "month",
        2,
        "bounded",
        "user",
        W0,
        W2,
    );
    let late = ms("2026-12-01T00:00:00Z");
    let r = check_through(&w, "months", &q, login(), NS_RET, "UTC", late)
        .await
        .cohorts;
    assert_eq!(
        flat(&r),
        [
            ("2026-08-01T00:00:00Z".into(), None, 1, vec![0, 1, 0]),
            ("2026-09-01T00:00:00Z".into(), None, 7, vec![5, 0, 0]),
        ]
    );
    // With data through 2026-10-12 the periods ending in November are not complete.
    let r = check(
        &w,
        "months, data through October",
        &q,
        login(),
        NS_RET,
        "UTC",
    )
    .await;
    assert_eq!(
        flat(&r),
        [
            ("2026-08-01T00:00:00Z".into(), None, 1, vec![0, 1]),
            ("2026-09-01T00:00:00Z".into(), None, 7, vec![5]),
        ]
    );

    // Offsets whose period ends after data_through are left out.
    let through = ms("2026-09-22T00:00:00Z");
    let c = check_through(
        &w,
        "horizon",
        &ret_query("bounded"),
        login(),
        NS_RET,
        "UTC",
        through,
    )
    .await;
    assert_eq!(c.cohorts[0].returned, [1, 2, 2]);
    assert_eq!(c.cohorts[0].share.len(), 3);
    assert_eq!(c.cohorts[1].returned, [1, 2]);
    assert_eq!(c.cohorts[0].size, 4);

    // The default cohort event is `account_created`.
    let q: RetentionQuery = serde_json::from_value(json!({
        "return": {"event": "login"}, "period": "week", "periods": 3, "mode": "bounded",
        "unit": "user", "range": {"from": W0, "to": W2},
    }))
    .unwrap();
    assert_eq!(q.cohort.names(), ["account_created"]);
}

#[tokio::test]
async fn retention_matches_the_reference_on_the_big_fixture() {
    let Some(w) = world("adhoc_retention_golden").await else {
        return;
    };
    let from = "2026-08-03T00:00:00Z";
    let to = "2026-09-28T00:00:00Z";
    let mut cohorts = 0;
    for unit in ["user", "account"] {
        for (period, periods) in [("day", 10), ("week", 8), ("month", 3)] {
            for mode in ["bounded", "unbounded"] {
                for (name, ret, selector) in [
                    (
                        "purchase",
                        json!({"event": "purchase"}),
                        events(&["purchase"]),
                    ),
                    (
                        "list",
                        json!({"event": ["import_started", "purchase"]}),
                        events(&["import_started", "purchase"]),
                    ),
                    ("any", json!({"any_event": true}), any()),
                ] {
                    let q = retention(json!("signup"), ret, period, periods, mode, unit, from, to);
                    cohorts += check(
                        &w,
                        &format!("{unit}/{period}/{mode}/{name}"),
                        &q,
                        selector,
                        NS_TOUCAN,
                        "UTC",
                    )
                    .await
                    .len();
                }
            }
        }
    }
    assert!(cohorts > 100, "the fixture produces cohorts: {cohorts}");

    // Filters, a breakdown on a dimension, a zone, and a return filter.
    let q = with(
        retention(
            json!({"any_of": ["signup", "workspace_created"]}),
            json!({"event": "purchase"}),
            "week",
            6,
            "bounded",
            "user",
            from,
            to,
        ),
        json!({
            "cohort_filters": [{"field": "country", "op": "neq", "value": "US"}],
            "filters": [{"field": "account.plan", "op": "neq", "value": "free"}],
            "breakdown": "person.first_touch_channel",
        }),
    );
    check(
        &w,
        "filters and breakdown",
        &q,
        events(&["purchase"]),
        NS_TOUCAN,
        "UTC",
    )
    .await;
    let q = retention(
        json!("signup"),
        json!({"event": "purchase"}),
        "week",
        6,
        "unbounded",
        "account",
        from,
        to,
    );
    check(
        &w,
        "berlin",
        &q,
        events(&["purchase"]),
        NS_TOUCAN,
        "Europe/Berlin",
    )
    .await;
    check(
        &w,
        "return filter",
        &q,
        ReturnSelector::Events {
            event: wrapt_analytics_api::EventSelector::Name("purchase".to_owned()),
            filters: vec![wrapt_analytics_api::Filter {
                field: "properties.source".to_owned(),
                op: wrapt_analytics_api::FilterOp::Neq,
                value: Some(json!("demo")),
            }],
        },
        NS_TOUCAN,
        "UTC",
    )
    .await;
    let q = with(
        retention(
            json!("signup"),
            json!({"event": "purchase"}),
            "month",
            2,
            "bounded",
            "user",
            from,
            to,
        ),
        json!({"breakdown": "country"}),
    );
    let c = check_through(
        &w,
        "month breakdown",
        &q,
        events(&["purchase"]),
        NS_TOUCAN,
        "UTC",
        DATA_THROUGH_MS,
    )
    .await;
    assert!(c.sql.contains("LIMIT 1 BY uuid"));
}

/// DT4a review M5: unbounded retention counts a unit that returns in period k or any later
/// period, whatever the number of displayed periods. A unit whose only return lies beyond the
/// displayed horizon still counts in the unbounded columns, and columns 1..=3 are the same
/// whether the table shows 3 or 6 periods.
#[tokio::test]
async fn unbounded_retention_does_not_depend_on_the_displayed_periods() {
    let Some(env) = Env::new("adhoc_retention_horizon").await else {
        return;
    };
    let day = fixture::DAY_MS;
    let d0 = ms("2026-09-07T10:00:00Z");
    // (account, event, days after d0): a1 returns only on day 5; a2 on day 1.
    let rows = [
        ("a1", "signup", 0),
        ("a1", "login", 5),
        ("a2", "signup", 0),
        ("a2", "login", 1),
    ];
    let events: Vec<_> = rows
        .iter()
        .enumerate()
        .map(|(i, (account, event, days))| {
            let mut e = Env::bare_event(i as u128, "retx", 9, event, d0 + days * day);
            e.account_id = (*account).to_owned();
            e.person_id = fixture::anon_pid(i as u128);
            e
        })
        .collect();
    env.insert_events(&events).await;
    let dbs = env.compile_dbs();
    let through = ts("2026-12-01T00:00:00Z");
    let table = |periods: u8, mode: &'static str| {
        let dbs = dbs.clone();
        let env = &env;
        async move {
            let q = retention(
                json!("signup"),
                json!({"event": "login"}),
                "day",
                periods,
                mode,
                "account",
                "2026-09-07T00:00:00Z",
                "2026-09-08T00:00:00Z",
            );
            let query: RetentionQuery = serde_json::from_value(q).unwrap();
            let compiled = compile_retention(&RetentionInput {
                query: &query,
                ret: events_of("login"),
                dbs: &dbs,
                namespace: "retx",
                property_ids: vec![9],
                property_slugs: BTreeMap::new(),
                timezone: "UTC",
                from: ts("2026-09-07T00:00:00Z"),
                to: ts("2026-09-08T00:00:00Z"),
                data_through: through,
            })
            .unwrap();
            let rows: Vec<RetentionRow> = exec_rows(&env.handle, &compiled.compiled, &[])
                .await
                .unwrap();
            shape_retention(&compiled.shape, &rows, through)
        }
    };
    let three = table(3, "unbounded").await;
    let six = table(6, "unbounded").await;
    assert_eq!(three[0].returned, [2, 2, 1, 1], "{three:?}");
    assert_eq!(six[0].returned, [2, 2, 1, 1, 1, 1, 0], "{six:?}");
    assert_eq!(three[0].returned[..=3], six[0].returned[..=3]);
    // Bounded retention is unchanged.
    let bounded = table(6, "bounded").await;
    assert_eq!(bounded[0].returned, [0, 1, 0, 0, 0, 1, 0], "{bounded:?}");
}

fn events_of(name: &str) -> ReturnSelector {
    events(&[name])
}
