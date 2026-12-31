//! `GET /api/v1/search` through the assembled HTTP app (ADR-0011 D13, D14, D15): the documented
//! shape validated against the generated OpenAPI document, authentication and scope gates, every
//! parameter error, `Cache-Control: no-store`, and two end-to-end paths: a graph entity of the
//! widgets fixture indexed through its event, and a task created through the real tasks API.
//! Needs `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::{Value, json};
use support::search::{WidgetsSearch, create_widget, search_adapter};
use support::spec::Spec;
use support::{
    MAYA, TOM, TestApp, authenticate, body_json, build_on, config, create_fixture_sequences,
    grant_platform_roles, http_app, load_fixture_people, send, session_cx, sign_in, widgets,
};
use wrapt_app::ProcessRole;
use wrapt_core::principal::Role;
use wrapt_graph::Acl;
use wrapt_http::HttpApp;
use wrapt_http::ratelimit::RateQuota;
use wrapt_identity::CreatePat;
use wrapt_testkit::TestDb;

const SEARCH: &str = "/api/v1/search";

struct World {
    t: TestApp,
    app: HttpApp,
    provider: Arc<WidgetsSearch>,
    cookie: String,
}

/// The app with the widgets fixture and its search provider, the sequences, the registry synced
/// and Maya signed in. The `expensive` class is raised: these tests send many searches at once
/// (the class itself is `wrapt-http`'s and the MCP lane's business).
async fn world() -> World {
    let provider = WidgetsSearch::new();
    let test = TestDb::new().await.unwrap();
    grant_platform_roles(&test).await;
    let mut cfg = config(&test, &[]);
    cfg.http.rate_limits.expensive = RateQuota::new(1000, 1, 1000);
    let t = build_on(
        test,
        cfg,
        ProcessRole::Server,
        vec![widgets(), search_adapter(provider.clone())],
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
    let cookie = sign_in(&app, MAYA).await;
    World {
        t,
        app,
        provider,
        cookie,
    }
}

fn spec(t: &TestApp) -> Spec {
    Spec::new(&wrapt_app::http::document(&t.app).unwrap())
}

enum Who<'a> {
    Cookie(&'a str),
    Bearer(&'a str),
    Nobody,
}

fn get(path_and_query: &str, who: &Who<'_>) -> Request<Body> {
    let b = Request::builder().uri(path_and_query);
    let b = match who {
        Who::Cookie(cookie) => b.header(header::COOKIE, *cookie),
        Who::Bearer(token) => b.header(header::AUTHORIZATION, format!("Bearer {token}")),
        Who::Nobody => b,
    };
    b.body(Body::empty()).unwrap()
}

async fn search(w: &World, query: &str) -> (u16, Value, axum::http::HeaderMap) {
    let res = send(
        &w.app,
        get(&format!("{SEARCH}{query}"), &Who::Cookie(&w.cookie)),
        None,
    )
    .await;
    let status = res.status().as_u16();
    let headers = res.headers().clone();
    (status, body_json(res).await, headers)
}

async fn drain(t: &TestApp) {
    wrapt_testkit::events::drain(&t.app.platform.events, t.test.db())
        .await
        .unwrap();
}

fn refs_of(body: &Value) -> Vec<String> {
    body["groups"]
        .as_array()
        .unwrap()
        .iter()
        .flat_map(|g| g["items"].as_array().unwrap())
        .map(|h| h["ref"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn the_operation_is_in_the_servers_document_with_its_parameters() {
    let w = world().await;
    let doc = serde_json::to_value(wrapt_app::http::document(&w.t.app).unwrap()).unwrap();
    let op = &doc["paths"][SEARCH]["get"];
    assert_eq!(op["operationId"], "search_query");
    assert_eq!(op["tags"], json!(["search"]));
    assert_eq!(op["parameters"].as_array().unwrap().len(), 8);
}

#[tokio::test]
async fn the_project_parameter_resolves_through_the_registry() {
    let w = world().await;
    create_widget(&w.t, &w.provider, "Pilot week review", Acl::org()).await;
    drain(&w.t).await;
    // `all` and the Default project (a row with no project counts as Default while isolation is
    // off) find it; an unknown project is a 404 with a problem body
    for project in ["all", "default"] {
        let (status, body, _) = search(&w, &format!("?q=pilot&project={project}")).await;
        assert_eq!(status, 200, "{project}: {body}");
        assert_eq!(body["groups"].as_array().unwrap().len(), 1, "{project}");
    }
    let (status, body, _) = search(&w, "?q=pilot&project=nowhere").await;
    assert_eq!(status, 404, "{body}");
}

#[tokio::test]
async fn an_authenticated_search_returns_the_documented_shape() {
    let w = world().await;
    create_widget(&w.t, &w.provider, "Pilot week review", Acl::org()).await;
    create_widget(&w.t, &w.provider, "Pilot retrospective", Acl::org()).await;
    drain(&w.t).await;
    let doc = spec(&w.t);

    for query in [
        "?q=pilot&kinds=widget",
        "?q=pilot&kinds=widget&group=none&limit=1",
        "?q=pilot",
        "?q=nothing-matches-this-at-all",
    ] {
        let (status, body, headers) = search(&w, query).await;
        assert_eq!(status, 200, "{query}: {body}");
        doc.check("GET", SEARCH, 200, "application/json", &body);
        assert_eq!(
            headers.get(header::CACHE_CONTROL).unwrap(),
            "no-store",
            "{query}"
        );
    }

    let (_, body, _) = search(&w, "?q=pilot&kinds=widget").await;
    let groups = body["groups"].as_array().unwrap();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0]["kind"], "widget");
    assert_eq!(groups[0]["total_estimate"], 2);
    assert_eq!(groups[0]["next_cursor"], Value::Null);
    assert_eq!(body["next_cursor"], Value::Null);
    assert_eq!(body["truncated"], false);
    let hit = &groups[0]["items"][0];
    assert_eq!(hit["kind"], "widget");
    assert!(hit["ref"].as_str().unwrap().starts_with("WG-"));
    assert!(hit["title"].as_str().unwrap().contains("ilot"));
    assert!(hit["highlights"]["title"].is_array());
    assert!(hit["score"].as_f64().unwrap() > 0.0);

    let (_, flat, _) = search(&w, "?q=pilot&kinds=widget&group=none&limit=1").await;
    assert_eq!(flat["groups"].as_array().unwrap().len(), 1);
    assert_eq!(flat["groups"][0]["kind"], Value::Null);
    assert!(flat["next_cursor"].is_string(), "{flat}");
}

#[tokio::test]
async fn without_credentials_the_answer_is_401() {
    let w = world().await;
    let res = send(
        &w.app,
        get(&format!("{SEARCH}?q=pilot"), &Who::Nobody),
        None,
    )
    .await;
    assert_eq!(res.status(), 401);
    let body = body_json(res).await;
    assert_eq!(body["code"], "unauthenticated");
    spec(&w.t).check("GET", SEARCH, 401, "application/problem+json", &body);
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

#[tokio::test]
async fn a_token_needs_the_search_scope() {
    let w = world().await;
    create_widget(&w.t, &w.provider, "Pilot week review", Acl::org()).await;
    drain(&w.t).await;
    let doc = spec(&w.t);

    let tasks_only = pat_with(&w.t, Some(&["tasks:read"])).await;
    let res = send(
        &w.app,
        get(&format!("{SEARCH}?q=pilot"), &Who::Bearer(&tasks_only)),
        None,
    )
    .await;
    assert_eq!(res.status(), 403);
    let body = body_json(res).await;
    assert_eq!(body["code"], "forbidden");
    doc.check("GET", SEARCH, 403, "application/problem+json", &body);

    let scoped = pat_with(&w.t, Some(&["search:read"])).await;
    let res = send(
        &w.app,
        get(
            &format!("{SEARCH}?q=pilot&kinds=widget"),
            &Who::Bearer(&scoped),
        ),
        None,
    )
    .await;
    // The scope opens the endpoint; the token still reads no module, so it sees no hit.
    assert_eq!(res.status(), 200);
    let body = body_json(res).await;
    assert!(refs_of(&body).is_empty(), "{body}");
    doc.check("GET", SEARCH, 200, "application/json", &body);
}

#[tokio::test]
async fn parameter_errors_are_400_problems_with_the_pointer() {
    let w = world().await;
    create_widget(&w.t, &w.provider, "Pilot week review", Acl::org()).await;
    drain(&w.t).await;
    let (_, first, _) = search(&w, "?q=pilot&kinds=widget&group=none&limit=1").await;
    assert!(first["next_cursor"].is_null(), "one hit, one page: {first}");
    let doc = spec(&w.t);
    let cases: [(&str, &str); 11] = [
        ("", "/q"),
        ("?q=%20%20", "/q"),
        ("?q=a&kinds=", "/kinds"),
        ("?q=a&nope=1", "/nope"),
        ("?q=a&q=b", "/q"),
        ("?q=a&mode=hybrid", "/mode"),
        ("?q=a&group=kind&limit=21", "/limit"),
        ("?q=a&group=none&limit=101", "/limit"),
        ("?q=a&limit=0", "/limit"),
        ("?q=a&group=kind&cursor=abc", "/cursor"),
        ("?q=a&facets=%25%25", "/facets"),
    ];
    for (query, pointer) in cases {
        let (status, body, _) = search(&w, query).await;
        assert_eq!(status, 400, "{query}: {body}");
        assert_eq!(body["code"], "invalid_query", "{query}: {body}");
        assert_eq!(body["errors"][0]["pointer"], pointer, "{query}: {body}");
        doc.check("GET", SEARCH, 400, "application/problem+json", &body);
    }
}

#[tokio::test]
async fn a_cursor_from_another_query_is_refused_and_the_same_query_continues() {
    let w = world().await;
    for title in ["Pilot alpha", "Pilot beta", "Pilot gamma"] {
        create_widget(&w.t, &w.provider, title, Acl::org()).await;
    }
    drain(&w.t).await;

    let (_, page1, _) = search(&w, "?q=pilot&kinds=widget&group=none&limit=2").await;
    let cursor = page1["next_cursor"]
        .as_str()
        .expect("a second page")
        .to_owned();
    assert_eq!(refs_of(&page1).len(), 2);

    let (status, body, _) = search(
        &w,
        &format!("?q=pilot&kinds=widget&group=none&limit=2&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let rest = refs_of(&body);
    assert_eq!(rest.len(), 1);
    assert!(!refs_of(&page1).contains(&rest[0]));
    assert!(body["next_cursor"].is_null());

    let (status, body, _) = search(
        &w,
        &format!("?q=beta&kinds=widget&group=none&limit=2&cursor={cursor}"),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["code"], "cursor_mismatch");
    spec(&w.t).check("GET", SEARCH, 400, "application/problem+json", &body);

    let (status, body, _) = search(&w, "?q=pilot&kinds=widget&group=none&cursor=%25%25").await;
    assert_eq!(status, 400);
    assert_eq!(body["errors"][0]["pointer"], "/cursor");
}

#[tokio::test]
async fn facets_travel_as_base64url_json() {
    let w = world().await;
    create_widget(&w.t, &w.provider, "Pilot week review", Acl::org()).await;
    drain(&w.t).await;
    let filter = json!({"and": [{"field": "status", "op": "eq", "value": "open"}]});
    let facets = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&filter).unwrap());
    let (status, body, _) = search(&w, &format!("?q=pilot&kinds=widget&facets={facets}")).await;
    assert_eq!(status, 200, "{body}");
    // The fixture documents carry no `status` facet, so a status filter matches nothing.
    assert!(refs_of(&body).is_empty(), "{body}");
}

#[tokio::test]
async fn an_entity_is_found_after_its_event_and_hidden_from_who_may_not_see_it() {
    let w = world().await;
    let (_, public) = create_widget(&w.t, &w.provider, "Northwind pilot week", Acl::org()).await;
    let private = Acl {
        visibility: wrapt_graph::Visibility::Restricted,
        principals: vec![MAYA.as_uuid()],
        data_class: None,
    };
    let (_, secret) = create_widget(&w.t, &w.provider, "Northwind secret plan", private).await;

    // Before the event is consumed nothing is indexed.
    let (_, before, _) = search(&w, "?q=northwind&kinds=widget").await;
    assert!(refs_of(&before).is_empty(), "{before}");

    drain(&w.t).await;
    let (_, maya, _) = search(&w, "?q=northwind&kinds=widget").await;
    let mut found = refs_of(&maya);
    found.sort();
    let mut expected = vec![public.to_string(), secret.to_string()];
    expected.sort();
    assert_eq!(found, expected, "{maya}");

    let tom = sign_in(&w.app, TOM).await;
    let res = send(
        &w.app,
        get(
            &format!("{SEARCH}?q=northwind&kinds=widget"),
            &Who::Cookie(&tom),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    let body = body_json(res).await;
    assert_eq!(refs_of(&body), [public.to_string()], "{body}");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_task_created_through_the_tasks_api_is_found_by_a_typo() {
    let w = world().await;
    let csrf = authenticate(&w.t, &w.cookie).await.csrf_token.unwrap();
    let payload = serde_json::to_vec(&json!({"title": "Quarterly onboarding checklist"})).unwrap();
    let res = send(
        &w.app,
        Request::builder()
            .method("POST")
            .uri("/api/v1/tasks")
            .header(header::COOKIE, &w.cookie)
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &csrf)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::CONTENT_LENGTH, payload.len())
            .body(Body::from(payload))
            .unwrap(),
        None,
    )
    .await;
    assert_eq!(res.status(), 201);
    let created = body_json(res).await;
    let key = created["key"].as_str().unwrap().to_owned();

    drain(&w.t).await;
    let (status, body, _) = search(&w, "?q=onbaording&kinds=task").await;
    assert_eq!(status, 200, "{body}");
    spec(&w.t).check("GET", SEARCH, 200, "application/json", &body);
    assert_eq!(refs_of(&body), std::slice::from_ref(&key), "{body}");
    let hit = &body["groups"][0]["items"][0];
    assert_eq!(hit["kind"], "task");
    assert_eq!(hit["title"], "Quarterly onboarding checklist");
    assert_eq!(hit["chip"]["status"], "todo");

    // A token with `search:read` alone reads no module, so it finds nothing (the token holds no
    // `tasks` scope, so it cannot read tasks).
    let search_only = pat_with(&w.t, Some(&["search:read"])).await;
    let res = send(
        &w.app,
        get(
            &format!("{SEARCH}?q=onboarding&kinds=task"),
            &Who::Bearer(&search_only),
        ),
        None,
    )
    .await;
    assert_eq!(res.status(), 200);
    assert!(refs_of(&body_json(res).await).is_empty());

    // The key finds it too, and a delete removes it from the index.
    let (_, by_key, _) = search(&w, &format!("?q={key}&kinds=task")).await;
    assert_eq!(refs_of(&by_key), std::slice::from_ref(&key));
    let res = send(
        &w.app,
        Request::builder()
            .method("DELETE")
            .uri(format!("/api/v1/tasks/{key}"))
            .header(header::COOKIE, &w.cookie)
            .header(header::ORIGIN, support::APP_ORIGIN)
            .header("x-csrf-token", &csrf)
            .header(header::IF_MATCH, "\"1\"")
            .body(Body::empty())
            .unwrap(),
        None,
    )
    .await;
    assert!(res.status().is_success(), "{}", res.status());
    drain(&w.t).await;
    let (_, gone, _) = search(&w, "?q=onboarding&kinds=task").await;
    assert!(refs_of(&gone).is_empty(), "{gone}");
}
