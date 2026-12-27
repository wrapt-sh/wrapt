//! ADR-0031 queries through the real Tasks routes and the platform compiler.

use crate::support::{
    http::{Api as App, Reply, TASKS},
    member, user,
};
use serde_json::{Value, json};
use wrapt_core::time::{Clock, Timestamp};
use wrapt_tasks_api::{CreateTask, Task};

const QUERY: &str = "/api/v1/tasks:query";
const FIELDS: &[&str] = &[
    "title",
    "status",
    "status_category",
    "type",
    "priority",
    "priority_rank",
    "assignee",
    "creator",
    "labels",
    "due",
    "created_at",
    "updated_at",
    "completed_at",
    "canceled_at",
    "archived_at",
    "parent",
    "has_children",
    "blocked",
    "subscribed",
    "source_kind",
    "source_ref",
    "visibility",
    "custom.kind",
    "custom.surface",
    "custom.repos",
    "has_pr",
    "pr_state",
    "custom.expected_effect",
    "rank",
    "linked",
];
async fn create(app: &App, input: Value) -> Task {
    let input: CreateTask = serde_json::from_value(input).unwrap();
    app.fx
        .service
        .create(&app.fx.cx(member(1)), input)
        .await
        .unwrap()
}
async fn query(app: &App, token: &str, body: Value) -> Reply {
    app.call(token, "POST", QUERY, QUERY, &[], Some(body)).await
}
async fn ok(app: &App, body: Value) -> Value {
    let r = query(app, "tok-ann", body).await;
    assert_eq!(r.status, 200, "{}", r.body);
    r.body
}
fn keys(body: &Value) -> Vec<String> {
    body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["key"].as_str().unwrap().into())
        .collect()
}
fn condition(field: &str, op: &str, value: Value) -> Value {
    let mut c = json!({"field":field, "op":op});
    c["value"] = value;
    c
}

#[tokio::test]
async fn task_summary_visibility_is_projected_in_flat_and_grouped_results() {
    let app = App::new().await;
    let org = create(&app, json!({"title":"Fictional org task"})).await;
    let restricted = create(
        &app,
        json!({"title":"Fictional shared task", "visibility":"restricted", "principals":[user(2)]}),
    )
    .await;
    let hidden = create(
        &app,
        json!({"title":"Fictional private task", "visibility":"restricted"}),
    )
    .await;
    for group_by in [Value::Null, json!({"field":"status"})] {
        let r = query(&app, "tok-bob", json!({"group_by":group_by})).await;
        assert_eq!(r.status, 200, "{}", r.body);
        let rows: Vec<&Value> = if group_by.is_null() {
            r.body["items"].as_array().unwrap().iter().collect()
        } else {
            r.body["groups"]
                .as_array()
                .unwrap()
                .iter()
                .flat_map(|g| g["items"].as_array().unwrap())
                .collect()
        };
        assert_eq!(rows.len(), 2, "{}", r.body);
        assert_eq!(
            rows.iter().find(|r| r["key"] == org.key).unwrap()["visibility"],
            "org"
        );
        assert_eq!(
            rows.iter().find(|r| r["key"] == restricted.key).unwrap()["visibility"],
            "restricted"
        );
        assert!(rows.iter().all(|r| r["key"] != hidden.key));
    }
}

#[tokio::test]
async fn suggested_blockers_agree_in_filter_list_and_detail_until_accepted() {
    let app = App::new().await;
    let task = create(&app, json!({"title":"Ordinary task"})).await;
    let blocker = create(&app, json!({"title":"Potential blocker","mode":"suggest"})).await;
    let cx = app.fx.cx(member(1));
    app.fx
        .service
        .add_relation(
            &cx,
            &blocker.key,
            wrapt_tasks_api::NewRelation {
                kind: wrapt_tasks_api::RelationKind::Blocks,
                target: task.key.clone(),
            },
            None,
        )
        .await
        .unwrap();
    for expected in [false, true] {
        let filtered = app.list("tok-ann", "q=blocked%3Atrue").await;
        assert_eq!(filtered.status, 200, "{}", filtered.body);
        let list = app.list("tok-ann", "").await;
        assert_eq!(list.status, 200, "{}", list.body);
        let row = list.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["key"] == task.key)
            .unwrap();
        let detail = app.get("tok-ann", &task.key).await;
        assert_eq!(detail.status, 200);
        assert_eq!(
            (
                keys(&filtered.body).contains(&task.key),
                row["blocked"].as_bool().unwrap(),
                detail.body["blocked"].as_bool().unwrap()
            ),
            (expected, expected, expected),
            "filter, list row and detail must count the same open blockers",
        );
        if !expected {
            app.fx
                .service
                .accept(
                    &cx,
                    &blocker.key,
                    wrapt_tasks_api::AcceptSuggestion::default(),
                    None,
                )
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn registered_fields_filter_with_the_declared_operators() {
    let app = App::new().await;
    let parent = create(&app, json!({"title":"Parent", "priority":"low"})).await;
    let task = create(&app, json!({"title":"annual billing", "priority":"high", "assignee_id":user(1), "labels":["bug","billing"], "parent":parent.key, "due_date":"2026-11-01", "custom":{"kind":"bug","repos":["wrapt.example/unknown"]}})).await;
    sqlx::query("UPDATE tasks.task SET source_ref='M-1' WHERE id=$1")
        .bind(task.id.as_uuid())
        .execute(app.fx.test.admin())
        .await
        .unwrap();
    let at = app.fx.clock.now().to_string();
    let cases = [
        condition("title", "eq", json!(task.title)),
        condition("title", "starts_with", json!("annual")),
        condition("title", "contains", json!("BILLING")),
        condition("title", "neq", json!("Parent")),
        condition("status", "in", json!(["todo", "in_progress"])),
        condition("status", "not_in", json!(["done", "canceled"])),
        condition("status_category", "eq", json!("unstarted")),
        condition("type", "eq", json!("dev")),
        condition("priority", "eq", json!("high")),
        condition("priority_rank", "eq", json!(2)),
        condition("priority_rank", "lt", json!(3)),
        condition("priority_rank", "lte", json!(2)),
        condition("priority_rank", "gt", json!(1)),
        condition("priority_rank", "gte", json!(2)),
        condition("priority_rank", "between", json!([1, 3])),
        condition("assignee", "eq", json!("@me")),
        condition("creator", "eq", json!(user(1))),
        condition("labels", "contains_any", json!(["bug"])),
        condition("labels", "contains_all", json!(["bug", "billing"])),
        condition("labels", "contains_none", json!(["chore"])),
        condition("due", "eq", json!("2026-11-01")),
        condition("created_at", "eq", json!(at)),
        condition("updated_at", "eq", json!(at)),
        condition("completed_at", "is_null", Value::Null),
        condition("canceled_at", "is_null", Value::Null),
        condition("archived_at", "is_null", Value::Null),
        condition("parent", "eq", json!(parent.key)),
        condition("has_children", "eq", json!(false)),
        condition("blocked", "eq", json!(false)),
        condition("subscribed", "eq", json!(true)),
        condition("source_kind", "eq", json!("meeting")),
        condition("source_ref", "eq", json!("M-1")),
        condition("visibility", "eq", json!("org")),
        condition("custom.kind", "eq", json!("bug")),
        condition(
            "custom.repos",
            "contains_any",
            json!(["wrapt.example/unknown"]),
        ),
        condition("rank", "eq", json!(task.rank)),
    ];
    for c in cases {
        let body = ok(
            &app,
            json!({"filter":{"and":[condition("title","eq",json!(task.title)),c.clone()]}}),
        )
        .await;
        assert_eq!(keys(&body), std::slice::from_ref(&task.key), "{c}");
    }
    assert_eq!(
        keys(
            &ok(
                &app,
                json!({"filter":condition("labels","is_empty",Value::Null)})
            )
            .await
        ),
        std::slice::from_ref(&parent.key)
    );
    let ab = create(
        &app,
        json!({"title":"Experiment", "type":"ab", "custom":{"surface":"web"}}),
    )
    .await;
    assert_eq!(
        keys(
            &ok(
                &app,
                json!({"filter":condition("custom.surface","eq",json!("web"))})
            )
            .await
        ),
        [ab.key]
    );
    app.fx
        .service
        .add_relation(
            &app.fx.cx(member(1)),
            &task.key,
            serde_json::from_value(json!({"kind":"relates_to","target":parent.key})).unwrap(),
            None,
        )
        .await
        .unwrap();
    // ADR-0004 deliberately keeps linked conditions JSON-only.
    assert_eq!(keys(&ok(&app,json!({"filter":condition("linked","has",json!({"kind":"relates_to","ref":parent.key}))})).await), [task.key]);
}

#[tokio::test]
async fn adr_dsl_examples_and_free_text_use_the_tasks_registry() {
    let app = App::new().await;
    let ab = create(
        &app,
        json!({"title":"annual billing experiment", "type":"ab", "assignee_id":user(1)}),
    )
    .await;
    let dev = create(
        &app,
        json!({"title":"Checkout fix", "labels":["bug"],"custom":{"kind":"bug"}}),
    )
    .await;
    let cases = [
        (
            "q=type%3Aab%20status%3Atodo%2Cin_progress%20assignee%3A%40me",
            vec![ab.key.clone()],
        ),
        ("q=-labels%3Abug", vec![ab.key.clone()]),
        ("q=custom.kind%3Abug", vec![dev.key.clone()]),
        ("q=blocked%3Atrue", vec![]),
        (
            "q=has_children%3Afalse",
            vec![dev.key.clone(), ab.key.clone()],
        ),
        ("q=%22annual%20billing%22", vec![ab.key.clone()]),
    ];
    for (q, expected) in cases {
        let r = app.list("tok-ann", q).await;
        assert_eq!(r.status, 200, "{}", r.body);
        assert_eq!(keys(&r.body), expected, "{q}");
    }
    let r = app.list("tok-ann", "q=linked%3AT-1").await;
    assert_eq!(r.code(), "invalid_query");
}

#[tokio::test]
async fn custom_repos_accept_other_values_and_empty_or_absent_keys() {
    let app = App::new().await;
    let other = create(
        &app,
        json!({"title":"Other repo", "custom":{"repos":["new.example/repo","api"]}}),
    )
    .await;
    let empty = create(&app, json!({"title":"Empty repos", "custom":{"repos":[]}})).await;
    let absent = create(&app, json!({"title":"Absent repos"})).await;
    for op in ["contains_any", "contains_all"] {
        assert_eq!(
            keys(
                &ok(
                    &app,
                    json!({"filter":condition("custom.repos",op,json!(["new.example/repo"]))})
                )
                .await
            ),
            std::slice::from_ref(&other.key)
        );
        assert!(
            keys(
                &ok(
                    &app,
                    json!({"filter":condition("custom.repos",op,json!(["missing.example/repo"]))})
                )
                .await
            )
            .is_empty()
        );
    }
    assert_eq!(
        keys(
            &ok(
                &app,
                json!({"filter":condition("custom.repos","is_empty",Value::Null)})
            )
            .await
        ),
        [absent.key, empty.key]
    );
}

#[tokio::test]
async fn defaults_apply_each_completed_window_suggestions_and_lifecycle_overrides() {
    let app = App::new().await;
    app.fx
        .clock
        .set("2026-10-24T12:00:00Z".parse::<Timestamp>().unwrap());
    let open = create(&app, json!({"title":"Open"})).await;
    let suggested = create(&app, json!({"title":"Suggestion", "mode":"suggest"})).await;
    for status in ["done", "canceled"] {
        for age in [2, 10, 40] {
            let mut input = json!({"title":format!("{status} {age}"),"status":status});
            if status == "canceled" {
                input["cancel_reason"] = json!("obsolete");
            }
            let t = create(&app, input).await;
            sqlx::query("UPDATE tasks.task SET completed_at=CASE WHEN status='done' THEN $2::timestamptz - $3::int * interval '1 day' END,canceled_at=CASE WHEN status='canceled' THEN $2::timestamptz - $3::int * interval '1 day' END WHERE id=$1")
            .bind(t.id.as_uuid()).bind(app.fx.clock.now()).bind(age).execute(app.fx.test.admin()).await.unwrap();
        }
    }
    for (window, n) in [("1d", 1), ("7d", 3), ("14d", 5), ("30d", 5), ("all", 7)] {
        let b = ok(&app, json!({"completed_window":window})).await;
        assert_eq!(keys(&b).len(), n, "{window}");
        let r = app
            .list("tok-ann", &format!("completed_window={window}"))
            .await;
        assert_eq!(r.status, 200);
        assert_eq!(keys(&r.body).len(), n);
    }
    assert_eq!(keys(&ok(&app, json!({})).await).len(), 5);
    assert_eq!(
        keys(&ok(&app, json!({"include_suggested":true})).await).len(),
        6
    );
    assert_eq!(
        keys(
            &ok(
                &app,
                json!({"filter":condition("status","eq",json!("suggested"))})
            )
            .await
        ),
        [suggested.key]
    );
    assert_eq!(
        keys(
            &ok(
                &app,
                json!({"completed_window":"1d","filter":condition("status","eq",json!("done"))})
            )
            .await
        )
        .len(),
        3
    );
    app.fx
        .service
        .archive(&app.fx.cx(member(1)), &open.key, None)
        .await
        .unwrap();
    let b = ok(
        &app,
        json!({"filter":condition("archived_at","gte",json!("2026-01-01T00:00:00Z"))}),
    )
    .await;
    assert_eq!(keys(&b), [open.key]);
    assert_eq!(keys(&ok(&app,json!({"completed_window":"1d","filter":condition("completed_at","gte",json!("2020-01-01T00:00:00Z"))})).await).len(),3);
}

#[tokio::test]
async fn invalid_queries_list_all_fields_and_reject_unknown_members_and_options() {
    let app = App::new().await;
    let r = query(
        &app,
        "tok-ann",
        json!({"filter":condition("missing","eq",json!(1))}),
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.code(), "invalid_query");
    let mut actual: Vec<_> = r.body["valid_fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    actual.sort_unstable();
    let mut expected = FIELDS.to_vec();
    expected.sort_unstable();
    assert_eq!(actual, expected);
    for body in [
        json!({"filter":{"and":[]}}),
        json!({"filter":{"or":[]}}),
        json!({"completed_window":"8d"}),
        json!({"include_suggested":"true"}),
    ] {
        let r = query(&app, "tok-ann", body).await;
        assert_eq!(r.code(), "invalid_query", "{}", r.body);
    }
    for q in [
        "completed_window=8d",
        "include_suggested=yes",
        "view=x&view=y",
        "unexpected=true",
        "limit=0",
    ] {
        assert_eq!(app.list("tok-ann", q).await.code(), "invalid_query", "{q}");
    }
    let r = query(&app, "tok-agent", json!({})).await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        app.list("tok-other-module", "").await.body["items"],
        json!([])
    );
    app.fx.gate(false).await;
    assert_eq!(query(&app, "tok-ann", json!({})).await.status, 503);
    assert_eq!(app.list("tok-ann", "").await.status, 503);
    // Lists preserve the same GET contract while adding Tasks options.
    assert_eq!(TASKS, "/api/v1/tasks");
}

#[tokio::test]
async fn sorting_grouping_and_source_kinds_follow_the_field_contract() {
    let app = App::new().await;
    let a=create(&app,json!({"title":"A", "priority":"urgent", "assignee_id":user(1),"due_date":"2026-10-30", "custom":{"kind":"bug"}})).await;
    let b = create(
        &app,
        json!({"title":"B", "type":"ab", "custom":{"surface":"web"}}),
    )
    .await;
    for field in [
        "title",
        "priority_rank",
        "due",
        "created_at",
        "updated_at",
        "completed_at",
        "canceled_at",
        "archived_at",
        "rank",
    ] {
        let first = ok(&app, json!({"sort":[{"field":field}],"limit":1})).await;
        let rest = ok(
            &app,
            json!({"sort":[{"field":field}],"limit":1,"cursor":first["next_cursor"]}),
        )
        .await;
        let mut found = keys(&first);
        found.extend(keys(&rest));
        found.sort();
        let mut expected = vec![a.key.clone(), b.key.clone()];
        expected.sort();
        assert_eq!(found, expected, "{field}");
    }
    for field in [
        "status",
        "status_category",
        "type",
        "priority",
        "assignee",
        "due",
        "labels",
        "parent",
        "source_kind",
        "custom.kind",
        "custom.surface",
    ] {
        let grouped = ok(&app, json!({"group_by":{"field":field}})).await;
        assert_eq!(
            grouped["groups"]
                .as_array()
                .unwrap()
                .iter()
                .map(|g| g["count"].as_u64().unwrap())
                .sum::<u64>(),
            2,
            "{field}"
        );
    }
    for field in [
        "status",
        "priority",
        "type",
        "assignee",
        "creator",
        "labels",
        "has_children",
        "blocked",
        "subscribed",
        "source_ref",
        "custom.kind",
        "custom.surface",
        "custom.repos",
        "visibility",
        "parent",
        "source_kind",
    ] {
        let r = query(&app, "tok-bob", json!({"sort":[{"field":field}]})).await;
        assert_eq!(r.code(), "invalid_query", "{field}");
    }
    for field in [
        "title",
        "creator",
        "has_children",
        "blocked",
        "subscribed",
        "source_ref",
        "custom.repos",
        "visibility",
        "rank",
        "priority_rank",
        "created_at",
        "updated_at",
        "completed_at",
        "canceled_at",
        "archived_at",
    ] {
        assert_eq!(
            query(&app, "tok-bob", json!({"group_by":{"field":field}}))
                .await
                .code(),
            "invalid_query",
            "{field}"
        );
    }
    for (prefix, kind) in [
        ("M", "meeting"),
        ("L", "loop"),
        ("TH", "thread"),
        ("C", "crm"),
        ("P", "crm"),
        ("D", "crm"),
        ("N", "note"),
        ("T", "task"),
        ("AB", "ab"),
        ("X", "other"),
    ] {
        sqlx::query("UPDATE tasks.task SET source_ref=$2 WHERE id=$1")
            .bind(a.id.as_uuid())
            .bind(format!("{prefix}-12"))
            .execute(app.fx.test.admin())
            .await
            .unwrap();
        assert!(
            keys(
                &ok(
                    &app,
                    json!({"filter":condition("source_kind","eq",json!(kind))})
                )
                .await
            )
            .contains(&a.key)
        );
    }
}

#[tokio::test]
async fn viewer_scoped_filters_and_summaries_hide_related_content_outside_its_acl() {
    let app = App::new().await;
    let target = create(
        &app,
        json!({"title":"Visible target", "labels":["billing"]}),
    )
    .await;
    let child=create(&app,json!({"title":"Restricted child", "parent":target.key, "status":"done", "visibility":"restricted"})).await;
    let blocker = create(
        &app,
        json!({"title":"Restricted blocker", "visibility":"restricted"}),
    )
    .await;
    app.fx
        .service
        .add_relation(
            &app.fx.cx(member(1)),
            &blocker.key,
            serde_json::from_value(json!({"kind":"blocks","target":target.key})).unwrap(),
            None,
        )
        .await
        .unwrap();
    let parent = create(
        &app,
        json!({"title":"Restricted parent", "visibility":"restricted"}),
    )
    .await;
    let ordinary_child = create(&app, json!({"title":"Visible child", "parent":parent.key})).await;
    for (token, visible) in [("tok-bob", false), ("tok-ann", true)] {
        for field in ["has_children", "blocked"] {
            for value in [false, true] {
                let r=query(&app,token,json!({"filter":{"and":[condition("title","eq",json!(target.title)),condition(field,"eq",json!(value))]}})).await;
                assert_eq!(r.status, 200, "{}", r.body);
                assert_eq!(
                    keys(&r.body).len(),
                    usize::from(visible == value),
                    "{token} {field} {value}"
                );
            }
        }
        let r = query(
            &app,
            token,
            json!({"filter":condition("title","eq",json!(target.title))}),
        )
        .await;
        let row = &r.body["items"][0];
        assert_eq!(
            row["children"],
            json!({"total":u32::from(visible),"done":u32::from(visible)})
        );
        assert_eq!(row["blocked"], visible);
        assert_eq!(row["labels"][0]["name"], "billing");
        assert_eq!(row["labels"][0]["color"], "#6B7280");
        assert_eq!(row.as_object().unwrap().len(), 17, "with the project");
        let r = query(
            &app,
            token,
            json!({"filter":condition("title","eq",json!(ordinary_child.title))}),
        )
        .await;
        assert_eq!(
            r.body["items"][0]["parent"],
            if visible {
                json!(parent.key)
            } else {
                Value::Null
            }
        );
        let r = query(
            &app,
            token,
            json!({"filter":condition("parent","eq",json!(parent.key))}),
        )
        .await;
        assert_eq!(keys(&r.body).len(), usize::from(visible));
        // Counts and row projection behave identically inside grouped pages.
        let r=query(&app,token,json!({"filter":condition("title","eq",json!(target.title)),"group_by":{"field":"status"}})).await;
        assert_eq!(
            r.body["groups"][0]["items"][0]["children"]["total"],
            u32::from(visible)
        );
        assert_eq!(r.body["groups"][0]["items"][0]["blocked"], visible);
    }
    app.fx
        .service
        .delete(&app.fx.cx(member(1)), &child.key, None)
        .await
        .unwrap();
    app.fx
        .service
        .update(
            &app.fx.cx(member(1)),
            &blocker.key,
            serde_json::from_value(json!({"status":"done"})).unwrap(),
            None,
        )
        .await
        .unwrap();
    app.fx
        .service
        .delete(&app.fx.cx(member(1)), &parent.key, None)
        .await
        .unwrap();
    let r = ok(
        &app,
        json!({"filter":condition("title","eq",json!(target.title))}),
    )
    .await;
    assert_eq!(r["items"][0]["children"], json!({"total":0,"done":0}));
    assert_eq!(r["items"][0]["blocked"], false);
    let r = ok(
        &app,
        json!({"filter":condition("title","eq",json!(ordinary_child.title))}),
    )
    .await;
    assert!(r["items"][0]["parent"].is_null());
}

#[tokio::test]
async fn subscribed_filters_use_only_the_viewers_subscriptions() {
    let app = App::new().await;
    let ann = create(&app, json!({"title":"Ann subscription"})).await;
    let bob = create(&app, json!({"title":"Bob subscription"})).await;
    app.fx
        .service
        .unsubscribe(&app.fx.cx(member(1)), &bob.key)
        .await
        .unwrap();
    app.fx
        .service
        .subscribe(&app.fx.cx(member(2)), &bob.key)
        .await
        .unwrap();
    for (token, key) in [("tok-ann", ann.key), ("tok-bob", bob.key)] {
        let r = query(
            &app,
            token,
            json!({"filter":condition("subscribed","eq",json!(true))}),
        )
        .await;
        assert_eq!(keys(&r.body), [key]);
        let r = app.list(token, "q=subscribed%3Atrue").await;
        assert_eq!(keys(&r.body).len(), 1);
    }
}

#[tokio::test]
async fn cursor_pages_cover_120_tasks_once_and_keep_unmoved_rows_stable_during_writes() {
    let app = App::new().await;
    let mut tasks = Vec::new();
    for n in 0..120 {
        tasks.push(create(&app,json!({"title":format!("Task {n}"),"priority":(["none","low","medium","high"][n%4])})).await);
    }
    tasks.sort_by(|a, b| {
        let priority = |t: &Task| {
            if t.priority.as_i64() == 0 {
                5
            } else {
                t.priority.as_i64()
            }
        };
        (priority(a), &a.rank, a.id.as_uuid()).cmp(&(priority(b), &b.rank, b.id.as_uuid()))
    });
    let expected: Vec<_> = tasks.iter().map(|t| t.key.clone()).collect();
    let first = ok(&app, json!({"limit":25,"include_total":true})).await;
    assert_eq!(first["total"], 120);
    assert_eq!(keys(&first), expected[..25]);
    let inserted = create(
        &app,
        json!({"title":"Inserted before cursor","priority":"urgent"}),
    )
    .await;
    for index in [3, 40, 110] {
        app.fx
            .service
            .update(
                &app.fx.cx(member(1)),
                &tasks[index].key,
                serde_json::from_value(json!({"title":"Updated without moving"})).unwrap(),
                None,
            )
            .await
            .unwrap();
    }
    let mut got = keys(&first);
    let mut cursor = first["next_cursor"].clone();
    let mut pages = 1;
    while !cursor.is_null() {
        let p = ok(
            &app,
            json!({"limit":25,"cursor":cursor,"include_total":true}),
        )
        .await;
        assert_eq!(p["total"], 121);
        got.extend(keys(&p));
        cursor = p["next_cursor"].clone();
        pages += 1;
        assert!(pages <= 5);
    }
    assert_eq!(pages, 5);
    assert_eq!(got, expected);
    assert!(!got.contains(&inserted.key));
    for change in [
        json!({"sort":[{"field":"title"}]}),
        json!({"include_suggested":true}),
        json!({"completed_window":"all"}),
    ] {
        let mut request = change;
        request["cursor"] = first["next_cursor"].clone();
        assert_eq!(
            query(&app, "tok-ann", request).await.code(),
            "cursor_mismatch"
        );
    }
}

#[tokio::test]
async fn status_board_counts_cursors_and_column_continuation_follow_board_order() {
    let app = App::new().await;
    let statuses = [
        "backlog",
        "todo",
        "in_progress",
        "in_review",
        "done",
        "canceled",
        "suggested",
    ];
    for status in statuses {
        for n in 0..5 {
            let mut input = json!({"title":format!("{status} {n}"),"status":status});
            if status == "suggested" {
                input["mode"] = json!("suggest");
            }
            if status == "canceled" {
                input["cancel_reason"] = json!("obsolete");
            }
            create(&app, input).await;
        }
    }
    let board = ok(
        &app,
        json!({"include_suggested":true,"group_by":{"field":"status","per_group_limit":3}}),
    )
    .await;
    let groups = board["groups"].as_array().unwrap();
    assert_eq!(
        groups
            .iter()
            .map(|g| g["key"].as_str().unwrap())
            .collect::<Vec<_>>(),
        statuses
    );
    for g in groups {
        assert_eq!(g["count"], 5);
        assert_eq!(g["items"].as_array().unwrap().len(), 3);
        assert!(g["next_cursor"].is_string());
        let more=ok(&app,json!({"include_suggested":true,"group_by":{"field":"status","per_group_limit":3,"group_key":g["key"]},"cursor":g["next_cursor"]})).await;
        assert_eq!(more["groups"].as_array().unwrap().len(), 1);
        let rest = &more["groups"][0];
        assert_eq!(rest["key"], g["key"]);
        assert_eq!(rest["count"], 5);
        assert!(rest["next_cursor"].is_null());
        let mut ids: Vec<_> = g["items"]
            .as_array()
            .unwrap()
            .iter()
            .chain(rest["items"].as_array().unwrap())
            .map(|t| t["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids.len(), 5);
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 5);
    }
    assert_eq!(query(&app,"tok-ann",json!({"include_suggested":true,"group_by":{"field":"status"},"cursor":groups[0]["next_cursor"]})).await.code(),"invalid_query");
    assert_eq!(query(&app,"tok-ann",json!({"include_suggested":true,"group_by":{"field":"status","group_key":"todo"},"cursor":groups[0]["next_cursor"]})).await.code(),"cursor_mismatch");
    assert_eq!(
        query(
            &app,
            "tok-ann",
            json!({"group_by":{"field":"status"},"include_total":true})
        )
        .await
        .code(),
        "invalid_query"
    );
}

#[tokio::test]
async fn assignee_grouping_has_a_null_column_with_its_own_cursor_and_counts() {
    let app = App::new().await;
    for n in 0..4 {
        create(&app, json!({"title":format!("Unassigned {n}")})).await;
    }
    create(&app, json!({"title":"Assigned", "assignee_id":user(2)})).await;
    let board = ok(
        &app,
        json!({"group_by":{"field":"assignee","per_group_limit":2}}),
    )
    .await;
    assert_eq!(board["groups"][0]["key"], json!(user(2)));
    assert_eq!(board["groups"][0]["count"], 1);
    let null_group = &board["groups"][1];
    assert!(null_group["key"].is_null());
    assert_eq!(null_group["count"], 4);
    let more=ok(&app,json!({"group_by":{"field":"assignee","per_group_limit":2,"group_key":null_group["key"]},"cursor":null_group["next_cursor"]})).await;
    assert_eq!(more["groups"].as_array().unwrap().len(), 1);
    assert_eq!(more["groups"][0]["count"], 4);
    let first = keys(null_group);
    let last = keys(&more["groups"][0]);
    assert_eq!(first.len(), 2);
    assert_eq!(last.len(), 2);
    assert!(first.iter().all(|k| !last.contains(k)));
    assert!(more["groups"][0]["next_cursor"].is_null());
}

#[tokio::test]
async fn nullable_custom_arrays_treat_json_null_as_no_values() {
    let app = App::new().await;
    let task = create(
        &app,
        json!({"title":"Optional repositories", "custom":{"repos":null}}),
    )
    .await;
    assert_eq!(
        keys(
            &ok(
                &app,
                json!({"filter":condition("custom.repos","is_empty",Value::Null)})
            )
            .await
        ),
        [task.key]
    );
    for op in ["contains_any", "contains_all"] {
        assert!(
            keys(
                &ok(
                    &app,
                    json!({"filter":condition("custom.repos",op,json!(["repo.example"]))})
                )
                .await
            )
            .is_empty()
        );
    }
}

#[tokio::test]
async fn built_in_views_list_plain_queries_and_run_their_filters_and_options() {
    let app = App::new().await;
    app.fx.clock.set("2026-10-24T12:00:00Z".parse().unwrap());
    let open = create(
        &app,
        json!({"title":"Mine overdue", "assignee_id":user(1),"due_date":"2026-10-23"}),
    )
    .await;
    let other = app
        .fx
        .service
        .create(
            &app.fx.cx(member(2)),
            serde_json::from_value(json!({"title":"Other work"})).unwrap(),
        )
        .await
        .unwrap();
    let recent = create(&app, json!({"title":"Recently done","status":"done"})).await;
    let old = create(&app, json!({"title":"Old done","status":"done"})).await;
    sqlx::query(
        "UPDATE tasks.task SET completed_at=$2::timestamptz - interval '10 days' WHERE id=$1",
    )
    .bind(old.id.as_uuid())
    .bind(app.fx.clock.now())
    .execute(app.fx.test.admin())
    .await
    .unwrap();
    let canceled = create(
        &app,
        json!({"title":"Canceled","status":"canceled","cancel_reason":"obsolete"}),
    )
    .await;
    let suggested = create(&app, json!({"title":"Suggested","mode":"suggest"})).await;
    let dismissed = create(&app, json!({"title":"Dismissed","mode":"suggest"})).await;
    app.fx
        .service
        .dismiss(
            &app.fx.cx(member(1)),
            &dismissed.key,
            serde_json::from_value(json!({"reason":"dismissed"})).unwrap(),
            None,
        )
        .await
        .unwrap();
    app.fx
        .service
        .add_relation(
            &app.fx.cx(member(1)),
            &other.key,
            serde_json::from_value(json!({"kind":"blocks","target":open.key})).unwrap(),
            None,
        )
        .await
        .unwrap();
    let views = app
        .call(
            "tok-ann",
            "GET",
            "/api/v1/tasks/views",
            "/api/v1/tasks/views",
            &[],
            None,
        )
        .await;
    assert_eq!(views.status, 200, "{}", views.body);
    let views = views.body.as_array().unwrap();
    assert_eq!(
        views
            .iter()
            .map(|v| v["id"].as_str().unwrap())
            .collect::<Vec<_>>(),
        [
            "all_open",
            "my_assigned",
            "my_created",
            "my_subscribed",
            "suggested",
            "overdue",
            "due_today",
            "due_this_week",
            "blocked",
            "recently_completed",
            "canceled",
            "archived"
        ]
    );
    for v in views {
        let _: wrapt_core::query::QueryRequest =
            serde_json::from_value(v["query"].clone()).unwrap();
        assert!(v["layout"]["view"].is_string());
        assert!(v["layout"]["completed_window"].is_string());
        assert!(v["layout"]["include_suggested"].is_boolean());
        assert!(v["layout"]["properties"].is_array());
        let result = ok(&app, json!({"view":v["id"]})).await;
        let mut actual = keys(&result);
        actual.sort();
        let mut expected: Vec<_> = match v["id"].as_str().unwrap() {
            "all_open" => vec![open.key.clone(), other.key.clone()],
            "my_assigned" | "overdue" | "blocked" => vec![open.key.clone()],
            "my_created" | "my_subscribed" => vec![
                open.key.clone(),
                recent.key.clone(),
                old.key.clone(),
                canceled.key.clone(),
            ],
            "suggested" => vec![suggested.key.clone()],
            "due_today" | "due_this_week" => vec![],
            "recently_completed" => vec![recent.key.clone()],
            "canceled" => vec![canceled.key.clone()],
            "archived" => vec![dismissed.key.clone()],
            _ => unreachable!(),
        };
        expected.sort();
        assert_eq!(actual, expected, "{}", v["id"]);
        let uri = format!("view={}", v["id"].as_str().unwrap());
        let get = app.list("tok-ann", &uri).await;
        assert_eq!(get.status, 200);
        let mut from_get = keys(&get.body);
        from_get.sort();
        assert_eq!(from_get, expected);
        // The query/layout split also works without the built-in id.
        let mut wire = v["query"].clone();
        wire["completed_window"] = v["layout"]["completed_window"].clone();
        wire["include_suggested"] = v["layout"]["include_suggested"].clone();
        let mut standalone = keys(&ok(&app, wire).await);
        standalone.sort();
        assert_eq!(standalone, expected);
    }
    assert_eq!(
        keys(
            &ok(
                &app,
                json!({"view":"all_open","filter":condition("assignee","eq",json!("@me"))})
            )
            .await
        ),
        [open.key]
    );
    assert_eq!(
        query(&app, "tok-ann", json!({"view":"unknown"}))
            .await
            .code(),
        "invalid_query"
    );
    app.fx.gate(false).await;
    assert_eq!(
        app.call(
            "tok-ann",
            "GET",
            "/api/v1/tasks/views",
            "/api/v1/tasks/views",
            &[],
            None
        )
        .await
        .status,
        503
    );
}

#[tokio::test]
async fn client_filter_keeps_20_conditions_and_depth_three_under_overdue_defaults() {
    let app = App::new().await;
    app.fx.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    let matches = create(&app, json!({"title":"Matches","due_date":"2026-10-23"})).await;
    create(
        &app,
        json!({"title":"View excludes","due_date":"2026-10-25"}),
    )
    .await;
    create(
        &app,
        json!({"title":"Client excludes","due_date":"2026-10-23","priority":"high"}),
    )
    .await;
    let filter = |count| json!({"and":(0..count).map(|_| json!({"or":[{"and":[{"field":"priority","op":"eq","value":"none"}]}]})).collect::<Vec<_>>()});
    let body = ok(
        &app,
        json!({"view":"overdue","filter":filter(20),"include_total":true}),
    )
    .await;
    assert_eq!(keys(&body), [matches.key]);
    assert_eq!(body["total"], 1);
    let error = query(
        &app,
        "tok-ann",
        json!({"view":"overdue","filter":filter(21)}),
    )
    .await;
    assert_eq!(error.code(), "invalid_query");
    assert!(error.body.to_string().contains("20"), "{}", error.body);
}

#[tokio::test]
async fn completed_window_cursor_mismatches_when_fourteen_days_changes_to_thirty() {
    let app = App::new().await;
    for title in ["A", "B", "C"] {
        create(&app, json!({"title":title})).await;
    }
    let first = ok(&app, json!({"completed_window":"14d","limit":1})).await;
    assert!(first["next_cursor"].is_string());
    let same = query(
        &app,
        "tok-ann",
        json!({"completed_window":"14d","limit":1,"cursor":first["next_cursor"]}),
    )
    .await;
    assert_eq!(same.status, 200, "{}", same.body);
    let changed = query(
        &app,
        "tok-ann",
        json!({"completed_window":"30d","limit":1,"cursor":first["next_cursor"]}),
    )
    .await;
    assert_eq!(changed.code(), "cursor_mismatch");
}

#[tokio::test]
async fn query_body_preserves_platform_problem_codes_and_field_pointers() {
    let app = App::new().await;
    let unknown = query(&app, "tok-ann", json!({"surprise":true})).await;
    assert_eq!(unknown.code(), "unknown_field");
    assert_eq!(unknown.body["errors"][0]["pointer"], "/surprise");
    assert!(
        unknown.body["valid_fields"]
            .as_array()
            .unwrap()
            .contains(&json!("completed_window"))
    );
    let invalid = query(&app, "tok-ann", json!({"completed_window":"8d"})).await;
    assert_eq!(invalid.code(), "invalid_query");
    assert_eq!(invalid.body["errors"][0]["pointer"], "/completed_window");
    let malformed = app
        .run(
            QUERY,
            axum::http::Request::builder()
                .method("POST")
                .uri(QUERY)
                .header("Authorization", "Bearer tok-ann")
                .header("Content-Type", "application/json")
                .body(axum::body::Body::from("{"))
                .unwrap(),
        )
        .await;
    assert_eq!(malformed.code(), "malformed_request");
}
