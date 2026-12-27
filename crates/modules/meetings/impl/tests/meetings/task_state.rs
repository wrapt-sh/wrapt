//! The `meetings.task_state` consumer (CC2a G4.7): a person's decision in Tasks is the action
//! item's state in Meetings.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;

use super::support::Fx;
use super::support::ai::growth_insights;
use super::support::notes::NoteSpec;

const ACCEPTED: &str = "tasks.task.suggestion_accepted";
const DISMISSED: &str = "tasks.task.suggestion_dismissed";
const STATUS_CHANGED: &str = "tasks.task.status_changed";

async fn processed(f: &Fx) -> (Uuid, Vec<(String, Uuid, String)>) {
    let meeting = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let items = sqlx::query(
        "SELECT text, task_id, task_ref FROM meetings.action_item WHERE meeting_id = $1 ORDER BY created_at, id",
    )
    .bind(meeting)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get("text"), r.get("task_id"), r.get("task_ref")))
    .collect();
    (meeting, items)
}

async fn state(f: &Fx, meeting: Uuid, like: &str) -> (String, Option<String>) {
    let r = sqlx::query(
        "SELECT state, dismiss_reason FROM meetings.action_item WHERE meeting_id = $1 AND text LIKE $2",
    )
    .bind(meeting)
    .bind(format!("{like}%"))
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    (r.get("state"), r.get("dismiss_reason"))
}

#[tokio::test]
async fn acceptance_and_dismissal_in_tasks_set_the_item_state_and_reason() {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, a_id, a_ref) = items[0].clone();
    let (_, b_id, b_ref) = items[1].clone();
    f.emit_task_event(
        ACCEPTED,
        &a_ref,
        a_id,
        json!({"status": "todo", "assignee_id": null}),
    )
    .await;
    f.emit_task_event(DISMISSED, &b_ref, b_id, json!({"reason": "dismissed"}))
        .await;
    f.drain_events().await;
    assert_eq!(
        state(&f, meeting, "Ship the pricing").await,
        ("accepted".into(), None)
    );
    assert_eq!(
        state(&f, meeting, "Update the launch").await,
        ("dismissed".into(), Some("dismissed".into()))
    );
}

#[tokio::test]
async fn an_event_is_applied_once_and_unknown_tasks_are_ignored() {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, a_id, a_ref) = items[0].clone();
    f.emit_task_event(
        ACCEPTED,
        &a_ref,
        a_id,
        json!({"status": "backlog", "assignee_id": null}),
    )
    .await;
    f.emit_task_event(
        ACCEPTED,
        "T-999",
        Uuid::now_v7(),
        json!({"status": "todo", "assignee_id": null}),
    )
    .await;
    f.drain_events().await;
    f.drain_events().await;
    assert_eq!(state(&f, meeting, "Ship the pricing").await.0, "accepted");
    assert_eq!(state(&f, meeting, "Update the launch").await.0, "suggested");
    let seen: i64 = f.count("processed_event").await;
    assert!(seen >= 2, "both events were recorded, once each");
    // The recorded event is not applied again: a later state change by Meetings stays.
    sqlx::query("UPDATE meetings.action_item SET state = 'suggested' WHERE meeting_id = $1")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.drain_events().await;
    assert_eq!(state(&f, meeting, "Ship the pricing").await.0, "suggested");
}

#[tokio::test]
async fn a_withdrawal_by_meetings_does_not_turn_a_superseded_item_into_a_dismissed_one() {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, b_id, b_ref) = items[1].clone();
    sqlx::query("UPDATE meetings.action_item SET state = 'superseded' WHERE meeting_id = $1 AND text LIKE 'Update%'")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.emit_task_event(DISMISSED, &b_ref, b_id, json!({"reason": "superseded"}))
        .await;
    f.drain_events().await;
    assert_eq!(
        state(&f, meeting, "Update the launch").await.0,
        "superseded"
    );
}

// ---- a purge owed to Tasks outlives a delayed acceptance ---------------------

async fn pending_of(f: &Fx, _meeting: Uuid, task_ref: &str) -> Option<String> {
    sqlx::query_scalar("SELECT c1_pending FROM meetings.action_item WHERE task_ref = $1")
        .bind(task_ref)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn skip_by_owner(f: &Fx) {
    f.svc
        .skip(
            &f.session(1, wrapt_core::principal::Role::Member),
            "M-1",
            wrapt_meetings_api::dto::SkipRequest {
                reason: wrapt_meetings_api::SkipReason::ManualSkip,
                objector_participant_id: None,
            },
            None,
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn a_withdrawal_refused_because_the_task_was_accepted_becomes_an_excerpt_clearing() {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let a_ref = items[0].2.clone();
    // Tasks accepted the first suggestion; Meetings has not heard yet, so the purge asks for a
    // withdrawal, which Tasks refuses because the task is no longer a suggestion.
    f.tasks
        .dismiss_errors
        .lock()
        .unwrap()
        .push_back(wrapt_tasks_api::TasksError::Invalid(Vec::new()));
    // The clearing fails once (Tasks is down): the obligation must survive.
    f.tasks
        .clear_errors
        .lock()
        .unwrap()
        .push_back(wrapt_tasks_api::TasksError::Unavailable);
    skip_by_owner(&f).await;
    assert_eq!(
        pending_of(&f, meeting, &a_ref).await.as_deref(),
        Some("clear"),
        "the refused withdrawal is now a clearing, and it is still owed"
    );
    assert!(f.tasks.cleared.lock().unwrap().is_empty());
    // The next sweep clears it.
    f.run_sweep().await;
    assert!(
        f.tasks.cleared.lock().unwrap().contains(&a_ref),
        "the excerpt of the accepted task was cleared"
    );
    assert_eq!(pending_of(&f, meeting, &a_ref).await, None);
}

#[tokio::test]
async fn an_acceptance_after_a_purge_keeps_the_clearing_owed() {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, a_id, a_ref) = items[0].clone();
    // Tasks is down when the meeting is skipped: both withdrawals stay owed.
    for _ in 0..2 {
        f.tasks
            .dismiss_errors
            .lock()
            .unwrap()
            .push_back(wrapt_tasks_api::TasksError::Unavailable);
    }
    skip_by_owner(&f).await;
    assert_eq!(
        pending_of(&f, meeting, &a_ref).await.as_deref(),
        Some("dismiss")
    );
    // The acceptance arrives late.
    f.emit_task_event(
        ACCEPTED,
        &a_ref,
        a_id,
        json!({"status": "todo", "assignee_id": null}),
    )
    .await;
    f.drain_events().await;
    assert_eq!(
        pending_of(&f, meeting, &a_ref).await.as_deref(),
        Some("clear"),
        "the accepted task still carries the excerpt"
    );
    f.run_sweep().await;
    assert!(f.tasks.cleared.lock().unwrap().contains(&a_ref));
    assert_eq!(pending_of(&f, meeting, &a_ref).await, None);
}

async fn task_status(f: &Fx, meeting: Uuid, like: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT task_status FROM meetings.action_item WHERE meeting_id = $1 AND text LIKE $2",
    )
    .bind(meeting)
    .bind(format!("{like}%"))
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn task_state_consumer_mirrors_status_category() {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, a_id, a_ref) = items[0].clone();
    let (_, b_id, b_ref) = items[1].clone();
    assert_eq!(task_status(&f, meeting, "Ship the pricing").await, None);

    // Accepting makes the task open.
    f.emit_task_event(
        ACCEPTED,
        &a_ref,
        a_id,
        json!({"status": "todo", "assignee_id": null}),
    )
    .await;
    f.drain_events().await;
    assert_eq!(
        task_status(&f, meeting, "Ship the pricing")
            .await
            .as_deref(),
        Some("open")
    );

    // The status category follows: started is still open, done and canceled are not.
    for (to, expect) in [
        ("in_progress", "open"),
        ("done", "done"),
        ("todo", "open"),
        ("canceled", "canceled"),
        ("backlog", "open"),
    ] {
        f.emit_task_event(
            STATUS_CHANGED,
            &a_ref,
            a_id,
            json!({"from": "todo", "to": to}),
        )
        .await;
        f.drain_events().await;
        assert_eq!(
            task_status(&f, meeting, "Ship the pricing")
                .await
                .as_deref(),
            Some(expect),
            "{to}"
        );
    }

    // A dismissed suggestion is a canceled task; other items are untouched.
    f.emit_task_event(DISMISSED, &b_ref, b_id, json!({"reason": "dismissed"}))
        .await;
    f.drain_events().await;
    assert_eq!(
        task_status(&f, meeting, "Update the launch")
            .await
            .as_deref(),
        Some("canceled")
    );
    // A task that is not ours matches nothing.
    f.emit_task_event(
        STATUS_CHANGED,
        "T-999",
        Uuid::now_v7(),
        json!({"from": "todo", "to": "done"}),
    )
    .await;
    f.drain_events().await;
    assert_eq!(
        task_status(&f, meeting, "Ship the pricing")
            .await
            .as_deref(),
        Some("open")
    );
}

// ---- the live frame (CC2b G11.6) ---------------------------------------------------------------

#[tokio::test]
async fn a_changed_item_emits_one_meeting_updated_for_its_meeting_and_a_replay_or_foreign_task_none()
 {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, a_id, a_ref) = items[0].clone();
    let before = f.outbox("meetings.meeting.updated").await.len();
    let version_before: i64 =
        sqlx::query_scalar("SELECT version FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    // A task that is not ours changes nothing and emits nothing.
    f.emit_task_event(
        ACCEPTED,
        "T-999",
        Uuid::now_v7(),
        json!({"status": "todo", "assignee_id": null}),
    )
    .await;
    f.drain_events().await;
    assert_eq!(f.outbox("meetings.meeting.updated").await.len(), before);
    f.emit_task_event(
        ACCEPTED,
        &a_ref,
        a_id,
        json!({"status": "todo", "assignee_id": null}),
    )
    .await;
    f.drain_events().await;
    let events = f.outbox("meetings.meeting.updated").await;
    assert_eq!(
        events.len(),
        before + 1,
        "exactly one event for the accepted item"
    );
    let last = events.last().unwrap();
    assert_eq!(last["meeting_id"], json!(meeting));
    assert_eq!(last["fields"], json!(["action_item"]));
    let version_after: i64 =
        sqlx::query_scalar("SELECT version FROM meetings.meeting WHERE id = $1")
            .bind(meeting)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(version_after, version_before + 1);
    // The same decision again (a later acceptance of an already accepted item) changes no row.
    f.emit_task_event(
        ACCEPTED,
        &a_ref,
        a_id,
        json!({"status": "todo", "assignee_id": null}),
    )
    .await;
    f.drain_events().await;
    f.drain_events().await;
    assert_eq!(f.outbox("meetings.meeting.updated").await.len(), before + 1);
}

#[tokio::test]
async fn task_events_in_reverse_version_order_keep_the_newest_status() {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, a_id, a_ref) = items[0].clone();
    // `done` at version 3 arrives first, then the older `todo` at version 2.
    f.emit_task_event_at(
        STATUS_CHANGED,
        &a_ref,
        a_id,
        json!({"from": "in_progress", "to": "done"}),
        Some(3),
    )
    .await;
    f.drain_events().await;
    assert_eq!(
        task_status(&f, meeting, "Ship the pricing")
            .await
            .as_deref(),
        Some("done")
    );
    let updated = f.outbox("meetings.meeting.updated").await.len();
    f.emit_task_event_at(
        STATUS_CHANGED,
        &a_ref,
        a_id,
        json!({"from": "backlog", "to": "todo"}),
        Some(2),
    )
    .await;
    f.drain_events().await;
    assert_eq!(
        task_status(&f, meeting, "Ship the pricing")
            .await
            .as_deref(),
        Some("done"),
        "an older status event does not reopen the item"
    );
    assert_eq!(
        f.outbox("meetings.meeting.updated").await.len(),
        updated,
        "an ignored event emits nothing"
    );
    // An acceptance at a lower version (a distinct event) does not write `open` over `done`.
    f.emit_task_event_at(
        ACCEPTED,
        &a_ref,
        a_id,
        json!({"status": "todo", "assignee_id": null}),
        Some(2),
    )
    .await;
    f.drain_events().await;
    assert_eq!(state(&f, meeting, "Ship the pricing").await.0, "accepted");
    assert_eq!(
        task_status(&f, meeting, "Ship the pricing")
            .await
            .as_deref(),
        Some("done"),
        "an older acceptance does not reopen the item"
    );
    // A newer status still applies.
    f.emit_task_event_at(
        STATUS_CHANGED,
        &a_ref,
        a_id,
        json!({"from": "done", "to": "in_progress"}),
        Some(4),
    )
    .await;
    f.drain_events().await;
    assert_eq!(
        task_status(&f, meeting, "Ship the pricing")
            .await
            .as_deref(),
        Some("open")
    );
}

#[tokio::test]
async fn backfill_sets_the_status_of_tasks_closed_before_the_upgrade() {
    use wrapt_tasks_api::TaskStatus;
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, _, a_ref) = items[0].clone();
    let (_, _, b_ref) = items[1].clone();
    // Linked before the upgrade: accepted, no mirrored status; Tasks has the task done and the
    // other one in progress.
    sqlx::query("UPDATE meetings.action_item SET state = 'accepted', task_status = NULL WHERE meeting_id = $1")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    {
        let mut known = f.tasks.known.lock().unwrap();
        known.insert(a_ref, (TaskStatus::Done, 7));
        known.insert(b_ref, (TaskStatus::InProgress, 3));
    }
    f.enqueue(
        wrapt_meetings::TASK_STATUS_BACKFILL_KIND,
        serde_json::json!({}),
    )
    .await;
    f.drain_jobs_now().await;
    assert_eq!(
        task_status(&f, meeting, "Ship the pricing")
            .await
            .as_deref(),
        Some("done")
    );
    assert_eq!(
        task_status(&f, meeting, "Update the launch")
            .await
            .as_deref(),
        Some("open")
    );
    let version: Option<i64> = sqlx::query_scalar(
        "SELECT task_version FROM meetings.action_item WHERE meeting_id = $1 AND text LIKE 'Ship%'",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(version, Some(7));
    // The open filter and the follow-ups count only the open item now.
    let open: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1 \
           AND COALESCE(task_status, 'open') = 'open'",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(open, 1);
    // A status event older than the back-filled version is ignored.
    let (_, a_id, a_ref) = items[0].clone();
    f.emit_task_event_at(
        STATUS_CHANGED,
        &a_ref,
        a_id,
        json!({"from": "backlog", "to": "todo"}),
        Some(6),
    )
    .await;
    f.drain_events().await;
    assert_eq!(
        task_status(&f, meeting, "Ship the pricing")
            .await
            .as_deref(),
        Some("done")
    );
}

/// Review finding A1-4: restoring a dismissed suggestion in Tasks returns the action item to
/// suggested/open, and it is a follow-up candidate of the next occurrence again.
#[tokio::test]
async fn restoring_a_dismissed_suggestion_returns_the_item_to_suggested() {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, b_id, b_ref) = items[1].clone();
    f.emit_task_event(DISMISSED, &b_ref, b_id, json!({"reason": "dismissed"}))
        .await;
    f.drain_events().await;
    assert_eq!(
        state(&f, meeting, "Update the launch").await,
        ("dismissed".into(), Some("dismissed".into()))
    );
    f.emit_task_event(
        "tasks.task.restored",
        &b_ref,
        b_id,
        json!({"status": "suggested"}),
    )
    .await;
    f.drain_events().await;
    assert_eq!(
        state(&f, meeting, "Update the launch").await,
        ("suggested".into(), None)
    );
    let task_status: Option<String> = sqlx::query_scalar(
        "SELECT task_status FROM meetings.action_item WHERE meeting_id = $1 AND text LIKE 'Update%'",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(task_status.as_deref(), Some("open"));
    // The follow-up context (MTG-FR-36) lists it again: suggested or accepted with an open task.
    let listed: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.action_item \
         WHERE meeting_id = $1 AND text LIKE 'Update%' AND state IN ('suggested', 'accepted') \
           AND task_status = 'open'",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(listed, 1);
}

/// Review of the A1-4 fix: a delayed restoration older than the dismissal does not undo it.
#[tokio::test]
async fn an_older_restoration_does_not_undo_a_newer_dismissal() {
    let f = Fx::new().await;
    let (meeting, items) = processed(&f).await;
    let (_, b_id, b_ref) = items[1].clone();
    f.emit_task_event_at(
        DISMISSED,
        &b_ref,
        b_id,
        json!({"reason": "dismissed"}),
        Some(4),
    )
    .await;
    f.drain_events().await;
    f.emit_task_event_at(
        "tasks.task.restored",
        &b_ref,
        b_id,
        json!({"status": "suggested"}),
        Some(3),
    )
    .await;
    f.drain_events().await;
    assert_eq!(
        state(&f, meeting, "Update the launch").await,
        ("dismissed".into(), Some("dismissed".into())),
        "the older restoration is ignored"
    );
}
