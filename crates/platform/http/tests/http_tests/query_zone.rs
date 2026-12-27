//! Local-time relative values and module base filters against the widgets fixture.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use jiff::tz::TimeZone;
use serde_json::{Value, json};
use sqlx::Row;
use support::graph::{QueryDb, Seed, member, user};
use wrapt_core::ErrorCode;
use wrapt_core::query::{Filter, QueryRequest};
use wrapt_fixture_widgets::http::fields;
use wrapt_http::ApiError;
use wrapt_http::query::{
    QueryEnv, QueryResult, ResolvedRefs, RunInputs, RunOptions, build_page, compile_list, run,
    run_with,
};

#[tokio::test]
async fn query_zone_due_before_today_depends_on_the_viewers_zone() {
    let db = QueryDb::new().await;
    for date in ["2026-10-23", "2026-10-24", "2026-10-25"] {
        db.widget(Seed::new(date).due(date)).await;
    }
    let request: QueryRequest = serde_json::from_value(json!({
        "filter": {"field": "due_on", "op": "lt", "value": {"relative": "today"}},
        "sort": [{"field": "due_on"}]
    }))
    .unwrap();
    let q = fields().validate(&request, user(1)).unwrap();
    let viewer = member(user(1));
    let refs = ResolvedRefs::new();
    for (name, expected) in [
        ("Pacific/Kiritimati", vec!["2026-10-23", "2026-10-24"]),
        ("Pacific/Pago_Pago", vec![]),
        ("UTC", vec!["2026-10-23"]),
    ] {
        let zone = TimeZone::get(name).unwrap();
        let env = QueryEnv::new(
            &viewer,
            db.graph.registry(),
            "2026-10-24T10:30:00Z".parse().unwrap(),
            &refs,
        )
        .with_zone(&zone);
        let mut qb = compile_list(fields(), &q, &env, "w.title").unwrap();
        let mut tx = db.widgets_tx(user(1)).await;
        let rows = qb.build().fetch_all(&mut *tx).await.unwrap();
        let page = build_page(&q, &rows, &mut |row| row.try_get::<String, _>("title")).unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(page.items, expected, "{name}");
        let result = query_options(
            &db,
            &request,
            RunOptions {
                zone: Some(&zone),
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        assert_eq!(page_of(result).items, expected, "run_with in {name}");
    }
}

fn request(body: Value) -> QueryRequest {
    serde_json::from_value(body).unwrap()
}

fn filter(body: Value) -> Filter {
    serde_json::from_value(body).unwrap()
}

fn page_of(result: QueryResult<String>) -> wrapt_core::page::Page<String> {
    let QueryResult::Page(page) = result else {
        panic!("expected a flat page")
    };
    page
}

async fn query_options(
    db: &QueryDb,
    request: &QueryRequest,
    options: RunOptions<'_>,
) -> Result<QueryResult<String>, ApiError> {
    let viewer = member(user(1));
    let mut tx = db.widgets_tx(user(1)).await;
    let result = run_with(
        &mut tx,
        &db.graph,
        fields(),
        request,
        &RunInputs {
            principal: &viewer,
            me: user(1),
            now: "2026-10-24T10:30:00Z".parse().unwrap(),
        },
        options,
        "w.title",
        |row| row.try_get("title"),
    )
    .await;
    tx.rollback().await.unwrap();
    result
}

#[tokio::test]
async fn query_base_runs_a_maximum_request_with_its_own_full_depth_budget() {
    let db = QueryDb::new().await;
    db.widget(Seed::new("matches")).await;
    db.widget(Seed::new("base excludes")).await;
    db.widget(Seed::new("matches").status("doing")).await;
    let tree = |n: usize, condition: &Value| json!({"and": (0..n).map(|_| json!({"or": [{"and": [condition]}]})).collect::<Vec<_>>()});
    let request = request(
        json!({"filter": tree(20, &json!({"field": "status", "op": "eq", "value": "todo"})), "include_total": true}),
    );
    let base = filter(tree(
        6,
        &json!({"field": "title", "op": "eq", "value": "matches"}),
    ));
    let result = query_options(
        &db,
        &request,
        RunOptions {
            base_filter: Some(&base),
            ..RunOptions::default()
        },
    )
    .await
    .unwrap();
    let page = page_of(result);
    assert_eq!(page.items, ["matches"]);
    assert_eq!(page.total, Some(1));
}

#[tokio::test]
async fn query_base_and_request_both_restrict_lists_groups_totals_and_group_cursors() {
    let db = QueryDb::new().await;
    for seed in [
        Seed::new("todo high a").priority(3),
        Seed::new("todo high b").priority(2),
        Seed::new("doing high").status("doing").priority(2),
        Seed::new("base excludes").priority(1),
        Seed::new("request excludes").status("done").priority(3),
        Seed::new("restricted")
            .priority(3)
            .restricted_to(&[user(2).as_uuid()]),
        Seed::new("archived")
            .priority(3)
            .archived("2026-10-20T00:00:00Z"),
        Seed::new("deleted")
            .priority(3)
            .deleted("2026-10-20T00:00:00Z"),
    ] {
        db.widget(seed).await;
    }
    let base = filter(json!({"field": "priority", "op": "gte", "value": 2}));
    let options = RunOptions {
        base_filter: Some(&base),
        ..RunOptions::default()
    };
    let body = json!({"filter": {"field": "status", "op": "in", "value": ["todo", "doing"]}, "sort": [{"field": "title"}], "include_total": true});
    let mut flat = request(body.clone());
    let all = page_of(query_options(&db, &flat, options).await.unwrap());
    assert_eq!(all.items, ["doing high", "todo high a", "todo high b"]);
    assert_eq!(all.total, Some(3));
    flat.limit = wrapt_core::page::Limit::new(1).unwrap();
    let first = page_of(query_options(&db, &flat, options).await.unwrap());
    assert_eq!(first.items, ["doing high"]);
    assert_eq!(first.total, Some(3));
    assert!(first.next_cursor.is_some());

    let mut body = body;
    body["include_total"] = json!(false);
    body["group_by"] = json!({"field": "status", "per_group_limit": 1});
    let QueryResult::Grouped(groups) = query_options(&db, &request(body.clone()), options)
        .await
        .unwrap()
    else {
        panic!("expected groups")
    };
    assert_eq!(groups.groups.len(), 2);
    let todo = &groups.groups[0];
    assert_eq!(todo.key, json!("todo"));
    assert_eq!(todo.count, 2);
    assert_eq!(todo.items, ["todo high a"]);
    let doing = &groups.groups[1];
    assert_eq!(doing.key, json!("doing"));
    assert_eq!(doing.count, 1);
    assert_eq!(doing.items, ["doing high"]);
    body["group_by"]["group_key"] = json!("todo");
    body["cursor"] = json!(todo.next_cursor.as_ref().unwrap().as_str());
    let QueryResult::Grouped(more) = query_options(&db, &request(body), options).await.unwrap()
    else {
        panic!("expected groups")
    };
    assert_eq!(more.groups.len(), 1);
    assert_eq!(more.groups[0].count, 2);
    assert_eq!(more.groups[0].items, ["todo high b"]);
    assert!(more.groups[0].next_cursor.is_none());
}

#[tokio::test]
async fn query_base_archive_condition_lifts_archive_predicate_in_every_statement() {
    let db = QueryDb::new().await;
    db.widget(Seed::new("live")).await;
    db.widget(Seed::new("archived").archived("2026-10-20T00:00:00Z"))
        .await;
    db.widget(
        Seed::new("trashed")
            .archived("2026-10-20T00:00:00Z")
            .deleted("2026-10-21T00:00:00Z"),
    )
    .await;
    let base = filter(json!({"field": "archived_at", "op": "gt", "value": "2026-10-01T00:00:00Z"}));
    let options = RunOptions {
        base_filter: Some(&base),
        ..RunOptions::default()
    };
    let flat = page_of(
        query_options(&db, &request(json!({"include_total": true})), options)
            .await
            .unwrap(),
    );
    assert_eq!(flat.items, ["archived"]);
    assert_eq!(flat.total, Some(1));
    let QueryResult::Grouped(groups) = query_options(
        &db,
        &request(json!({"group_by": {"field": "status"}})),
        options,
    )
    .await
    .unwrap() else {
        panic!("expected groups")
    };
    assert_eq!(groups.groups.len(), 1);
    assert_eq!(groups.groups[0].count, 1);
    assert_eq!(groups.groups[0].items, ["archived"]);
}

#[tokio::test]
async fn query_base_cursor_is_valid_only_with_the_same_base() {
    let db = QueryDb::new().await;
    for title in ["a", "b", "c"] {
        db.widget(Seed::new(title).priority(3)).await;
    }
    let a = filter(json!({"field": "priority", "op": "gte", "value": 1}));
    let b = filter(json!({"field": "priority", "op": "gte", "value": 2}));
    let options = RunOptions {
        base_filter: Some(&a),
        ..RunOptions::default()
    };
    let mut request = request(json!({"sort": [{"field": "title"}], "limit": 1}));
    let first = page_of(query_options(&db, &request, options).await.unwrap());
    request.cursor = first.next_cursor;
    let second = page_of(query_options(&db, &request, options).await.unwrap());
    assert_eq!(second.items, ["b"]);
    for base in [Some(&b), None] {
        let err = query_options(
            &db,
            &request,
            RunOptions {
                base_filter: base,
                ..options
            },
        )
        .await
        .unwrap_err();
        assert_eq!(err.problem().code, ErrorCode::CursorMismatch);
    }
}

#[tokio::test]
async fn query_base_refs_are_resolved_with_the_same_visibility_rules_as_request_refs() {
    let db = QueryDb::new().await;
    let (gadget, key) = db.gadget("visible gadget").await;
    let (restricted, restricted_key) = db
        .gadget_with(
            "restricted gadget",
            wrapt_graph::Acl {
                visibility: wrapt_graph::Visibility::Restricted,
                principals: vec![user(2).as_uuid()],
                data_class: None,
            },
        )
        .await;
    db.widget(Seed::new("visible ref").gadget(gadget)).await;
    db.widget(Seed::new("hidden ref").gadget(restricted)).await;
    for (reference, expected) in [
        (key.to_string(), vec!["visible ref"]),
        (restricted_key.to_string(), vec![]),
        ("GD-99999".to_owned(), vec![]),
    ] {
        let base = filter(json!({"field": "gadget", "op": "eq", "value": reference}));
        let result = query_options(
            &db,
            &request(json!({"include_total": true})),
            RunOptions {
                base_filter: Some(&base),
                ..RunOptions::default()
            },
        )
        .await
        .unwrap();
        let page = page_of(result);
        assert_eq!(page.items, expected);
        assert_eq!(page.total, Some(expected.len() as u64));
    }
}

#[tokio::test]
async fn query_run_without_options_matches_run_with_defaults_including_cursors() {
    let db = QueryDb::new().await;
    for title in ["a", "b"] {
        db.widget(Seed::new(title).due("2026-10-23")).await;
    }
    let request = request(
        json!({"filter": {"field": "due_on", "op": "lt", "value": {"relative": "today"}}, "sort": [{"field": "title"}], "limit": 1, "include_total": true}),
    );
    let expected = query_options(&db, &request, RunOptions::default())
        .await
        .unwrap();
    let viewer = member(user(1));
    let mut tx = db.widgets_tx(user(1)).await;
    let actual = run(
        &mut tx,
        &db.graph,
        fields(),
        &request,
        &RunInputs {
            principal: &viewer,
            me: user(1),
            now: "2026-10-24T10:30:00Z".parse().unwrap(),
        },
        "w.title",
        |row| row.try_get::<String, _>("title"),
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
    assert_eq!(actual, expected);
}
