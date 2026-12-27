//! UI4 G1: lifecycle history, guarded inverse operations and their HTTP contract.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use support::http::{Api, Reply};
use support::{ASSIGNED, EV_DONE, Fx, OVERDUE, Payload, SUGGESTED, draft, raise_for, user};
use uuid::Uuid;
use wrapt_core::auth::Authenticated;
use wrapt_core::time::Timestamp;
use wrapt_db::Tx;
use wrapt_http::ApiError;
use wrapt_http::idempotency::{ReplayGuard, StoredOutcome};
use wrapt_realtime::broadcast::BroadcastMessage;
use wrapt_shell::{PublishFailed, Publisher, inbox_service};

fn api(fx: &Fx) -> Api {
    Api::new(fx.deps.clone(), fx.clock.clone())
}

#[derive(Debug, PartialEq, sqlx::FromRow)]
struct History {
    state: String,
    version: i64,
    snoozed_until: Option<Timestamp>,
    seen_at: Option<Timestamp>,
    prior_state: Option<String>,
    prior_snoozed_until: Option<Timestamp>,
    prior_seen_at: Option<Timestamp>,
    updated_at: Timestamp,
}

async fn history(fx: &Fx, id: &str) -> History {
    sqlx::query_as(
        "SELECT state, version, snoozed_until, seen_at, prior_state, prior_snoozed_until, \
         prior_seen_at, updated_at FROM shell.inbox_item WHERE id = $1",
    )
    .bind(id.parse::<Uuid>().unwrap())
    .fetch_one(fx.test.admin())
    .await
    .unwrap()
}

fn cleared(row: &History) {
    assert!(row.prior_state.is_none(), "{row:?}");
    assert!(row.prior_snoozed_until.is_none(), "{row:?}");
    assert!(row.prior_seen_at.is_none(), "{row:?}");
}

fn ok(reply: &Reply) {
    assert_eq!(reply.status, 200, "{}", reply.body);
}

fn problem(reply: &Reply, status: u16, code: &str) {
    assert_eq!(
        (reply.status, reply.code()),
        (status, code),
        "{}",
        reply.body
    );
}

fn etag(reply: &Reply, version: i64) {
    ok(reply);
    assert_eq!(reply.body["version"], version);
    assert_eq!(reply.headers["etag"], format!("\"{version}\""));
}

async fn inverse(api: &Api, id: &str, action: &str, version: i64) -> Reply {
    api.act_with(
        "u1",
        id,
        action,
        None,
        &[("if-match", &format!("\"{version}\""))],
    )
    .await
}

async fn snooze(api: &Api, id: &str, until: Timestamp) -> Reply {
    api.act("u1", id, "snooze", Some(json!({"until": until})))
        .await
}

async fn event_count(fx: &Fx) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events.outbox")
        .fetch_one(fx.test.admin())
        .await
        .unwrap()
}

async fn keyed(fx: &Fx, key: &str) -> String {
    let mut d = draft(SUGGESTED, &[user(1)], None, key);
    d.dedupe_key = Some(key.to_owned());
    inbox_service(fx.deps.clone())
        .raise(&fx.system_ctx(), d)
        .await
        .unwrap()
        .raised[0]
        .item_id
        .to_string()
}

fn changed(reply: &Reply) -> Vec<String> {
    ok(reply);
    let mut ids: Vec<String> = reply.body["changed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|id| id.as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

fn expected(id: &str, version: i64) -> Value {
    json!({"id": id, "expected_version": version})
}

#[tokio::test]
async fn new_item_done_and_read_tracking_keep_lifecycle_history() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = raise_for(&fx, 1, SUGGESTED, None, "one").await;
    let initial = history(&fx, &id).await;
    assert_eq!(initial.version, 1);
    cleared(&initial);
    assert_eq!(api.list("u1", "").await.body["items"][0]["version"], 1);
    let read = api
        .batch("u1", json!({"ids": [id], "action": "seen"}))
        .await;
    assert!(changed(&read).is_empty());
    assert_eq!(read.body["items"][0]["version"], 1);
    etag(&api.act("u1", &id, "unread", None).await, 1);
    etag(&api.act("u1", &id, "done", None).await, 2);
    let done = history(&fx, &id).await;
    assert_eq!(done.prior_state.as_deref(), Some("open"));
    assert!(done.prior_seen_at.is_none());
    assert!(done.seen_at.is_some());
    assert!(done.prior_snoozed_until.is_none());
    let before = event_count(&fx).await;
    etag(&api.act("u1", &id, "done", None).await, 2);
    assert_eq!(history(&fx, &id).await, done);
    assert_eq!(event_count(&fx).await, before);
}

#[tokio::test]
async fn snooze_records_prior_state_and_identical_snooze_is_a_noop() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = raise_for(&fx, 1, SUGGESTED, None, "one").await;
    let first = fx.in_hours(2);
    etag(&snooze(&api, &id, first).await, 2);
    let before = history(&fx, &id).await;
    assert_eq!(before.prior_state.as_deref(), Some("open"));
    assert!(before.prior_seen_at.is_none());
    fx.clock.advance(jiff::SignedDuration::from_mins(1));
    let events = event_count(&fx).await;
    etag(&snooze(&api, &id, first).await, 2);
    assert_eq!(history(&fx, &id).await, before);
    assert_eq!(event_count(&fx).await, events);
    etag(&snooze(&api, &id, fx.in_hours(4)).await, 3);
    let later = history(&fx, &id).await;
    assert_eq!(later.prior_state.as_deref(), Some("snoozed"));
    assert_eq!(later.prior_snoozed_until, Some(first));
    assert_eq!(later.prior_seen_at, before.seen_at);
    etag(&api.act("u1", &id, "done", None).await, 4);
    let done = history(&fx, &id).await;
    assert_eq!(done.prior_state.as_deref(), Some("snoozed"));
    assert_eq!(done.prior_snoozed_until, later.snoozed_until);
    assert_eq!(done.prior_seen_at, later.seen_at);
}

#[tokio::test]
async fn dedupe_content_updates_keep_the_lifecycle_version() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = keyed(&fx, "dedupe").await;
    ok(&snooze(&api, &id, fx.in_hours(2)).await);
    let before = history(&fx, &id).await;
    let mut d = draft(SUGGESTED, &[user(1)], None, "updated");
    d.dedupe_key = Some("dedupe".to_owned());
    d.body_md = "new body".to_owned();
    d.due_at = Some(fx.in_hours(1));
    let result = inbox_service(fx.deps.clone())
        .raise(&fx.system_ctx(), d)
        .await
        .unwrap();
    assert_eq!(result.raised[0].item_id.to_string(), id);
    assert_eq!(history(&fx, &id).await, before);
    let item = &api.list("u1", "tab=snoozed").await.body["items"][0];
    assert_eq!(item["title"], "updated");
    assert_eq!(item["body_md"], "new body");
    assert_eq!(item["due_at"], json!(fx.in_hours(1)));
}

#[tokio::test]
async fn resolve_by_key_and_subject_increment_version_and_clear_history() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = keyed(&fx, "resolved-key").await;
    ok(&snooze(&api, &id, fx.in_hours(2)).await);
    let svc = inbox_service(fx.deps.clone());
    assert_eq!(
        svc.resolve(&fx.system_ctx(), SUGGESTED, "resolved-key")
            .await
            .unwrap(),
        1
    );
    let row = history(&fx, &id).await;
    assert_eq!((row.state.as_str(), row.version), ("resolved", 3));
    cleared(&row);
    assert_eq!(
        svc.resolve(&fx.system_ctx(), SUGGESTED, "resolved-key")
            .await
            .unwrap(),
        0
    );
    assert_eq!(history(&fx, &id).await, row);
    let subject = fx.entity("condition").await;
    let id = raise_for(&fx, 1, OVERDUE, Some(&subject), "overdue").await;
    ok(&snooze(&api, &id, fx.in_hours(2)).await);
    fx.emit(EV_DONE, &subject, &Payload::to(&[user(1)], "done"))
        .await;
    fx.drain().await;
    let row = history(&fx, &id).await;
    assert_eq!((row.state.as_str(), row.version), ("resolved", 3));
    cleared(&row);
}

async fn assert_restore_event(fx: &Fx, id: &str, kind: &str, until: Option<Timestamp>) {
    let rows: Vec<(Value, String, Uuid, Value)> = sqlx::query_as(
        "SELECT payload, subject_ref, subject_id, acl FROM events.outbox \
         WHERE type = $1 AND subject_id = $2 ORDER BY id DESC",
    )
    .bind(kind)
    .bind(id.parse::<Uuid>().unwrap())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let (payload, subject, subject_id, acl) = &rows[0];
    assert_eq!(subject, &format!("inbox:{id}"));
    assert_eq!(subject_id.to_string(), id);
    assert_eq!(acl["visibility"], "restricted");
    assert_eq!(acl["principals"], json!([user(1)]));
    let mut want =
        json!({"id": id, "recipient_id": user(1), "type_id": SUGGESTED, "class": "action_item"});
    if let Some(until) = until {
        want["until"] = json!(until);
    }
    assert_eq!(*payload, want);
}

#[tokio::test]
async fn reopen_restores_unread_and_counts_and_emits_recipient_event() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = raise_for(&fx, 1, SUGGESTED, None, "unread").await;
    let initial_counts = api.counts("u1").await.body;
    assert_eq!(initial_counts["unread"], 1);
    ok(&api.act("u1", &id, "done", None).await);
    assert_eq!(api.counts("u1").await.body["unread"], 0);
    // A read toggle between the forward write and Undo does not spoil its version.
    etag(&api.act("u1", &id, "unread", None).await, 2);
    ok(&api
        .batch("u1", json!({"ids": [id], "action": "seen"}))
        .await);
    let before = event_count(&fx).await;
    let r = inverse(&api, &id, "reopen", 2).await;
    etag(&r, 3);
    assert_eq!(r.body["state"], "open");
    assert!(r.body["seen_at"].is_null());
    assert_eq!(api.counts("u1").await.body, initial_counts);
    cleared(&history(&fx, &id).await);
    assert_eq!(event_count(&fx).await, before + 1);
    assert_restore_event(&fx, &id, "inbox.item.reopened", None).await;
}

#[tokio::test]
async fn unsnooze_restores_read_state_and_unread_count() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = raise_for(&fx, 1, SUGGESTED, None, "unread").await;
    ok(&snooze(&api, &id, fx.in_hours(2)).await);
    assert_eq!(api.counts("u1").await.body["unread"], 0);
    etag(&inverse(&api, &id, "unsnooze", 2).await, 3);
    assert!(history(&fx, &id).await.seen_at.is_none());
    assert_eq!(api.counts("u1").await.body["unread"], 1);
    ok(&api
        .batch("u1", json!({"ids": [id], "action": "seen"}))
        .await);
    let seen = history(&fx, &id).await.seen_at;
    ok(&snooze(&api, &id, fx.in_hours(2)).await);
    ok(&api.act("u1", &id, "unread", None).await);
    etag(&inverse(&api, &id, "unsnooze", 4).await, 5);
    assert_eq!(history(&fx, &id).await.seen_at, seen);
    assert_eq!(api.counts("u1").await.body["unread"], 0);
}

async fn restores_snooze_or_open(expired: bool, action: &str) {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = raise_for(&fx, 1, SUGGESTED, None, "later").await;
    let until = fx.in_hours(2);
    ok(&snooze(&api, &id, until).await);
    let seen = history(&fx, &id).await.seen_at;
    if action == "reopen" {
        ok(&api.act("u1", &id, "done", None).await);
    } else {
        ok(&snooze(&api, &id, fx.in_hours(4)).await);
    }
    if expired {
        fx.clock.advance(jiff::SignedDuration::from_hours(3));
    }
    let before = event_count(&fx).await;
    let r = inverse(&api, &id, action, 3).await;
    etag(&r, 4);
    let row = history(&fx, &id).await;
    assert_eq!(row.state, if expired { "open" } else { "snoozed" });
    assert_eq!(row.snoozed_until, (!expired).then_some(until));
    assert_eq!(row.seen_at, seen);
    cleared(&row);
    assert_eq!(event_count(&fx).await, before + 1);
    assert_restore_event(
        &fx,
        &id,
        if expired {
            "inbox.item.reopened"
        } else {
            "inbox.item.snoozed"
        },
        (!expired).then_some(until),
    )
    .await;
}

#[tokio::test]
async fn reopen_restores_future_snooze_or_opens_after_it_expires() {
    restores_snooze_or_open(false, "reopen").await;
    restores_snooze_or_open(true, "reopen").await;
}

#[tokio::test]
async fn unsnooze_restores_earlier_snooze_or_opens_after_it_expires() {
    restores_snooze_or_open(false, "unsnooze").await;
    restores_snooze_or_open(true, "unsnooze").await;
}

#[tokio::test]
async fn legacy_restore_without_history_keeps_read_state() {
    let fx = Fx::new().await;
    let api = api(&fx);
    for (state, action, seen) in [("done", "reopen", true), ("snoozed", "unsnooze", false)] {
        let id = raise_for(&fx, 1, SUGGESTED, None, state).await;
        sqlx::query("UPDATE shell.inbox_item SET state = $2, seen_at = $3, snoozed_until = $4 WHERE id = $1")
            .bind(id.parse::<Uuid>().unwrap())
            .bind(state)
            .bind(seen.then_some(fx.now()))
            .bind((state == "snoozed").then_some(fx.in_hours(2)))
            .execute(fx.test.admin()).await.unwrap();
        let r = inverse(&api, &id, action, 1).await;
        etag(&r, 2);
        assert_eq!(r.body["state"], "open");
        assert_eq!(history(&fx, &id).await.seen_at, seen.then_some(fx.now()));
        cleared(&history(&fx, &id).await);
    }
}

#[tokio::test]
async fn inverse_preconditions_precede_state_and_noops_emit_nothing() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = raise_for(&fx, 1, SUGGESTED, None, "one").await;
    for action in ["reopen", "unsnooze"] {
        let before = history(&fx, &id).await;
        let events = event_count(&fx).await;
        etag(&inverse(&api, &id, action, 1).await, 1);
        assert_eq!(history(&fx, &id).await, before);
        assert_eq!(event_count(&fx).await, events);
        problem(
            &inverse(&api, &id, action, 99).await,
            412,
            "version_conflict",
        );
    }
    ok(&snooze(&api, &id, fx.in_hours(2)).await);
    problem(
        &inverse(&api, &id, "reopen", 1).await,
        412,
        "version_conflict",
    );
    problem(&inverse(&api, &id, "reopen", 2).await, 409, "conflict");
    ok(&api.act("u1", &id, "done", None).await);
    problem(&inverse(&api, &id, "unsnooze", 3).await, 409, "conflict");
    sqlx::query("UPDATE shell.inbox_item SET state = 'resolved' WHERE id = $1")
        .bind(id.parse::<Uuid>().unwrap())
        .execute(fx.test.admin())
        .await
        .unwrap();
    let before = history(&fx, &id).await;
    let events = event_count(&fx).await;
    for action in ["reopen", "unsnooze"] {
        problem(
            &inverse(&api, &id, action, 2).await,
            412,
            "version_conflict",
        );
        problem(&inverse(&api, &id, action, 3).await, 409, "conflict");
    }
    assert_eq!(history(&fx, &id).await, before);
    assert_eq!(event_count(&fx).await, events);
}

#[tokio::test]
async fn inverse_requires_if_match_and_conflicts_show_current_with_no_write() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = raise_for(&fx, 1, SUGGESTED, None, "one").await;
    for action in ["reopen", "unsnooze"] {
        problem(
            &api.act("u1", &id, action, None).await,
            428,
            "precondition_required",
        );
        problem(
            &api.act_with("u1", &id, action, None, &[("if-match", "*")])
                .await,
            428,
            "precondition_required",
        );
        for malformed in ["W/\"1\"", "1", "\"1\", \"2\""] {
            problem(
                &api.act_with("u1", &id, action, None, &[("if-match", malformed)])
                    .await,
                400,
                "malformed_request",
            );
        }
    }
    let done = api.act("u1", &id, "done", None).await;
    let before = history(&fx, &id).await;
    let events = event_count(&fx).await;
    let stale = inverse(&api, &id, "reopen", 1).await;
    problem(&stale, 412, "version_conflict");
    assert_eq!(stale.body["current_version"], 2);
    assert_eq!(stale.body["current"], done.body);
    assert_eq!(history(&fx, &id).await, before);
    assert_eq!(event_count(&fx).await, events);
    etag(&inverse(&api, &id, "reopen", 2).await, 3);
}

#[tokio::test]
async fn inverse_authorization_uses_recipient_read_rule_and_scope() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let entity = fx.entity("subject").await;
    let id = raise_for(&fx, 1, SUGGESTED, Some(&entity), "one").await;
    ok(&api.act("u1", &id, "done", None).await);
    // These credentials can read personal Inbox content, but do not hold tasks:read.
    let personal = raise_for(&fx, 1, SUGGESTED, None, "personal").await;
    ok(&api.act("u1", &personal, "done", None).await);
    for (token, status, code) in [
        ("u2", 404, "not_found"),
        ("u1-read", 403, "forbidden"),
        ("agent1-review", 403, "forbidden"),
    ] {
        let r = api
            .act_with(
                token,
                &personal,
                "reopen",
                None,
                &[("if-match", "\"1\""), ("idempotency-key", "denied")],
            )
            .await;
        problem(&r, status, code);
        assert!(r.body.get("current").is_none());
    }
    fx.restrict(&entity, &[user(2)]).await;
    problem(&inverse(&api, &id, "reopen", 1).await, 404, "not_found");
    fx.restrict(&entity, &[user(1)]).await;
    let r = api
        .act_with("u1-narrow", &id, "reopen", None, &[("if-match", "\"2\"")])
        .await;
    etag(&r, 3);
    // A read-capable token with no subject scope cannot see the item, even in a conflict.
    let crm = fx
        .entity_in(
            "crm-subject",
            "crm",
            wrapt_events::Visibility::Org,
            &[],
            None,
        )
        .await;
    let id = raise_for(&fx, 1, SUGGESTED, Some(&crm), "crm").await;
    ok(&api.act("u1", &id, "done", None).await);
    problem(
        &api.act_with("u1-narrow", &id, "reopen", None, &[("if-match", "\"1\"")])
            .await,
        404,
        "not_found",
    );
    assert_eq!(history(&fx, &id).await.state, "done");
}

fn has_field(reply: &Reply, pointer: &str) {
    assert!(
        reply.body["errors"]
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["pointer"] == pointer),
        "{}",
        reply.body
    );
}

#[tokio::test]
async fn inverse_batches_validate_field_presence_size_and_distinct_ids() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let id = raise_for(&fx, 1, SUGGESTED, None, "one").await;
    for action in ["reopen", "unsnooze"] {
        for items in [
            None,
            Some(json!([])),
            Some(json!([expected(&id, 1), expected(&id, 1)])),
            Some(json!(
                (0..201)
                    .map(|_| expected(&Uuid::now_v7().to_string(), 1))
                    .collect::<Vec<_>>()
            )),
        ] {
            let mut body = json!({"action": action});
            if let Some(items) = items {
                body["items"] = items;
            }
            let r = api.batch("u1", body).await;
            problem(&r, 422, "validation_failed");
            assert!(
                r.body["errors"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .any(|e| e["pointer"].as_str().unwrap().starts_with("/items")),
                "{}",
                r.body
            );
        }
        for (name, value) in [
            ("ids", json!([id])),
            ("ids", json!([])),
            ("group_keys", json!(["a"])),
            ("group_keys", json!([])),
            ("until", json!(fx.in_hours(1))),
        ] {
            let mut body = json!({"action": action, "items": [expected(&id, 1)]});
            body[name] = value;
            let r = api.batch("u1", body).await;
            problem(&r, 422, "validation_failed");
            has_field(&r, &format!("/{name}"));
        }
    }
    for action in ["done", "snooze", "unread", "seen"] {
        for items in [json!([]), json!([expected(&id, 1)])] {
            let r = api
                .batch(
                    "u1",
                    json!({"action": action, "ids": [id], "items": items, "until": fx.in_hours(1)}),
                )
                .await;
            problem(&r, 422, "validation_failed");
            has_field(&r, "/items");
        }
    }
    // These arrays stay optional and non-nullable in the generated contract.
    let schema = api.spec.schema("BatchBody");
    for field in ["ids", "group_keys", "items"] {
        assert_eq!(schema["properties"][field]["type"], "array");
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v == field)
        );
        assert!(
            !api.spec
                .request_errors(
                    "POST",
                    "/api/v1/inbox/items:batchUpdate",
                    &json!({"action": "done", field: null})
                )
                .is_empty()
        );
    }
}

#[tokio::test]
async fn batch_versions_are_checked_together_before_any_state_or_write() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let mut ids = Vec::new();
    for name in ["a", "b", "c"] {
        let id = raise_for(&fx, 1, SUGGESTED, None, name).await;
        ok(&api.act("u1", &id, "done", None).await);
        ids.push(id);
    }
    let before = event_count(&fx).await;
    let r = api.batch("u1", json!({"action": "reopen", "items": [expected(&ids[2], 1), expected(&ids[0], 2), expected(&ids[1], 99)]})).await;
    problem(&r, 412, "version_conflict");
    let errors = r.body["errors"].as_array().unwrap();
    assert_eq!(errors.len(), 2);
    has_field(&r, "/items/0/expected_version");
    has_field(&r, "/items/2/expected_version");
    for id in &ids {
        assert_eq!(history(&fx, id).await.state, "done");
    }
    assert_eq!(event_count(&fx).await, before);
    let r = api.batch("u1", json!({"action": "reopen", "items": ids.iter().map(|id| expected(id, 2)).collect::<Vec<_>>()})).await;
    assert_eq!(changed(&r), ids);
    for item in r.body["items"].as_array().unwrap() {
        assert_eq!(item["version"], 3);
        assert_eq!(item["state"], "open");
    }
    let r = api.batch("u1", json!({"action": "reopen", "items": ids.iter().map(|id| expected(id, 3)).collect::<Vec<_>>()})).await;
    assert!(changed(&r).is_empty());
}

#[tokio::test]
async fn inverse_agent_batch_over_twenty_is_forbidden() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, actor, title, \
         primary_action, lifecycle, state) SELECT gen_random_uuid(), $1, 'tasks.suggested', \
         'action_item', 'info', '{\"type\":\"user\"}', 'item', 'open', 'event', 'done' \
         FROM generate_series(1, 21) RETURNING id",
    )
    .bind(user(1).as_uuid())
    .fetch_all(fx.test.admin())
    .await
    .unwrap();
    let items: Vec<_> = ids.iter().map(|id| expected(&id.to_string(), 1)).collect();
    let r = api
        .batch_with(
            "agent1",
            json!({"action": "reopen", "items": items}),
            &[("idempotency-key", "agent-batch")],
        )
        .await;
    problem(&r, 403, "forbidden");
    let r = api
        .batch_with(
            "agent1",
            json!({"action": "reopen", "items": &items[..20]}),
            &[("idempotency-key", "agent-twenty")],
        )
        .await;
    assert_eq!(changed(&r).len(), 20);
}

#[tokio::test]
async fn newer_dedupe_holder_refuses_single_and_atomic_batch_reopen() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let a = keyed(&fx, "a").await;
    let b = keyed(&fx, "b").await;
    for id in [&a, &b] {
        ok(&api.act("u1", id, "done", None).await);
    }
    let replacement = keyed(&fx, "b").await;
    // Both open and snoozed holders prevent restoring an older done item.
    for state in ["open", "snoozed"] {
        if state == "snoozed" {
            ok(&snooze(&api, &replacement, fx.in_hours(2)).await);
        }
        let before = event_count(&fx).await;
        problem(&inverse(&api, &b, "reopen", 2).await, 409, "conflict");
        let r = api
            .batch(
                "u1",
                json!({"action": "reopen", "items": [expected(&a, 2), expected(&b, 2)]}),
            )
            .await;
        problem(&r, 409, "conflict");
        assert_eq!(history(&fx, &a).await.state, "done");
        assert_eq!(history(&fx, &b).await.state, "done");
        assert_eq!(event_count(&fx).await, before);
    }
}

#[tokio::test]
async fn batch_state_conflicts_restore_nothing_and_versions_win_over_state() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let a = raise_for(&fx, 1, SUGGESTED, None, "a").await;
    let b = raise_for(&fx, 1, SUGGESTED, None, "b").await;
    ok(&api.act("u1", &a, "done", None).await);
    ok(&snooze(&api, &b, fx.in_hours(2)).await);
    let before = event_count(&fx).await;
    let body = |v| json!({"action": "reopen", "items": [expected(&a, v), expected(&b, 2)]});
    problem(&api.batch("u1", body(1)).await, 412, "version_conflict");
    problem(&api.batch("u1", body(2)).await, 409, "conflict");
    assert_eq!(history(&fx, &a).await.state, "done");
    assert_eq!(history(&fx, &b).await.state, "snoozed");
    assert_eq!(event_count(&fx).await, before);
}

async fn concurrent_insert_conflict(batch: bool) {
    let fx = Fx::new().await;
    let api = api(&fx);
    // UUIDv7 order guarantees the non-colliding row restores first in a batch.
    let a = keyed(&fx, "a").await;
    let b = keyed(&fx, "b").await;
    for id in [&a, &b] {
        ok(&api.act("u1", id, "done", None).await);
    }
    let before_a = history(&fx, &a).await;
    let before_b = history(&fx, &b).await;
    let events = event_count(&fx).await;
    let mut competitor = fx.test.admin().begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *competitor)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO shell.inbox_item (id, recipient_id, type_id, class, severity, actor, title, \
         primary_action, lifecycle, dedupe_key) VALUES (gen_random_uuid(), $1, \
         'tasks.suggested', 'action_item', 'info', '{\"type\":\"user\"}', 'replacement', \
         'open', 'event', 'b')",
    )
    .bind(user(1).as_uuid())
    .execute(&mut *competitor)
    .await
    .unwrap();
    let restore = async {
        if batch {
            api.batch(
                "u1",
                json!({"action": "reopen", "items": [expected(&a, 2), expected(&b, 2)]}),
            )
            .await
        } else {
            inverse(&api, &b, "reopen", 2).await
        }
    };
    let controller = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let waiting: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity a JOIN pg_locks l \
                     ON l.pid = a.pid WHERE a.datname = current_database() AND a.pid <> $1 \
                     AND a.wait_event_type = 'Lock' AND NOT l.granted \
                     AND $1 = ANY(pg_blocking_pids(a.pid)) \
                     AND a.query LIKE 'UPDATE shell.inbox_item%')",
                )
                .bind(pid)
                .fetch_one(fx.test.admin())
                .await
                .unwrap();
                if waiting {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("restore must wait on the competing insert's unique-index entry");
        competitor.commit().await.unwrap();
    };
    let (r, ()) = tokio::join!(restore, controller);
    problem(&r, 409, "conflict");
    assert_eq!(history(&fx, &a).await, before_a);
    assert_eq!(history(&fx, &b).await, before_b);
    assert_eq!(event_count(&fx).await, events);
}

#[tokio::test]
async fn concurrent_insertion_refuses_single_restore_with_conflict() {
    concurrent_insert_conflict(false).await;
}

#[tokio::test]
async fn concurrent_insertion_rolls_back_every_batch_restore_and_event() {
    concurrent_insert_conflict(true).await;
}

#[tokio::test]
async fn batch_changed_tracks_only_actual_lifecycle_changes_and_group_members() {
    let fx = Fx::new().await;
    let api = api(&fx);
    let mut members = Vec::new();
    for title in ["first", "second"] {
        let mut d = draft(ASSIGNED, &[user(1)], None, title);
        d.group_vars.insert("g".to_owned(), "team".to_owned());
        members.push(
            inbox_service(fx.deps.clone())
                .raise(&fx.system_ctx(), d)
                .await
                .unwrap()
                .raised[0]
                .item_id
                .to_string(),
        );
    }
    let r = api
        .batch(
            "u1",
            json!({"group_keys": ["tasks.assigned:team"], "action": "done"}),
        )
        .await;
    assert_eq!(changed(&r), members);
    assert_eq!(r.body["items"].as_array().unwrap().len(), 2);
    assert!(
        r.body["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["version"] == 2)
    );
    let r = api
        .batch("u1", json!({"ids": members, "action": "done"}))
        .await;
    assert!(
        changed(&r).is_empty(),
        "another request already completed these"
    );
    let id = raise_for(&fx, 1, SUGGESTED, None, "later").await;
    let body = |until| json!({"ids": [id], "action": "snooze", "until": until});
    assert_eq!(
        changed(&api.batch("u1", body(fx.in_hours(2))).await).as_slice(),
        std::slice::from_ref(&id)
    );
    assert!(changed(&api.batch("u1", body(fx.in_hours(2))).await).is_empty());
    assert_eq!(
        changed(&api.batch("u1", body(fx.in_hours(3))).await).as_slice(),
        std::slice::from_ref(&id)
    );
    for action in ["seen", "unread"] {
        assert!(
            changed(
                &api.batch("u1", json!({"ids": [id], "action": action}))
                    .await
            )
            .is_empty()
        );
    }
    let r = api
        .batch(
            "u1",
            json!({"action": "unsnooze", "items": [expected(&id, 3)]}),
        )
        .await;
    assert_eq!(changed(&r), [id]);
    assert_eq!(r.body["items"][0]["version"], 4);
}

/// A test replay guard using the same subject ACL lookup as the composition root.
struct SubjectGuard(wrapt_shell::ShellDeps, Arc<wrapt_core::time::ManualClock>);

impl ReplayGuard for SubjectGuard {
    fn may_replay<'a>(
        &'a self,
        current: &'a Authenticated,
        stored: &'a StoredOutcome,
    ) -> Pin<Box<dyn Future<Output = Result<bool, ApiError>> + Send + 'a>> {
        Box::pin(async move {
            let cx = support::ctx_of((*current.principal).clone(), &self.1);
            let mut tx = Tx::begin(&self.0.db, wrapt_shell::SCHEMA, &cx)
                .await
                .unwrap();
            let visible = self
                .0
                .graph
                .entity_acl(&mut tx, cx.principal(), &stored.resource_ids)
                .await
                .unwrap();
            tx.rollback().await.unwrap();
            Ok(stored
                .resource_ids
                .iter()
                .all(|id| visible.contains_key(id)))
        })
    }
}

#[tokio::test]
async fn idempotent_replays_store_etags_changed_and_one_restore_event() {
    let fx = Fx::new().await;
    let guard = Arc::new(SubjectGuard(fx.deps.clone(), fx.clock.clone()));
    let db = fx.deps.db.clone();
    let api = Api::configured(fx.deps.clone(), fx.clock.clone(), move |cx| {
        cx.with_idempotency(db, Some(guard))
    });
    let subject = fx.entity("replay").await;
    let id = raise_for(&fx, 1, SUGGESTED, Some(&subject), "one").await;
    let body = json!({"ids": [id], "action": "done"});
    let headers = [("idempotency-key", "forward")];
    let first = api.batch_with("u1", body.clone(), &headers).await;
    assert_eq!(changed(&first).as_slice(), std::slice::from_ref(&id));
    let replay = api.batch_with("u1", body, &headers).await;
    ok(&replay);
    assert_eq!(first.body, replay.body);
    let headers = [("idempotency-key", "undo-single"), ("if-match", "\"2\"")];
    let first = api.act_with("u1", &id, "reopen", None, &headers).await;
    etag(&first, 3);
    let before = event_count(&fx).await;
    let replay = api.act_with("u1", &id, "reopen", None, &headers).await;
    etag(&replay, 3);
    assert_eq!(replay.body, first.body);
    assert_eq!(event_count(&fx).await, before);
    let body = json!({"action": "snooze", "ids": [id], "until": fx.in_hours(2)});
    ok(&api.batch("u1", body).await);
    let body = json!({"action": "unsnooze", "items": [expected(&id, 4)]});
    let headers = [("idempotency-key", "undo-batch")];
    let first = api.batch_with("u1", body.clone(), &headers).await;
    assert_eq!(changed(&first).as_slice(), std::slice::from_ref(&id));
    let before = event_count(&fx).await;
    let replay = api.batch_with("u1", body, &headers).await;
    assert_eq!(replay.body, first.body);
    assert_eq!(event_count(&fx).await, before);
    // Stored subject declarations also protect inverse replays after access narrows.
    fx.restrict(&subject, &[user(2)]).await;
    let r = api
        .act_with(
            "u1",
            &id,
            "reopen",
            None,
            &[("idempotency-key", "undo-single"), ("if-match", "\"2\"")],
        )
        .await;
    problem(&r, 409, "conflict");
    assert!(r.body.get("current").is_none());
}

#[derive(Default)]
struct Notices(Mutex<Vec<BroadcastMessage>>);

#[async_trait::async_trait]
impl Publisher for Notices {
    async fn publish(
        &self,
        _db: &wrapt_db::Db,
        messages: &[BroadcastMessage],
    ) -> Result<(), PublishFailed> {
        self.0.lock().unwrap().extend_from_slice(messages);
        Ok(())
    }
}

#[tokio::test]
async fn restore_publishes_a_kind_only_notice_for_user_me() {
    let notices = Arc::new(Notices::default());
    let fx = Fx::comments_publishing(notices.clone()).await;
    let api = api(&fx);
    let id = raise_for(&fx, 1, SUGGESTED, None, "one").await;
    ok(&api.act("u1", &id, "done", None).await);
    fx.drain().await;
    notices.0.lock().unwrap().clear();
    etag(&inverse(&api, &id, "reopen", 2).await, 3);
    fx.drain().await;
    let sent = notices.0.lock().unwrap();
    assert_eq!(sent.len(), 1);
    let BroadcastMessage::User {
        user_id,
        kind,
        reference,
        id,
        acl,
        ..
    } = &sent[0]
    else {
        panic!("{:?}", sent[0]);
    };
    assert_eq!(*user_id, user(1));
    assert_eq!(kind, "inbox.item.reopened");
    assert!(reference.is_none() && id.is_none() && acl.is_none());
}
