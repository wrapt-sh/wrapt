//! Tasks integrations through the composed worker and HTTP app.
use super::fixture::{World, refs};
use serde_json::json;

#[tokio::test]
async fn api_created_task_is_searchable_only_to_readers_and_archive_removes_it() {
    let w = World::new().await;
    w.create(json!({"title":"Fictional zephyr guide"})).await;
    w.create(json!({"title":"Fictional zephyr restricted guide", "visibility":"restricted"}))
        .await;
    w.drain().await;
    let found = w.search(&w.maya, "zephyr").await;
    let mut keys = refs(&found);
    keys.sort_unstable();
    assert_eq!(keys, ["T-1", "T-2"]);
    assert_eq!(refs(&w.search(&w.tom, "zephyr").await), ["T-1"]);
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/tasks/{key}:archive",
            "/api/v1/tasks/T-1:archive",
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.drain().await;
    assert!(refs(&w.search(&w.tom, "zephyr").await).is_empty());
    let (status, body) = w
        .call(
            &w.maya,
            "POST",
            "/api/v1/tasks/{key}:unarchive",
            "/api/v1/tasks/T-1:unarchive",
            None,
        )
        .await;
    assert_eq!(status, 200, "{body}");
    w.drain().await;
    assert_eq!(refs(&w.search(&w.tom, "zephyr").await), ["T-1"]);
}

#[tokio::test]
async fn task_refs_supply_the_chip_and_r_route_target_and_bootstrap_exposes_the_gate() {
    let w = World::new().await;
    let task = w.create(json!({"title":"Fictional task chip"})).await;
    let (status, batch) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/refs:resolve",
            "/api/v1/refs:resolve?refs=T-1",
            None,
        )
        .await;
    assert_eq!(status, 200, "{batch}");
    let chip = &batch["items"][0];
    assert_eq!(chip["ref"], "T-1");
    assert_eq!(chip["module"], "tasks");
    assert_eq!(chip["entity_type"], "task");
    assert_eq!(chip["chip_state"], "todo");
    assert_eq!(chip["title"], task["title"]);
    // The SPA's /r/T-1 loader uses this resolve response to choose its route.
    let (status, route) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/refs/{ref}",
            "/api/v1/refs/T-1",
            None,
        )
        .await;
    assert_eq!(status, 200, "{route}");
    assert_eq!(route["url"], "/tasks/T-1");
    assert_eq!(route["id"], task["id"]);
    let (status, bootstrap) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/bootstrap",
            "/api/v1/bootstrap",
            None,
        )
        .await;
    assert_eq!(status, 200, "{bootstrap}");
    assert!(
        bootstrap["features"]
            .as_array()
            .unwrap()
            .contains(&json!("tasks.enabled"))
    );
}

#[tokio::test]
async fn the_servers_document_mounts_the_tasks_operations() {
    let w = World::new().await;
    let doc = serde_json::to_value(wrapt_app::http::document(&w.t.app).unwrap()).unwrap();
    for (path, method, id) in [
        ("/api/v1/tasks", "get", "tasks_list"),
        ("/api/v1/tasks", "post", "tasks_create"),
        ("/api/v1/tasks/{key}", "get", "tasks_get"),
        ("/api/v1/tasks/{key}", "patch", "tasks_update"),
        ("/api/v1/tasks/{key}", "delete", "tasks_delete"),
    ] {
        assert_eq!(
            doc["paths"][path][method]["operationId"], id,
            "{method} {path}"
        );
    }
}

async fn resolve_t1(w: &World) -> (u16, serde_json::Value) {
    w.call(
        &w.maya,
        "GET",
        "/api/v1/refs/{ref}",
        "/api/v1/refs/T-1",
        None,
    )
    .await
}

#[tokio::test]
async fn refs_show_the_updated_title_and_status_chip_after_a_patch_and_a_delete() {
    let w = World::new().await;
    let created = w.create(json!({"title":"Welcome to tasks"})).await;
    assert_eq!(created["key"], "T-1");
    let (status, one) = resolve_t1(&w).await;
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["module"], "tasks");
    assert_eq!(one["entity_type"], "task");
    assert_eq!(one["title"], "Welcome to tasks");
    assert_eq!(one["chip_state"], "todo");
    assert_eq!(one["url"], "/tasks/T-1");

    let (status, patched) = w
        .call(
            &w.maya,
            "PATCH",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1",
            Some(json!({"title":"Renamed task", "status":"done", "expected_version":1})),
        )
        .await;
    assert_eq!(status, 200, "{patched}");
    assert_eq!(patched["version"], 2);

    let (status, one) = resolve_t1(&w).await;
    assert_eq!(status, 200, "{one}");
    assert_eq!(one["title"], "Renamed task");
    assert_eq!(one["chip_state"], "done");

    // Tom sees the same through the list.
    let (status, list) = w
        .call(&w.tom, "GET", "/api/v1/tasks", "/api/v1/tasks", None)
        .await;
    assert_eq!(status, 200, "{list}");
    assert_eq!(list["items"][0]["title"], "Renamed task");

    // After a delete the ref resolves as a bare deleted key.
    let delete = axum::http::Request::builder()
        .method("DELETE")
        .uri("/api/v1/tasks/T-1")
        .header(axum::http::header::COOKIE, &w.maya.cookie)
        .header(axum::http::header::ORIGIN, crate::support::APP_ORIGIN)
        .header("x-csrf-token", &w.maya.csrf)
        .header(axum::http::header::IF_MATCH, "\"2\"")
        .body(axum::body::Body::empty())
        .unwrap();
    let res = crate::support::send(&w.app, delete, None).await;
    assert_eq!(res.status(), 204);
    let (status, one) = resolve_t1(&w).await;
    assert_eq!(status, 200, "{one}");
    assert!(one["title"].is_null(), "{one}");
    let (status, gone) = w
        .call(
            &w.maya,
            "GET",
            "/api/v1/tasks/{key}",
            "/api/v1/tasks/T-1",
            None,
        )
        .await;
    assert_eq!(status, 404);
    assert_eq!(gone["code"], "not_found");
}

#[tokio::test]
async fn a_cookie_write_without_the_csrf_token_is_refused_before_the_module() {
    let w = World::new().await;
    let req = axum::http::Request::builder()
        .method("POST")
        .uri("/api/v1/tasks")
        .header(axum::http::header::COOKIE, &w.maya.cookie)
        .header(axum::http::header::ORIGIN, crate::support::APP_ORIGIN)
        .header(axum::http::header::CONTENT_TYPE, "application/json")
        .body(axum::body::Body::from(r#"{"title":"x"}"#))
        .unwrap();
    let res = crate::support::send(&w.app, req, None).await;
    assert_eq!(res.status(), 403);
    assert_eq!(crate::support::body_json(res).await["code"], "forbidden");
}
