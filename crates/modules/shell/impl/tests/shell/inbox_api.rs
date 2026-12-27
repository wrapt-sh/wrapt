//! The Inbox endpoints (plan D8) through the layered stack; every JSON response is validated
//! against the router's OpenAPI document.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::http::{Api, ids, titles};
use support::{APPROVAL, ASSIGNED, Fx, OVERDUE, SUGGESTED, raise_for, user};

fn api(fx: &Fx) -> Api {
    Api::new(fx.deps.clone(), fx.clock.clone())
}

#[tokio::test]
async fn operation_ids_are_unique_and_follow_the_collection_verb_style() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let got = api.spec.operation_ids();
    for want in [
        "inbox_items_list",
        "inbox_counts_get",
        "inbox_items_done",
        "inbox_items_snooze",
        "inbox_items_unread",
        "inbox_items_reopen",
        "inbox_items_unsnooze",
        "inbox_items_batch_update",
    ] {
        assert!(got.iter().any(|g| g == want), "{want} in {got:?}");
    }
    let mut dedup = got.clone();
    dedup.dedup();
    assert_eq!(dedup, got);
}

#[tokio::test]
async fn only_the_callers_own_items_are_listed_or_reachable() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let mine = raise_for(&fx, 2, SUGGESTED, None, "mine").await;
    raise_for(&fx, 3, SUGGESTED, None, "theirs").await;
    assert_eq!(titles(&api.list("u2", "").await), ["mine"]);
    let theirs = fx.items_of(3).await[0].id.to_string();
    for action in ["done", "unread"] {
        let r = api.act("u2", &theirs, action, None).await;
        assert_eq!((r.status, r.code()), (404, "not_found"));
    }
    let r = api.act("u2", "not-a-uuid", "done", None).await;
    assert_eq!(r.status, 404);
    let r = api
        .batch("u2", json!({ "ids": [mine, theirs], "action": "done" }))
        .await;
    assert_eq!(r.status, 404);
    assert!(
        fx.items_of(2).await.iter().all(|i| i.state == "open"),
        "all or nothing"
    );
    assert_eq!(api.list("u9", "").await.status, 200);
}

#[tokio::test]
async fn tabs_counts_and_actions() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let assigned = raise_for(&fx, 2, ASSIGNED, None, "assigned").await;
    let suggested = raise_for(&fx, 2, SUGGESTED, None, "suggested").await;
    let overdue = raise_for(&fx, 2, OVERDUE, None, "overdue").await;
    let approval = raise_for(&fx, 2, APPROVAL, None, "approval").await;
    let c = api.counts("u2").await;
    assert_eq!(c.status, 200);
    assert_eq!(
        (
            &c.body["all"],
            &c.body["needs_action"],
            &c.body["mentions"],
            &c.body["review"]
        ),
        (&json!(4), &json!(3), &json!(1), &json!(1))
    );
    assert_eq!(c.body["unread"], 4);
    assert_eq!(titles(&api.list("u2", "tab=mentions").await), ["assigned"]);
    assert_eq!(titles(&api.list("u2", "tab=review").await), ["approval"]);
    assert_eq!(
        api.list("u2", "tab=needs_action").await.body["items"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    // done
    let r = api.act("u2", &assigned, "done", None).await;
    assert_eq!((r.status, r.body["state"].as_str()), (200, Some("done")));
    // done on a condition item that disallows it
    let r = api.act("u2", &approval, "done", None).await;
    assert_eq!((r.status, r.code()), (409, "conflict"));
    // snooze: past, too far, ok
    for until in [fx.in_hours(-1), fx.in_hours(24 * 91)] {
        let r = api
            .act("u2", &suggested, "snooze", Some(json!({ "until": until })))
            .await;
        assert_eq!((r.status, r.code()), (422, "validation_failed"));
    }
    let r = api
        .act(
            "u2",
            &suggested,
            "snooze",
            Some(json!({ "until": fx.in_hours(5) })),
        )
        .await;
    assert_eq!((r.status, r.body["state"].as_str()), (200, Some("snoozed")));
    assert_eq!(titles(&api.list("u2", "tab=snoozed").await), ["suggested"]);
    assert_eq!(titles(&api.list("u2", "tab=done").await), ["assigned"]);

    // seen / unread
    let r = api
        .batch("u2", json!({ "ids": [overdue], "action": "seen" }))
        .await;
    assert_eq!(r.status, 200);
    assert!(!r.body["items"][0]["seen_at"].is_null());
    assert_eq!(api.counts("u2").await.body["unread"], 1);
    let r = api.act("u2", &overdue, "unread", None).await;
    assert!(r.body["seen_at"].is_null());
    assert_eq!(api.counts("u2").await.body["unread"], 2);

    // a bad tab and a snooze batch without `until`
    assert_eq!(api.list("u2", "tab=nope").await.status, 400);
    let r = api
        .batch("u2", json!({ "ids": [overdue], "action": "snooze" }))
        .await;
    assert_eq!(r.status, 422);
}

#[tokio::test]
async fn needs_action_order_follows_the_prd_example() {
    let fx = Fx::new().await;
    let api = api(&fx);
    // ten items of mixed severity and due dates in Needs action (SHL-FR-41)
    let rows: [(&str, &str, Option<i64>); 10] = [
        ("warn-late", "warn", Some(30)),
        ("bad-none", "bad", None),
        ("info-soon", "info", Some(1)),
        ("bad-soon", "bad", Some(2)),
        ("warn-none", "warn", None),
        ("bad-later", "bad", Some(9)),
        ("info-none", "info", None),
        ("warn-soon", "warn", Some(3)),
        ("bad-soon-2", "bad", Some(2)),
        ("info-late", "info", Some(50)),
    ];
    for (i, (title, severity, due)) in rows.iter().enumerate() {
        let due_at = due.map(|h| fx.in_hours(h));
        let created: wrapt_core::time::Timestamp =
            format!("2026-10-20T10:00:0{i}Z").parse().unwrap();
        sqlx::query(
            "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, actor, \
             title, primary_action, lifecycle, due_at, created_at) \
             VALUES (gen_random_uuid(), $1, 'tasks.suggested', 'action_item', $2, \
             '{\"type\":\"user\"}', $3, 'open', 'event', $4, $5)",
        )
        .bind(user(2).as_uuid())
        .bind(severity)
        .bind(title)
        .bind(due_at)
        .bind(created)
        .execute(fx.test.admin())
        .await
        .unwrap();
    }
    let r = api.list("u2", "tab=needs_action&limit=7").await;
    // severity (bad, warn, info), then due ascending with none last, then newest first
    assert_eq!(
        titles(&r),
        [
            "bad-soon-2",
            "bad-soon",
            "bad-later",
            "bad-none",
            "warn-soon",
            "warn-late",
            "warn-none"
        ]
    );
    assert!(!r.body["next_cursor"].is_null());
    // the cursor continues exactly where the page stopped, and only for its tab
    let cursor = r.body["next_cursor"].as_str().unwrap();
    let next = api
        .list("u2", &format!("tab=needs_action&cursor={cursor}"))
        .await;
    assert_eq!(titles(&next), ["info-soon", "info-late", "info-none"]);
    assert!(next.body["next_cursor"].is_null());
    let wrong = api.list("u2", &format!("tab=all&cursor={cursor}")).await;
    assert_eq!((wrong.status, wrong.code()), (400, "cursor_mismatch"));
    let junk = api.list("u2", "cursor=%25%25").await;
    assert_eq!(junk.status, 400);
}

#[tokio::test]
async fn batch_caps_are_200_and_20_for_agents() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let mk = |n: usize| {
        (0..n)
            .map(|_| uuid::Uuid::now_v7().to_string())
            .collect::<Vec<_>>()
    };
    let r = api
        .batch("u1", json!({ "ids": mk(201), "action": "done" }))
        .await;
    assert_eq!((r.status, r.code()), (422, "validation_failed"));
    assert!(r.body["detail"].as_str().unwrap().contains("200"));
    // an agent over 20 items is refused as forbidden
    sqlx::query(
        "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, actor, title, \
         primary_action, lifecycle) \
         SELECT gen_random_uuid(), $1, 'tasks.suggested', 'action_item', 'info', \
         '{\"type\":\"user\"}', 'n' || g, 'open', 'event' FROM generate_series(1, 21) g",
    )
    .bind(user(1).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let real: Vec<String> = fx
        .items_of(1)
        .await
        .iter()
        .map(|i| i.id.to_string())
        .collect();
    let r = api
        .batch("agent1", json!({ "ids": real, "action": "seen" }))
        .await;
    assert_eq!((r.status, r.code()), (403, "forbidden"));
    let r = api
        .batch("agent1", json!({ "ids": &real[..20], "action": "seen" }))
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    let _ = ids(&r);
}

#[tokio::test]
async fn an_agent_whose_policy_is_not_direct_cannot_change_items() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let item = raise_for(&fx, 1, SUGGESTED, None, "mine").await;
    let id = item.clone();
    // `agent1-review` holds inbox:write but no write policy, which means `review`
    let r = api.act("agent1-review", &id, "done", None).await;
    assert_eq!((r.status, r.code()), (403, "forbidden"), "{}", r.body);
    assert!(r.body["detail"].as_str().unwrap().contains("review"));
    let r = api
        .batch("agent1-review", json!({ "ids": [&id], "action": "seen" }))
        .await;
    assert_eq!((r.status, r.code()), (403, "forbidden"), "{}", r.body);
    let rows = fx.items_of(1).await;
    assert_eq!(rows[0].state, "open");
    assert!(!rows[0].seen);
    // the same agent with a direct policy may
    let r = api.act("agent1", &id, "unread", None).await;
    assert_eq!(r.status, 200, "{}", r.body);
}
