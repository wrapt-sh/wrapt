//! Boards tools through the assembled gateway (ADR-0103): profiles, direct writes with `expect`,
//! stale hashes, review and approval, undo, recorded and denied writes, attribution and the kill
//! switch. Needs `WRAPT_TEST_DATABASE_URL`.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::documents;
use crate::support;

use documents::{World, error_code};
use serde_json::{Value, json};
use support::{MAYA, mcp::ok_content};

const READ_SCOPES: &[&str] = &["boards:read", "search:read", "links:read", "threads:read"];
const WRITE_SCOPES: &[&str] = &[
    "boards:read",
    "boards:write",
    "search:read",
    "review:read",
    "review:write",
    "links:read",
    "threads:read",
];

/// Runs the collaboration leader of the app under test until the returned token is cancelled.
async fn runtime(
    w: &World,
) -> (
    tokio_util::sync::CancellationToken,
    tokio::task::JoinHandle<Result<(), wrapt_app::supervise::SuperviseError>>,
) {
    let (_http, tasks) = support::http_app_with_extensions(&w.t);
    let stop = tokio_util::sync::CancellationToken::new();
    let run = tokio::spawn(wrapt_app::supervise::supervise(
        stop.clone(),
        std::time::Duration::from_secs(5),
        tasks,
    ));
    for _ in 0..200 {
        let ready: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM boards.collab_leader)")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
        if ready {
            return (stop, run);
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    panic!("the boards leader did not start");
}

async fn board(w: &World, title: &str) -> Value {
    w.rest("POST", "/api/v1/boards", Some(json!({"title": title})))
        .await
}

fn sticky(text: &str) -> Value {
    json!({"t":"sticky","x":0,"y":0,"text":text,"s":{"fill":"yellow"}})
}

async fn approve(w: &World, key: &str) -> Value {
    let current = w
        .rest("GET", &format!("/api/v1/review/proposals/{key}"), None)
        .await;
    let etag = format!("\"{}\"", current["version"]);
    let (status, body) = w
        .rest_as(
            &w.token,
            "POST",
            &format!("/api/v1/review/proposals/{key}:approve"),
            Some(json!({})),
            &[("if-match", &etag)],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["state"], "applied", "{body}");
    body
}

async fn items(w: &World, a: &support::mcp::AgentCreds, key: &str) -> Vec<Value> {
    let body = w
        .agent_call(a, "boards_read_items", json!({"key": key}))
        .await;
    ok_content(&body)["items"]
        .as_array()
        .cloned()
        .unwrap_or_default()
}

fn tool_names(body: &Value) -> Vec<String> {
    body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_owned())
        .filter(|n| n.starts_with("boards_"))
        .collect()
}

#[tokio::test]
async fn tools_list_follows_the_toolsets_and_has_no_delete() {
    let w = World::new().await;
    for (profile, sets, scopes, count) in [
        ("boards_reader", vec!["boards"], READ_SCOPES.to_vec(), 4),
        (
            "boards_writer",
            vec!["boards", "boards-write"],
            WRITE_SCOPES.to_vec(),
            11,
        ),
        (
            "boards_write_only",
            vec!["boards-write"],
            WRITE_SCOPES.to_vec(),
            7,
        ),
        ("without_boards", vec!["core"], READ_SCOPES.to_vec(), 0),
    ] {
        let a = w.agent(profile, &sets, &scopes, "review", None).await;
        let body = w.agent_request(&a, "tools/list", None, json!({})).await;
        let names = tool_names(&body);
        assert_eq!(names.len(), count, "{profile}: {names:?}");
        assert!(names.iter().all(|n| !n.contains("delete")), "{names:?}");
    }
    let a = w
        .agent(
            "boards_all",
            &["boards", "boards-write"],
            WRITE_SCOPES,
            "review",
            None,
        )
        .await;
    let body = w.agent_request(&a, "tools/list", None, json!({})).await;
    let mut names = tool_names(&body);
    names.sort();
    assert_eq!(
        names,
        [
            "boards_add_items",
            "boards_arrange_items",
            "boards_create_board",
            "boards_find",
            "boards_fit_frame",
            "boards_get",
            "boards_list",
            "boards_place_item",
            "boards_read_items",
            "boards_revert_edit",
            "boards_update_items"
        ]
    );
}

#[tokio::test]
async fn direct_add_then_update_with_expect_and_attribution() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let b = board(&w, "Fictional retro").await;
    let key = b["key"].as_str().unwrap();
    let a = w
        .agent(
            "boards-direct",
            &["boards", "boards-write"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let add = w
        .agent_call(
            &a,
            "boards_add_items",
            json!({"key":key,"items":[sticky("alpha"),sticky("beta")],"reason":"seed","idempotency_key":"add-1"}),
        )
        .await;
    let added = ok_content(&add);
    assert_eq!(added["status"], "applied", "{add}");
    assert_eq!(added["ref"], key);
    assert_eq!(added["added"].as_array().unwrap().len(), 2);
    assert!(added["revert_token"].is_string());
    // A repeated call with the same key returns the same result and adds nothing.
    let again = w
        .agent_call(
            &a,
            "boards_add_items",
            json!({"key":key,"items":[sticky("alpha"),sticky("beta")],"reason":"seed","idempotency_key":"add-1"}),
        )
        .await;
    assert_eq!(ok_content(&again), added);
    let read = items(&w, &a, key).await;
    assert_eq!(read.len(), 2);
    // The agent mark: every item names its source.
    for item in &read {
        assert!(item["by"].as_str().unwrap().starts_with("agent:"), "{item}");
        assert_eq!(item["hash"].as_str().unwrap().len(), 12);
    }
    let first = &added["added"][0];
    let patched = w
        .agent_call(
            &a,
            "boards_update_items",
            json!({"key":key,"patches":[{"id":first["id"],"expect":first["hash"],"text":"gamma","x":40}],"idempotency_key":"upd-1"}),
        )
        .await;
    let result = ok_content(&patched);
    assert_eq!(result["status"], "applied", "{patched}");
    assert_ne!(result["changed"][0]["hash"], first["hash"]);
    let actor: Value = sqlx::query_scalar("SELECT actor FROM boards.agent_edit WHERE id=$1::uuid")
        .bind(added["revert_token"].as_str().unwrap())
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(actor["type"], "agent", "{actor}");
    assert_eq!(actor["user_id"], json!(support::TOM));
    // Without `expect` the call is refused before anything changes.
    let missing = w
        .agent_call(
            &a,
            "boards_update_items",
            json!({"key":key,"patches":[{"id":first["id"],"text":"delta"}],"idempotency_key":"upd-2"}),
        )
        .await;
    assert_eq!(missing["result"]["isError"], true, "{missing}");
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_stale_expect_is_a_409_and_nothing_is_applied() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let b = board(&w, "Fictional stale").await;
    let key = b["key"].as_str().unwrap();
    let a = w
        .agent(
            "boards-stale",
            &["boards", "boards-write"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let add = w
        .agent_call(
            &a,
            "boards_add_items",
            json!({"key":key,"items":[sticky("one"),sticky("two")],"idempotency_key":"s-add"}),
        )
        .await;
    let added = ok_content(&add);
    let (one, two) = (&added["added"][0], &added["added"][1]);
    // A first update moves `one`; its old hash is stale now.
    let moved = w
        .agent_call(
            &a,
            "boards_update_items",
            json!({"key":key,"patches":[{"id":one["id"],"expect":one["hash"],"x":500}],"idempotency_key":"s-move"}),
        )
        .await;
    assert_eq!(ok_content(&moved)["status"], "applied");
    let refused = w
        .agent_call(
            &a,
            "boards_update_items",
            json!({"key":key,"patches":[
                {"id":two["id"],"expect":two["hash"],"text":"changed two"},
                {"id":one["id"],"expect":one["hash"],"text":"changed one"}
            ],"idempotency_key":"s-stale"}),
        )
        .await;
    assert_eq!(error_code(&refused), "conflict");
    let problem: Value =
        serde_json::from_str(refused["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert!(
        problem["hint"]
            .as_str()
            .unwrap()
            .contains(one["id"].as_str().unwrap())
    );
    // Nothing of the batch was applied, not even the fresh patch.
    let read = items(&w, &a, key).await;
    let text = |id: &Value| read.iter().find(|i| i["id"] == *id).unwrap()["text"].clone();
    assert_eq!(text(&two["id"]), "two");
    assert_eq!(text(&one["id"]), "one");
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn review_holds_the_batch_and_approval_applies_it() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let b = board(&w, "Fictional review").await;
    let key = b["key"].as_str().unwrap();
    // The grant's policy is review.
    let a = w
        .agent(
            "boards-review",
            &["boards", "boards-write", "review"],
            WRITE_SCOPES,
            "review",
            None,
        )
        .await;
    let args =
        json!({"key":key,"items":[sticky("held")],"reason":"propose","idempotency_key":"r-1"});
    let body = w.agent_call(&a, "boards_add_items", args.clone()).await;
    let result = ok_content(&body);
    assert_eq!(result["status"], "proposed", "{body}");
    let proposal = result["proposal"].as_str().unwrap().to_owned();
    assert_eq!(result["review_url"], format!("/review/{proposal}"));
    assert!(items(&w, &a, key).await.is_empty(), "nothing applied yet");
    assert_eq!(
        ok_content(&w.agent_call(&a, "boards_add_items", args).await),
        result,
        "a retry returns the proposal"
    );
    approve(&w, &proposal).await;
    let read = items(&w, &a, key).await;
    assert_eq!(read.len(), 1);
    assert_eq!(read[0]["text"], "held");
    assert!(read[0]["by"].as_str().unwrap().starts_with("agent:"));
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn board_policy_review_and_read_only_floor_a_direct_grant() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let b = board(&w, "Fictional floors").await;
    let key = b["key"].as_str().unwrap();
    let a = w
        .agent(
            "boards-floor",
            &["boards", "boards-write", "review"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    sqlx::query("UPDATE boards.board SET agent_policy='review' WHERE id=$1::uuid")
        .bind(b["id"].as_str().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let body = w
        .agent_call(
            &a,
            "boards_add_items",
            json!({"key":key,"items":[sticky("floor")],"idempotency_key":"f-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "proposed", "{body}");
    sqlx::query("UPDATE boards.board SET agent_policy='read_only' WHERE id=$1::uuid")
        .bind(b["id"].as_str().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let body = w
        .agent_call(
            &a,
            "boards_add_items",
            json!({"key":key,"items":[sticky("blocked")],"idempotency_key":"f-2"}),
        )
        .await;
    assert_eq!(error_code(&body), "forbidden", "{body}");
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn revert_undoes_the_batch_and_replays() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let b = board(&w, "Fictional undo").await;
    let key = b["key"].as_str().unwrap();
    let a = w
        .agent(
            "boards-undo",
            &["boards", "boards-write"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let add = w
        .agent_call(
            &a,
            "boards_add_items",
            json!({"key":key,"items":[sticky("temp")],"idempotency_key":"u-1"}),
        )
        .await;
    let token = ok_content(&add)["revert_token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(items(&w, &a, key).await.len(), 1);
    let undo = w
        .agent_call(
            &a,
            "boards_revert_edit",
            json!({"key":key,"revert_token":token,"idempotency_key":"u-2"}),
        )
        .await;
    let result = ok_content(&undo);
    assert_eq!(result["status"], "applied", "{undo}");
    assert_eq!(result["removed"].as_array().unwrap().len(), 1);
    assert!(items(&w, &a, key).await.is_empty());
    let again = w
        .agent_call(
            &a,
            "boards_revert_edit",
            json!({"key":key,"revert_token":token,"idempotency_key":"u-3"}),
        )
        .await;
    assert_eq!(ok_content(&again)["already_reverted"], true, "{again}");
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn record_only_and_deny_create_nothing() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let b = board(&w, "Fictional policies").await;
    let key = b["key"].as_str().unwrap();
    let recorder = w
        .agent(
            "boards-record",
            &["boards", "boards-write"],
            WRITE_SCOPES,
            "record_only",
            None,
        )
        .await;
    let body = w
        .agent_call(
            &recorder,
            "boards_add_items",
            json!({"key":key,"items":[sticky("noted")],"idempotency_key":"rec-1"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "recorded", "{body}");
    assert!(items(&w, &recorder, key).await.is_empty());
    let body = w
        .agent_call(
            &recorder,
            "boards_create_board",
            json!({"title":"Fictional recorded board","idempotency_key":"rec-2"}),
        )
        .await;
    assert_eq!(ok_content(&body)["status"], "recorded", "{body}");
    let denier = w
        .agent(
            "boards-deny",
            &["boards", "boards-write"],
            WRITE_SCOPES,
            "deny",
            None,
        )
        .await;
    for (name, args) in [
        (
            "boards_add_items",
            json!({"key":key,"items":[sticky("no")],"idempotency_key":"deny-1"}),
        ),
        (
            "boards_create_board",
            json!({"title":"Fictional denied board","idempotency_key":"deny-2"}),
        ),
    ] {
        let body = w.agent_call(&denier, name, args).await;
        assert_eq!(error_code(&body), "forbidden", "{name}: {body}");
    }
    let list = w.rest("GET", "/api/v1/boards", None).await;
    let titles: Vec<_> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["title"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(titles, ["Fictional policies"], "no board was created");
    assert!(items(&w, &denier, key).await.is_empty());
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn create_board_direct_is_restricted_to_the_person_and_reads_are_acl_bound() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let a = w
        .agent(
            "boards-create",
            &["boards", "boards-write"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let body = w
        .agent_call(
            &a,
            "boards_create_board",
            json!({"title":"Fictional agent board","items":{"items":[sticky("first")]},"idempotency_key":"c-1"}),
        )
        .await;
    let created = ok_content(&body);
    assert_eq!(created["status"], "applied", "{body}");
    let key = created["ref"].as_str().unwrap();
    assert_eq!(items(&w, &a, key).await.len(), 1);
    let got = w.agent_call(&a, "boards_get", json!({"key":key})).await;
    let outline = ok_content(&got);
    assert_eq!(outline["board"]["title"], "Fictional agent board");
    assert_eq!(outline["counts"]["sticky"], 1);
    // Created for Tom (the on-behalf-of person), restricted until he shares it: Maya cannot see
    // it, so an agent acting for her cannot either.
    let maya = support::mcp::agent_with(
        &w.t,
        MAYA,
        "boards-maya",
        support::mcp::AgentProfile {
            toolsets: &["boards"],
            scopes: READ_SCOPES,
            data_classes: &[],
            resource_limit: None,
            policies: json!({"*":{"mode":"review"}}),
        },
    )
    .await;
    let hidden = w.agent_call(&maya, "boards_get", json!({"key":key})).await;
    assert_eq!(error_code(&hidden), "not_found", "{hidden}");
    let listed = w.agent_call(&a, "boards_list", json!({})).await;
    assert_eq!(ok_content(&listed)["items"][0]["key"], key);
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn find_searches_board_titles() {
    let w = World::new().await;
    let b = board(&w, "Fictional quokka planning").await;
    w.drain().await;
    let a = w
        .agent("boards-find", &["boards"], READ_SCOPES, "review", None)
        .await;
    let body = w
        .agent_call(&a, "boards_find", json!({"query":"quokka"}))
        .await;
    let result = ok_content(&body);
    assert_eq!(result["items"][0]["key"], b["key"], "{body}");
    assert_eq!(result["items"][0]["title"], "Fictional quokka planning");
}

#[tokio::test]
async fn the_kill_switch_turns_every_tool_off() {
    let w = World::new().await;
    let b = board(&w, "Fictional switch").await;
    let a = w
        .agent(
            "boards-switch",
            &["boards", "boards-write"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let ok = w.agent_call(&a, "boards_list", json!({})).await;
    assert_eq!(ok["result"]["isError"], false, "{ok}");
    let off = json!({"all": false, "groups": [], "users": [], "percentage": 0});
    sqlx::query(
        "INSERT INTO settings.value (key, value, version, updated_by, updated_at)
         VALUES ('boards.enabled', $1, 1, $2, $3)
         ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value,
            version = settings.value.version + 1",
    )
    .bind(off)
    .bind(json!({"type": "user", "user_id": MAYA}))
    .bind(w.t.app.platform.clock.now())
    .execute(w.t.test.admin())
    .await
    .unwrap();
    w.t.app.platform.settings.load().await.unwrap();
    let key = b["key"].clone();
    for (name, args) in [
        ("boards_list", json!({})),
        ("boards_get", json!({"key":key})),
        ("boards_read_items", json!({"key":key})),
        (
            "boards_add_items",
            json!({"key":key,"items":[sticky("x")],"idempotency_key":"k-1"}),
        ),
        (
            "boards_create_board",
            json!({"title":"Fictional off","idempotency_key":"k-2"}),
        ),
    ] {
        let body = w.agent_call(&a, name, args).await;
        assert_eq!(error_code(&body), "service_unavailable", "{name}: {body}");
    }
}

#[tokio::test]
async fn read_items_counts_comments_anchored_on_each_item() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let b = board(&w, "Fictional comment counts").await;
    let key = b["key"].as_str().unwrap();
    let a = w
        .agent(
            "boards-counts",
            &["boards", "boards-write"],
            &[
                "boards:read",
                "boards:write",
                "comments:read",
                "search:read",
                "review:read",
                "review:write",
                "links:read",
                "threads:read",
            ],
            "direct",
            None,
        )
        .await;
    let add = w
        .agent_call(
            &a,
            "boards_add_items",
            json!({"key":key,"items":[sticky("alpha"),sticky("beta")],"reason":"seed","idempotency_key":"count-1"}),
        )
        .await;
    let first = ok_content(&add)["added"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    for body in ["one", "two"] {
        let made = w
            .rest(
                "POST",
                "/api/v1/comments",
                Some(json!({"subject": key, "body_md": body, "anchor": {"item": first}})),
            )
            .await;
        assert_eq!(made["anchor"], json!({"item": first}), "{made}");
    }
    let read = w
        .agent_call(
            &a,
            "boards_read_items",
            json!({"key": key, "include": ["comments"]}),
        )
        .await;
    assert_eq!(ok_content(&read)["comments"], json!({ first: 2 }), "{read}");
    stop.cancel();
    let _ = run.await;
}

#[tokio::test]
async fn agents_create_v1_kinds_and_read_them_by_type_and_tag() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let b = board(&w, "Fictional kinds").await;
    let key = b["key"].as_str().unwrap();
    let a = w
        .agent(
            "boards-kinds",
            &["boards", "boards-write"],
            WRITE_SCOPES,
            "direct",
            None,
        )
        .await;
    let add = w
        .agent_call(
            &a,
            "boards_add_items",
            json!({"key":key,"idempotency_key":"kinds-1","items":[
                {"t":"table","d":{"cells":[["a","b"],["c","d"]]},"tags":["ux"]},
                {"t":"embed","d":{"url":"https://docs.example/guide"}},
                {"t":"stroke","d":{"pts":[0,0,10,10],"bw":10,"bh":10}},
                {"t":"shape","s":{"shape":"star"}},
            ]}),
        )
        .await;
    assert_eq!(ok_content(&add)["status"], "applied", "{add}");
    let tables = w
        .agent_call(
            &a,
            "boards_read_items",
            json!({"key":key,"type":["table","stroke"],"tag":["ux"]}),
        )
        .await;
    let read = ok_content(&tables)["items"].as_array().unwrap().clone();
    assert_eq!(read.len(), 1, "{tables}");
    assert_eq!(read[0]["t"], "table");
    // An unsafe link is refused with a validation error, and the type enum has no `pen`.
    let bad = w
        .agent_call(
            &a,
            "boards_add_items",
            json!({"key":key,"idempotency_key":"kinds-2","items":[
                {"t":"embed","d":{"url":"javascript:alert(1)"}}]}),
        )
        .await;
    assert_eq!(bad["result"]["isError"], true, "{bad}");
    let list = w.agent_request(&a, "tools/list", None, json!({})).await;
    let text = list.to_string();
    assert!(
        text.contains("\"stroke\"") && !text.contains("\"pen\""),
        "{text}"
    );
    stop.cancel();
    run.await.unwrap().unwrap();
}

#[tokio::test]
async fn link_preview_needs_edit_access_and_refuses_bad_and_internal_urls() {
    let w = World::new().await;
    let (stop, run) = runtime(&w).await;
    let b = board(&w, "Fictional links").await;
    let key = b["key"].as_str().unwrap();
    let path = format!("/api/v1/boards/{key}/link-preview");
    // A bad URL is a 422, before anything is fetched.
    for url in [
        "javascript:alert(1)",
        "file:///etc/passwd",
        "https://u:p@docs.example/",
        "nope",
    ] {
        let (status, body) = w
            .rest_as(&w.token, "POST", &path, Some(json!({"url": url})), &[])
            .await;
        assert_eq!(status, 422, "{url}: {body}");
    }
    // An internal address is never fetched: the preview is unavailable.
    for url in [
        "http://127.0.0.1/",
        "http://169.254.169.254/latest/",
        "http://[::1]/",
    ] {
        let (status, body) = w
            .rest_as(&w.token, "POST", &path, Some(json!({"url": url})), &[])
            .await;
        assert_eq!(status, 200, "{url}: {body}");
        assert_eq!(body["status"], "unavailable", "{body}");
        assert_eq!(body["url"], url);
        assert!(body.get("title").is_none(), "{body}");
    }
    // A viewer cannot ask.
    let etag = format!("\"{}\"", b["version"]);
    let (status, body) = w
        .rest_as(
            &w.token,
            "PATCH",
            &format!("/api/v1/boards/{key}"),
            Some(json!({"org_role":"viewer"})),
            &[("if-match", &etag)],
        )
        .await;
    assert_eq!(status, 200, "{body}");
    let tom = support::mcp::pat(&w.t, support::TOM).await;
    let (status, _) = w
        .rest_as(
            &tom,
            "POST",
            &path,
            Some(json!({"url": "https://docs.example/"})),
            &[],
        )
        .await;
    assert_eq!(status, 403);
    stop.cancel();
    run.await.unwrap().unwrap();
}
