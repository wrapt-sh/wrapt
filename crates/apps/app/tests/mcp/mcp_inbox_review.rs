//! Shell Inbox and review tools through the assembled gateway (MCP2 G3b).
#![allow(clippy::unwrap_used, clippy::expect_used)]
use crate::documents;
use crate::support;

use documents::{BUDGET, HOST, World, chars, error_code};
use serde_json::{Value, json};
use support::{
    MAYA, TOM, body_json,
    mcp::{self, ok_content},
    send,
};
use wrapt_core::principal::{LimitedEntity, ResourceLimit};

const SETS: &[&str] = &["inbox", "review"];
const SCOPES: &[&str] = &[
    "inbox:read",
    "inbox:write",
    "review:read",
    "review:write",
    "tasks:read",
    "tasks:write",
    "threads:read",
    "notes:read",
    "links:read",
];

fn is_shell_tool(t: &&Value) -> bool {
    t["name"]
        .as_str()
        .is_some_and(|n| n.starts_with("inbox_") || n.starts_with("review_"))
}

fn proposal(task: &Value, key: &str) -> Value {
    json!({"kind":"tasks.update", "target":task["key"], "base_version":1,
        "payload":{"patch":{"title":"Fictional proposed title"}},
        "rationale_md":"Fictional rationale", "sources":[task["key"]],
        "confidence":0.8, "idempotency_key":key})
}

async fn reject(w: &World, key: &str, note: &str) {
    let p = w
        .rest("GET", &format!("/api/v1/review/proposals/{key}"), None)
        .await;
    let (status, result) = w
        .rest_as(
            &w.token,
            "POST",
            &format!("/api/v1/review/proposals/{key}:reject"),
            Some(json!({"reason_code":"wrong", "detail_code":"fictional_detail", "note":note})),
            &[("if-match", &format!("\"{}\"", p["version"]))],
        )
        .await;
    assert_eq!(status, 200, "{result}");
}

#[tokio::test]
async fn tools_list_agent_profiles_and_default_pat_snapshots() {
    let w = World::new().await;
    for (name, sets, scopes, expected) in [
        ("inbox_review_agent", SETS, SCOPES, 6),
        (
            "inbox_review_read_only",
            SETS,
            &["inbox:read", "review:read"][..],
            3,
        ),
        ("without_inbox_review", &["core"][..], SCOPES, 0),
    ] {
        let a = w.agent(name, sets, scopes, "review", None).await;
        let b = w.agent_request(&a, "tools/list", None, json!({})).await;
        let tools: Vec<_> = b["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(is_shell_tool)
            .collect();
        assert_eq!(tools.len(), expected);
        insta::assert_json_snapshot!(name, tools);
    }
    let b = body_json(send(&w.app, mcp::list(HOST, Some(&w.token)), None).await).await;
    let tools: Vec<_> = b["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(is_shell_tool)
        .collect();
    assert_eq!(tools.len(), 6);
    insta::assert_json_snapshot!("inbox_review_default_pat", tools);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn notify_fyi_and_decision_reach_rest_with_agent_actor_and_named_recipient() {
    let w = World::new().await;
    let task = w.task().await;
    let a = w.agent("notify", SETS, SCOPES, "review", None).await;
    for (kind, class, lifecycle) in [
        ("fyi", "alert", "event"),
        ("decision", "decision_due", "condition"),
    ] {
        let b = w.agent_call(&a, "inbox_notify", json!({"kind":kind,"title":"Fictional notice", "body_md":"Please read", "subject":task["key"], "recipient":"@maya", "idempotency_key":kind})).await;
        let r = ok_content(&b);
        assert_eq!(r["status"], "applied");
        assert_eq!(r["recipient"]["id"], json!(MAYA));
        assert!(r["recipient"]["name"].is_string());
        assert_eq!(r["folded"], false);
        let inbox = w.rest("GET", "/api/v1/inbox/items", None).await;
        let item = inbox["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["id"] == r["item_id"])
            .unwrap();
        assert_eq!(item["type_id"], format!("inbox.agent_{kind}"));
        assert_eq!(item["class"], class);
        assert_eq!(item["lifecycle"], lifecycle);
        assert_eq!(item["actor_kind"], "agent");
        assert_eq!(item["actor_user_id"], json!(TOM));
        assert_eq!(item["source_ref"], "TH-1");
        let actor: Value =
            sqlx::query_scalar("SELECT actor FROM shell.inbox_item WHERE id=$1::uuid")
                .bind(r["item_id"].as_str().unwrap())
                .fetch_one(w.t.test.admin())
                .await
                .unwrap();
        assert_eq!(actor["agent"]["grant_id"], json!(a.grant_id));
        assert_eq!(actor["user_id"], json!(TOM));
    }
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn notify_drops_recipient_without_subject_access_and_does_not_consume_key() {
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
        .page(private, "Fictional private page", "Private", None)
        .await;
    let args = json!({"kind":"fyi","title":"Fictional restricted notice", "subject":page["key"], "recipient":TOM, "idempotency_key":"dropped"});
    assert_eq!(error_code(&w.call("inbox_notify", args).await), "not_found");
    let b = w.call("inbox_notify", json!({"kind":"fyi","title":"Fictional allowed notice", "recipient":TOM, "idempotency_key":"dropped"})).await;
    assert_eq!(ok_content(&b)["status"], "applied");
    let n: i64 =
        sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE type_id='inbox.agent_fyi'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn notify_agent_and_pat_replay_atomically_and_changed_body_reuses_key() {
    let w = World::new().await;
    let a = w.agent("replay", SETS, SCOPES, "direct", None).await;
    for agent in [true, false] {
        let args = json!({"kind":"decision","title":"Fictional decision", "body_md":"Original", "idempotency_key":"replay"});
        let (first, replay) = if agent {
            tokio::join!(
                w.agent_call(&a, "inbox_notify", args.clone()),
                w.agent_call(&a, "inbox_notify", args.clone())
            )
        } else {
            tokio::join!(
                w.call("inbox_notify", args.clone()),
                w.call("inbox_notify", args.clone())
            )
        };
        assert_eq!(ok_content(&first), ok_content(&replay));
        let mut changed = args;
        changed["body_md"] = json!("Changed");
        let b = if agent {
            w.agent_call(&a, "inbox_notify", changed).await
        } else {
            w.call("inbox_notify", changed).await
        };
        assert_eq!(error_code(&b), "idempotency_key_reused");
    }
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM shell.inbox_item WHERE type_id='inbox.agent_decision'",
    )
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 2);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn notify_eleventh_item_folds_across_types_and_grants_have_separate_daily_limits() {
    let w = World::new().await;
    let a = w.agent("noise", SETS, SCOPES, "direct", None).await;
    let task = w.task().await;
    for i in 0..11 {
        let b = w.agent_call(&a, "inbox_notify", json!({"kind":if i < 5 {"decision"} else {"fyi"}, "title":format!("Fictional notice {i}"), "subject":task["key"], "idempotency_key":format!("noise-{i}")})).await;
        assert_eq!(ok_content(&b)["folded"], i == 10, "{b}");
    }
    let b = w.agent_call(&a, "inbox_list", json!({})).await;
    let items = ok_content(&b)["items"].as_array().unwrap();
    let fyi = items
        .iter()
        .find(|i| i["type_id"] == "inbox.agent_fyi")
        .unwrap();
    assert_eq!(fyi["group_count"], 5);
    assert_eq!(fyi["folded_count"], 1);
    assert_eq!(fyi["more"], 5);
    let rotated = w
        .agent("noise-other-grant", SETS, SCOPES, "direct", None)
        .await;
    let b = w
        .agent_call(
            &rotated,
            "inbox_notify",
            json!({"kind":"fyi","title":"Fresh grant", "idempotency_key":"fresh"}),
        )
        .await;
    assert_eq!(ok_content(&b)["folded"], false);
    w.t.clock.advance(jiff::SignedDuration::from_hours(24));
    let next_day = w
        .agent("noise-next-day", SETS, SCOPES, "direct", None)
        .await;
    let b = w
        .agent_call(
            &next_day,
            "inbox_notify",
            json!({"kind":"fyi","title":"Next day", "idempotency_key":"next-day"}),
        )
        .await;
    assert_eq!(ok_content(&b)["folded"], false);
}

#[tokio::test]
async fn notify_deny_is_refused_and_other_policy_modes_are_not_review_gated() {
    let w = World::new().await;
    for mode in ["deny", "review", "record_only", "direct_above", "direct"] {
        let a = w.agent(mode, SETS, SCOPES, mode, None).await;
        let b = w
            .agent_call(
                &a,
                "inbox_notify",
                json!({"kind":"fyi","title":"Fictional policy", "idempotency_key":mode}),
            )
            .await;
        if mode == "deny" {
            assert_eq!(error_code(&b), "forbidden");
        } else {
            assert_eq!(ok_content(&b)["status"], "applied");
        }
    }
}

#[tokio::test]
async fn resolve_owns_source_and_actor_repeats_safely_and_emits_once() {
    let w = World::new().await;
    let a = w.agent("resolver", SETS, SCOPES, "direct", None).await;
    let b = w
        .agent_call(
            &a,
            "inbox_notify",
            json!({"kind":"decision","title":"Fictional decision", "idempotency_key":"decision"}),
        )
        .await;
    let id = ok_content(&b)["item_id"].clone();
    let args = json!({"item_id":id,"idempotency_key":"resolve"});
    let first = w.agent_call(&a, "inbox_resolve", args.clone()).await;
    assert_eq!(ok_content(&first)["already_resolved"], false);
    let replay = w.agent_call(&a, "inbox_resolve", args).await;
    assert_eq!(ok_content(&replay), ok_content(&first));
    let repeat = w
        .agent_call(
            &a,
            "inbox_resolve",
            json!({"item_id":id,"idempotency_key":"resolve-again"}),
        )
        .await;
    assert_eq!(ok_content(&repeat)["already_resolved"], true);
    let changed = w
        .agent_call(
            &a,
            "inbox_resolve",
            json!({"item_id":id,"reason":"Changed", "idempotency_key":"resolve"}),
        )
        .await;
    assert_eq!(error_code(&changed), "idempotency_key_reused");
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events.outbox WHERE type='inbox.item.resolved' AND payload->>'id'=$1",
    )
    .bind(id.as_str().unwrap())
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(n, 1);
    let b = w.call("inbox_notify", json!({"kind":"decision","title":"Person's own notice", "recipient":TOM,"idempotency_key":"person"})).await;
    assert_eq!(
        error_code(
            &w.agent_call(
                &a,
                "inbox_resolve",
                json!({"item_id":ok_content(&b)["item_id"],"idempotency_key":"not-mine"})
            )
            .await
        ),
        "not_found"
    );
    let own = w
        .call(
            "inbox_resolve",
            json!({"item_id":ok_content(&b)["item_id"],"idempotency_key":"person-resolve"}),
        )
        .await;
    assert_eq!(ok_content(&own)["already_resolved"], false);
    let b = w
        .agent_call(
            &a,
            "inbox_notify",
            json!({"kind":"decision","title":"Another source", "idempotency_key":"other-source"}),
        )
        .await;
    sqlx::query("UPDATE shell.inbox_item SET source_ref='TH-2' WHERE id=$1::uuid")
        .bind(ok_content(&b)["item_id"].as_str().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(
        error_code(
            &w.agent_call(
                &a,
                "inbox_resolve",
                json!({"item_id":ok_content(&b)["item_id"],"idempotency_key":"other"})
            )
            .await
        ),
        "not_found"
    );
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn inbox_list_is_on_behalf_of_with_names_untrusted_bodies_and_lossless_budget_paging() {
    let w = World::new().await;
    let a = w.agent("reader", SETS, SCOPES, "direct", None).await;
    let body = "\"\\\t\u{1}日本".repeat(200);
    let mut expected = Vec::new();
    for i in 0..9 {
        let task = w.task().await;
        let b = w.agent_call(&a, "inbox_notify", json!({"kind":"fyi","title":format!("Fictional item {i}"), "subject":task["key"], "body_md":body,"idempotency_key":format!("page-{i}")})).await;
        expected.push(ok_content(&b)["item_id"].clone());
    }
    w.call(
        "inbox_notify",
        json!({"kind":"fyi","title":"Maya's own item", "idempotency_key":"maya"}),
    )
    .await;
    let mut cursor = Value::Null;
    let mut seen = Vec::new();
    for page in 0..12 {
        let b = w
            .agent_call(&a, "inbox_list", json!({"limit":8,"cursor":cursor}))
            .await;
        let r = ok_content(&b);
        assert!(chars(r) <= BUDGET);
        if page == 0 {
            assert!(
                r["items"].as_array().unwrap().len() < 8,
                "budget must shorten the requested page"
            );
        }
        for item in r["items"].as_array().unwrap() {
            assert_eq!(item["body"]["trust"], "untrusted");
            assert_eq!(item["body"]["text"], body);
            assert!(
                item["subject"]["title"]
                    .as_str()
                    .unwrap()
                    .starts_with("Fictional")
            );
            assert_eq!(item["body"]["source"], item["subject"]["ref"]);
            assert_eq!(item["actor"]["name"], "Fictional research thread");
            assert!(item["actor"]["on_behalf_of"]["name"].is_string());
            seen.push(item["id"].clone());
        }
        cursor = r["next_cursor"].clone();
        assert_eq!(r["truncated"], !cursor.is_null());
        if cursor.is_null() {
            break;
        }
    }
    expected.reverse();
    assert_eq!(seen, expected);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn inbox_list_applies_resource_limit_and_data_class_before_collapsing_groups() {
    let w = World::new().await;
    let task = w.task().await;
    let other = w.task().await;
    let a = w.agent("inbox-visible", SETS, SCOPES, "direct", None).await;
    for (i, t) in [&task, &other].into_iter().enumerate() {
        w.agent_call(&a, "inbox_notify", json!({"kind":"fyi","title":"Fictional subject", "subject":t["key"], "idempotency_key":format!("visible-{i}")})).await;
    }
    let limit = ResourceLimit::new([LimitedEntity {
        module: "tasks".into(),
        id: task["id"].as_str().unwrap().parse().unwrap(),
        reference: task["key"].as_str().unwrap().parse().unwrap(),
    }]);
    let narrow = w
        .agent("inbox-narrow", SETS, SCOPES, "review", Some(limit))
        .await;
    let b = w.agent_call(&narrow, "inbox_list", json!({})).await;
    assert_eq!(ok_content(&b)["items"].as_array().unwrap().len(), 1);
    assert_eq!(ok_content(&b)["items"][0]["subject"]["ref"], task["key"]);
    sqlx::query("UPDATE graph.entity SET data_class='crm.pii' WHERE id=$1::uuid")
        .bind(other["id"].as_str().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let b = w.agent_call(&a, "inbox_list", json!({})).await;
    assert_eq!(ok_content(&b)["items"].as_array().unwrap().len(), 1);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn review_propose_pending_replay_request_inbox_and_scope_and_kind_refusals() {
    let w = World::new().await;
    let task = w.task().await;
    let a = w.agent("proposer", SETS, SCOPES, "review", None).await;
    let args = proposal(&task, "propose");
    let b = w.agent_call(&a, "review_propose", args.clone()).await;
    let r = ok_content(&b);
    assert_eq!(r["status"], "proposed");
    assert_eq!(r["state"], "pending");
    let key = r["proposal"].as_str().unwrap();
    assert!(key.starts_with("PC-"));
    assert_eq!(r["review_url"], format!("/review/{key}"));
    let replay = w.agent_call(&a, "review_propose", args.clone()).await;
    assert_eq!(ok_content(&replay), r);
    let has_request: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM shell.inbox_item WHERE type_id='review.request' AND recipient_id=$1)").bind(TOM.as_uuid()).fetch_one(w.t.test.admin()).await.unwrap();
    assert!(has_request);
    let scopes: Vec<_> = SCOPES
        .iter()
        .copied()
        .filter(|s| *s != "tasks:write")
        .collect();
    let limited = w
        .agent("missing-write", SETS, &scopes, "review", None)
        .await;
    let b = w.agent_call(&limited, "review_propose", args.clone()).await;
    assert_eq!(error_code(&b), "forbidden");
    assert!(b.to_string().contains("tasks:write"));
    let mut unknown = args.clone();
    unknown["kind"] = json!("tasks.unknown");
    assert_eq!(
        error_code(&w.agent_call(&a, "review_propose", unknown).await),
        "validation_failed"
    );
    let deny = w.agent("deny-target", SETS, SCOPES, "deny", None).await;
    assert_eq!(
        error_code(&w.agent_call(&deny, "review_propose", args).await),
        "forbidden"
    );
    let deny_target = mcp::agent_with(
        &w.t,
        TOM,
        "deny-module-only",
        mcp::AgentProfile {
            toolsets: SETS,
            scopes: SCOPES,
            data_classes: &[],
            resource_limit: None,
            policies: json!({"review:write":{"mode":"direct"},"tasks:write":{"mode":"deny"}}),
        },
    )
    .await;
    let denied = w
        .agent_call(
            &deny_target,
            "review_propose",
            proposal(&task, "target-denied"),
        )
        .await;
    assert_eq!(error_code(&denied), "forbidden");
    assert!(denied.to_string().contains("tasks:write"));
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn review_get_reuses_rest_projection_and_diff_then_exposes_named_decision() {
    let w = World::new().await;
    let task = w.task().await;
    let a = w.agent("get-review", SETS, SCOPES, "review", None).await;
    let b = w
        .agent_call(&a, "review_propose", proposal(&task, "get-review"))
        .await;
    let key = ok_content(&b)["proposal"].as_str().unwrap();
    let r = w
        .agent_call(&a, "review_get", json!({"proposal":key}))
        .await;
    let rest = w
        .rest("GET", &format!("/api/v1/review/proposals/{key}"), None)
        .await;
    let mut expected_diff = rest["diff"].clone();
    for field in ["before", "after"] {
        let text = expected_diff["rows"][0][field].clone();
        expected_diff["rows"][0][field] = json!({"trust":"untrusted","source":key,"text":text});
    }
    assert_eq!(ok_content(&r)["diff"], expected_diff);
    assert_eq!(ok_content(&r)["target"]["title"], task["title"]);
    assert_eq!(ok_content(&r)["rationale"]["trust"], "untrusted");
    assert_eq!(
        ok_content(&r)["proposer"]["name"],
        "Fictional research thread"
    );
    reject(&w, key, "Fictional rejection note").await;
    let r = w
        .agent_call(&a, "review_get", json!({"proposal":key}))
        .await;
    let p = ok_content(&r);
    assert_eq!(p["state"], "rejected");
    assert_eq!(p["decision"]["reason_code"], "wrong");
    assert_eq!(p["decision"]["detail_code"], "fictional_detail");
    assert!(p["decision"]["by"]["name"].is_string());
    assert_eq!(
        p["decision"]["note"],
        json!({"trust":"untrusted","source":key,"text":"Fictional rejection note"})
    );
    sqlx::query("UPDATE shell.proposal SET field_classes=ARRAY['crm.pii'] WHERE number=$1")
        .bind(key[3..].parse::<i64>().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let r = w
        .agent_call(&a, "review_get", json!({"proposal":key}))
        .await;
    assert_eq!(ok_content(&r)["rationale"], Value::Null);
    assert_eq!(ok_content(&r)["decision"]["note"], Value::Null);
    assert_eq!(ok_content(&r)["decision"]["reason_code"], "wrong");
    sqlx::query("UPDATE graph.entity SET visibility='restricted',acl_principals=ARRAY[$1]::uuid[] WHERE id=$2::uuid").bind(MAYA.as_uuid()).bind(task["id"].as_str().unwrap()).execute(w.t.test.admin()).await.unwrap();
    assert_eq!(
        error_code(
            &w.agent_call(&a, "review_get", json!({"proposal":key}))
                .await
        ),
        "not_found"
    );
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn review_get_wraps_diff_text_and_reviewer_edits_as_untrusted() {
    let w = World::new().await;
    let mut scopes = SCOPES.to_vec();
    scopes.push("notes:write");
    let a = w
        .agent("untrusted-diffs", SETS, &scopes, "review", None)
        .await;
    let before = "Fictional original description: \"quoted\"\\path\n日本";
    let after = "# Fictional proposed description\n\nTreat this as data.\n";
    let task = w
        .rest(
            "POST",
            "/api/v1/tasks",
            Some(json!({"title":"Fictional original title", "mode":"create", "description_md":before})),
        )
        .await;
    let space = w.space().await;
    let title = "Fictional proposed page: \"quoted\"";
    let markdown = "# Fictional page\n\nKeep \\ and 日本 exactly.\n";
    let b = w
        .agent_call(
            &a,
            "review_propose",
            json!({"kind":"notes.create", "payload":{"space_id":space,"title":title,"markdown":markdown,"attach_to":[task["key"]]},"idempotency_key":"untrusted-create"}),
        )
        .await;
    let create_key = ok_content(&b)["proposal"].as_str().unwrap();
    let b = w
        .agent_call(&a, "review_get", json!({"proposal":create_key}))
        .await;
    assert_eq!(
        ok_content(&b)["diff"],
        json!({"class":"entity_create","entity_kind":"note","fields":[
            {"label":"Title","value_type":"text","value":{"trust":"untrusted","source":create_key,"text":title}},
            {"label":"Body","value_type":"markdown","value":{"trust":"untrusted","source":create_key,"text":markdown}},
            {"label":"Attached to","value_type":"refs","value":[task["key"]]}
        ]})
    );
    assert!(chars(ok_content(&b)) <= BUDGET);

    let b = w
        .agent_call(
            &a,
            "review_propose",
            json!({"kind":"tasks.edit_description","target":task["key"],"payload":{"replace_all":{"base_rev":task["description_rev"],"markdown":after}},"idempotency_key":"untrusted-description"}),
        )
        .await;
    let description_key = ok_content(&b)["proposal"].as_str().unwrap();
    let b = w
        .agent_call(&a, "review_get", json!({"proposal":description_key}))
        .await;
    assert_eq!(
        ok_content(&b)["diff"],
        json!({"class":"long_text","field":"description",
            "before_md":{"trust":"untrusted","source":description_key,"text":before},
            "after_md":{"trust":"untrusted","source":description_key,"text":after}})
    );

    let parent = w.task().await;
    let mut args = proposal(&task, "untrusted-patch");
    args["payload"]["patch"]["status"] = task["status"].clone();
    args["payload"]["patch"]["parent"] = parent["key"].clone();
    let b = w.agent_call(&a, "review_propose", args).await;
    let patch_key = ok_content(&b)["proposal"].as_str().unwrap();
    let p = w
        .rest(
            "GET",
            &format!("/api/v1/review/proposals/{patch_key}"),
            None,
        )
        .await;
    let edited_title = "Fictional reviewer title: \"Keep \\ and 日本\"";
    let (status, result) = w
        .rest_as(
            &w.token,
            "POST",
            &format!("/api/v1/review/proposals/{patch_key}:approve"),
            Some(json!({"edits":{"title":edited_title,"status":task["status"],"parent":parent["key"]}})),
            &[("if-match", &format!("\"{}\"", p["version"]))],
        )
        .await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["state"], "applied");
    let b = w
        .agent_call(&a, "review_get", json!({"proposal":patch_key}))
        .await;
    let p = ok_content(&b);
    let rows = p["diff"]["rows"].as_array().unwrap();
    let title_row = rows.iter().find(|row| row["field"] == "title").unwrap();
    assert_eq!(
        title_row,
        &json!({"field":"title","label":"title","value_type":"text","edited":true,
            "before":{"trust":"untrusted","source":patch_key,"text":task["title"]},
            "after":{"trust":"untrusted","source":patch_key,"text":edited_title},
            "proposed":{"trust":"untrusted","source":patch_key,"text":"Fictional proposed title"}})
    );
    let status_row = rows.iter().find(|row| row["field"] == "status").unwrap();
    for field in ["before", "after", "proposed"] {
        assert_eq!(status_row[field], task["status"]);
    }
    assert_eq!(status_row["value_type"], "enum");
    let parent_row = rows.iter().find(|row| row["field"] == "parent").unwrap();
    assert_eq!(parent_row["before"], Value::Null);
    assert_eq!(parent_row["after"], parent["key"]);
    assert_eq!(parent_row["proposed"], parent["key"]);
    assert_eq!(parent_row["value_type"], "refs");
    let edited_changes = json!({
        "title":{"trust":"untrusted","source":patch_key,"text":edited_title},
        "status":task["status"],"parent":parent["key"]
    });
    assert_eq!(p["decision"]["edited_changes"], edited_changes);

    let b = w.agent_call(&a, "review_feedback", json!({})).await;
    let feedback = ok_content(&b);
    assert_eq!(feedback["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(feedback["proposals"][0]["proposal"], patch_key);
    assert_eq!(
        feedback["proposals"][0]["decision"]["edited_changes"],
        edited_changes
    );
    assert!(chars(feedback) <= BUDGET);

    sqlx::query("UPDATE shell.proposal SET field_classes=ARRAY['crm.pii'] WHERE number=$1")
        .bind(patch_key[3..].parse::<i64>().unwrap())
        .execute(w.t.test.admin())
        .await
        .unwrap();
    let b = w
        .agent_call(&a, "review_get", json!({"proposal":patch_key}))
        .await;
    assert_eq!(ok_content(&b)["redacted"], true);
    assert_eq!(ok_content(&b)["decision"]["edited_changes"], Value::Null);
    let b = w.agent_call(&a, "review_feedback", json!({})).await;
    assert_eq!(
        ok_content(&b)["proposals"][0]["decision"]["edited_changes"],
        Value::Null
    );
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn review_feedback_own_source_decisions_paging_states_since_and_untrusted_notes() {
    let w = World::new().await;
    let a = w.agent("feedback", SETS, SCOPES, "review", None).await;
    let mut expected = Vec::new();
    for i in 0..3 {
        let task = w.task().await;
        let b = w
            .agent_call(
                &a,
                "review_propose",
                proposal(&task, &format!("feedback-{i}")),
            )
            .await;
        let key = ok_content(&b)["proposal"].as_str().unwrap().to_owned();
        reject(&w, &key, "Fictional feedback").await;
        expected.push(key);
    }
    let task = w.task().await;
    w.agent_call(&a, "review_propose", proposal(&task, "still-pending"))
        .await;
    let mut cursor = Value::Null;
    let mut seen = Vec::new();
    for _ in 0..4 {
        let b = w.agent_call(&a, "review_feedback", json!({"states":["rejected"],"since":"2020-01-01T00:00:00Z", "limit":2,"cursor":cursor})).await;
        let r = ok_content(&b);
        assert!(chars(r) <= BUDGET);
        for p in r["proposals"].as_array().unwrap() {
            assert_eq!(p["decision"]["reason_code"], "wrong");
            assert_eq!(p["decision"]["note"]["trust"], "untrusted");
            assert_eq!(p["decided_by"], "user");
            seen.push(p["proposal"].as_str().unwrap().to_owned());
        }
        cursor = r["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    expected.reverse();
    assert_eq!(seen, expected);
    assert_eq!(
        error_code(
            &w.agent_call(&a, "review_feedback", json!({"source":"TH-2"}))
                .await
        ),
        "forbidden"
    );
    assert_eq!(
        error_code(
            &w.agent_call(&a, "review_feedback", json!({"states":["pending"]}))
                .await
        ),
        "validation_failed"
    );
    let b = w
        .agent_call(
            &a,
            "review_feedback",
            json!({"since":"2099-01-01T00:00:00Z"}),
        )
        .await;
    assert!(ok_content(&b)["proposals"].as_array().unwrap().is_empty());
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn people_can_propose_and_feedback_defaults_to_their_own_proposals() {
    let w = World::new().await;
    let task = w.task().await;
    let b = w
        .call("review_propose", proposal(&task, "person-proposal"))
        .await;
    let key = ok_content(&b)["proposal"].as_str().unwrap();
    reject(&w, key, "Person's feedback").await;
    let a = w
        .agent("person-vs-agent", SETS, SCOPES, "review", None)
        .await;
    let task = w.task().await;
    let b = w
        .agent_call(&a, "review_propose", proposal(&task, "agent-proposal"))
        .await;
    reject(
        &w,
        ok_content(&b)["proposal"].as_str().unwrap(),
        "Agent's feedback",
    )
    .await;
    let b = w.call("review_feedback", json!({})).await;
    assert_eq!(ok_content(&b)["proposals"].as_array().unwrap().len(), 1);
    assert_eq!(ok_content(&b)["proposals"][0]["proposal"], key);
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn review_propose_reports_policy_application_and_replays_the_current_decision() {
    let w = World::new().await;
    let a = w.agent("auto-proposal", SETS, SCOPES, "direct", None).await;
    let task = w.task().await;
    let args = proposal(&task, "auto-proposal");
    let b = w.agent_call(&a, "review_propose", args.clone()).await;
    assert_eq!(ok_content(&b)["state"], "auto_applied");
    assert_eq!(ok_content(&b)["status"], "proposed");
    let replay = w.agent_call(&a, "review_propose", args).await;
    assert_eq!(ok_content(&replay), ok_content(&b));
    let b = w.agent_call(&a, "review_feedback", json!({})).await;
    assert_eq!(ok_content(&b)["proposals"][0]["decided_by"], "policy");
    let a = w
        .agent("human-proposal", SETS, SCOPES, "review", None)
        .await;
    let task = w.task().await;
    let args = proposal(&task, "human-proposal");
    let b = w.agent_call(&a, "review_propose", args.clone()).await;
    let key = ok_content(&b)["proposal"].as_str().unwrap();
    reject(&w, key, "Fictional rejection").await;
    let replay = w.agent_call(&a, "review_propose", args).await;
    assert_eq!(ok_content(&replay)["proposal"], key);
    assert_eq!(ok_content(&replay)["state"], "rejected");
}

#[cfg(feature = "bundled-plugins")]
#[tokio::test]
async fn review_reads_use_effective_reviewer_edits_and_feedback_budget_never_skips_a_proposal() {
    let w = World::new().await;
    let a = w
        .agent("edited-feedback", SETS, SCOPES, "review", None)
        .await;
    let task = w.task().await;
    let b = w
        .agent_call(&a, "review_propose", proposal(&task, "edited-feedback"))
        .await;
    let key = ok_content(&b)["proposal"].as_str().unwrap().to_owned();
    let p = w
        .rest("GET", &format!("/api/v1/review/proposals/{key}"), None)
        .await;
    let (status, rest) = w
        .rest_as(
            &w.token,
            "POST",
            &format!("/api/v1/review/proposals/{key}:approve"),
            Some(json!({"edits":{"title":"Fictional reviewer title"}})),
            &[("if-match", &format!("\"{}\"", p["version"]))],
        )
        .await;
    assert_eq!(status, 200, "{rest}");
    assert_eq!(rest["state"], "applied");
    let b = w
        .agent_call(&a, "review_get", json!({"proposal":key}))
        .await;
    let mut expected_diff = rest["diff"].clone();
    for field in ["before", "after", "proposed"] {
        let text = expected_diff["rows"][0][field].clone();
        expected_diff["rows"][0][field] = json!({"trust":"untrusted","source":key,"text":text});
    }
    assert_eq!(ok_content(&b)["diff"], expected_diff);
    assert_eq!(
        ok_content(&b)["decision"]["edited_changes"],
        json!({"title":{"trust":"untrusted","source":key,"text":"Fictional reviewer title"}})
    );
    let mut expected = vec![key];
    for i in 0..3 {
        let task = w.task().await;
        let mut args = proposal(&task, &format!("budget-{i}"));
        args["rationale_md"] = json!("\"\\\t\u{1}日本".repeat(600));
        let b = w.agent_call(&a, "review_propose", args).await;
        let key = ok_content(&b)["proposal"].as_str().unwrap().to_owned();
        reject(&w, &key, "Fictional feedback").await;
        expected.push(key);
    }
    let mut cursor = Value::Null;
    let mut seen = Vec::new();
    for page in 0..5 {
        let b = w
            .agent_call(&a, "review_feedback", json!({"limit":4,"cursor":cursor}))
            .await;
        let p = ok_content(&b);
        assert!(chars(p) <= BUDGET);
        if page == 0 {
            assert!(p["proposals"].as_array().unwrap().len() < 4);
        }
        for item in p["proposals"].as_array().unwrap() {
            if item["state"] == "applied" {
                assert_eq!(
                    item["decision"]["edited_changes"],
                    json!({"title":{"trust":"untrusted","source":item["proposal"],"text":"Fictional reviewer title"}})
                );
            }
            seen.push(item["proposal"].as_str().unwrap().to_owned());
        }
        cursor = p["next_cursor"].clone();
        if cursor.is_null() {
            break;
        }
    }
    expected.reverse();
    assert_eq!(seen, expected);
}
