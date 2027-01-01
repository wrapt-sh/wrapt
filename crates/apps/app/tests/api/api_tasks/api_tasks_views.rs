//! Saved Tasks views round-trip through shell and run through the composed Tasks routes.
use crate::support::{
    MAYA, TestApp, authenticate, body_json, build_on, config, http_app, load_fixture_people, send,
    sign_in,
};
use crate::tasks_form::{self, Tasks};
use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use serde_json::{Value, json};
use wrapt_app::ProcessRole;
use wrapt_core::{query::QueryRequest, time::Clock};
use wrapt_http::HttpApp;

async fn call(
    (t, tasks): (&TestApp, &Tasks),
    app: &HttpApp,
    cookie: &str,
    csrf: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut b = Request::builder()
        .method(method)
        .uri(path)
        .header(header::COOKIE, cookie);
    if method != "GET" {
        b = b
            .header(header::ORIGIN, crate::support::APP_ORIGIN)
            .header("x-csrf-token", csrf);
    }
    let request = match body {
        Some(value) => b
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&value).unwrap()))
            .unwrap(),
        None => b.body(Body::empty()).unwrap(),
    };
    let response = send(app, request, None).await;
    let status = response.status();
    let body = body_json(response).await;
    crate::support::spec::Spec::new(&tasks.document(t)).check(
        method,
        path.split('?').next().unwrap(),
        status.as_u16(),
        if status.is_client_error() || status.is_server_error() {
            "application/problem+json"
        } else {
            "application/json"
        },
        &body,
    );
    (status, body)
}

#[tokio::test]
async fn saved_tasks_view_preserves_plain_query_layout_options_and_runs_after_reload() {
    let test = tasks_form::database().await;
    crate::support::grant_platform_roles(&test).await;
    let cfg = config(&test, &[]);
    let t = build_on(test, cfg, ProcessRole::Server, vec![]).await;
    load_fixture_people(&t).await;
    let tasks = Tasks::start(&t).await;
    let cx = wrapt_core::Ctx::system("tasks.views.tests", t.clock.clone());
    t.app
        .platform
        .graph
        .sync_registry(&t.app.platform.db, &cx)
        .await
        .unwrap();
    let app = http_app(&t);
    let cookie = sign_in(&app, MAYA).await;
    let csrf = authenticate(&t, &cookie).await.csrf_token.unwrap();
    let mut expected = Vec::new();
    for (title, extra) in [
        ("Visible repo work", json!({})),
        ("Suggested repo work", json!({"mode":"suggest"})),
        ("Completed repo work", json!({"status":"done"})),
    ] {
        let mut input = json!({"title":title,"custom":{"repos":["outside-choices.example/repo"]}});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let (status, task) = call(
            (&t, &tasks),
            &app,
            &cookie,
            &csrf,
            "POST",
            "/api/v1/tasks",
            Some(input),
        )
        .await;
        assert_eq!(status, StatusCode::CREATED, "{task}");
        expected.push(task["key"].as_str().unwrap().to_owned());
        if task["status"] == "done" {
            sqlx::query("UPDATE tasks.task SET completed_at=$2::timestamptz - interval '20 days' WHERE id=$1")
                .bind(task["id"].as_str().unwrap().parse::<uuid::Uuid>().unwrap()).bind(t.clock.now()).execute(t.test.admin()).await.unwrap();
        }
    }
    let query = json!({"filter":{"field":"custom.repos","op":"contains_all","value":["outside-choices.example/repo"]}});
    let layout = json!({"completed_window":"30d","include_suggested":true,"view":"board"});
    let (status, saved) = call(
        (&t, &tasks),
        &app,
        &cookie,
        &csrf,
        "POST",
        "/api/v1/views",
        Some(json!({"collection":"tasks","name":"Repository board","query":query,"layout":layout})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{saved}");
    let (status, listed) = call(
        (&t, &tasks),
        &app,
        &cookie,
        &csrf,
        "GET",
        "/api/v1/views?collection=tasks",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listed}");
    let loaded = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["id"] == saved["id"])
        .unwrap();
    assert_eq!(loaded["query"], query);
    assert_eq!(loaded["layout"], layout);
    let _: QueryRequest = serde_json::from_value(loaded["query"].clone()).unwrap();
    let (status, defaults) = call(
        (&t, &tasks),
        &app,
        &cookie,
        &csrf,
        "POST",
        "/api/v1/tasks:query",
        Some(loaded["query"].clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{defaults}");
    assert_eq!(defaults["items"].as_array().unwrap().len(), 1);
    let mut wire = loaded["query"].clone();
    wire["completed_window"] = loaded["layout"]["completed_window"].clone();
    wire["include_suggested"] = loaded["layout"]["include_suggested"].clone();
    let (status, result) = call(
        (&t, &tasks),
        &app,
        &cookie,
        &csrf,
        "POST",
        "/api/v1/tasks:query",
        Some(wire),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let mut actual: Vec<_> = result["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["key"].as_str().unwrap().to_owned())
        .collect();
    actual.sort();
    expected.sort();
    assert_eq!(actual, expected);
    // The shell still refuses Tasks options in its canonical query member.
    let (status,_)=call((&t, &tasks), &app,&cookie,&csrf,"POST","/api/v1/views",Some(json!({"collection":"tasks","name":"Invalid query options","query":{"completed_window":"30d"},"layout":{}}))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
}
