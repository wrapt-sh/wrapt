//! The hourly noise limit and groups (plan D7, D8).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use serde_json::json;
use support::http::{Api, ids};
use support::{ASSIGNED, BURSTY, Fx, draft, user};
use wrapt_core::principal::DataClass;
use wrapt_shell::inbox_service;

#[tokio::test]
async fn a_hundred_subjects_make_at_most_twenty_items_and_one_overflow() {
    let fx = Fx::new().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    let svc = inbox_service(fx.deps.clone());
    let mut subjects = Vec::new();
    for i in 0..100 {
        subjects.push(fx.entity(&format!("s{i}")).await);
    }
    for s in &subjects {
        let mut d = draft(BURSTY, &[user(2)], Some(s), "burst");
        d.group_vars.insert("g".to_owned(), s.reference.to_string());
        svc.raise(&fx.system_ctx(), d).await.unwrap();
    }
    let items = fx.items_of(2).await;
    assert_eq!(items.len(), 21, "20 items plus the overflow item");
    assert_eq!(items.iter().filter(|i| i.overflow).count(), 1);
    assert_eq!(fx.occurrences().await, 100);

    let list = api.list("u2", "limit=200").await;
    let overflow = list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["overflow"] == true)
        .unwrap()
        .clone();
    assert_eq!(overflow["folded_count"], 80);
    assert!(overflow["subject_ref"].is_null());

    // narrow 30 of the folded subjects (indices 20..) to someone else: the count drops
    for s in &subjects[20..50] {
        fx.restrict(s, &[user(3)]).await;
    }
    let list = api.list("u2", "limit=200").await;
    let overflow = list.body["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["overflow"] == true)
        .unwrap()
        .clone();
    assert_eq!(overflow["folded_count"], 50);

    // a narrower token reads fewer: user 1 token with only tasks:read still reads tasks
    // subjects; the count for a reader who can read none hides the item
    for s in &subjects[20..] {
        fx.restrict(s, &[user(3)]).await;
    }
    let list = api.list("u2", "limit=200").await;
    assert!(
        list.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["overflow"] == false),
        "no readable folded occurrence: the overflow item is hidden"
    );
    assert_eq!(list.body["items"].as_array().unwrap().len(), 20);
}

#[tokio::test]
async fn a_folded_occurrence_never_counts_on_an_item_about_another_subject() {
    let fx = Fx::new().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    let svc = inbox_service(fx.deps.clone());
    let a = fx.entity("a").await;
    let b = fx.entity("b").await;
    // 20 items about other subjects fill the limit, one about A is the newest in A's group
    for i in 0..19 {
        let s = fx.entity(&format!("f{i}")).await;
        let mut d = draft(BURSTY, &[user(2)], Some(&s), "fill");
        d.group_vars.insert("g".to_owned(), format!("f{i}"));
        svc.raise(&fx.system_ctx(), d).await.unwrap();
    }
    let mut about_a = draft(BURSTY, &[user(2)], Some(&a), "about a");
    about_a
        .group_vars
        .insert("g".to_owned(), "shared".to_owned());
    svc.raise(&fx.system_ctx(), about_a).await.unwrap();
    // over the limit: one more about A in A's group folds into A's item, one about B (same
    // group key) must not
    let mut more_a = draft(BURSTY, &[user(2)], Some(&a), "more a");
    more_a
        .group_vars
        .insert("g".to_owned(), "shared".to_owned());
    svc.raise(&fx.system_ctx(), more_a).await.unwrap();
    let mut about_b = draft(BURSTY, &[user(2)], Some(&b), "about b");
    about_b
        .group_vars
        .insert("g".to_owned(), "shared".to_owned());
    svc.raise(&fx.system_ctx(), about_b).await.unwrap();

    let items = fx.items_of(2).await;
    assert_eq!(items.len(), 21, "20 items and the overflow item for B");
    let list = api.list("u2", "limit=200").await;
    let rows = list.body["items"].as_array().unwrap();
    let a_row = rows.iter().find(|i| i["title"] == "about a").unwrap();
    assert_eq!(a_row["subject_ref"], "tx:a");
    let b_overflow = rows.iter().find(|i| i["overflow"] == true).unwrap();
    assert_eq!(b_overflow["folded_count"], 1, "only B's occurrence");
    let _ = (ids(&list), ASSIGNED, DataClass::Revenue);
}

#[tokio::test]
async fn a_whole_group_is_done_and_snoozed_through_group_keys() {
    let fx = Fx::new().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    let svc = inbox_service(fx.deps.clone());
    for (group, n) in [("x", 3), ("y", 2)] {
        for i in 0..n {
            let mut d = draft(ASSIGNED, &[user(2)], None, &format!("{group}{i}"));
            d.group_vars.insert("g".to_owned(), group.to_owned());
            svc.raise(&fx.system_ctx(), d).await.unwrap();
        }
    }
    let r = api
        .batch(
            "u2",
            json!({ "group_keys": ["tasks.assigned:x"], "action": "done" }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(r.body["items"].as_array().unwrap().len(), 3);
    let items = fx.items_of(2).await;
    assert_eq!(items.iter().filter(|i| i.state == "done").count(), 3);
    let r = api
        .batch(
            "u2",
            json!({ "group_keys": ["tasks.assigned:y"], "action": "snooze", "until": fx.in_hours(3) }),
        )
        .await;
    assert_eq!(r.status, 200, "{}", r.body);
    assert_eq!(
        fx.items_of(2)
            .await
            .iter()
            .filter(|i| i.state == "snoozed")
            .count(),
        2
    );
    let events = fx.event_types().await;
    assert_eq!(events.iter().filter(|t| *t == "inbox.item.done").count(), 3);
    assert_eq!(
        events.iter().filter(|t| *t == "inbox.item.snoozed").count(),
        2
    );
}

#[tokio::test]
async fn a_group_over_the_cap_is_refused_and_nothing_changes() {
    let fx = Fx::new().await;
    let api = Api::new(fx.deps.clone(), fx.clock.clone());
    // 201 items in one group, inserted directly
    sqlx::query(
        "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, actor, title, \
         primary_action, lifecycle, group_key) \
         SELECT gen_random_uuid(), $1, 'tasks.assigned', 'assignment', 'info', '{\"type\":\"user\"}', \
         'n' || g, 'open', 'event', 'big' FROM generate_series(1, 201) g",
    )
    .bind(user(2).as_uuid())
    .execute(fx.test.admin())
    .await
    .unwrap();
    let r = api
        .batch("u2", json!({ "group_keys": ["big"], "action": "done" }))
        .await;
    assert_eq!((r.status, r.code()), (422, "validation_failed"));
    assert!(r.body["detail"].as_str().unwrap().contains("200"));
    assert_eq!(
        fx.items_of(2)
            .await
            .iter()
            .filter(|i| i.state == "open")
            .count(),
        201
    );
}
