//! Due buckets and multi-membership groups through the real Tasks query routes.
use crate::support::{
    http::Api,
    member,
    query::{create, keys, ok, query},
    user,
};
use jiff::{ToSpan, civil::Date, tz::TimeZone};
use proptest::test_runner::{Config, RngSeed, TestRunner};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use wrapt_core::time::Timestamp;
use wrapt_tasks_api::Task;

const BUCKETS: &[&str] = &[
    "overdue",
    "today",
    "this_week",
    "next_week",
    "later",
    "earlier",
];

fn due_bucket(today: Date, due: Option<Date>, closed: bool) -> Option<&'static str> {
    let due = due?;
    let sunday = today
        .checked_add((6 - i64::from(today.weekday().to_monday_zero_offset())).days())
        .unwrap();
    Some(if due < today {
        if closed { "earlier" } else { "overdue" }
    } else if due == today {
        "today"
    } else if due <= sunday {
        "this_week"
    } else if due <= sunday.checked_add(7.days()).unwrap() {
        "next_week"
    } else {
        "later"
    })
}

async fn assert_due_buckets(app: &Api, tasks: &[(Task, Option<i64>)], name: &str, at: Timestamp) {
    app.fx.clock.set(at);
    app.fx.zones.set(user(1), name);
    let today = at.as_jiff().to_zoned(TimeZone::get(name).unwrap()).date();
    sqlx::query("UPDATE tasks.task SET due_date=$1::date + split_part(title,' ',2)::int WHERE due_date IS NOT NULL")
        .bind(today.to_string()).execute(app.fx.test.admin()).await.unwrap();
    let mut expected: BTreeMap<Option<&str>, Vec<String>> = BTreeMap::new();
    for (task, offset) in tasks {
        let due = offset.map(|d| today.checked_add(d.days()).unwrap());
        let closed = matches!(task.status.as_str(), "done" | "canceled");
        expected
            .entry(due_bucket(today, due, closed))
            .or_default()
            .push(task.key.clone());
    }
    let body = ok(
        app,
        "tok-ann",
        json!({"completed_window":"all","group_by":{"field":"due","per_group_limit":200}}),
    )
    .await;
    let groups = body["groups"].as_array().unwrap();
    let order: Vec<Value> = BUCKETS
        .iter()
        .filter(|b| expected.contains_key(&Some(**b)))
        .map(|b| json!(b))
        .chain(std::iter::once(Value::Null))
        .collect();
    assert_eq!(
        groups.iter().map(|g| g["key"].clone()).collect::<Vec<_>>(),
        order,
        "{name} {at}"
    );
    assert_eq!(groups.len(), expected.len());
    for group in groups {
        let mut actual = keys(group);
        actual.sort();
        let mut wanted = expected[&group["key"].as_str()].clone();
        wanted.sort();
        assert_eq!(actual, wanted, "{name} {at} bucket {}", group["key"]);
        assert_eq!(group["count"], wanted.len());
        assert!(group["next_cursor"].is_null());
    }
}

#[test]
fn due_buckets_match_the_local_reference_for_fixed_boundaries_and_24_random_cases() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let app = rt.block_on(Api::new());
    app.fx.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    let mut tasks = Vec::new();
    for offset in -15..15 {
        for status in ["todo", "done", "canceled"] {
            let mut input = json!({"title":format!("day {offset} {status}"),"status":status,"due_date":"2026-10-24"});
            if status == "canceled" {
                input["cancel_reason"] = json!("obsolete");
            }
            tasks.push((rt.block_on(create(&app, input)), Some(offset)));
        }
    }
    tasks.push((
        rt.block_on(create(&app, json!({"title":"No due date"}))),
        None,
    ));
    let zones = [
        "UTC",
        "Pacific/Kiritimati",
        "Pacific/Pago_Pago",
        "Europe/Berlin",
        "America/New_York",
        "Australia/Lord_Howe",
    ];
    for name in &zones[..3] {
        for at in [
            "2026-10-24T10:30:00Z",
            "2026-10-25T12:00:00Z",
            "2026-10-26T12:00:00Z",
        ] {
            rt.block_on(assert_due_buckets(&app, &tasks, name, at.parse().unwrap()));
        }
    }
    let mut runner = TestRunner::new(Config {
        cases: 24,
        rng_seed: RngSeed::Fixed(20_261_024),
        failure_persistence: None,
        ..Config::default()
    });
    runner
        .run(
            &(0usize..zones.len(), 0i64..(5 * 366 * 86_400)),
            |(zone, seconds)| {
                let at = "2025-01-01T00:00:00Z"
                    .parse::<jiff::Timestamp>()
                    .unwrap()
                    .checked_add(seconds.seconds())
                    .unwrap();
                rt.block_on(assert_due_buckets(
                    &app,
                    &tasks,
                    zones[zone],
                    Timestamp::from_jiff(at),
                ));
                Ok(())
            },
        )
        .unwrap();
}

#[tokio::test]
async fn due_group_keys_accept_bucket_names_and_null_but_reject_unknown_names() {
    let app = Api::new().await;
    app.fx.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    let later = create(&app, json!({"title":"Future","due_date":"2027-01-01"})).await;
    let none = create(&app, json!({"title":"No date"})).await;
    for (key, expected) in [(json!("later"), later.key), (Value::Null, none.key)] {
        let body = ok(
            &app,
            "tok-ann",
            json!({"group_by":{"field":"due","group_key":key}}),
        )
        .await;
        assert_eq!(body["groups"].as_array().unwrap().len(), 1);
        assert_eq!(body["groups"][0]["key"], key);
        assert_eq!(keys(&body["groups"][0]), [expected]);
    }
    let error = query(
        &app,
        "tok-ann",
        json!({"group_by":{"field":"due","group_key":"soon"}}),
    )
    .await;
    assert_eq!(error.code(), "invalid_query");
}

#[tokio::test]
async fn label_groups_repeat_enriched_rows_count_nulls_and_continue_only_the_selected_label() {
    let app = Api::new().await;
    let parent = create(&app, json!({"title":"Parent"})).await;
    let task = create(
        &app,
        json!({"title":"A repeated","parent":parent.key,"labels":["alpha","Beta"]}),
    )
    .await;
    let counted = create(
        &app,
        json!({"title":"A with children","labels":["alpha","Beta"]}),
    )
    .await;
    let child = create(
        &app,
        json!({"title":"Child","parent":counted.key,"status":"done"}),
    )
    .await;
    let a = create(&app, json!({"title":"B alpha","labels":["alpha"]})).await;
    let b = create(&app, json!({"title":"C beta","labels":["Beta"]})).await;
    let none = create(&app, json!({"title":"D none"})).await;
    let body = ok(
        &app,
        "tok-ann",
        json!({"sort":[{"field":"title"}],"group_by":{"field":"labels","per_group_limit":2}}),
    )
    .await;
    let groups = body["groups"].as_array().unwrap();
    assert_eq!(
        groups.iter().map(|g| g["key"].clone()).collect::<Vec<_>>(),
        [json!("alpha"), json!("Beta"), Value::Null]
    );
    for (group, next) in groups[..2].iter().zip([a.key, b.key]) {
        assert_eq!(group["count"], 3);
        let row = &group["items"][0];
        assert_eq!(row["key"], task.key);
        assert_eq!(row["parent"], parent.key);
        assert_eq!(row["children"], json!({"total":0,"done":0}));
        assert_eq!(
            row["labels"]
                .as_array()
                .unwrap()
                .iter()
                .map(|l| l["name"].clone())
                .collect::<Vec<_>>(),
            [json!("alpha"), json!("Beta")]
        );
        let counted_row = &group["items"][1];
        assert_eq!(counted_row["key"], counted.key);
        assert_eq!(counted_row["children"], json!({"total":1,"done":1}));
        assert_eq!(counted_row["labels"], row["labels"]);
        let more = ok(&app, "tok-ann", json!({"sort":[{"field":"title"}],"group_by":{"field":"labels","per_group_limit":2,"group_key":group["key"]},"cursor":group["next_cursor"]})).await;
        assert_eq!(more["groups"].as_array().unwrap().len(), 1);
        assert_eq!(more["groups"][0]["key"], group["key"]);
        assert_eq!(more["groups"][0]["count"], 3);
        assert_eq!(keys(&more["groups"][0]), [next]);
        assert!(more["groups"][0]["next_cursor"].is_null());
    }
    assert_eq!(groups[2]["count"], 3);
    let nulls = ok(
        &app,
        "tok-ann",
        json!({"group_by":{"field":"labels","group_key":null}}),
    )
    .await;
    let mut actual = keys(&nulls["groups"][0]);
    actual.sort();
    let mut expected = vec![parent.key, child.key, none.key];
    expected.sort();
    assert_eq!(actual, expected);
}

#[tokio::test]
async fn parent_groups_use_numeric_key_order_and_hide_restricted_or_trashed_parents() {
    let app = Api::new().await;
    let first = create(&app, json!({"title":"First parent"})).await;
    // Cross the single-digit key boundary, where lexical order differs from numeric order.
    for i in 0..8 {
        create(&app, json!({"title":format!("Filler {i}")})).await;
    }
    let restricted = create(
        &app,
        json!({"title":"Restricted parent","visibility":"restricted"}),
    )
    .await;
    let trashed = create(&app, json!({"title":"Trashed parent"})).await;
    let mut children = Vec::new();
    for parent in [&first, &restricted, &trashed] {
        children.push(
            create(
                &app,
                json!({"title":format!("Child of {}",parent.key),"parent":parent.key}),
            )
            .await,
        );
    }
    app.fx
        .service
        .delete(&app.fx.cx(member(1)), &trashed.key, None)
        .await
        .unwrap();
    for (token, inside) in [("tok-ann", true), ("tok-bob", false)] {
        let request = json!({"filter":{"field":"title","op":"starts_with","value":"Child of"},"group_by":{"field":"parent"}});
        let body = ok(&app, token, request.clone()).await;
        let expected = if inside {
            vec![json!(first.key), json!(restricted.key), Value::Null]
        } else {
            vec![json!(first.key), Value::Null]
        };
        let groups = body["groups"].as_array().unwrap();
        assert_eq!(
            groups.iter().map(|g| g["key"].clone()).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(keys(&groups[0]), [children[0].key.clone()]);
        if inside {
            assert_eq!(keys(&groups[1]), [children[1].key.clone()]);
        }
        let nulls = groups.last().unwrap();
        assert_eq!(nulls["count"], if inside { 1 } else { 2 });
        for row in nulls["items"].as_array().unwrap() {
            assert!(row["parent"].is_null());
        }
        let mut selected = request;
        selected["group_by"]["group_key"] = Value::Null;
        let selected = ok(&app, token, selected).await;
        assert_eq!(selected["groups"], json!([nulls]));
    }
}
