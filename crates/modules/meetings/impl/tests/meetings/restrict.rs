//! The persisted obligation to restrict derived tasks: every transition of a
//! meeting with content to private owes its tasks a restriction that survives a Tasks outage.

use sqlx::Row;
use uuid::Uuid;
use wrapt_tasks_api::TasksError;

use super::support::Fx;
use super::support::ai::growth_insights;
use super::support::google::Cal;
use super::support::notes::NoteSpec;

async fn owed(f: &Fx, id: Uuid) -> bool {
    f.meeting(id)
        .await
        .get::<Option<wrapt_core::Timestamp>, _>("tasks_restrict_due_at")
        .is_some()
}

async fn processed() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    // One task is accepted by a person, the other is still a suggestion.
    sqlx::query(
        "UPDATE meetings.action_item SET state = 'accepted' \
         WHERE meeting_id = $1 AND text LIKE 'Update%'",
    )
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    f.tasks.visibility.lock().unwrap().clear();
    (f, id)
}

#[tokio::test]
async fn a_note_update_that_makes_the_meeting_private_restricts_suggested_and_accepted_tasks() {
    let (f, id) = processed().await;
    assert_eq!(f.tasks.tasks(), 2);
    let mut v2 = NoteSpec::growth("not_aaa", "evt-1").titled("Fictional growth sync [no-record]");
    v2.updated = "2026-10-20T10:50:00Z";
    f.put_and_sync(&v2).await;
    assert_eq!(
        f.meeting(id).await.get::<String, _>("record_decision"),
        "import_private"
    );
    let narrowed = f.tasks.visibility.lock().unwrap().clone();
    let mut keys: Vec<_> = narrowed.iter().map(|c| c.key.clone()).collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 2, "both tasks were narrowed: {narrowed:?}");
    for call in &narrowed {
        assert_eq!(call.input.data_class.as_deref(), Some("recordings.private"));
    }
    assert_eq!(f.tasks.cleared.lock().unwrap().len(), 2, "no excerpt left");
    assert!(!owed(&f, id).await, "the obligation is cleared once served");
}

#[tokio::test]
async fn a_tasks_outage_leaves_the_obligation_set_and_the_retry_restricts_the_tasks() {
    let (f, id) = processed().await;
    f.tasks
        .visibility_errors
        .lock()
        .unwrap()
        .push_back(TasksError::Unavailable);
    f.cal(
        &Cal::new("evt-1", "2026-10-20T10:00:00Z", "2026-10-20T10:30:00Z")
            .by(2)
            .private(),
    )
    .await;
    assert_eq!(
        f.meeting(id).await.get::<String, _>("record_decision"),
        "import_private"
    );
    assert!(owed(&f, id).await, "the failed restriction stays owed");
    assert!(f.tasks.cleared.lock().unwrap().is_empty());

    // The retry (the clock moves past the backoff) finishes the work and clears the column.
    f.drain_jobs().await;
    assert!(!owed(&f, id).await);
    assert_eq!(f.tasks.cleared.lock().unwrap().len(), 2);
    let narrowed = f.tasks.visibility.lock().unwrap().clone();
    assert_eq!(narrowed.len(), 3, "one failed call, then both tasks");
    assert!(
        narrowed
            .iter()
            .all(|c| c.input.data_class.as_deref() == Some("recordings.private"))
    );
}
