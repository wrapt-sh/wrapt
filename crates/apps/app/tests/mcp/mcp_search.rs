//! The MCP tool `search.query` on the public listener of the assembled app (ADR-0011 D12, T6.2):
//! registration, scope visibility, the schema bounds, the lossless result budget in both
//! groupings, a maximal hit, boundary-sized results through the gateway and the shared
//! `expensive` bucket. Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::collections::BTreeSet;

use axum::http::StatusCode;
use serde_json::{Value, json};
use support::mcp::{call, list, ok_content, tool_names};
use support::search::{
    FixtureSearch, activity_widgets, create_widget, create_widget_docs, metering_gadgets,
    search_adapter,
};
use support::{
    MAYA, TestApp, body_json, build_on, config, create_fixture_sequences, grant_platform_roles,
    http_app, load_fixture_people, send, session_cx,
};
use wrapt_app::ProcessRole;
use wrapt_core::principal::Role;
use wrapt_graph::Acl;
use wrapt_http::HttpApp;
use wrapt_http::ratelimit::RateQuota;
use wrapt_identity::CreatePat;
use wrapt_search_api::{Anchor, DocAcl, Part, SearchDoc};
use wrapt_testkit::TestDb;

/// A `Host` the public listener accepts.
const HOST: &str = "localhost:5173";
/// The gateway's result budget.
const BUDGET: usize = 24_000;

struct World {
    t: TestApp,
    app: HttpApp,
    widgets: std::sync::Arc<FixtureSearch>,
    gadgets: std::sync::Arc<FixtureSearch>,
    token: String,
}

/// The app with the fixture widgets and gadgets registered as the platform modules `activity` and
/// `metering` (scopes name only platform modules, so a PAT can read only those), with their search
/// providers; the PAT reads `search` and both. `expensive` is the
/// quota of the `expensive` class: the default for the sharing test, raised for the others.
async fn world(expensive: Option<RateQuota>) -> World {
    let widgets_search = FixtureSearch::activity();
    let gadgets_search = FixtureSearch::metering();
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = expensive.unwrap_or(RateQuota::new(1000, 1, 1000));
    // The PAT's general class (20/s, burst 40) is not under test here; the paging and boundary
    // tests make well over 40 calls in quick succession, so it must not answer 429 first.
    cfg.http.rate_limits.token = RateQuota::new(1000, 1, 1000);
    let t = build_on(
        test,
        cfg,
        ProcessRole::Server,
        vec![
            activity_widgets(),
            metering_gadgets(),
            search_adapter(widgets_search.clone()),
            search_adapter(gadgets_search.clone()),
        ],
    )
    .await;
    create_fixture_sequences(&t.test).await;
    let cx = wrapt_core::Ctx::system("test", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(t.test.db(), &cx)
        .await
        .unwrap();
    load_fixture_people(&t).await;
    let app = http_app(&t);
    let token = pat_with(
        &t,
        Some(&[
            "search:read",
            "activity:read",
            "metering:read",
            "links:read",
        ]),
    )
    .await;
    World {
        t,
        app,
        widgets: widgets_search,
        gadgets: gadgets_search,
        token,
    }
}

async fn pat_with(t: &TestApp, scopes: Option<&[&str]>) -> String {
    t.app
        .platform
        .identity
        .tokens()
        .create(
            &session_cx(t, MAYA, Role::Admin, 60),
            CreatePat {
                name: "fixture".to_owned(),
                scopes: scopes.map(|list| list.iter().map(|s| s.parse().unwrap()).collect()),
                expires_in_days: None,
            },
        )
        .await
        .unwrap()
        .token
}

async fn drain(t: &TestApp) {
    wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
}

/// `search_query` through the gateway with the world's PAT: the whole JSON-RPC body.
async fn search(w: &World, args: Value) -> Value {
    search_as(w, &w.token, args).await
}

async fn search_as(w: &World, token: &str, args: Value) -> Value {
    let res = send(&w.app, call(HOST, Some(token), "search_query", args), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    body_json(res).await
}

fn is_tool_error(body: &Value) -> bool {
    body["result"]["isError"] == true
}

fn error_code(body: &Value) -> String {
    let text = body["result"]["content"][0]["text"].as_str().unwrap();
    let doc: Value = serde_json::from_str(text).unwrap();
    doc["code"].as_str().unwrap().to_owned()
}

/// The characters of the compact JSON of a structured result, as the gateway counts them.
fn chars(value: &Value) -> usize {
    serde_json::to_string(value).unwrap().chars().count()
}

fn refs(result: &Value) -> Vec<String> {
    result["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

/// A title of exactly `len` characters (at most 500) that contains the word `pilot` many times.
fn long_title(len: usize) -> String {
    let mut title = "pilot notes ".repeat(len / 12 + 1);
    title.truncate(len);
    title
}

/// Words of 17 characters, so that a snippet of 24 words reaches its 400-character cap.
fn long_body() -> String {
    (0..60)
        .map(|i| format!("pilotwordnumber{:02}", i % 100))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Twelve words of 52 characters: a snippet of eight reaches the 400-character cap.
fn wide_body() -> String {
    (0..12)
        .map(|i| format!("{i:x>52}"))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Seeds `n` widgets whose titles are `base_len`, `base_len + 1`, … characters long, each with
/// a long body, so that a handful of hits fill the budget.
async fn seed_widgets(w: &World, n: usize, base_len: usize) -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    for i in 0..n {
        let title = long_title(base_len + i);
        let (_, reference) = create_widget_docs(&w.t, &w.widgets, &title, Acl::org(), |acl| {
            vec![
                SearchDoc::main(title.clone(), acl)
                    .with_subtitle("s".repeat(200))
                    .with_body(long_body()),
            ]
        })
        .await;
        all.insert(reference.to_string());
    }
    drain(&w.t).await;
    all
}

// ---------------------------------------------------------------- registration and visibility

#[tokio::test]
async fn the_tool_is_registered_loaded_up_front_and_listed_for_a_pat_with_the_scope() {
    let w = world(None).await;
    let res = send(&w.app, list(HOST, Some(&w.token)), None).await;
    assert_eq!(res.status(), StatusCode::OK);
    let body = body_json(res).await;
    assert_eq!(
        tool_names(&body),
        [
            "links_list",
            // A person's PAT holds `plugins:read` implicitly (ADR-0115 A3, narrowed to people).
            "plugins_list",
            "search_query",
            "wrapt_get",
            "wrapt_whoami"
        ]
    );
    let tool = body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "search_query")
        .unwrap();
    assert_eq!(tool["_meta"]["anthropic/alwaysLoad"], true, "{tool}");
    assert!(tool["description"].as_str().unwrap().chars().count() <= 1000);
    assert!(tool["inputSchema"]["allOf"][0]["if"].is_object(), "{tool}");
    assert_eq!(tool["inputSchema"]["required"], json!(["q"]));
}

#[tokio::test]
async fn a_pat_with_the_scope_gets_hits_and_one_without_never_sees_the_tool() {
    let w = world(None).await;
    create_widget(&w.t, &w.widgets, "Pilot week review", Acl::org()).await;
    drain(&w.t).await;
    let body = search(&w, json!({"q": "pilot"})).await;
    assert!(!is_tool_error(&body), "{body}");
    let result = ok_content(&body);
    assert_eq!(refs(result).len(), 1, "{result}");
    assert_eq!(
        result["groups"][0]["kind"],
        Value::Null,
        "group=none by default"
    );
    assert_eq!(result["truncated"], false);
    assert_eq!(
        result["groups"][0]["items"][0]["title"],
        "Pilot week review"
    );

    // `search:read` plus a module scope that exists in the app opens the tool as well.
    let scoped = pat_with(&w.t, Some(&["search:read", "tasks:read"])).await;
    let res = send(&w.app, list(HOST, Some(&scoped)), None).await;
    assert!(tool_names(&body_json(res).await).contains(&"search_query".to_owned()));

    // Without `search:read` the tool is not listed and a call is the unknown-tool error.
    let tasks_only = pat_with(&w.t, Some(&["tasks:read"])).await;
    let res = send(&w.app, list(HOST, Some(&tasks_only)), None).await;
    assert!(!tool_names(&body_json(res).await).contains(&"search_query".to_owned()));
    let hidden = search_as(&w, &tasks_only, json!({"q": "pilot"})).await;
    assert_eq!(hidden["error"]["code"], -32602, "{hidden}");
}

// ---------------------------------------------------------------- the schema bounds

#[tokio::test]
async fn the_advertised_limits_are_accepted_and_one_past_them_is_refused_by_the_schema() {
    let w = world(None).await;
    create_widget(&w.t, &w.widgets, "Pilot week review", Acl::org()).await;
    drain(&w.t).await;
    let cases = [
        (json!({"q": "pilot"}), true),
        (json!({"q": "pilot", "limit": 1}), true),
        (json!({"q": "pilot", "limit": 100}), true),
        (json!({"q": "pilot", "group": "none", "limit": 100}), true),
        (json!({"q": "pilot", "limit": 101}), false),
        (json!({"q": "pilot", "limit": 0}), false),
        (json!({"q": "pilot", "group": "kind", "limit": 20}), true),
        (json!({"q": "pilot", "group": "kind", "limit": 1}), true),
        (json!({"q": "pilot", "group": "kind", "limit": 21}), false),
        (json!({"q": "pilot", "group": "kind"}), true),
        (
            json!({"q": "pilot", "group": "kind", "cursor": "abc"}),
            false,
        ),
        (json!({"q": "pilot", "mode": "lexical"}), true),
        (json!({"q": "pilot", "mode": "hybrid"}), false),
        (json!({"q": "   "}), false),
        (json!({"q": "x".repeat(201)}), false),
        (json!({"q": "pilot", "kinds": []}), false),
        (json!({"q": "pilot", "kinds": ["Widget"]}), false),
        (json!({"q": "pilot", "kinds": ["widget"]}), true),
        (json!({"q": "pilot", "extra": 1}), false),
        (
            json!({"q": "pilot", "facets": {"and": [{"field": "status", "op": "eq", "value": "open"}]}}),
            true,
        ),
        (
            json!({"q": "pilot", "facets": {"and": [{"field": "status", "op": "in", "value": ["open", "done"]}]}}),
            true,
        ),
        (
            json!({"q": "pilot", "facets": {"and": [{"field": "status", "op": "eq", "value": ["open"]}]}}),
            false,
        ),
        (
            json!({"q": "pilot", "facets": {"and": [{"field": "status", "op": "in", "value": "open"}]}}),
            false,
        ),
        (
            json!({"q": "pilot", "facets": {"and": [{"field": "Status", "op": "eq", "value": 1}]}}),
            false,
        ),
        (json!({"q": "pilot", "facets": {"and": []}}), false),
    ];
    for (args, accepted) in cases {
        let body = search(&w, args.clone()).await;
        if accepted {
            assert!(!is_tool_error(&body), "{args}: {body}");
        } else {
            assert!(is_tool_error(&body), "{args}: {body}");
            assert_eq!(error_code(&body), "validation_failed", "{args}: {body}");
        }
    }
}

// ---------------------------------------------------------------- the budget, group=none

#[tokio::test]
async fn a_budget_limited_flat_list_continues_without_loss_or_repeats() {
    let w = world(None).await;
    let all = seed_widgets(&w, 60, 400).await;
    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0;
    let mut cut_pages = 0;
    loop {
        let mut args = json!({"q": "pilot", "kinds": ["widget"], "limit": 100});
        if let Some(c) = &cursor {
            args["cursor"] = json!(c);
        }
        let body = search(&w, args).await;
        assert!(!is_tool_error(&body), "{body}");
        let result = ok_content(&body);
        assert!(chars(result) <= BUDGET, "{} chars", chars(result));
        seen.extend(refs(result));
        pages += 1;
        assert!(pages < 40, "no end in sight");
        cursor = result["next_cursor"].as_str().map(str::to_owned);
        if result["truncated"] == true {
            cut_pages += 1;
            assert!(cursor.is_some(), "a cut page always continues: {result}");
            assert!(!refs(result).is_empty());
        }
        if cursor.is_none() {
            assert_eq!(result["truncated"], false, "the last page is not cut");
            break;
        }
    }
    assert!(
        cut_pages >= 2,
        "the budget cut {cut_pages} pages of {pages}"
    );
    let unique: BTreeSet<String> = seen.iter().cloned().collect();
    assert_eq!(unique.len(), seen.len(), "a hit came twice: {seen:?}");
    assert_eq!(unique, all, "every hit exactly once");
}

// ---------------------------------------------------------------- the budget, group=kind

#[tokio::test]
async fn budget_limited_groups_continue_through_their_own_cursors_without_loss() {
    let w = world(None).await;
    let widgets_seeded = seed_widgets(&w, 24, 380).await;
    let mut all = widgets_seeded;
    for i in 0..24 {
        let (_, reference) =
            create_widget_docs(&w.t, &w.gadgets, &long_title(380 + i), Acl::org(), |acl| {
                vec![
                    SearchDoc::main(long_title(380 + i), acl)
                        .with_subtitle("s".repeat(200))
                        .with_body(long_body()),
                ]
            })
            .await;
        all.insert(reference.to_string());
    }
    drain(&w.t).await;

    let body = search(&w, json!({"q": "pilot", "group": "kind", "limit": 20})).await;
    assert!(!is_tool_error(&body), "{body}");
    let result = ok_content(&body);
    assert!(chars(result) <= BUDGET);
    assert_eq!(result["truncated"], true, "forty hits do not fit one page");
    assert_eq!(result["next_cursor"], Value::Null);
    let groups = result["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 2, "{result}");
    assert!(
        !groups[0]["items"].as_array().unwrap().is_empty()
            && groups[1]["items"].as_array().unwrap().is_empty(),
        "the cut is in the first group, the second comes empty: {result}"
    );
    for g in groups {
        assert!(g["next_cursor"].is_string(), "every group continues: {g}");
    }

    let mut seen = refs(result);
    for g in groups {
        let kind = g["kind"].as_str().unwrap().to_owned();
        let mut cursor = g["next_cursor"].as_str().map(str::to_owned);
        let mut guard = 0;
        while let Some(c) = cursor {
            guard += 1;
            assert!(guard < 40);
            let body = search(
                &w,
                json!({"q": "pilot", "kinds": [kind], "group": "none", "limit": 100, "cursor": c}),
            )
            .await;
            assert!(!is_tool_error(&body), "{body}");
            let page = ok_content(&body);
            assert!(chars(page) <= BUDGET);
            seen.extend(refs(page));
            cursor = page["next_cursor"].as_str().map(str::to_owned);
        }
    }
    let unique: BTreeSet<String> = seen.iter().cloned().collect();
    assert_eq!(unique.len(), seen.len(), "a hit came twice");
    assert_eq!(unique, all, "every hit exactly once");
}

/// A `group=kind` query can return exactly one group; trimming decides by the request's
/// grouping, not by the number of groups.
#[tokio::test]
async fn a_budget_limited_single_group_keeps_its_cursor_in_the_group() {
    let w = world(None).await;
    let all = seed_widgets(&w, 30, 450).await;

    let body = search(&w, json!({"q": "pilot", "group": "kind", "limit": 20})).await;
    assert!(!is_tool_error(&body), "{body}");
    let result = ok_content(&body);
    assert!(chars(result) <= BUDGET);
    assert_eq!(
        result["truncated"], true,
        "twenty long hits do not fit: {result}"
    );
    let groups = result["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1, "{result}");
    assert!(
        groups[0]["next_cursor"].is_string(),
        "the group continues through its own cursor: {result}"
    );
    assert_eq!(result["next_cursor"], Value::Null, "{result}");

    let mut seen = refs(result);
    let kind = groups[0]["kind"].as_str().unwrap().to_owned();
    let mut cursor = groups[0]["next_cursor"].as_str().map(str::to_owned);
    let mut guard = 0;
    while let Some(c) = cursor {
        guard += 1;
        assert!(guard < 40);
        let body = search(
            &w,
            json!({"q": "pilot", "kinds": [kind], "group": "none", "limit": 100, "cursor": c}),
        )
        .await;
        assert!(!is_tool_error(&body), "{body}");
        let page = ok_content(&body);
        seen.extend(refs(page));
        cursor = page["next_cursor"].as_str().map(str::to_owned);
    }
    let unique: BTreeSet<String> = seen.iter().cloned().collect();
    assert_eq!(unique.len(), seen.len(), "a hit came twice");
    assert_eq!(unique, all, "every hit exactly once");
}

// ---------------------------------------------------------------- a maximal hit

#[tokio::test]
async fn a_hit_with_every_field_at_its_maximum_is_returned_first_in_both_modes() {
    let w = world(None).await;
    seed_widgets(&w, 20, 400).await;
    let segment = |i: u64, acl: DocAcl| {
        SearchDoc::main(long_title(500), acl)
            .with_part(
                Part::Segment,
                Some(Anchor::Segment {
                    t_ms: i * 1000,
                    end_ms: i * 1000 + 500,
                    speaker: Some("P-12".to_owned()),
                }),
            )
            .with_body(wide_body())
    };
    let (_, big) = create_widget_docs(&w.t, &w.widgets, &long_title(500), Acl::org(), |acl| {
        vec![
            SearchDoc::main(long_title(500), acl.clone())
                .with_subtitle("s".repeat(200))
                .with_body(wide_body())
                .with_facet("status", "x".repeat(100)),
            segment(10, acl.clone()),
            segment(20, acl.clone()),
            segment(30, acl),
        ]
    })
    .await;
    drain(&w.t).await;
    let key = big.to_string();
    for group in ["none", "kind"] {
        let body = search(&w, json!({"q": key, "group": group, "limit": 20})).await;
        assert!(!is_tool_error(&body), "{group}: {body}");
        let result = ok_content(&body);
        let first = &result["groups"][0]["items"][0];
        assert_eq!(first["ref"], key.as_str(), "{group}: {result}");
        let size = chars(first);
        assert!(size < 4000, "{group}: one hit is {size} characters");
        assert_eq!(first["title"].as_str().unwrap().chars().count(), 500);
        assert_eq!(first["subtitle"].as_str().unwrap().chars().count(), 200);
        assert_eq!(first["snippet"].as_str().unwrap().chars().count(), 400);
        assert_eq!(
            first["chip"]["status"].as_str().unwrap().chars().count(),
            100
        );
        assert_eq!(
            first["more_anchors"].as_array().unwrap().len(),
            2,
            "{first}"
        );
        assert!(chars(result) <= BUDGET);
    }
}

// ---------------------------------------------------------------- boundary-sized results

#[tokio::test]
async fn results_at_the_budget_boundary_pass_the_gateway_untouched_and_every_cursor_works() {
    let w = world(None).await;
    // A ladder of titles one character longer each, so that windows of consecutive hits have
    // sizes that differ by a few characters.
    seed_widgets(&w, 100, 300).await;

    // The cursor after each hit, one hit per call.
    let mut cursors: Vec<Option<String>> = vec![None];
    loop {
        let mut args = json!({"q": "pilot", "kinds": ["widget"], "limit": 1});
        if let Some(c) = cursors.last().unwrap() {
            args["cursor"] = json!(c);
        }
        let body = search(&w, args).await;
        let next = ok_content(&body)["next_cursor"].as_str().map(str::to_owned);
        if next.is_none() {
            break;
        }
        cursors.push(next);
    }
    assert!(cursors.len() >= 95, "{} cursors", cursors.len());

    // The tool's own value, called as the gateway would, to prove that the gateway adds nothing.
    let tool = wrapt_search::mcp_tools(wrapt_search::SearchDeps {
        db: w.t.app.platform.db.clone(),
        graph: w.t.app.platform.graph.clone(),
        projects: None,
    })
    .remove(0);
    let cx = session_cx(&w.t, MAYA, Role::Admin, 60);

    let mut best: Option<(usize, usize)> = None; // (gap, start)
    let mut cut_windows = 0;
    for (start, cursor) in cursors.iter().enumerate().take(80) {
        let mut args = json!({"q": "pilot", "kinds": ["widget"], "limit": 100});
        if let Some(c) = cursor {
            args["cursor"] = json!(c);
        }
        let body = search(&w, args.clone()).await;
        let result = ok_content(&body);
        let size = chars(result);
        assert!(size <= BUDGET);
        let direct = (tool.handler)(wrapt_mcp_api::ToolCall {
            cx: cx.clone(),
            args,
        })
        .await
        .unwrap()
        .value;
        assert_eq!(&direct, result, "the gateway changed the tool's result");
        if result["truncated"] == true {
            cut_windows += 1;
            let gap = BUDGET - size;
            if best.is_none_or(|(g, _)| gap < g) {
                best = Some((gap, start));
            }
            // The next hit would not have fitted: it is at least ~700 characters.
            assert!(gap < 4000);
            // Both cursors it returned are accepted by the next call.
            let next = result["next_cursor"].as_str().unwrap();
            let again = search(
                &w,
                json!({"q": "pilot", "kinds": ["widget"], "limit": 100, "cursor": next}),
            )
            .await;
            assert!(!is_tool_error(&again), "{again}");
        }
        // Enough windows, and one of them ends within a few characters of the budget.
        if cut_windows >= 20 && best.is_some_and(|(g, _)| g <= 40) {
            break;
        }
    }
    assert!(cut_windows >= 20, "{cut_windows} windows were cut");
    let (gap, start) = best.unwrap();
    // The best window lands within a few characters of the budget.
    assert!(gap <= 40, "the closest window is {gap} characters short");

    // The same window asked for exactly the hits that fit (no cut) passes untouched too, and
    // asking for one more is cut back to the same hits.
    let mut args = json!({"q": "pilot", "kinds": ["widget"], "limit": 100});
    if let Some(c) = &cursors[start] {
        args["cursor"] = json!(c);
    }
    let cut = search(&w, args.clone()).await;
    let n = refs(ok_content(&cut)).len();
    for (limit, truncated) in [(n, false), (n + 1, true)] {
        args["limit"] = json!(limit);
        let body = search(&w, args.clone()).await;
        let result = ok_content(&body);
        assert_eq!(refs(result), refs(ok_content(&cut)), "limit {limit}");
        assert_eq!(result["truncated"], truncated, "limit {limit}");
        let text = serde_json::to_string(result).unwrap();
        assert!(!text.contains('…'), "the gateway cut a string");
    }
}

// ---------------------------------------------------------------- the shared expensive bucket

#[tokio::test]
async fn mcp_and_rest_searches_share_the_expensive_bucket() {
    // ADR-0004's default is 5/s, burst 5, per principal. The burst is what is under test, so the
    // refill is one request an hour: the bucket cannot refill between calls on a loaded runner.
    let w = world(Some(RateQuota::new(1, 3600, 5))).await;
    create_widget(&w.t, &w.widgets, "Pilot week review", Acl::org()).await;
    drain(&w.t).await;
    let rest = |token: &str| {
        axum::http::Request::builder()
            .uri("/api/v1/search?q=pilot&kinds=widget")
            .header(axum::http::header::AUTHORIZATION, format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap()
    };
    // Three REST calls and two tool calls spend the burst of five.
    for _ in 0..3 {
        assert_eq!(send(&w.app, rest(&w.token), None).await.status(), 200);
    }
    for _ in 0..2 {
        let body = search(&w, json!({"q": "pilot"})).await;
        assert!(!is_tool_error(&body), "{body}");
    }
    // The sixth, over either door, is refused: the tool with `rate_limited`, REST with 429.
    let refused = search(&w, json!({"q": "pilot"})).await;
    assert!(is_tool_error(&refused), "{refused}");
    assert_eq!(error_code(&refused), "rate_limited");
    let text = refused["result"]["content"][0]["text"].as_str().unwrap();
    let doc: Value = serde_json::from_str(text).unwrap();
    assert_eq!(doc["retryable"], true, "{doc}");
    assert!(doc["hint"].as_str().unwrap().contains("retry in"), "{doc}");
    assert_eq!(send(&w.app, rest(&w.token), None).await.status(), 429);
    // The other tools are not charged.
    let res = send(
        &w.app,
        call(HOST, Some(&w.token), "wrapt_whoami", json!({})),
        None,
    )
    .await;
    assert!(!is_tool_error(&body_json(res).await));
}

// ---------------------------------------------------------------- the project argument

#[tokio::test]
async fn the_tool_takes_a_project_argument_with_isolation_off() {
    let w = world(None).await;
    create_widget(&w.t, &w.widgets, "Pilot week review", Acl::org()).await;
    drain(&w.t).await;

    // the schema declares it
    let res = send(&w.app, list(HOST, Some(&w.token)), None).await;
    let listed = body_json(res).await;
    let tool = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "search_query")
        .unwrap()
        .clone();
    assert!(tool["inputSchema"]["properties"]["project"].is_object());

    // `all` adds no filter; a row with no project counts as the Default project while off
    for project in ["all", "default"] {
        let body = search(&w, json!({"q": "pilot", "project": project})).await;
        assert!(!is_tool_error(&body), "{project}: {body}");
        assert_eq!(refs(ok_content(&body)).len(), 1, "{project}");
    }
    // an unknown project is not found, whoever asks
    let body = search(&w, json!({"q": "pilot", "project": "nowhere"})).await;
    assert!(is_tool_error(&body), "{body}");
    assert_eq!(error_code(&body), "not_found");
}
