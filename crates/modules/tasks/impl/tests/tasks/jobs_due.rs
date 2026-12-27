//! Assignee-local dates, DST, per-date notice markers and lifecycle eligibility.
use super::support::{jobs::*, *};
use serde_json::{Value, json};
use sqlx::Row;
use wrapt_tasks_api::{Task, TaskPatch};

async fn assigned(f: &Fx, date: &str) -> Task {
    f.service
        .create(
            &f.cx(member(1)),
            serde_json::from_value(
                json!({"title":"Fictional due task","assignee_id":user(2),"due_date":date}),
            )
            .unwrap(),
        )
        .await
        .unwrap()
}
async fn zone(f: &Fx, name: &str) {
    sqlx::query("UPDATE identity.\"user\" SET timezone=$2 WHERE id=$1")
        .bind(user(2).as_uuid())
        .bind(name)
        .execute(f.test.admin())
        .await
        .unwrap();
}

async fn markers(f: &Fx, task: &Task) -> (Option<wrapt_core::Date>, Option<wrapt_core::Date>) {
    sqlx::query_as(
        "SELECT due_soon_notified_for, overdue_notified_for FROM tasks.task WHERE id = $1",
    )
    .bind(task.id.as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

async fn due_events(f: &Fx, task: &Task) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT type FROM events.outbox WHERE subject_id = $1 AND type IN ('tasks.task.due_soon', 'tasks.task.overdue', 'tasks.task.due_cleared') ORDER BY occurred_at, id",
    )
    .bind(task.id.as_uuid())
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn due_job_uses_zone_override_and_caches_each_assignee_per_run() {
    let f = Fx::new().await;
    f.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    f.zones.set(user(2), "Pacific/Kiritimati");
    assigned(&f, "2026-10-24").await;
    assigned(&f, "2026-10-24").await;
    f.service
        .create(
            &f.cx(member(1)),
            serde_json::from_value(json!({
                "title": "Fictional UTC due task",
                "assignee_id": user(1),
                "due_date": "2026-10-24"
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    run(&f, "tasks.due").await;
    assert_eq!(f.events("tasks.task.overdue").await.len(), 2);
    assert_eq!(f.events("tasks.task.due_soon").await.len(), 1);
    assert_eq!(f.zones.lookups(user(2)), 1);
    assert_eq!(f.zones.lookups(user(1)), 1);
    run(&f, "tasks.due").await;
    assert_eq!(f.events("tasks.task.overdue").await.len(), 2);
    assert_eq!(f.events("tasks.task.due_soon").await.len(), 1);
    assert_eq!(f.zones.lookups(user(2)), 2);
    assert_eq!(f.zones.lookups(user(1)), 2);
}

#[tokio::test]
async fn zone_change_reconciles_overdue_before_due_soon_and_allows_a_fresh_overdue() {
    let f = Fx::new().await;
    f.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    f.zones.set(user(2), "Pacific/Kiritimati");
    let task = assigned(&f, "2026-10-24").await;
    run(&f, "tasks.due").await;
    assert_eq!(markers(&f, &task).await, (None, task.due_date));
    assert_eq!(due_events(&f, &task).await, ["tasks.task.overdue"]);

    f.zones.set(user(2), "UTC");
    run(&f, "tasks.due").await;
    assert_eq!(markers(&f, &task).await, (task.due_date, None));
    let expected = [
        "tasks.task.overdue",
        "tasks.task.due_cleared",
        "tasks.task.due_soon",
    ];
    assert_eq!(due_events(&f, &task).await, expected);
    let cleared = f.events("tasks.task.due_cleared").await;
    assert_eq!(
        cleared[0].get::<Value, _>("payload"),
        json!({"assignee_id": user(2), "due_date": "2026-10-24"})
    );

    run(&f, "tasks.due").await;
    assert_eq!(due_events(&f, &task).await, expected);
    assert_eq!(markers(&f, &task).await, (task.due_date, None));
    f.zones.set(user(2), "Pacific/Kiritimati");
    run(&f, "tasks.due").await;
    assert_eq!(
        due_events(&f, &task).await,
        [
            "tasks.task.overdue",
            "tasks.task.due_cleared",
            "tasks.task.due_soon",
            "tasks.task.overdue",
        ]
    );
    assert_eq!(markers(&f, &task).await, (task.due_date, task.due_date));

    // Both markers are now set; withdrawing overdue must also reset the old soon marker.
    f.zones.set(user(2), "UTC");
    run(&f, "tasks.due").await;
    assert_eq!(markers(&f, &task).await, (task.due_date, None));
    assert_eq!(
        due_events(&f, &task).await,
        [
            "tasks.task.overdue",
            "tasks.task.due_cleared",
            "tasks.task.due_soon",
            "tasks.task.overdue",
            "tasks.task.due_cleared",
            "tasks.task.due_soon",
        ]
    );
}

#[tokio::test]
async fn zone_change_clears_a_stale_due_soon_notice_and_both_markers() {
    let f = Fx::new().await;
    f.clock.set("2026-10-24T10:30:00Z".parse().unwrap());
    f.zones.set(user(2), "Pacific/Kiritimati");
    let task = assigned(&f, "2026-10-26").await;
    run(&f, "tasks.due").await;
    assert_eq!(markers(&f, &task).await, (task.due_date, None));
    f.zones.set(user(2), "UTC");
    run(&f, "tasks.due").await;
    assert_eq!(markers(&f, &task).await, (None, None));
    assert_eq!(
        due_events(&f, &task).await,
        ["tasks.task.due_soon", "tasks.task.due_cleared"]
    );
    let cleared = f.events("tasks.task.due_cleared").await;
    assert_eq!(
        cleared[0].get::<Value, _>("payload"),
        json!({"assignee_id": user(2), "due_date": "2026-10-26"})
    );
    run(&f, "tasks.due").await;
    assert_eq!(f.events("tasks.task.due_cleared").await.len(), 1);
    f.zones.set(user(2), "Pacific/Kiritimati");
    run(&f, "tasks.due").await;
    assert_eq!(f.events("tasks.task.due_soon").await.len(), 2);
    assert_eq!(markers(&f, &task).await, (task.due_date, None));
}

#[tokio::test]
async fn los_angeles_uses_assignee_midnight_and_not_utc_midnight() {
    let f = Fx::new().await;
    zone(&f, "America/Los_Angeles").await;
    f.clock.set("2026-10-25T00:30:00Z".parse().unwrap());
    let task = assigned(&f, "2026-10-24").await;
    run(&f, "tasks.due").await;
    assert!(f.events("tasks.task.overdue").await.is_empty());
    assert_eq!(f.events("tasks.task.due_soon").await.len(), 1);
    f.clock.set("2026-10-25T08:30:00Z".parse().unwrap());
    run(&f, "tasks.due").await;
    let events = f.events("tasks.task.overdue").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get::<Value, _>("payload"),
        json!({"assignee_id":user(2),"due_date":"2026-10-24"})
    );
    let marker: Option<wrapt_core::Date> =
        sqlx::query_scalar("SELECT overdue_notified_for FROM tasks.task WHERE id=$1")
            .bind(task.id.as_uuid())
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(marker, task.due_date);
}

#[tokio::test]
async fn due_dates_follow_both_dst_change_days_in_los_angeles() {
    for (due, start, before, after) in [
        (
            "2026-11-01",
            "2026-11-01T07:30:00Z",
            "2026-11-02T07:30:00Z",
            "2026-11-02T08:30:00Z",
        ),
        (
            "2026-03-08",
            "2026-03-08T08:30:00Z",
            "2026-03-09T06:30:00Z",
            "2026-03-09T07:30:00Z",
        ),
    ] {
        let f = Fx::new().await;
        zone(&f, "America/Los_Angeles").await;
        f.clock.set(start.parse().unwrap());
        assigned(&f, due).await;
        run(&f, "tasks.due").await;
        f.clock.set(before.parse().unwrap());
        run(&f, "tasks.due").await;
        assert!(f.events("tasks.task.overdue").await.is_empty(), "{due}");
        assert_eq!(f.events("tasks.task.due_soon").await.len(), 1, "{due}");
        f.clock.set(after.parse().unwrap());
        run(&f, "tasks.due").await;
        assert_eq!(f.events("tasks.task.overdue").await.len(), 1, "{due}");
    }
}

#[tokio::test]
async fn notices_are_once_per_due_date_and_invalid_timezone_falls_back_to_utc() {
    let f = Fx::new().await;
    zone(&f, "Fictional/Invalid").await;
    f.clock.set("2026-10-25T00:30:00Z".parse().unwrap());
    let task = assigned(&f, "2026-10-24").await;
    run(&f, "tasks.due").await;
    run(&f, "tasks.due").await;
    assert_eq!(f.events("tasks.task.overdue").await.len(), 1);
    assert!(f.events("tasks.task.due_soon").await.is_empty());
    f.service
        .update(
            &f.cx(member(1)),
            &task.key,
            TaskPatch {
                due_date: Some(Some("2026-10-23".parse().unwrap())),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    run(&f, "tasks.due").await;
    run(&f, "tasks.due").await;
    assert_eq!(f.events("tasks.task.overdue").await.len(), 2);
}

#[tokio::test]
async fn due_job_skips_closed_trashed_archived_unassigned_undated_and_future_tasks() {
    let f = Fx::new().await;
    f.clock.set("2026-10-25T12:00:00Z".parse().unwrap());
    for extra in [
        json!({"status":"done"}),
        json!({"status":"canceled","cancel_reason":"wont_do"}),
        json!({"assignee_id":null}),
        json!({"due_date":null}),
        json!({"due_date":"2026-11-01"}),
    ] {
        let mut input = json!({"title":"Fictional excluded task","due_date":"2026-10-24","assignee_id":user(2)});
        input
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        f.service
            .create(&f.cx(member(1)), serde_json::from_value(input).unwrap())
            .await
            .unwrap();
    }
    let trash = assigned(&f, "2026-10-24").await;
    f.service
        .delete(&f.cx(member(1)), &trash.key, None)
        .await
        .unwrap();
    let archived = assigned(&f, "2026-10-24").await;
    f.service
        .archive(&f.cx(member(1)), &archived.key, None)
        .await
        .unwrap();
    run(&f, "tasks.due").await;
    assert!(f.events("tasks.task.overdue").await.is_empty());
    assert!(f.events("tasks.task.due_soon").await.is_empty());
}
