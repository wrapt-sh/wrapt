//! Assignment grants access only with sharing rights and safe provenance.
use crate::support::{http::Api, user};
use serde_json::json;
use wrapt_core::principal::Role;
use wrapt_identity::SeedUser;

async fn another_guest(api: &Api) {
    api.fx
        .deps
        .identity
        .seed_users(&[SeedUser {
            id: user(10),
            email: "collaborator@wrapt.example",
            handle: "@collaborator",
            display_name: "Fictional collaborator",
            role: Role::Guest,
        }])
        .await
        .unwrap();
}

#[tokio::test]
async fn guest_assignment_requires_share_and_preserves_acl() {
    let api = Api::new().await;
    another_guest(&api).await;
    let task = api
        .create(
            "tok-ann",
            json!({"title":"Shared work","principals":[user(3)]}),
        )
        .await;
    assert_eq!(task.status, 201);
    let key = task.body["key"].as_str().unwrap();
    let denied = api
        .patch("tok-guest", key, &[], json!({"assignee_id":user(10)}))
        .await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    let after = api.get("tok-ann", key).await;
    assert_eq!(after.body, task.body);
    let principals: Vec<uuid::Uuid> =
        sqlx::query_scalar("SELECT acl_principals FROM graph.entity WHERE id=$1")
            .bind(
                task.body["id"]
                    .as_str()
                    .unwrap()
                    .parse::<uuid::Uuid>()
                    .unwrap(),
            )
            .fetch_one(api.fx.test.admin())
            .await
            .unwrap();
    assert_eq!(principals, vec![user(3).as_uuid()]);
}

#[tokio::test]
async fn agent_assignment_requires_share_with_if_match() {
    let api = Api::new().await;
    let task = api.create_ok("Agent assignment").await;
    let key = task["key"].as_str().unwrap();
    let denied = api
        .patch(
            "tok-agent",
            key,
            &[("If-Match", "\"1\"")],
            json!({"assignee_id":user(3)}),
        )
        .await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    assert_eq!(api.get("tok-ann", key).await.body, task);
}

#[tokio::test]
async fn member_assignment_shares_guest_and_allows_read() {
    let api = Api::new().await;
    let task = api.create_ok("Member assignment").await;
    let key = task["key"].as_str().unwrap();
    assert_eq!(api.get("tok-guest", key).await.status, 404);
    let changed = api
        .patch("tok-ann", key, &[], json!({"assignee_id":user(3)}))
        .await;
    assert_eq!(changed.status, 200, "{}", changed.body);
    assert_eq!(changed.body["principals"], json!([user(3)]));
    assert_eq!(changed.body["assignee_id"], json!(user(3)));
    assert_eq!(api.get("tok-guest", key).await.status, 200);
    // Assigning an existing reader grants no access and needs no sharing permission.
    let allowed = api
        .patch(
            "tok-agent",
            key,
            &[("If-Match", "\"2\"")],
            json!({"assignee_id":user(3)}),
        )
        .await;
    assert_eq!(allowed.status, 200, "{}", allowed.body);
    let created = api
        .create(
            "tok-ann",
            json!({"title":"Assigned at creation","assignee_id":user(3)}),
        )
        .await;
    assert_eq!(created.status, 201, "{}", created.body);
    assert_eq!(created.body["principals"], json!([user(3)]));
}

#[tokio::test]
async fn assignment_refuses_excerpt_widening_from_restricted_source() {
    let api = Api::new().await;
    let source = api.create_ok("Initially public source").await;
    let task = api
        .create("tok-ann", json!({"title":"Excerpt holder","source":{"ref":source["key"],"excerpt":"Fictional excerpt"}}))
        .await;
    assert_eq!(task.status, 201, "{}", task.body);
    let source_key = source["key"].as_str().unwrap();
    let restricted = api
        .call(
            "tok-ann",
            "POST",
            "/api/v1/tasks/{key}:setVisibility",
            &format!("/api/v1/tasks/{source_key}:setVisibility"),
            &[],
            Some(json!({"visibility":"restricted","principals":[]})),
        )
        .await;
    assert_eq!(restricted.status, 200, "{}", restricted.body);
    let key = task.body["key"].as_str().unwrap();
    let denied = api
        .patch("tok-ann", key, &[], json!({"assignee_id":user(3)}))
        .await;
    assert_eq!((denied.status, denied.code()), (409, "conflict"));
    assert_eq!(api.get("tok-ann", key).await.body, task.body);
}

#[tokio::test]
async fn guest_creation_cannot_share_with_another_guest() {
    let api = Api::new().await;
    another_guest(&api).await;
    let own = api
        .create(
            "tok-guest",
            json!({"title":"Guest's work","assignee_id":user(3)}),
        )
        .await;
    assert_eq!(own.status, 201, "{}", own.body);
    assert_eq!(own.body["principals"], json!([user(3)]));
    let count = api.fx.count().await;
    let denied = api
        .create(
            "tok-guest",
            json!({"title":"Guest sharing","assignee_id":user(10)}),
        )
        .await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    assert_eq!(api.fx.count().await, count);
}

#[tokio::test]
async fn restricted_assignment_cannot_add_an_outside_guest() {
    let api = Api::new().await;
    let task = api
        .create(
            "tok-ann",
            json!({"title":"Restricted work","visibility":"restricted"}),
        )
        .await;
    assert_eq!(task.status, 201);
    let key = task.body["key"].as_str().unwrap();
    let denied = api
        .patch("tok-ann", key, &[], json!({"assignee_id":user(3)}))
        .await;
    assert_eq!((denied.status, denied.code()), (422, "validation_failed"));
    assert_eq!(denied.body["errors"][0]["pointer"], "/assignee_id");
    assert_eq!(api.get("tok-ann", key).await.body, task.body);
}

#[tokio::test]
async fn agent_accept_assignment_requires_share() {
    let api = Api::new().await;
    let task = api
        .create("tok-ann", json!({"title":"Suggestion","mode":"suggest"}))
        .await;
    assert_eq!(task.status, 201);
    let key = task.body["key"].as_str().unwrap();
    let denied = api
        .call(
            "tok-agent",
            "POST",
            "/api/v1/tasks/{key}:accept",
            &format!("/api/v1/tasks/{key}:accept"),
            &[
                ("If-Match", "\"1\""),
                ("Idempotency-Key", "accept-assignment"),
            ],
            Some(json!({"assignee_id":user(3)})),
        )
        .await;
    assert_eq!((denied.status, denied.code()), (403, "forbidden"));
    assert_eq!(api.get("tok-ann", key).await.body, task.body);
}

#[tokio::test]
async fn agent_batch_assignment_requires_share() {
    let api = Api::new().await;
    for atomic in [false, true] {
        let task = api.create_ok("Batched assignment").await;
        let key = task["key"].as_str().unwrap();
        let denied = api
            .call(
                "tok-agent", "POST", "/api/v1/tasks:batchUpdate", "/api/v1/tasks:batchUpdate",
                &[("Idempotency-Key", if atomic { "atomic-assignment" } else { "batch-assignment" })],
                Some(json!({"atomic":atomic,"items":[{"key":key,"if_match":1,"patch":{"assignee_id":user(3)}}]})),
            )
            .await;
        assert_eq!(denied.body[0]["status"], 403, "{}", denied.body);
        assert_eq!(denied.body[0]["problem"]["code"], "forbidden");
        assert_eq!(api.get("tok-ann", key).await.body, task);
    }
}
