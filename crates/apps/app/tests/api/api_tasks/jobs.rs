//! Registered maintenance jobs through real Tasks events and the composed Inbox consumer.
use super::fixture::World;
use crate::support::{MAYA, TOM};
use serde_json::json;
use wrapt_core::Ctx;
use wrapt_db::Tx;
use wrapt_jobs::{Generation, JobDraft};
use wrapt_tasks_api::{TaskPatch, TaskStatus};
use wrapt_testkit::jobs::{DrainOptions, drain_until_idle};

async fn run(w: &World, kind: &str) {
    let cx = Ctx::system("tasks.composed.jobs", w.t.clock.clone());
    let db = &w.t.app.platform.db;
    let jobs = &w.t.app.jobs;
    jobs.sync(db, &cx, Generation(1)).await.unwrap();
    let mut tx = Tx::begin(db, wrapt_tasks::SCHEMA, &cx).await.unwrap();
    jobs.enqueue(&mut tx, JobDraft::new(kind, &json!({})))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let report = drain_until_idle(jobs, db, DrainOptions::new().with_clock(w.t.clock.clone()))
        .await
        .unwrap();
    assert_eq!(report.by_kind.get(kind), Some(&1), "{report:?}");
    assert_eq!((report.discarded, report.retried), (0, 0), "{report:?}");
    w.drain().await;
}
async fn count(w: &World, kind: &str, state: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM shell.inbox_item WHERE type_id=$1 AND state=$2 AND recipient_id=$3",
    )
    .bind(kind)
    .bind(state)
    .bind(TOM.as_uuid())
    .fetch_one(w.t.test.admin())
    .await
    .unwrap()
}
async fn replay(w: &World) {
    let before: (i64,i64,i64) = sqlx::query_as("SELECT (SELECT count(*) FROM shell.inbox_item), (SELECT count(*) FROM shell.inbox_occurrence), (SELECT count(*) FROM events.outbox WHERE type LIKE 'inbox.%')").fetch_one(w.t.test.admin()).await.unwrap();
    let report = wrapt_testkit::events::replay(
        &w.t.app.platform.events,
        &w.t.app.platform.db,
        "inbox.items",
    )
    .await
    .unwrap();
    assert!(report.parked.values().all(|n| *n == 0), "{report:?}");
    let after: (i64,i64,i64) = sqlx::query_as("SELECT (SELECT count(*) FROM shell.inbox_item), (SELECT count(*) FROM shell.inbox_occurrence), (SELECT count(*) FROM events.outbox WHERE type LIKE 'inbox.%')").fetch_one(w.t.test.admin()).await.unwrap();
    assert_eq!(after, before);
}

#[tokio::test]
async fn suggestion_job_raises_one_reminder_for_the_hint_and_replay_creates_no_second_item() {
    let w = World::new().await;
    w.t.clock.set("2026-10-23T12:00:00Z".parse().unwrap());
    let producer = Ctx::system("tasks.composed.producer", w.t.clock.clone());
    let service = wrapt_tasks::service(w.deps());
    service.create(&producer, serde_json::from_value(json!({"title":"Fictional suggestion content","mode":"suggest","assignee_hint":TOM})).unwrap()).await.unwrap();
    w.drain().await;
    w.t.clock.set("2026-10-28T12:00:00Z".parse().unwrap());
    run(&w, "tasks.suggestions").await;
    assert_eq!(count(&w, "tasks.suggestion_reminder", "open").await, 1);
    let wrong: i64 = sqlx::query_scalar("SELECT count(*) FROM shell.inbox_item WHERE type_id='tasks.suggestion_reminder' AND recipient_id=$1").bind(MAYA.as_uuid()).fetch_one(w.t.test.admin()).await.unwrap();
    assert_eq!(wrong, 0);
    run(&w, "tasks.suggestions").await;
    assert_eq!(count(&w, "tasks.suggestion_reminder", "open").await, 1);
    replay(&w).await;
}

#[tokio::test]
async fn due_job_swaps_alerts_without_an_edit_and_only_resolves_when_the_condition_ends() {
    let w = World::new().await;
    w.t.clock.set("2026-10-24T12:00:00Z".parse().unwrap());
    let service = wrapt_tasks::service(w.deps());
    let cx = w.cx(MAYA);
    let task = service
        .create(
            &cx,
            serde_json::from_value(
                json!({"title":"Fictional due content","assignee_id":TOM,"due_date":"2026-10-25"}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    run(&w, "tasks.due").await;
    assert_eq!(count(&w, "tasks.due_soon", "open").await, 1);
    assert_eq!(count(&w, "tasks.overdue", "open").await, 0);
    w.t.clock.set("2026-10-26T12:00:00Z".parse().unwrap());
    run(&w, "tasks.due").await;
    assert_eq!(count(&w, "tasks.due_soon", "open").await, 0);
    assert_eq!(count(&w, "tasks.due_soon", "resolved").await, 1);
    assert_eq!(count(&w, "tasks.overdue", "open").await, 1);
    run(&w, "tasks.due").await;
    replay(&w).await;
    service
        .update(
            &cx,
            &task.key,
            TaskPatch {
                title: Some("Fictional unrelated edit".into()),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    w.drain().await;
    assert_eq!(count(&w, "tasks.overdue", "open").await, 1);
    service
        .update(
            &cx,
            &task.key,
            TaskPatch {
                due_date: Some(Some("2026-10-30".parse().unwrap())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    w.drain().await;
    assert_eq!(count(&w, "tasks.overdue", "open").await, 0);
    service
        .update(
            &cx,
            &task.key,
            TaskPatch {
                due_date: Some(Some("2026-10-24".parse().unwrap())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    run(&w, "tasks.due").await;
    assert_eq!(count(&w, "tasks.overdue", "open").await, 1);
    service
        .update(
            &cx,
            &task.key,
            TaskPatch {
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    w.drain().await;
    assert_eq!(count(&w, "tasks.overdue", "open").await, 0);
    service
        .update(
            &cx,
            &task.key,
            TaskPatch {
                status: Some(TaskStatus::Todo),
                due_date: Some(Some("2026-10-23".parse().unwrap())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    run(&w, "tasks.due").await;
    assert_eq!(count(&w, "tasks.overdue", "open").await, 1);
    run(&w, "tasks.due").await;
    replay(&w).await;
    let overdue_events: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type='tasks.task.overdue'")
            .fetch_one(w.t.test.admin())
            .await
            .unwrap();
    assert_eq!(overdue_events, 3);
}

#[tokio::test]
async fn due_job_uses_the_shell_preference_and_resolves_overdue_when_it_is_cleared() {
    let w = World::new().await;
    w.t.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    assert_eq!(
        w.t.app
            .platform
            .identity
            .user(TOM)
            .await
            .unwrap()
            .unwrap()
            .timezone,
        "UTC"
    );
    let prefs = "/api/v1/me/preferences";
    let (status, body) = w
        .call(
            &w.tom,
            "PATCH",
            prefs,
            prefs,
            Some(json!({"time_zone": "Pacific/Kiritimati"})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["time_zone"], "Pacific/Kiritimati");
    let task = wrapt_tasks::service(w.deps())
        .create(
            &w.cx(MAYA),
            serde_json::from_value(json!({
                "title": "Fictional preference-local deadline",
                "assignee_id": TOM,
                "due_date": "2026-10-24"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    run(&w, "tasks.due").await;
    assert_eq!(count(&w, "tasks.overdue", "open").await, 1);
    let (status, inbox) = w
        .call(
            &w.tom,
            "GET",
            "/api/v1/inbox/items",
            "/api/v1/inbox/items",
            None,
        )
        .await;
    assert_eq!(status, 200, "{inbox}");
    let notice = inbox["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["type_id"] == "tasks.overdue")
        .unwrap();
    assert_eq!(notice["subject_ref"], task.key);
    assert_eq!(notice["state"], "open");
    let id = notice["id"].as_str().unwrap();

    let query = "/api/v1/tasks:query";
    let (status, overdue) = w
        .call(
            &w.tom,
            "POST",
            query,
            query,
            Some(json!({"view":"overdue"})),
        )
        .await;
    assert_eq!(status, 200, "{overdue}");
    assert_eq!(overdue["items"].as_array().unwrap().len(), 1);
    assert_eq!(overdue["items"][0]["key"], task.key);

    let (status, body) = w
        .call(
            &w.tom,
            "PATCH",
            prefs,
            prefs,
            Some(json!({"time_zone": null})),
        )
        .await;
    assert_eq!(status, 200, "{body}");
    assert!(body["time_zone"].is_null());
    let (status, overdue) = w
        .call(
            &w.tom,
            "POST",
            query,
            query,
            Some(json!({"view":"overdue"})),
        )
        .await;
    assert_eq!(status, 200, "{overdue}");
    assert!(overdue["items"].as_array().unwrap().is_empty());
    run(&w, "tasks.due").await;
    assert_eq!(count(&w, "tasks.overdue", "open").await, 0);
    assert_eq!(count(&w, "tasks.overdue", "resolved").await, 1);
    assert_eq!(count(&w, "tasks.due_soon", "open").await, 1);
    let state: String = sqlx::query_scalar("SELECT state FROM shell.inbox_item WHERE id = $1")
        .bind(id.parse::<uuid::Uuid>().unwrap())
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "resolved");
    replay(&w).await;
}
