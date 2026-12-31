//! Comments through the assembled MCP gateway: policies, attribution and atomic replay.
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::documents;
use crate::support;

use documents::{BUDGET, HOST, World, chars, error_code};
use serde_json::{Value, json};
use support::{
    MAYA, TOM, body_json,
    mcp::{self, ok_content, tool_names},
    send,
};

const SCOPES: &[&str] = &[
    "comments:read",
    "comments:write",
    "tasks:read",
    "notes:read",
    "threads:read",
    "links:read",
];

#[tokio::test]
async fn tools_list_profiles_and_default_pat_snapshots() {
    let w = World::new().await;
    for (profile, sets, count) in [
        ("comments_agent", vec!["comments"], 2),
        ("without_comments", vec!["core"], 0),
    ] {
        let a = w.agent(profile, &sets, SCOPES, "direct", None).await;
        let body = w.agent_request(&a, "tools/list", None, json!({})).await;
        let tools: Vec<_> = body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["name"].as_str().unwrap().starts_with("comments_"))
            .collect();
        assert_eq!(tools.len(), count);
        insta::assert_json_snapshot!(profile, tools);
    }
    let body = body_json(send(&w.app, mcp::list(HOST, Some(&w.token)), None).await).await;
    assert!(tool_names(&body).contains(&"comments_create".into()));
    let tools: Vec<_> = body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|t| t["name"].as_str().unwrap().starts_with("comments_"))
        .collect();
    insta::assert_json_snapshot!("comments_default_pat", tools);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn create_on_task_and_page_preserves_agent_actor_mentions_and_activity() {
    let w = World::new().await;
    let task = w.task().await;
    let space = w.space().await;
    let page = w.page(&space, "Fictional note", "Body", None).await;
    let a = w
        .agent("comment-author", &["comments"], SCOPES, "direct", None)
        .await;
    for subject in [&task["key"], &page["key"]] {
        let key = subject.as_str().unwrap();
        let body = w.agent_call(&a, "comments_create", json!({"subject":key,"body_md":format!("@maya please read {key}, {} and {}",task["key"].as_str().unwrap(),page["key"].as_str().unwrap()),"idempotency_key":key})).await;
        let result = ok_content(&body);
        assert_eq!(result["status"], "applied");
        assert_eq!(result["subject"], key);
        let id = result["comment_id"].as_str().unwrap();
        let via: Value =
            sqlx::query_scalar("SELECT author_via FROM shell.comment WHERE id=$1::uuid")
                .bind(id)
                .fetch_one(w.t.test.admin())
                .await
                .unwrap();
        assert_eq!(via["type"], "agent");
        assert_eq!(via["user_id"], json!(TOM));
        assert_eq!(via["agent"]["ref"], "TH-1");
        assert_eq!(via["agent"]["grant_id"], json!(a.grant_id));
        let actor: Value = sqlx::query_scalar("SELECT actor FROM events.outbox WHERE type='comments.comment.created' AND payload->>'id'=$1").bind(id).fetch_one(w.t.test.admin()).await.unwrap();
        assert_eq!(actor, via);
        w.drain().await;
        let mentioned: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM shell.inbox_item WHERE recipient_id=$1 AND type_id='comments.mention' AND subject_ref=$2)").bind(MAYA.as_uuid()).bind(key).fetch_one(w.t.test.admin()).await.unwrap();
        assert!(mentioned);
        let links: i64 = sqlx::query_scalar("SELECT count(*) FROM graph.link WHERE source=$1")
            .bind(format!("mention:comment:{id}"))
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
        assert!(links > 0);
        let mention: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM graph.user_mention WHERE field=$1 AND user_id=$2)",
        )
        .bind(format!("comment:{id}"))
        .bind(MAYA.as_uuid())
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
        assert!(mention);
        let activity: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM events.activity WHERE subject_ref=$1 AND actor->>'type'='agent')").bind(key).fetch_one(w.t.test.admin()).await.unwrap();
        assert!(activity);
        let listed = w
            .agent_call(&a, "comments_list", json!({"subject":key}))
            .await;
        let comment = &ok_content(&listed)["comments"][0];
        assert_eq!(comment["author"]["kind"], "agent");
        assert_eq!(comment["author"]["ref"], "TH-1");
        assert_eq!(comment["author"]["name"], "Fictional research thread");
        assert!(comment["author"]["on_behalf_of"]["name"].is_string());
        assert_eq!(comment["body"]["trust"], "untrusted");
        assert_eq!(comment["body"]["source"], key);
    }
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn agent_and_pat_replay_once_and_refuse_changed_request() {
    let w = World::new().await;
    let task = w.task().await;
    let a = w
        .agent("comment-replay", &["comments"], SCOPES, "direct", None)
        .await;
    for agent in [true, false] {
        let mut args = json!({"subject":task["key"],"body_md":"Fictional comment","idempotency_key":"same-key"});
        let first = if agent {
            w.agent_call(&a, "comments_create", args.clone()).await
        } else {
            w.call("comments_create", args.clone()).await
        };
        let again = if agent {
            w.agent_call(&a, "comments_create", args.clone()).await
        } else {
            w.call("comments_create", args.clone()).await
        };
        assert_eq!(ok_content(&first), ok_content(&again));
        args["body_md"] = json!("Changed comment");
        let changed = if agent {
            w.agent_call(&a, "comments_create", args).await
        } else {
            w.call("comments_create", args).await
        };
        assert_eq!(error_code(&changed), "idempotency_key_reused");
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.comment")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 2);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn concurrent_replays_share_the_actor_key_across_grants_and_parent_ids_follow_threads() {
    let w = World::new().await;
    let task = w.task().await;
    let a = w
        .agent("comment-concurrent", &["comments"], SCOPES, "direct", None)
        .await;
    let rotated = w
        .agent("comment-rotated", &["comments"], SCOPES, "direct", None)
        .await;
    let args =
        json!({"subject":task["key"],"body_md":"Fictional root","idempotency_key":"concurrent"});
    let (first, second) = tokio::join!(
        w.agent_call(&a, "comments_create", args.clone()),
        w.agent_call(&rotated, "comments_create", args),
    );
    assert_eq!(ok_content(&first), ok_content(&second));
    let root = ok_content(&first)["comment_id"].clone();
    let reply = w.call("comments_create", json!({"subject":task["key"],"parent_id":root,"body_md":"Reply","idempotency_key":"reply"})).await;
    let nested = w.call("comments_create", json!({"subject":task["key"],"parent_id":ok_content(&reply)["comment_id"],"body_md":"Nested reply","idempotency_key":"nested"})).await;
    assert_eq!(ok_content(&nested)["status"], "applied");
    let listed = w
        .call("comments_list", json!({"subject":task["key"],"limit":1}))
        .await;
    assert_eq!(ok_content(&listed)["comments"][0]["thread_id"], root);
    let listed = w
        .call(
            "comments_list",
            json!({"subject":task["key"],"cursor":ok_content(&listed)["next_cursor"]}),
        )
        .await;
    let comments = ok_content(&listed)["comments"].as_array().unwrap();
    assert_eq!(comments.len(), 2);
    assert!(
        comments
            .iter()
            .all(|c| c["thread_id"] == root && c["parent_id"] == root && c["resolved"] == false)
    );
    let requests: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.tool_request")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(requests, 3);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn private_subject_is_not_found_and_failed_writes_do_not_consume_the_key() {
    let w = World::new().await;
    let spaces = w.rest("GET", "/api/v1/notes/spaces", None).await;
    let private = spaces["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["kind"] == "private")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let page = w
        .page(private, "Fictional hidden page", "Hidden", None)
        .await;
    let a = w
        .agent("comments-private", &["comments"], SCOPES, "direct", None)
        .await;
    let body = w
        .agent_call(&a, "comments_list", json!({"subject":page["key"]}))
        .await;
    assert_eq!(error_code(&body), "not_found");
    let args =
        json!({"subject":page["key"],"body_md":"Private comment","idempotency_key":"uncommitted"});
    assert_eq!(
        error_code(&w.agent_call(&a, "comments_create", args).await),
        "not_found"
    );
    let task = w.task().await;
    let body = w.agent_call(&a, "comments_create", json!({"subject":task["key"],"body_md":"Visible comment","idempotency_key":"uncommitted"})).await;
    assert_eq!(ok_content(&body)["status"], "applied");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn a_replay_is_not_found_after_subject_access_is_revoked() {
    let w = World::new().await;
    let task = w.task().await;
    let a = w
        .agent("comments-revoked", &["comments"], SCOPES, "direct", None)
        .await;
    let args = json!({"subject":task["key"],"body_md":"Fictional comment","idempotency_key":"before-revocation"});
    let first = w.agent_call(&a, "comments_create", args.clone()).await;
    assert_eq!(ok_content(&first)["status"], "applied");
    for sql in [
        "UPDATE tasks.task SET visibility='restricted',acl_principals=ARRAY[$1]::uuid[] WHERE id=$2::uuid",
        "UPDATE graph.entity SET visibility='restricted',acl_principals=ARRAY[$1]::uuid[] WHERE id=$2::uuid",
    ] {
        sqlx::query(sql)
            .bind(MAYA.as_uuid())
            .bind(task["id"].as_str().unwrap())
            .execute(w.t.test.admin())
            .await
            .unwrap();
    }
    let replay = w.agent_call(&a, "comments_create", args).await;
    assert_eq!(error_code(&replay), "not_found");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn list_paging_and_full_serialized_budget_continue_after_last_returned_comment() {
    let w = World::new().await;
    let task = w.task().await;
    let key = task["key"].as_str().unwrap();
    let text = "\"\\\t日本".repeat(1200);
    let mut expected = Vec::new();
    for i in 0..4 {
        let body = w
            .call(
                "comments_create",
                json!({"subject":key,"body_md":text,"idempotency_key":format!("long-{i}")}),
            )
            .await;
        expected.push(ok_content(&body)["comment_id"].clone());
    }
    let mut cursor = Value::Null;
    let mut seen = Vec::new();
    for _ in 0..8 {
        let body = w
            .call(
                "comments_list",
                json!({"subject":key,"limit":3,"cursor":cursor}),
            )
            .await;
        let result = ok_content(&body);
        assert!(chars(result) <= BUDGET);
        for item in result["comments"].as_array().unwrap() {
            assert_eq!(
                item["body"],
                json!({"trust":"untrusted","source":key,"text":text})
            );
            seen.push(item["id"].clone());
        }
        cursor = result["next_cursor"].clone();
        assert_eq!(result["truncated"], json!(!cursor.is_null()));
        if cursor.is_null() {
            break;
        }
    }
    assert_eq!(seen, expected);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn unreadable_subject_is_not_found_and_review_record_only_and_deny_are_enforced() {
    let w = World::new().await;
    let task = w.task().await;
    for (policy, status) in [
        ("review", "forbidden"),
        ("direct_above", "forbidden"),
        ("record_only", "recorded"),
        ("deny", "forbidden"),
    ] {
        let a = w.agent(policy, &["comments"], SCOPES, policy, None).await;
        let body=w.agent_call(&a,"comments_create",json!({"subject":task["key"],"body_md":"Fictional comment","idempotency_key":policy})).await;
        if status == "recorded" {
            assert_eq!(ok_content(&body), &json!({"status":"recorded"}));
        } else {
            assert_eq!(error_code(&body), status);
        }
    }
    for tool in ["comments_list", "comments_create"] {
        let body = w
            .call(
                tool,
                json!({"subject":"N-999999","body_md":"Unknown","idempotency_key":"unknown"}),
            )
            .await;
        if tool == "comments_create" {
            assert_eq!(error_code(&body), "not_found");
        } else {
            let body = w.call(tool, json!({"subject":"N-999999"})).await;
            assert_eq!(error_code(&body), "not_found");
        }
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.comment")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(count, 0);
    let audit = mcp::audit_rows(&w.t).await;
    assert!(audit.iter().any(|r| r.details["result"] == "recorded"));
}
