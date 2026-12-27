//! The composed Inbox raises `notes.mentioned` for a person mentioned in a page (plan D20,
//! WK2a F4): once per page and hour, never for someone who cannot read the page, and replaying
//! the events creates nothing.

use serde_json::Value;

use crate::api_notes::client::{ANN, Api, Block, Browser};
use crate::support::{MAYA, TOM};

async fn items(api: &Api, who: &Browser) -> Vec<Value> {
    let reply = api
        .call(
            who,
            "GET",
            "/api/v1/inbox/items",
            "/api/v1/inbox/items",
            &[],
            None,
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    reply.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|i| i["type_id"] == "notes.mentioned")
        .cloned()
        .collect()
}

async fn snapshot(api: &Api) -> (i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM shell.inbox_item),
                (SELECT count(*) FROM shell.inbox_occurrence),
                (SELECT count(*) FROM events.outbox WHERE type LIKE 'inbox.%')",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap()
}

async fn replay(api: &Api) {
    let before = snapshot(api).await;
    let report = wrapt_testkit::events::replay(
        &api.t.app.platform.events,
        &api.t.app.platform.db,
        "inbox.items",
    )
    .await
    .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    assert_eq!(snapshot(api).await, before, "replay creates nothing");
}

/// Forgets that `user` is mentioned in the page, as removing the mention from the text would.
async fn unmention(api: &Api, page: &str) {
    sqlx::query("DELETE FROM graph.user_mention WHERE entity_id = $1::uuid")
        .bind(page)
        .execute(api.t.test.admin())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_mention_raises_one_item_per_page_and_hour_for_the_mentioned_person() {
    let api = Api::new().await;
    let space = api.space("Product").await;
    // Created with a mention: Tom mentions Ann.
    let page = api
        .new_page(&api.tom, &space, "Review", "Please look, @ann.")
        .await;
    let id = page.body["id"].as_str().unwrap().to_owned();
    let key = page.body["key"].as_str().unwrap().to_owned();
    api.drain_events().await;
    let ann = items(&api, &api.ann).await;
    assert_eq!(ann.len(), 1, "{ann:?}");
    assert_eq!(ann[0]["title"], format!("You were mentioned in [[{key}]]"));
    assert_eq!(ann[0]["body_md"], "");
    assert_eq!(ann[0]["subject_ref"], key);
    // Nobody else hears about it, and the author is not told about their own mention of Ann.
    assert!(items(&api, &api.tom).await.is_empty());
    assert!(items(&api, &api.maya).await.is_empty());

    // The same person mentioned again in the same hour (the mention was taken out and put back
    // by the next edit): the same item.
    unmention(&api, &id).await;
    api.flush_blocks(
        id.parse().unwrap(),
        TOM,
        &[Block::mentioning("m1", "Again", "ann")],
    )
    .await;
    api.project().await;
    assert_eq!(items(&api, &api.ann).await.len(), 1);

    // An hour later it is a new item.
    // (Events carry the database's time, not the manual clock's: the event is moved forward.)
    unmention(&api, &id).await;
    api.flush_blocks(
        id.parse().unwrap(),
        TOM,
        &[Block::mentioning("m2", "And again", "ann")],
    )
    .await;
    let report = api.run_jobs().await;
    assert_eq!(report.discarded + report.retried, 0, "{report:?}");
    sqlx::query(
        "UPDATE events.outbox SET occurred_at = occurred_at + interval '1 hour'
         WHERE type = 'graph.user.mentioned'
           AND occurred_at = (SELECT max(occurred_at) FROM events.outbox WHERE type = 'graph.user.mentioned')",
    )
    .execute(api.t.test.admin())
    .await
    .unwrap();
    api.drain_events().await;
    assert_eq!(items(&api, &api.ann).await.len(), 2);

    // Another page in the same hour is another item.
    let second = api
        .new_page(&api.tom, &space, "Second review", "Also @ann")
        .await;
    api.drain_events().await;
    assert_eq!(
        items(&api, &api.ann).await.len(),
        3,
        "{}",
        second.body["key"]
    );
    replay(&api).await;
}

#[tokio::test]
async fn a_person_who_cannot_read_the_page_gets_nothing() {
    let api = Api::new().await;
    // Tom's restricted space: Ann is not a member.
    let team = api.create(&api.tom, "Team", "restricted").await;
    let team_id = team.body["id"].as_str().unwrap().to_owned();
    api.new_page(&api.tom, &team_id, "Private notes", "Not for you, @ann.")
        .await;
    api.drain_events().await;
    assert!(items(&api, &api.ann).await.is_empty());
    // Maya, a member, does read it and is told.
    let added = api.add_member(&api.tom, &team_id, MAYA, "editor").await;
    assert_eq!(added.status, 201);
    api.new_page(&api.tom, &team_id, "Shared notes", "For you, @maya.")
        .await;
    api.drain_events().await;
    assert_eq!(items(&api, &api.maya).await.len(), 1);
    assert!(items(&api, &api.ann).await.is_empty());
    let _ = ANN;
    replay(&api).await;
}
