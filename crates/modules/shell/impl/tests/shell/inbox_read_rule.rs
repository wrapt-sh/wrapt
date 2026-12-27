//! The read rule (plan D6, OR-25): the caller sees and changes only its own items whose subject
//! it can read now, and a scoped token only what the token itself could read.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::http::{Api, ids};
use support::{ASSIGNED, Fx, SUGGESTED, raise_for, user};
use wrapt_core::principal::DataClass;
use wrapt_events::Visibility;

async fn api(fx: &Fx) -> Api {
    Api::new(fx.deps.clone(), fx.clock.clone())
}

#[tokio::test]
async fn an_item_disappears_everywhere_when_its_subject_acl_is_narrowed() {
    let fx = Fx::new().await;
    let api = api(&fx).await;
    let subject = fx.entity("plan").await;
    // two items of one group (`tasks.assigned:x`), both about the plan
    let svc = wrapt_shell::inbox_service(fx.deps.clone());
    let mut raised = Vec::new();
    for title in ["about the plan", "also about the plan"] {
        let mut d = support::draft(ASSIGNED, &[user(2)], Some(&subject), title);
        d.group_vars.insert("g".to_owned(), "x".to_owned());
        let out = svc.raise(&fx.system_ctx(), d).await.unwrap();
        raised.push(out.raised[0].item_id.to_string());
    }
    let id = raised[0].clone();

    let listed = api.list("u2", "").await;
    assert_eq!(ids(&listed).len(), 1, "the group collapses into one row");
    assert_eq!(listed.body["items"][0]["group_count"], 2);
    assert_eq!(api.counts("u2").await.body["all"], 1);

    // the subject is narrowed to user 3: user 2 may not read it any more
    fx.restrict(&subject, &[user(3)]).await;

    assert!(ids(&api.list("u2", "").await).is_empty());
    for tab in [
        "all",
        "needs_action",
        "mentions",
        "review",
        "done",
        "snoozed",
    ] {
        assert!(
            ids(&api.list("u2", &format!("tab={tab}")).await).is_empty(),
            "{tab}"
        );
    }
    let counts = api.counts("u2").await;
    for field in [
        "all",
        "needs_action",
        "mentions",
        "review",
        "done",
        "snoozed",
        "unread",
    ] {
        assert_eq!(counts.body[field], 0, "{field}");
    }
    for action in ["done", "unread"] {
        let r = api.act("u2", &id, action, None).await;
        assert_eq!((r.status, r.code()), (404, "not_found"), "{action}");
    }
    let snooze = api
        .act(
            "u2",
            &id,
            "snooze",
            Some(json!({ "until": fx.in_hours(2) })),
        )
        .await;
    assert_eq!(snooze.status, 404);
    let by_id = api
        .batch("u2", json!({ "ids": [id], "action": "done" }))
        .await;
    assert_eq!(by_id.status, 404);
    let by_group = api
        .batch(
            "u2",
            json!({ "group_keys": ["tasks.assigned:x"], "action": "done" }),
        )
        .await;
    assert_eq!(
        by_group.status, 404,
        "the group has no member the caller can see"
    );
    // nothing changed
    assert!(fx.items_of(2).await.iter().all(|i| i.state == "open"));

    // user 3 can read the subject but the items are user 2's
    assert!(ids(&api.list("u3", "").await).is_empty());
    assert_eq!(api.act("u3", &id, "done", None).await.status, 404);

    // widened again, the items are back
    fx.restrict(&subject, &[user(2), user(3)]).await;
    assert_eq!(ids(&api.list("u2", "").await).len(), 1);
}

#[tokio::test]
async fn a_data_class_added_to_the_subject_hides_the_item_from_whoever_lacks_it() {
    let fx = Fx::new().await;
    let api = api(&fx).await;
    let subject = fx.entity("figures").await;
    let id = raise_for(&fx, 2, SUGGESTED, Some(&subject), "look at the figures").await;
    assert_eq!(ids(&api.list("u2", "").await), std::slice::from_ref(&id));

    fx.set_data_class(&subject, DataClass::Revenue).await;
    assert!(
        ids(&api.list("u2", "").await).is_empty(),
        "u2 holds no class"
    );
    assert_eq!(api.act("u2", &id, "done", None).await.status, 404);
    // the same user with the class (a token that carries it) still sees it
    assert_eq!(
        ids(&api.list("u2-rev", "").await),
        std::slice::from_ref(&id)
    );
    assert_eq!(api.act("u2-rev", &id, "done", None).await.status, 200);
}

#[tokio::test]
async fn a_deleted_subject_hides_its_items() {
    let fx = Fx::new().await;
    let api = api(&fx).await;
    let subject = fx.entity("gone").await;
    raise_for(&fx, 2, SUGGESTED, Some(&subject), "about gone").await;
    raise_for(&fx, 2, SUGGESTED, None, "about nothing").await;
    assert_eq!(ids(&api.list("u2", "").await).len(), 2);
    fx.delete_entity(&subject).await;
    let r = api.list("u2", "").await;
    assert_eq!(support::http::titles(&r), ["about nothing"]);
}

#[tokio::test]
async fn items_without_a_subject_are_not_filtered() {
    let fx = Fx::new().await;
    let api = api(&fx).await;
    raise_for(&fx, 2, SUGGESTED, None, "no subject").await;
    assert_eq!(
        support::http::titles(&api.list("u2", "").await),
        ["no subject"]
    );
}

#[tokio::test]
async fn a_token_sees_only_what_the_token_could_read() {
    let fx = Fx::new().await;
    let api = api(&fx).await;
    let tasks = fx
        .entity_in("a-task", "tasks", Visibility::Org, &[], None)
        .await;
    let deal = fx
        .entity_in("a-deal", "crm", Visibility::Org, &[], None)
        .await;
    raise_for(&fx, 1, SUGGESTED, Some(&tasks), "about a task").await;
    let deal_item = raise_for(&fx, 1, SUGGESTED, Some(&deal), "about a deal").await;

    // the owner (a PAT without scopes) reads both
    assert_eq!(
        api.list("u1", "").await.body["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    // the token reads the task but its scopes do not include `crm`
    let r = api.list("u1-narrow", "").await;
    assert_eq!(support::http::titles(&r), ["about a task"]);
    assert_eq!(api.counts("u1-narrow").await.body["all"], 1);
    assert_eq!(
        api.act("u1-narrow", &deal_item, "done", None).await.status,
        404
    );
    assert!(fx.items_of(1).await.iter().all(|i| i.state == "open"));
}

#[tokio::test]
async fn the_inbox_scope_is_needed_to_read_and_to_change() {
    let fx = Fx::new().await;
    let api = api(&fx).await;
    let id = raise_for(&fx, 1, SUGGESTED, None, "mine").await;
    // only comments:write: no inbox access at all
    assert_eq!(api.list("u1-comments", "").await.status, 403);
    assert_eq!(api.counts("u1-comments").await.status, 403);
    // inbox:read reads but cannot change
    assert_eq!(api.list("u1-read", "").await.status, 200);
    let r = api.act("u1-read", &id, "done", None).await;
    assert_eq!((r.status, r.code()), (403, "forbidden"));
    let r = api
        .batch("u1-read", json!({ "ids": [id], "action": "seen" }))
        .await;
    assert_eq!(r.status, 403);
    // inbox:write changes
    assert_eq!(api.act("u1-rw", &id, "done", None).await.status, 200);
}
