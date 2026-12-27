//! The comments API (plan D10): routes, status codes, preconditions, scopes, and every JSON
//! response validated against the router's OpenAPI document.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::{Value, json};
use support::http::{Api, Reply};
use support::{Entity, Fx, user};

const COLLECTION: &str = "/api/v1/comments";
const ITEM: &str = "/api/v1/comments/{id}";

async fn setup() -> (Fx, Api) {
    let fx = Fx::comments().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    (fx, api)
}

async fn post(api: &Api, token: &str, subject: &str, body: &str, parent: Option<&str>) -> Reply {
    let mut v = json!({"subject": subject, "body_md": body});
    if let Some(p) = parent {
        v["parent_id"] = json!(p);
    }
    api.call(token, "POST", COLLECTION, COLLECTION, Some(v))
        .await
}

async fn list(api: &Api, token: &str, query: &str) -> Reply {
    api.call(
        token,
        "GET",
        COLLECTION,
        &format!("{COLLECTION}?{query}"),
        None,
    )
    .await
}

async fn patch(api: &Api, token: &str, id: &str, body: Value, headers: &[(&str, &str)]) -> Reply {
    api.call_with(
        token,
        "PATCH",
        ITEM,
        &format!("{COLLECTION}/{id}"),
        Some(body),
        "application/merge-patch+json",
        headers,
    )
    .await
}

async fn delete(api: &Api, token: &str, id: &str) -> Reply {
    api.call(token, "DELETE", ITEM, &format!("{COLLECTION}/{id}"), None)
        .await
}

fn subject(e: &Entity) -> String {
    e.reference.to_string()
}

#[tokio::test]
async fn the_document_names_the_four_operations() {
    let (_fx, api) = setup().await;
    let ids = api.spec.operation_ids();
    for id in [
        "comments_list",
        "comments_create",
        "comments_update",
        "comments_delete",
    ] {
        assert!(ids.contains(&id.to_owned()), "{id} in {ids:?}");
    }
}

#[tokio::test]
async fn create_answers_201_with_the_comment_its_etag_and_location() {
    let (fx, api) = setup().await;
    let t = fx.entity("T-1").await;
    let r = post(&api, "u1", &subject(&t), "Hello **world**", None).await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    assert_eq!(r.headers["etag"], "\"1\"");
    assert!(
        r.headers["location"]
            .to_str()
            .unwrap()
            .starts_with("/api/v1/comments?subject=")
    );
    assert_eq!(r.body["body_md"], "Hello **world**");
    assert_eq!(r.body["subject_ref"], "tx:T-1");
    assert_eq!(r.body["subject_id"], t.id.to_string());
    assert_eq!(r.body["author_user_id"], user(1).to_string());
    assert_eq!(r.body["version"], 1);
    assert!(r.body["parent_id"].is_null() && r.body["deleted_at"].is_null());
    let l = list(&api, "u2", &format!("subject={}", subject(&t))).await;
    assert_eq!(l.status, 200);
    assert_eq!(l.body["items"].as_array().unwrap().len(), 1);
    assert!(l.body["next_cursor"].is_null());
    assert_eq!(l.body["items"][0]["id"], r.body["id"]);
}

#[tokio::test]
async fn list_pages_oldest_first_and_validates_its_query() {
    let (fx, api) = setup().await;
    let t = fx.entity("T-2").await;
    for i in 0..3 {
        fx.clock.advance(jiff::SignedDuration::from_secs(1));
        assert_eq!(
            post(&api, "u1", &subject(&t), &format!("c{i}"), None)
                .await
                .status,
            201
        );
    }
    let first = list(&api, "u1", "subject=tx:T-2&limit=2").await;
    assert_eq!(first.status, 200, "{:?}", first.body);
    let bodies: Vec<_> = first.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["body_md"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(bodies, ["c0", "c1"]);
    let cursor = first.body["next_cursor"].as_str().unwrap().to_owned();
    let second = list(
        &api,
        "u1",
        &format!("subject=tx:T-2&limit=2&cursor={cursor}"),
    )
    .await;
    assert_eq!(second.body["items"][0]["body_md"], "c2");
    assert!(second.body["next_cursor"].is_null());
    for bad in [
        "limit=2",
        "subject=tx:T-2&limit=0",
        "subject=tx:T-2&limit=201",
        "subject=tx:T-2&limit=x",
        "subject=tx:T-2&cursor=zzz",
        "subject=tx:T-2&subject=tx:T-2",
        "subject=tx:T-2&other=1",
        "subject=%20not%20a%20ref",
    ] {
        let r = list(&api, "u1", bad).await;
        assert_eq!(r.status, 400, "{bad}: {:?}", r.body);
        assert_eq!(r.code(), "invalid_query", "{bad}");
    }
}

#[tokio::test]
async fn unreadable_subjects_are_404_for_reads_and_writes() {
    let (fx, api) = setup().await;
    let secret = fx.restricted_entity("S-1", &[user(1)]).await;
    for token in ["u2", "u9"] {
        let r = list(&api, token, "subject=tx:S-1").await;
        assert_eq!((r.status, r.code()), (404, "not_found"), "{token}");
        let r = post(&api, token, "tx:S-1", "hi", None).await;
        assert_eq!((r.status, r.code()), (404, "not_found"), "{token}");
    }
    let r = list(&api, "u1", "subject=tx:missing").await;
    assert_eq!(r.status, 404);
    // the invalid reference text of a create is a validation error
    let r = post(&api, "u1", "not a ref", "hi", None).await;
    assert_eq!((r.status, r.code()), (422, "validation_failed"));
    // a guest in the ACL may comment
    fx.restrict(&secret, &[user(1), user(9)]).await;
    assert_eq!(
        post(&api, "u9", "tx:S-1", "guest here", None).await.status,
        201
    );
}

#[tokio::test]
async fn bodies_are_validated() {
    let (fx, api) = setup().await;
    let t = fx.entity("T-3").await;
    for body in [
        json!({"subject": "tx:T-3", "body_md": ""}),
        json!({"subject": "tx:T-3", "body_md": "x".repeat(65_537)}),
    ] {
        let r = api
            .call("u1", "POST", COLLECTION, COLLECTION, Some(body))
            .await;
        assert_eq!(
            (r.status, r.code()),
            (422, "validation_failed"),
            "{:?}",
            r.body
        );
    }
    let blank = post(&api, "u1", &subject(&t), "  \n ", None).await;
    assert_eq!((blank.status, blank.code()), (422, "validation_failed"));
    let unknown = api
        .call(
            "u1",
            "POST",
            COLLECTION,
            COLLECTION,
            Some(json!({"subject": "tx:T-3", "body_md": "x", "extra": 1})),
        )
        .await;
    assert_eq!(unknown.status, 400);
    let missing = api
        .call(
            "u1",
            "POST",
            COLLECTION,
            COLLECTION,
            Some(json!({"body_md": "x"})),
        )
        .await;
    assert_eq!(missing.status, 400);
}

#[tokio::test]
async fn replies_attach_to_the_root_and_a_foreign_parent_is_422() {
    let (fx, api) = setup().await;
    let _ = fx.entity("T-4").await;
    let _ = fx.entity("T-5").await;
    let root = post(&api, "u1", "tx:T-4", "root", None).await.body;
    let r1 = post(
        &api,
        "u2",
        "tx:T-4",
        "r1",
        Some(root["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(r1.status, 201);
    assert_eq!(r1.body["parent_id"], root["id"]);
    let r2 = post(
        &api,
        "u3",
        "tx:T-4",
        "r2",
        Some(r1.body["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!(r2.body["parent_id"], root["id"]);
    let wrong = post(
        &api,
        "u3",
        "tx:T-5",
        "wrong",
        Some(root["id"].as_str().unwrap()),
    )
    .await;
    assert_eq!((wrong.status, wrong.code()), (422, "validation_failed"));
}

#[tokio::test]
async fn token_scopes_gate_reading_and_writing() {
    let (fx, api) = setup().await;
    let _ = fx.entity("T-6").await;
    // comments:write + tasks:read writes and reads
    assert_eq!(post(&api, "u1-cw", "tx:T-6", "ok", None).await.status, 201);
    assert_eq!(list(&api, "u1-cw", "subject=tx:T-6").await.status, 200);
    // comments:read + tasks:read reads, cannot write
    assert_eq!(list(&api, "u1-cr", "subject=tx:T-6").await.status, 200);
    let r = post(&api, "u1-cr", "tx:T-6", "no", None).await;
    assert_eq!((r.status, r.code()), (403, "forbidden"));
    // comments:write alone cannot see the module of the subject
    let r = post(&api, "u1-comments", "tx:T-6", "no", None).await;
    assert_eq!(r.status, 404);
    // tasks:read alone reads no comments
    assert_eq!(list(&api, "u1-tasks", "subject=tx:T-6").await.status, 404);
}

#[tokio::test]
async fn update_needs_the_author_honours_if_match_and_bumps_the_etag() {
    let (fx, api) = setup().await;
    let _ = fx.entity("T-7").await;
    let c = post(&api, "u1", "tx:T-7", "draft", None).await.body;
    let id = c["id"].as_str().unwrap();
    let other = patch(&api, "u2", id, json!({"body_md": "mine now"}), &[]).await;
    assert_eq!((other.status, other.code()), (403, "forbidden"));
    let ok = patch(
        &api,
        "u1",
        id,
        json!({"body_md": "final"}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(ok.status, 200, "{:?}", ok.body);
    assert_eq!(ok.headers["etag"], "\"2\"");
    assert_eq!(ok.body["body_md"], "final");
    assert_eq!(ok.body["version"], 2);
    assert!(!ok.body["edited_at"].is_null());
    let stale = patch(
        &api,
        "u1",
        id,
        json!({"body_md": "again"}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    let by_body = patch(
        &api,
        "u1",
        id,
        json!({"body_md": "third", "expected_version": 2}),
        &[],
    )
    .await;
    assert_eq!(by_body.status, 200);
    let stale_body = patch(
        &api,
        "u1",
        id,
        json!({"body_md": "x", "expected_version": 2}),
        &[],
    )
    .await;
    assert_eq!(stale_body.status, 412);
    let both = patch(
        &api,
        "u1",
        id,
        json!({"body_md": "x", "expected_version": 3}),
        &[("if-match", "\"4\"")],
    )
    .await;
    assert_eq!(both.status, 400);
    // application/json is accepted too
    let plain = api
        .call(
            "u1",
            "PATCH",
            ITEM,
            &format!("{COLLECTION}/{id}"),
            Some(json!({"body_md": "plain"})),
        )
        .await;
    assert_eq!(plain.status, 200);
    // unknown ids and non-uuids are 404
    let missing = patch(
        &api,
        "u1",
        &uuid::Uuid::now_v7().to_string(),
        json!({"body_md": "x"}),
        &[],
    )
    .await;
    assert_eq!(missing.status, 404);
    let junk = patch(&api, "u1", "not-a-uuid", json!({"body_md": "x"}), &[]).await;
    assert_eq!(junk.status, 404);
    let empty = patch(&api, "u1", id, json!({"body_md": ""}), &[]).await;
    assert_eq!(empty.status, 422);
}

#[tokio::test]
async fn an_agent_must_send_a_version_and_edits_only_its_own_runs_comments() {
    let (fx, api) = setup().await;
    let _ = fx.entity("T-8").await;
    let human = post(&api, "u1", "tx:T-8", "human", None).await.body;
    let by_agent = post(&api, "agent-c", "tx:T-8", "from TH-1", None).await;
    assert_eq!(by_agent.status, 201, "{:?}", by_agent.body);
    assert_eq!(by_agent.body["author_via"]["agent"]["ref"], "TH-1");
    let id = by_agent.body["id"].as_str().unwrap();
    let no_version = patch(&api, "agent-c", id, json!({"body_md": "x"}), &[]).await;
    assert_eq!(
        (no_version.status, no_version.code()),
        (428, "precondition_required")
    );
    let other_run = patch(
        &api,
        "agent-c2",
        id,
        json!({"body_md": "x"}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(other_run.status, 403);
    let on_human = patch(
        &api,
        "agent-c",
        human["id"].as_str().unwrap(),
        json!({"body_md": "x"}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(on_human.status, 403);
    let ok = patch(
        &api,
        "agent-c",
        id,
        json!({"body_md": "revised"}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!(ok.status, 200, "{:?}", ok.body);
}

#[tokio::test]
async fn delete_by_the_author_or_an_admin_never_an_agent_and_the_thread_stays() {
    let (fx, api) = setup().await;
    let _ = fx.entity("T-9").await;
    let root = post(&api, "u1", "tx:T-9", "root", None).await.body;
    let rid = root["id"].as_str().unwrap();
    let reply = post(&api, "u2", "tx:T-9", "reply", Some(rid)).await.body;
    let denied = delete(&api, "u3", rid).await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    let agent = delete(&api, "agent-c", rid).await;
    assert_eq!(agent.status, 403);
    let own = delete(&api, "u1", rid).await;
    assert_eq!(own.status, 204);
    assert_eq!(own.body, Value::Null);
    let admin = delete(&api, "u8-admin", reply["id"].as_str().unwrap()).await;
    assert_eq!(admin.status, 204, "{:?}", admin.body);
    let l = list(&api, "u1", "subject=tx:T-9").await;
    let items = l.body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(
        items
            .iter()
            .all(|c| c["body_md"] == "" && !c["deleted_at"].is_null())
    );
    let gone = delete(&api, "u1", &uuid::Uuid::now_v7().to_string()).await;
    assert_eq!(gone.status, 404);
}

#[tokio::test]
async fn a_member_who_lost_the_subject_cannot_touch_its_comments() {
    let (fx, api) = setup().await;
    let t = fx.entity("T-10").await;
    let c = post(&api, "u2", "tx:T-10", "mine", None).await.body;
    fx.restrict(&t, &[user(1)]).await;
    let id = c["id"].as_str().unwrap();
    assert_eq!(
        patch(&api, "u2", id, json!({"body_md": "x"}), &[])
            .await
            .status,
        404
    );
    assert_eq!(delete(&api, "u2", id).await.status, 404);
    assert_eq!(list(&api, "u2", "subject=tx:T-10").await.status, 404);
}

#[tokio::test]
async fn the_idempotency_key_travels_on_the_comment_event() {
    let (fx, api) = setup().await;
    let _ = fx.entity("T-11").await;
    let body = json!({"subject": "tx:T-11", "body_md": "once"});
    let r = api
        .call_with(
            "u1",
            "POST",
            COLLECTION,
            COLLECTION,
            Some(body),
            "application/json",
            &[("idempotency-key", "k-1")],
        )
        .await;
    assert_eq!(r.status, 201, "{:?}", r.body);
    let keys: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT client_key FROM events.outbox WHERE type = 'comments.comment.created'",
    )
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    assert_eq!(keys, [Some("k-1".to_owned())]);
}

#[tokio::test]
async fn an_agent_without_a_direct_write_policy_is_refused_with_the_policy_named() {
    let (fx, api) = setup().await;
    let _ = fx.entity("T-42").await;
    let made = post(&api, "agent-c", "tx:T-42", "direct", None).await;
    assert_eq!(made.status, 201, "{:?}", made.body);
    let refused = post(&api, "agent-c-review", "tx:T-42", "no", None).await;
    assert_eq!((refused.status, refused.code()), (403, "forbidden"));
    assert!(refused.body["detail"].as_str().unwrap().contains("review"));
    let id = made.body["id"].as_str().unwrap();
    let edit = patch(
        &api,
        "agent-c-review",
        id,
        json!({"body_md": "no"}),
        &[("if-match", "\"1\"")],
    )
    .await;
    assert_eq!((edit.status, edit.code()), (403, "forbidden"));
    let listed = list(&api, "u1", "subject=tx:T-42").await;
    assert_eq!(listed.body["items"].as_array().unwrap().len(), 1);
}

async fn delete_with(api: &Api, token: &str, id: &str, headers: &[(&str, &str)]) -> Reply {
    api.call_with(
        token,
        "DELETE",
        ITEM,
        &format!("{COLLECTION}/{id}"),
        None,
        "application/json",
        headers,
    )
    .await
}

#[tokio::test]
async fn delete_honours_if_match() {
    let (fx, api) = setup().await;
    let t = fx.entity("T-43").await;
    let made = post(&api, "u1", "tx:T-43", "to delete", None).await;
    let id = made.body["id"].as_str().unwrap().to_owned();
    // edit once: the version is now 2
    let ok = patch(&api, "u1", &id, json!({"body_md": "edited"}), &[]).await;
    assert_eq!(ok.headers["etag"], "\"2\"");
    let stale = delete_with(&api, "u1", &id, &[("if-match", "\"1\"")]).await;
    assert_eq!((stale.status, stale.code()), (412, "version_conflict"));
    let l = list(&api, "u1", &format!("subject={}", subject(&t))).await;
    assert_eq!(l.body["items"][0]["body_md"], "edited");
    assert!(l.body["items"][0]["deleted_at"].is_null(), "{:?}", l.body);
    let ok = delete_with(&api, "u1", &id, &[("if-match", "\"2\"")]).await;
    assert_eq!(ok.status, 204, "{:?}", ok.body);
    // no header: a session deletes without a precondition
    let other = post(&api, "u1", "tx:T-43", "second", None).await;
    let other = other.body["id"].as_str().unwrap().to_owned();
    let ok = delete_with(&api, "u1", &other, &[]).await;
    assert_eq!(ok.status, 204, "{:?}", ok.body);
}
