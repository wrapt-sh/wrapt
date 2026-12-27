//! Ad hoc funnels (plan DT4 A7, D8, D10 to D12, D18): the compiled SQL returns what the naive
//! reference evaluator computes over the same fixture rows, for the three order modes and the
//! three units; the hand-written `fun` dataset pins one number per mode and unit, the window
//! edge, same-millisecond events, the breakdown and the person-level exclusions. Needs
//! `WRAPT_TEST_CLICKHOUSE_*`.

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
use wrapt_analytics::compile::funnel::{
    FunnelInput, FunnelRow, SAME_MS_NOTE, compile_funnel, shape_funnel,
};
use wrapt_analytics::compile::{Dbs, exec_rows};
use wrapt_analytics_api::{FunnelQuery, FunnelResult};

use fixture::{Env, Fixture, NS_FUN, NS_TOUCAN, build};
use reference::{FunnelRef, funnel_counts};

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

fn steps(names: &[&str]) -> Vec<Value> {
    names.iter().map(|n| json!({"event": n})).collect()
}

fn funnel(steps: Vec<Value>, window: &str, unit: &str, order: &str, from: &str, to: &str) -> Value {
    json!({
        "steps": steps, "window": window, "unit": unit, "order": order,
        "range": {"from": from, "to": to},
    })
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

/// Runs the funnel on ClickHouse and in the reference; asserts the counts agree; returns the
/// shaped results.
async fn check(w: &World, label: &str, q: &Value, namespace: &str) -> Vec<FunnelResult> {
    let query: FunnelQuery = serde_json::from_value(q.clone()).unwrap();
    let (from, to) = match &query.range {
        wrapt_analytics_api::TimeRange::Between { from, to } => (*from, *to),
        wrapt_analytics_api::TimeRange::Last { .. } => panic!("an absolute range"),
    };
    let compiled = compile_funnel(&FunnelInput {
        query: &query,
        dbs: &w.dbs,
        namespace,
        property_ids: w.fx.property_ids(namespace),
        property_slugs: w.fx.property_slugs(),
        from,
        to,
    })
    .unwrap_or_else(|e| panic!("{label}: compile: {e:?}"));
    assert!(
        compiled.compiled.sql.contains("LIMIT 1 BY uuid"),
        "{label}: a funnel reads the deduplicated set"
    );
    let rows: Vec<FunnelRow> = exec_rows(&w.env.handle, &compiled.compiled, &[])
        .await
        .unwrap_or_else(|e| panic!("{label}: {e}\n{}", compiled.compiled.sql));
    let shaped = shape_funnel(&compiled.shape, &rows);
    let want = funnel_counts(
        &w.fx,
        &FunnelRef {
            query: &query,
            namespace,
            from_ms: from.as_jiff().as_millisecond(),
            to_ms: to.as_jiff().as_millisecond(),
        },
    );
    let got: BTreeMap<String, Vec<u64>> = shaped
        .iter()
        .map(|r| {
            (
                r.segment.clone().unwrap_or_default(),
                r.steps.iter().map(|s| s.count).collect(),
            )
        })
        .collect();
    assert_eq!(got, want, "{label}\n{}", compiled.compiled.sql);
    shaped
}

fn counts(results: &[FunnelResult]) -> Vec<u64> {
    assert_eq!(results.len(), 1);
    results[0].steps.iter().map(|s| s.count).collect()
}

const FUN_FROM: &str = "2026-09-07T00:00:00Z";
const FUN_TO: &str = "2026-09-09T00:00:00Z";

fn fun(window: &str, unit: &str, order: &str) -> Value {
    funnel(
        steps(&["view", "signup", "purchase"]),
        window,
        unit,
        order,
        FUN_FROM,
        FUN_TO,
    )
}

#[tokio::test]
async fn pinned_funnels_checked_by_hand() {
    let Some(w) = world("adhoc_funnel_pin").await else {
        return;
    };
    // The table in `fixture::funnels` lists each person; these are the totals.
    for (order, want) in [
        ("ordered", vec![13, 8, 6]),
        ("strict", vec![13, 6, 5]),
        ("any_order", vec![13, 7, 6]),
    ] {
        let r = check(&w, order, &fun("60m", "user", order), NS_FUN).await;
        assert_eq!(counts(&r), want, "{order}");
    }
    // Units: accounts join the two people of `fx`; visitors join the cookie `fw-1`.
    let r = check(&w, "account", &fun("60m", "account", "ordered"), NS_FUN).await;
    assert_eq!(counts(&r), [12, 9, 7]);
    let r = check(&w, "visitor", &fun("60m", "visitor", "ordered"), NS_FUN).await;
    assert_eq!(counts(&r), [13, 9, 7]);
    for order in ["strict", "any_order"] {
        check(
            &w,
            &format!("account {order}"),
            &fun("60m", "account", order),
            NS_FUN,
        )
        .await;
        check(
            &w,
            &format!("visitor {order}"),
            &fun("60m", "visitor", order),
            NS_FUN,
        )
        .await;
    }

    // The window edge: person 2's purchase is exactly 60 minutes after the view. It is out of a
    // 60 minute window and in a 61 minute one, for every mode that has a window.
    let r = check(&w, "61m", &fun("61m", "user", "ordered"), NS_FUN).await;
    assert_eq!(counts(&r), [13, 8, 7]);
    let r = check(&w, "61m strict", &fun("61m", "user", "strict"), NS_FUN).await;
    assert_eq!(counts(&r), [13, 6, 6]);
    let r = check(&w, "61m any", &fun("61m", "user", "any_order"), NS_FUN).await;
    assert_eq!(counts(&r), [13, 7, 7]);
    // Person 9's signup is 61 minutes after the view: in at 62 minutes.
    let r = check(&w, "62m", &fun("62m", "user", "ordered"), NS_FUN).await;
    assert_eq!(counts(&r), [13, 9, 7]);

    // Conversion: step 1 has no previous step; the others divide by it and by step 1.
    let r = check(&w, "ordered shares", &fun("60m", "user", "ordered"), NS_FUN).await;
    let steps = &r[0].steps;
    assert_eq!(steps[0].from_previous, None);
    assert_eq!(steps[0].from_first, Some(1.0));
    assert_eq!(steps[1].from_previous, Some(8.0 / 13.0));
    assert_eq!(steps[2].from_previous, Some(6.0 / 8.0));
    assert_eq!(steps[2].from_first, Some(6.0 / 13.0));

    // A breakdown by a field of the entry event: biggest entry first.
    let q = with(
        fun("60m", "user", "ordered"),
        json!({"breakdown": "country"}),
    );
    let r = check(&w, "breakdown", &q, NS_FUN).await;
    let got: Vec<(Option<&str>, Vec<u64>)> = r
        .iter()
        .map(|f| {
            (
                f.segment.as_deref(),
                f.steps.iter().map(|s| s.count).collect(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (Some("DE"), vec![5, 3, 1]),
            (Some("FR"), vec![4, 2, 2]),
            (Some("US"), vec![4, 3, 3]),
        ]
    );
    let note = SAME_MS_NOTE;
    assert!(note.contains("same millisecond"));
}

#[tokio::test]
async fn funnels_match_the_reference_on_the_big_fixture() {
    let Some(w) = world("adhoc_funnel_golden").await else {
        return;
    };
    let from = "2026-08-03T00:00:00Z";
    let to = "2026-10-12T00:00:00Z";
    let signup_path = || steps(&["$pageview", "signup", "workspace_created", "purchase"]);
    let mut entered = 0;
    for unit in ["user", "account", "visitor"] {
        for order in ["ordered", "strict", "any_order"] {
            for window in ["1h", "3d", "90d"] {
                let q = funnel(signup_path(), window, unit, order, from, to);
                let r = check(&w, &format!("{unit}/{order}/{window}"), &q, NS_TOUCAN).await;
                entered += counts(&r)[0];
            }
        }
    }
    assert!(entered > 100, "the fixture produces data: {entered}");
    // Step filters, request filters, two events in a step, a breakdown on a dimension.
    let q = json!({
        "steps": [
            {"event": "signup"},
            {"event": {"any_of": ["workspace_created", "import_started"]},
             "filters": [{"field": "properties.source", "op": "neq", "value": "demo"}]},
            {"event": "purchase", "filters": [{"field": "properties.amount", "op": "gte", "value": 20}]},
        ],
        "window": "14d", "unit": "user", "order": "ordered",
        "range": {"from": "2026-08-10T00:00:00Z", "to": "2026-09-20T00:00:00Z"},
        "filters": [{"field": "account.plan", "op": "neq", "value": "free"}],
        "breakdown": "person.first_touch_channel",
    });
    check(&w, "filters and breakdown", &q, NS_TOUCAN).await;
    for order in ["strict", "any_order"] {
        check(
            &w,
            &format!("filters and breakdown {order}"),
            &with(q.clone(), json!({"order": order})),
            NS_TOUCAN,
        )
        .await;
    }
    // A breakdown by an event column and by a property, on accounts and visitors.
    for (unit, field) in [
        ("account", "country"),
        ("visitor", "device_type"),
        ("user", "properties.source"),
    ] {
        let q = with(
            funnel(
                steps(&["signup", "purchase"]),
                "30d",
                unit,
                "ordered",
                from,
                to,
            ),
            json!({"breakdown": field}),
        );
        check(&w, &format!("breakdown {field}"), &q, NS_TOUCAN).await;
    }
    // Another namespace sees none of it.
    let r = check(
        &w,
        "quince",
        &funnel(
            steps(&["signup", "purchase"]),
            "30d",
            "user",
            "ordered",
            from,
            to,
        ),
        fixture::NS_QUINCE,
    )
    .await;
    assert!(counts(&r)[0] > 0);
}
