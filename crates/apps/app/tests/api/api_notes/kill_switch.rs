//! The kill switch through the assembled app (plan D22, WK2a F5): with `notes.enabled` off every
//! REST route answers `503`, new collaboration sessions are read-only with the reason
//! `disabled`, and the derived-state work (projection, the sweep) keeps running; turned on again,
//! everything works.

use std::time::Duration;

use serde_json::{Value, json};

use crate::api_notes::client::{ANN, Api, Block, Reply, show};
use crate::api_notes::collab_kit::Server;
use crate::support::{MAYA, TOM};

async fn expect_off(
    api: &Api,
    who: &crate::api_notes::client::Browser,
    method: &str,
    template: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) {
    let reply: Reply = api.call(who, method, template, uri, headers, body).await;
    assert_eq!(
        (reply.status, reply.code()),
        (503, "service_unavailable"),
        "{method} {template}: {}",
        show(&reply)
    );
    assert_eq!(
        reply.body["detail"], "The notes module is turned off.",
        "{template}"
    );
}

#[tokio::test]
async fn every_route_answers_503_while_the_module_is_off() {
    let api = Api::new().await;
    let space = api.space("Product").await;
    let team = api.create(&api.tom, "Team", "restricted").await;
    let team_id = team.body["id"].as_str().unwrap().to_owned();
    let page = api.new_page(&api.tom, &space, "Plan", "Text").await;
    let other = api.new_page(&api.tom, &space, "Other", "Text").await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    let other_key = other.body["key"].as_str().unwrap().to_owned();
    api.gate(false).await;

    let tom = &api.tom;
    let s = |t: &str| t.replace("{id}", &space);
    let n = |t: &str| t.replace("{key}", &key);
    let team_path = |t: &str| t.replace("{id}", &team_id);
    expect_off(
        &api,
        tom,
        "GET",
        "/api/v1/notes/spaces",
        "/api/v1/notes/spaces",
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes/spaces",
        "/api/v1/notes/spaces",
        &[],
        Some(json!({"name": "New", "kind": "restricted"})),
    )
    .await;
    expect_off(
        &api,
        &api.maya,
        "PATCH",
        "/api/v1/notes/spaces/{id}",
        &s("/api/v1/notes/spaces/{id}"),
        &[("if-match", "\"1\"")],
        Some(json!({"name": "Renamed"})),
    )
    .await;
    expect_off(
        &api,
        &api.maya,
        "POST",
        "/api/v1/notes/spaces/{id}:archive",
        &s("/api/v1/notes/spaces/{id}:archive"),
        &[("if-match", "\"1\"")],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "GET",
        "/api/v1/notes/spaces/{id}/members",
        &team_path("/api/v1/notes/spaces/{id}/members"),
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes/spaces/{id}/members",
        &team_path("/api/v1/notes/spaces/{id}/members"),
        &[],
        Some(json!({"user_id": ANN, "role": "viewer"})),
    )
    .await;
    expect_off(
        &api,
        tom,
        "PATCH",
        "/api/v1/notes/spaces/{id}/members/{user_id}",
        &format!(
            "{}/{}",
            team_path("/api/v1/notes/spaces/{id}/members"),
            TOM.as_uuid()
        ),
        &[],
        Some(json!({"role": "editor"})),
    )
    .await;
    expect_off(
        &api,
        tom,
        "DELETE",
        "/api/v1/notes/spaces/{id}/members/{user_id}",
        &format!(
            "{}/{}",
            team_path("/api/v1/notes/spaces/{id}/members"),
            ANN.as_uuid()
        ),
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "GET",
        "/api/v1/notes/spaces/{id}/tree",
        &s("/api/v1/notes/spaces/{id}/tree"),
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "GET",
        "/api/v1/notes",
        "/api/v1/notes?q=plan",
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes:query",
        "/api/v1/notes:query",
        &[],
        Some(json!({})),
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes",
        "/api/v1/notes",
        &[],
        Some(json!({"space_id": space, "title": "X"})),
    )
    .await;
    expect_off(
        &api,
        tom,
        "GET",
        "/api/v1/notes/trash",
        "/api/v1/notes/trash",
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "GET",
        "/api/v1/notes/{key}",
        &n("/api/v1/notes/{key}"),
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "PATCH",
        "/api/v1/notes/{key}",
        &n("/api/v1/notes/{key}"),
        &[],
        Some(json!({"title": "Y"})),
    )
    .await;
    expect_off(
        &api,
        tom,
        "DELETE",
        "/api/v1/notes/{key}",
        &n("/api/v1/notes/{key}"),
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes/{key}:move",
        &n("/api/v1/notes/{key}:move"),
        &[],
        Some(json!({"parent": null})),
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes/{key}:restore",
        &n("/api/v1/notes/{key}:restore"),
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes/{key}:attach",
        &n("/api/v1/notes/{key}:attach"),
        &[],
        Some(json!({"target": other_key})),
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes/{key}:detach",
        &n("/api/v1/notes/{key}:detach"),
        &[],
        Some(json!({"target": other_key})),
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes/{key}:edit",
        &n("/api/v1/notes/{key}:edit"),
        &[],
        Some(json!({"ops": [{"op": "append", "markdown": "x"}]})),
    )
    .await;
    expect_off(
        &api,
        tom,
        "GET",
        "/api/v1/notes/{key}/edits",
        &n("/api/v1/notes/{key}/edits"),
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "POST",
        "/api/v1/notes/{key}/edits/{edit_id}:revert",
        &n("/api/v1/notes/{key}/edits/00000000-0000-7000-8000-000000000001:revert"),
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "GET",
        "/api/v1/notes/{key}/content",
        &n("/api/v1/notes/{key}/content"),
        &[],
        None,
    )
    .await;
    expect_off(
        &api,
        tom,
        "GET",
        "/api/v1/notes/{key}/export",
        &n("/api/v1/notes/{key}/export"),
        &[],
        None,
    )
    .await;

    // On again: everything works, and nothing was lost.
    api.gate(true).await;
    let again = api
        .call(
            tom,
            "GET",
            "/api/v1/notes/{key}/content",
            &n("/api/v1/notes/{key}/content"),
            &[],
            None,
        )
        .await;
    assert_eq!(again.status, 200, "{}", show(&again));
    let listed = api.list(tom).await;
    assert!(listed.iter().any(|x| x["name"] == "Team"));
}

#[tokio::test]
async fn the_projection_and_the_sweep_keep_running_while_the_module_is_off() {
    let api = Api::new().await;
    let space = api.space("Product").await;
    let page = api.new_page(&api.tom, &space, "Plan", "Text").await;
    let key = page.body["key"].as_str().unwrap().to_owned();
    let id = page.body["id"].as_str().unwrap().parse().unwrap();
    api.gate(false).await;
    api.flush_blocks(id, TOM, &[Block::paragraph("p1", "written while off")])
        .await;
    api.project().await;
    let stored: String =
        sqlx::query_scalar("SELECT markdown FROM notes.projection WHERE note_id = $1")
            .bind(id)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert!(stored.contains("written while off"));
    // Turned on, a reader sees what was projected while it was off.
    api.gate(true).await;
    let read = api
        .call(
            &api.tom,
            "GET",
            "/api/v1/notes/{key}/content",
            &format!("/api/v1/notes/{key}/content"),
            &[],
            None,
        )
        .await;
    assert!(
        read.body["body"]
            .as_str()
            .unwrap()
            .contains("written while off")
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn new_sessions_are_read_only_with_the_reason_disabled_and_writable_again_when_it_is_on() {
    let s = Server::new().await;
    let (_, note) = s.page("workspace", &[]).await;
    s.api.gate(false).await;
    let mut maya = s.peer(&s.api.maya, MAYA, note).await;
    maya.join().await;
    assert!(maya.is_read_only());
    maya.until(Duration::from_secs(5), |p| !p.read_only_reasons.is_empty())
        .await;
    assert_eq!(maya.read_only_reasons.last().unwrap(), "disabled");
    // Writes are not kept while the module is off.
    maya.insert(0, "dropped").await;
    maya.await_saved().await;
    assert_eq!(s.stored(note).await, "");
    // Turned on, the session is writable again without rejoining.
    s.api.gate(true).await;
    s.nudge(MAYA);
    maya.until(Duration::from_secs(8), |p| !p.is_read_only())
        .await;
}
