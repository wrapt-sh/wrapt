//! Comments on a board through the assembled app: anchors, closing and reopening, and the
//! Inbox item for the board's owner (BRD-FR-39), raised by the shell from Boards' comment
//! policy and described by Boards.

use serde_json::{Value, json};

use crate::api_boards::client::{Api, Browser};

const COMMENTS: &str = "/api/v1/comments";

async fn comment(api: &Api, who: &Browser, body: Value) -> Value {
    let r = api
        .call(who, "POST", COMMENTS, COMMENTS, &[], Some(body))
        .await;
    assert_eq!(r.status, 201, "{}", r.show());
    r.body
}

async fn drain(api: &Api) {
    let report = wrapt_testkit::events::drain(&api.t.app.platform.events, &api.t.app.platform.db)
        .await
        .unwrap();
    assert!(
        report.blocked.is_empty() && report.parked.values().all(|n| *n == 0),
        "{report:?}"
    );
}

async fn inbox_types(api: &Api, who: &Browser) -> Vec<String> {
    let r = api
        .call(
            who,
            "GET",
            "/api/v1/inbox/items",
            "/api/v1/inbox/items",
            &[],
            None,
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.show());
    r.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["type_id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_new_comment_tells_the_owner_unless_they_are_mentioned_or_wrote_it() {
    let api = Api::new().await;
    let created = api.create(&api.tom, json!({"title": "Roadmap"})).await;
    assert_eq!(created.status, 201, "{}", created.show());
    let key = created.body["key"].as_str().unwrap().to_owned();

    // Ann is an editor through the org; Tom owns the board and is not mentioned
    let root = comment(
        &api,
        &api.ann,
        json!({"subject": key, "body_md": "Looks good", "anchor": {"item": "note-1"}}),
    )
    .await;
    assert_eq!(root["anchor"], json!({"item": "note-1"}));
    drain(&api).await;
    assert_eq!(inbox_types(&api, &api.tom).await, ["boards.comment"]);
    assert!(inbox_types(&api, &api.ann).await.is_empty());

    // a reply is not "a comment on your board": the thread's own reply item covers it
    comment(
        &api,
        &api.ann,
        json!({"subject": key, "body_md": "More", "parent_id": root["id"]}),
    )
    .await;
    drain(&api).await;
    assert_eq!(inbox_types(&api, &api.tom).await, ["boards.comment"]);

    // the owner's own comment tells nobody; a mention is the mention's item, not a second one
    comment(
        &api,
        &api.tom,
        json!({"subject": key, "body_md": "Thanks", "anchor": {"x": 4, "y": 5}}),
    )
    .await;
    comment(
        &api,
        &api.ann,
        json!({"subject": key, "body_md": "Hey @tom, see this"}),
    )
    .await;
    drain(&api).await;
    let mut tom = inbox_types(&api, &api.tom).await;
    tom.sort();
    assert_eq!(tom, ["boards.comment", "comments.mention"], "{tom:?}");
    assert!(inbox_types(&api, &api.ann).await.is_empty());
}

#[tokio::test]
async fn closing_and_reopening_a_board_thread_raises_nothing() {
    let api = Api::new().await;
    let created = api.create(&api.tom, json!({"title": "Roadmap"})).await;
    let key = created.body["key"].as_str().unwrap().to_owned();
    let root = comment(
        &api,
        &api.tom,
        json!({"subject": key, "body_md": "Question", "anchor": {"item": "a1"}}),
    )
    .await;
    let id = root["id"].as_str().unwrap();
    let close = api
        .call(
            &api.ann,
            "POST",
            "/api/v1/comments/{id}:close",
            &format!("{COMMENTS}/{id}:close"),
            &[],
            None,
        )
        .await;
    assert_eq!(close.status, 200, "{}", close.show());
    assert!(close.body["resolved_at"].is_string());
    let reopen = api
        .call(
            &api.tom,
            "POST",
            "/api/v1/comments/{id}:reopen",
            &format!("{COMMENTS}/{id}:reopen"),
            &[],
            None,
        )
        .await;
    assert_eq!(reopen.status, 200, "{}", reopen.show());
    assert!(reopen.body["resolved_at"].is_null());
    drain(&api).await;
    assert!(inbox_types(&api, &api.tom).await.is_empty());
    assert!(inbox_types(&api, &api.ann).await.is_empty());
}
