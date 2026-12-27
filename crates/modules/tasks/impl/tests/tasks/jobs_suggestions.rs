//! UTC working-day reminders and atomic, repeatable suggestion lifecycle transitions.
use super::support::{jobs::*, *};
use serde_json::Value;
use sqlx::Row;
use wrapt_core::time::Clock;
use wrapt_tasks_api::{CancelReason, TaskStatus};

#[tokio::test]
async fn friday_suggestion_reminds_on_third_working_day_and_escalates_on_fifth_once() {
    let f = Fx::new().await;
    f.clock.set("2026-10-23T12:00:00Z".parse().unwrap()); // Friday
    let task = suggestion(&f, Some(user(2)), Some(user(1))).await;
    for at in ["2026-10-24T12:00:00Z", "2026-10-27T23:59:59Z"] {
        f.clock.set(at.parse().unwrap());
        run(&f, "tasks.suggestions").await;
        assert!(
            f.events("tasks.task.suggestion_reminder_due")
                .await
                .is_empty()
        );
    }
    f.clock.set("2026-10-28T00:00:00Z".parse().unwrap()); // Wednesday
    run(&f, "tasks.suggestions").await;
    let reminded = f.service.get(&f.cx(member(1)), &task.key).await.unwrap();
    assert_eq!(
        reminded.suggestion.unwrap().reminded_at,
        Some(f.clock.now())
    );
    let events = f.events("tasks.task.suggestion_reminder_due").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get::<Value, _>("payload")["recipient"],
        user(2).to_string()
    );
    assert_eq!(
        events[0].get::<Value, _>("actor")["component"],
        "tasks.suggestions"
    );
    assert!(
        f.events("tasks.task.suggestion_escalation_due")
            .await
            .is_empty()
    );
    run(&f, "tasks.suggestions").await;
    f.clock.set("2026-10-30T00:00:00Z".parse().unwrap()); // Friday
    run(&f, "tasks.suggestions").await;
    let escalated = f.service.get(&f.cx(member(1)), &task.key).await.unwrap();
    assert_eq!(
        escalated.suggestion.unwrap().escalated_at,
        Some(f.clock.now())
    );
    let events = f.events("tasks.task.suggestion_escalation_due").await;
    assert_eq!(events.len(), 1);
    assert_eq!(
        events[0].get::<Value, _>("payload")["recipient"],
        user(1).to_string()
    );
    run(&f, "tasks.suggestions").await;
    assert_eq!(
        f.events("tasks.task.suggestion_reminder_due").await.len(),
        1
    );
    assert_eq!(
        f.events("tasks.task.suggestion_escalation_due").await.len(),
        1
    );
    assert_eq!(
        f.service
            .get(&f.cx(member(1)), &task.key)
            .await
            .unwrap()
            .version,
        escalated.version
    );
}

#[tokio::test]
async fn stale_suggestion_is_dismissed_and_graph_archived_at_fourteen_calendar_days() {
    let f = Fx::new().await;
    f.clock.set("2026-10-23T12:00:00Z".parse().unwrap());
    let task = suggestion(&f, Some(user(2)), Some(user(1))).await;
    f.clock.set("2026-11-06T11:59:59Z".parse().unwrap());
    run(&f, "tasks.suggestions").await;
    assert_eq!(
        f.service
            .get(&f.cx(member(1)), &task.key)
            .await
            .unwrap()
            .status,
        TaskStatus::Suggested
    );
    f.clock.set("2026-11-06T12:00:00Z".parse().unwrap());
    run(&f, "tasks.suggestions").await;
    let dismissed = f.service.get(&f.cx(member(1)), &task.key).await.unwrap();
    assert_eq!(dismissed.status, TaskStatus::Canceled);
    assert_eq!(dismissed.cancel_reason, Some(CancelReason::Stale));
    assert_eq!(dismissed.canceled_at, Some(f.clock.now()));
    assert_eq!(dismissed.archived_at, Some(f.clock.now()));
    let state: String = sqlx::query_scalar("SELECT state FROM graph.entity WHERE id=$1")
        .bind(task.id.as_uuid())
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(state, "archived");
    run(&f, "tasks.suggestions").await;
    assert_eq!(f.events("tasks.task.suggestion_dismissed").await.len(), 1);
    assert_eq!(
        f.service
            .get(&f.cx(member(1)), &task.key)
            .await
            .unwrap()
            .version,
        dismissed.version
    );
}

#[tokio::test]
async fn reminder_falls_back_to_owner_and_missing_hints_only_set_markers() {
    let f = Fx::new().await;
    f.clock.set("2026-10-23T12:00:00Z".parse().unwrap());
    let owner = suggestion(&f, None, Some(user(1))).await;
    let none = suggestion(&f, None, None).await;
    f.clock.set("2026-10-30T12:00:00Z".parse().unwrap());
    run(&f, "tasks.suggestions").await;
    for key in [&owner.key, &none.key] {
        let s = f
            .service
            .get(&f.cx(member(1)), key)
            .await
            .unwrap()
            .suggestion
            .unwrap();
        assert!(s.reminded_at.is_some() && s.escalated_at.is_some());
    }
    for kind in [
        "tasks.task.suggestion_reminder_due",
        "tasks.task.suggestion_escalation_due",
    ] {
        let events = f.events(kind).await;
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].get::<Value, _>("payload")["recipient"],
            user(1).to_string()
        );
    }
    // A hint is not an escalation fallback: escalation belongs to the source owner.
    let hinted = suggestion(&f, Some(user(2)), None).await;
    f.clock.set("2026-11-06T12:00:00Z".parse().unwrap());
    run(&f, "tasks.suggestions").await;
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM events.outbox WHERE type='tasks.task.suggestion_escalation_due' AND subject_id=$1").bind(hinted.id.as_uuid()).fetch_one(f.test.admin()).await.unwrap();
    assert_eq!(count, 0);
}
