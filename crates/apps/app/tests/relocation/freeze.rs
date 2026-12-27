//! What the freeze holds and what Cancel undoes (plan D2 steps 2 to 4 and the Cancel sentence).

use axum::http::StatusCode;
use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_jobs::SchedulerConfig;
use wrapt_mail_api::EmailStatus;

use crate::fx::World;

async fn paused_queues(w: &World) -> Vec<String> {
    sqlx::query_scalar("SELECT name FROM jobs.queue WHERE paused ORDER BY name")
        .fetch_all(w.t.test.admin())
        .await
        .unwrap()
}

async fn queues(w: &World, id: Uuid) -> (Vec<String>, Vec<String>) {
    let row = sqlx::query(
        "SELECT queues_paused_before, queues_paused_by_move FROM relocation.attempt WHERE id = $1",
    )
    .bind(id)
    .fetch_one(w.t.test.admin())
    .await
    .unwrap();
    (
        row.get("queues_paused_before"),
        row.get("queues_paused_by_move"),
    )
}

async fn job_count(w: &World) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM jobs.job")
        .fetch_one(w.t.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_mail_job_queued_before_the_freeze_is_held_while_moving_and_sent_after_cancel() {
    let w = World::new().await;
    let id = w.attempt().await;
    let cx = Ctx::system("relocation.tests", w.t.clock.clone());
    let email = wrapt_app::send_test_email(&w.t.app, "ada@recipient.example")
        .await
        .unwrap();

    w.freeze(id).await;
    let report = w.drain().await;
    assert!(
        report.pending.iter().any(|j| j.kind == "mail.send"),
        "the mail job stays queued: {report:?}"
    );
    assert_eq!(w.capture.count(), 0, "nothing was sent while moving");
    let sender = w.t.app.platform.mail.sender();
    assert_eq!(
        sender.get(&cx, email).await.unwrap().status,
        EmailStatus::Pending
    );

    w.cancel(id).await;
    let report = w.drain().await;
    assert!(report.pending.is_empty(), "{report:?}");
    assert_eq!(w.capture.count(), 1, "the held send goes out after Cancel");
    assert_eq!(
        sender.get(&cx, email).await.unwrap().status,
        EmailStatus::Sent
    );
}

#[tokio::test]
async fn the_scheduler_enqueues_nothing_while_moving_and_a_queue_paused_before_stays_paused() {
    let w = World::new().await;
    let id = w.attempt().await;
    let cx = Ctx::system("relocation.tests", w.t.clock.clone());
    // An admin paused a queue before the move.
    w.t.app
        .jobs
        .pause_queue(w.t.test.db(), &cx, "maintenance")
        .await
        .unwrap();
    assert_eq!(paused_queues(&w).await, ["maintenance"]);
    let scheduler = || {
        w.t.app.jobs.scheduler(
            w.t.test.db().clone(),
            cx.clone(),
            SchedulerConfig::default(),
        )
    };

    // A day later every daily schedule is due; moving, the scheduler fires none of them.
    w.t.clock
        .advance(jiff::SignedDuration::from_secs(25 * 3600));
    w.freeze(id).await;
    let before = job_count(&w).await;
    let report = scheduler().tick().await.unwrap();
    assert_eq!(report.fired, 0, "{report:?}");
    assert_eq!(job_count(&w).await, before);

    // The move paused every queue that was running, and recorded the split.
    let all: Vec<String> = sqlx::query_scalar("SELECT name FROM jobs.queue ORDER BY name")
        .fetch_all(w.t.test.admin())
        .await
        .unwrap();
    assert_eq!(paused_queues(&w).await, all, "every queue is paused");
    let (was, by_move) = queues(&w, id).await;
    assert_eq!(was, ["maintenance"]);
    assert!(!by_move.contains(&"maintenance".to_owned()));
    assert_eq!(by_move.len(), all.len() - 1, "{by_move:?}");

    // Cancel resumes exactly what the move paused and the gate opens.
    w.cancel(id).await;
    assert_eq!(paused_queues(&w).await, ["maintenance"]);
    let report = scheduler().tick().await.unwrap();
    assert!(report.fired > 0, "the schedules fire again: {report:?}");
}

async fn loop_columns(w: &World, key: &str) -> (String, Option<String>) {
    let row = sqlx::query("SELECT status, paused_cause FROM loops.loop WHERE number = $1")
        .bind(key.trim_start_matches("L-").parse::<i64>().unwrap())
        .fetch_one(w.t.test.admin())
        .await
        .unwrap();
    (row.get("status"), row.get("paused_cause"))
}

/// Creates and publishes a loop; returns its key.
pub async fn published_loop(w: &World, name: &str) -> String {
    let res = w
        .send(w.maya.req(
            "POST",
            "/api/v1/loops",
            Some(json!({
                "name": name,
                "definition": {"instructions": "Collect the quarterly zephyr numbers."}
            })),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);
    let key = crate::support::body_json(res).await["loop"]["key"]
        .as_str()
        .unwrap()
        .to_owned();
    let res = w
        .send(
            w.maya
                .req("GET", &format!("/api/v1/loops/{key}/access"), None),
        )
        .await;
    let digest = crate::support::body_json(res).await["digest"].clone();
    let res = w
        .send(w.maya.req(
            "POST",
            &format!("/api/v1/loops/{key}:publish"),
            Some(json!({"access_digest": digest})),
        ))
        .await;
    let status = res.status();
    let body = crate::support::body_json(res).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    key
}

#[tokio::test]
async fn active_loops_are_paused_with_cause_moving_and_resume_after_cancel_a_manual_pause_stays() {
    let w = World::new().await;
    let id = w.attempt().await;
    let active = published_loop(&w, "Active digest").await;
    let manual = published_loop(&w, "Manually paused digest").await;
    let res = w
        .send(w.maya.req(
            "POST",
            &format!("/api/v1/loops/{manual}:pause"),
            Some(json!({"reason": "Paused by hand"})),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::OK);
    assert_eq!(loop_columns(&w, &active).await, ("active".into(), None));
    assert_eq!(
        loop_columns(&w, &manual).await,
        ("paused".into(), Some("manual".into()))
    );

    w.freeze(id).await;
    assert_eq!(
        loop_columns(&w, &active).await,
        ("paused".into(), Some("moving".into()))
    );
    assert_eq!(
        loop_columns(&w, &manual).await,
        ("paused".into(), Some("manual".into()))
    );

    w.cancel(id).await;
    assert_eq!(loop_columns(&w, &active).await, ("active".into(), None));
    assert_eq!(
        loop_columns(&w, &manual).await,
        ("paused".into(), Some("manual".into())),
        "a loop paused by a person stays paused"
    );
}

#[tokio::test]
async fn event_consumers_are_held_while_moving_and_catch_up_after_cancel() {
    let w = World::new().await;
    let id = w.attempt().await;
    let events = &w.t.app.platform.events;
    let db = w.t.test.db();
    let res = w
        .send(w.maya.req(
            "POST",
            "/api/v1/tasks",
            Some(json!({"title": "Before the move"})),
        ))
        .await;
    assert_eq!(res.status(), StatusCode::CREATED);

    w.freeze(id).await;
    let held = wrapt_testkit::events::drain(events, db).await.unwrap();
    assert_eq!(
        held.handled.values().sum::<u32>(),
        0,
        "no consumer started a batch: {held:?}"
    );
    w.cancel(id).await;
    let caught_up = wrapt_testkit::events::drain(events, db).await.unwrap();
    assert!(
        caught_up.handled.values().sum::<u32>() > 0,
        "the consumers catch up after Cancel: {caught_up:?}"
    );
}

#[tokio::test]
async fn cancel_returns_the_instance_to_normal_and_records_the_steps_on_the_attempt() {
    let w = World::new().await;
    let id = w.attempt().await;
    w.freeze(id).await;
    assert_eq!(w.attempt_state(id).await, "exporting");
    assert_eq!(w.mode().await, "moving");
    // A second attempt cannot start while one is open.
    let other = w.attempt_result().await;
    assert!(other.is_err(), "at most one open attempt");

    w.cancel(id).await;
    assert_eq!(w.attempt_state(id).await, "cancelled");
    assert_eq!(w.mode().await, "normal");
    let kinds: Vec<String> = sqlx::query_scalar(
        "SELECT step || ':' || kind FROM relocation.attempt_event WHERE attempt_id = $1 ORDER BY at, id",
    )
    .bind(id)
    .fetch_all(w.t.test.admin())
    .await
    .unwrap();
    assert_eq!(
        kinds,
        ["freezing:started", "freezing:finished", "cancel:cancelled"]
    );
}
