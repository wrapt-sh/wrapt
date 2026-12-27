//! `tasks_suggest` (CC2a G4.6, plan D9 to D13, C1): internal-side action items become suggested
//! tasks once, reprocessing updates, keeps or withdraws them, and a private meeting's tasks are
//! restricted and carry no excerpt.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_tasks_api::{CancelReason, Mode, TaskVisibility, TasksError};

use super::support::ai::{growth_insights, no_topics};
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

fn growth() -> NoteSpec {
    NoteSpec::growth("not_aaa", "evt-1")
}

fn item(text: &str, who: &str, evidence: &str, side: &str) -> Value {
    json!({
        "text": text, "owner": {"participant": who, "basis": "self_commitment"},
        "due": null, "evidence": [evidence], "kind_hint": null, "refs": [], "owner_side": side
    })
}

fn answer(items: Vec<Value>) -> Value {
    let mut out = growth_insights();
    out["action_items"] = Value::Array(items);
    out
}

/// A later version of the note with the same talk, answered with `output`.
async fn second(f: &Fx, output: Value) {
    let version = f.count("process_run").await;
    f.script_run(output, no_topics());
    let mut spec = Fx::retimed(&growth());
    spec.updated = Box::leak(format!("2026-10-20T11:{:02}:00Z", 40 + version).into_boxed_str());
    // A new transcript each time: the second line starts later than in the run before.
    spec.lines[1].at = Box::leak(format!("2026-10-20T10:00:{:02}Z", 22 + version).into_boxed_str());
    f.put_and_sync(&spec).await;
}

async fn row(f: &Fx, meeting: Uuid, text_like: &str) -> sqlx::postgres::PgRow {
    sqlx::query("SELECT * FROM meetings.action_item WHERE meeting_id = $1 AND text LIKE $2")
        .bind(meeting)
        .bind(format!("{text_like}%"))
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn each_internal_item_becomes_one_suggested_task_with_its_source_and_provenance() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    assert_eq!(f.tasks.create_count(), 2);
    let a = row(&f, meeting, "Ship the pricing page").await;
    let id: Uuid = a.get("id");
    let c = f.tasks.created_titled("Ship the pricing page");
    assert_eq!(c.mode, Some(Mode::Suggest));
    assert_eq!(c.type_key, "dev");
    assert_eq!(c.assignee_hint, Some(user(2)));
    assert_eq!(
        c.due_date.map(|d| d.to_string()).as_deref(),
        Some("2026-10-23")
    );
    assert_eq!(
        c.idempotency_key.as_deref(),
        Some(format!("meetings:M-1:action:{id}").as_str())
    );
    let source = c.source.clone().unwrap();
    assert_eq!(source.reference, "M-1");
    assert_eq!(source.anchor.as_deref(), Some("@00:15"));
    assert_eq!(
        source.excerpt.as_deref(),
        Some("I can ship the pricing page by Friday.")
    );
    assert_eq!(source.owner, Some(user(1)), "the meeting owner");
    let provenance = c.ai_provenance.clone().unwrap();
    assert_eq!(provenance["model"], "claude-opus-5-5");
    assert!(serde_json::to_vec(&provenance).unwrap().len() <= 4096);
    assert!(c.visibility.is_none() && c.principals.is_empty());
    // Called as the Meetings system actor, and the item remembers the task.
    assert!(f.tasks.actors.lock().unwrap().iter().all(|a| a == "System"));
    let key = f.tasks.key_of(c.idempotency_key.as_deref().unwrap());
    assert_eq!(
        a.get::<Option<String>, _>("task_ref").as_deref(),
        Some(key.as_str())
    );
    assert_eq!(
        a.get::<Option<Uuid>, _>("task_id"),
        Some(f.tasks.id_of(c.idempotency_key.as_deref().unwrap()))
    );
    // An unknown or missing kind hint takes the default type.
    assert_eq!(
        f.tasks
            .created_titled("Update the launch checklist")
            .type_key,
        "dev"
    );
}

#[tokio::test]
async fn external_items_are_never_sent_and_lose_an_internal_owner() {
    let f = Fx::new().await;
    let items = vec![
        item("Ship the pricing page", "p2", "s0002", "internal"),
        item("Send Northwind the contract", "p2", "s0003", "external"),
    ];
    let meeting = f.process(&growth(), answer(items)).await;
    assert_eq!(f.tasks.create_count(), 1);
    let external = row(&f, meeting, "Send Northwind").await;
    assert_eq!(external.get::<String, _>("state"), "external");
    assert!(
        external
            .get::<Option<Uuid>, _>("suggested_owner_user_id")
            .is_none()
    );
    assert!(external.get::<Option<Uuid>, _>("task_id").is_none());
}

#[tokio::test]
async fn a_rerun_sends_nothing_new_and_a_lost_answer_replays_through_the_idempotency_key() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    assert_eq!(f.tasks.create_count(), 2);
    wrapt_meetings::suggest_tasks(&f.deps, meeting)
        .await
        .unwrap();
    assert_eq!(
        f.tasks.create_count(),
        2,
        "items with a task are not sent again"
    );
    // The crash case: Tasks created the task but Meetings never stored it.
    let before = row(&f, meeting, "Ship the pricing page").await;
    sqlx::query(
        "UPDATE meetings.action_item SET task_id = NULL, task_ref = NULL WHERE meeting_id = $1",
    )
    .bind(meeting)
    .execute(f.test.admin())
    .await
    .unwrap();
    wrapt_meetings::suggest_tasks(&f.deps, meeting)
        .await
        .unwrap();
    assert_eq!(
        f.tasks.create_count(),
        4,
        "the replay is a create with the same key"
    );
    assert_eq!(f.tasks.tasks(), 2, "Tasks holds one task per key");
    let after = row(&f, meeting, "Ship the pricing page").await;
    assert_eq!(
        after.get::<Option<String>, _>("task_ref"),
        before.get::<Option<String>, _>("task_ref")
    );
}

#[tokio::test]
async fn reprocessing_updates_untouched_withdraws_unmatched_and_never_touches_accepted() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    assert_eq!(f.tasks.create_count(), 2);
    // B (the checklist) is accepted by a person; A keeps its text but gets a new one below.
    sqlx::query("UPDATE meetings.action_item SET state = 'accepted' WHERE meeting_id = $1 AND text LIKE 'Update the launch%'")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    // Run two: A reworded; B reworded (accepted: never touched); C is new; nothing drops A.
    let mut a = item("Ship the new pricing page", "p2", "s0002", "internal");
    a["due"] = json!({"date": "2026-10-22", "phrase": "Thursday"});
    let b = item(
        "Update the whole launch checklist",
        "p3",
        "s0003",
        "internal",
    );
    let c = item("Call the printer", "p1", "s0001", "internal");
    second(&f, answer(vec![a, b, c])).await;
    {
        let updates = f.tasks.updates.lock().unwrap();
        assert_eq!(updates.len(), 1, "only the untouched suggestion is updated");
        assert_eq!(
            updates[0].input.title.as_deref(),
            Some("Ship the new pricing page")
        );
        assert_eq!(updates[0].actor, "System");
    }
    let a_row = row(&f, meeting, "Ship the new").await;
    assert!(a_row.get::<Option<String>, _>("c1_pending").is_none());
    assert_eq!(f.tasks.create_count(), 3, "the new item is created once");
    assert!(f.tasks.dismissals.lock().unwrap().is_empty());
    let mut a_again = item("Ship the new pricing page", "p2", "s0002", "internal");
    a_again["due"] = json!({"date": "2026-10-22", "phrase": "Thursday"});
    // Run three drops C: its task is withdrawn as superseded.
    second(
        &f,
        answer(vec![
            a_again,
            item(
                "Update the whole launch checklist",
                "p3",
                "s0003",
                "internal",
            ),
        ]),
    )
    .await;
    let dismissals = f.tasks.dismissals.lock().unwrap().clone();
    assert_eq!(dismissals.len(), 1);
    assert_eq!(dismissals[0].input.reason, CancelReason::Superseded);
    let c_row = row(&f, meeting, "Call the printer").await;
    assert_eq!(c_row.get::<String, _>("state"), "superseded");
    assert_eq!(
        Some(dismissals[0].key.clone()),
        c_row.get::<Option<String>, _>("task_ref")
    );
    assert!(c_row.get::<Option<String>, _>("c1_pending").is_none());
    assert_eq!(
        f.tasks.update_count(),
        1,
        "the accepted task was never updated"
    );
}

#[tokio::test]
async fn a_person_edited_suggestion_is_kept_and_marked_edited() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    f.tasks
        .update_errors
        .lock()
        .unwrap()
        .push_back(TasksError::SuggestionEdited);
    second(
        &f,
        answer(vec![
            item("Ship the new pricing page", "p2", "s0002", "internal"),
            item("Update the launch checklist", "p3", "s0003", "internal"),
        ]),
    )
    .await;
    let a = row(&f, meeting, "Ship the new").await;
    assert_eq!(a.get::<String, _>("state"), "suggested");
    assert!(!a.get::<Vec<String>, _>("edited_fields").is_empty());
    assert!(a.get::<Option<String>, _>("c1_pending").is_none());
    // The next run keeps it without calling Tasks again.
    let calls = f.tasks.update_count();
    second(
        &f,
        answer(vec![
            item("Ship it all", "p2", "s0002", "internal"),
            item("Update the launch checklist", "p3", "s0003", "internal"),
        ]),
    )
    .await;
    assert_eq!(f.tasks.update_count(), calls);
}

#[tokio::test]
async fn a_private_meeting_never_calls_the_route_and_its_tasks_are_restricted_without_an_excerpt() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    // The meeting turned private after its insights ran (its tasks are not sent yet).
    sqlx::query(
        "UPDATE meetings.action_item SET task_id = NULL, task_ref = NULL WHERE meeting_id = $1",
    )
    .bind(meeting)
    .execute(f.test.admin())
    .await
    .unwrap();
    // A participant who is not an account holder never becomes a hint: Ben stays, Cleo goes.
    sqlx::query("UPDATE meetings.action_item SET suggested_owner_user_id = $2 WHERE meeting_id = $1 AND text LIKE 'Update%'")
        .bind(meeting)
        .bind(user(4).as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
    )
    .bind(meeting)
    .execute(f.test.admin())
    .await
    .unwrap();
    let before = f.tasks.create_count();
    wrapt_meetings::suggest_tasks(&f.deps, meeting)
        .await
        .unwrap();
    let new = &f.tasks.created()[before..];
    assert_eq!(new.len(), 2);
    let participants: Vec<UserId> = vec![user(1), user(2), user(3)];
    for c in new {
        assert_eq!(c.visibility, Some(TaskVisibility::Restricted));
        let mut got = c.principals.clone();
        got.sort_unstable();
        let mut want: Vec<Uuid> = participants.iter().map(UserId::as_uuid).collect();
        want.sort_unstable();
        assert_eq!(got, want);
        let source = c.source.clone().unwrap();
        assert!(source.excerpt.is_none(), "no excerpt for a private meeting");
        assert_eq!(source.reference, "M-1");
    }
    let ben = new
        .iter()
        .find(|c| c.title == "Ship the pricing page")
        .unwrap();
    assert_eq!(ben.assignee_hint, Some(user(2)));
    let non_participant = new.iter().find(|c| c.title.starts_with("Update")).unwrap();
    assert_eq!(
        non_participant.assignee_hint, None,
        "user 4 is not in the meeting"
    );
    // The insights route was called for the first run only.
    assert_eq!(f.calls_of("meetings.insights").len(), 1);
}

#[tokio::test]
async fn derived_tasks_are_restricted_with_the_private_class_and_lose_their_excerpt() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    sqlx::query("UPDATE meetings.action_item SET state = 'accepted' WHERE meeting_id = $1 AND text LIKE 'Update%'")
        .bind(meeting)
        .execute(f.test.admin())
        .await
        .unwrap();
    // A dismissed item's task is not derived work any more.
    let n = wrapt_meetings::restrict_derived_tasks(&f.deps, meeting)
        .await
        .unwrap();
    assert_eq!(n, 2);
    let calls = f.tasks.visibility.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    for c in &calls {
        assert_eq!(c.input.visibility, TaskVisibility::Restricted);
        assert_eq!(c.input.data_class.as_deref(), Some("recordings.private"));
        let mut got = c.input.principals.clone();
        got.sort_unstable();
        assert_eq!(
            got,
            vec![user(1).as_uuid(), user(2).as_uuid(), user(3).as_uuid()]
        );
        assert_eq!(c.actor, "System");
    }
    assert_eq!(f.tasks.cleared.lock().unwrap().len(), 2);
    // Idempotent: a second call asks again and Tasks answers the same.
    assert_eq!(
        wrapt_meetings::restrict_derived_tasks(&f.deps, meeting)
            .await
            .unwrap(),
        2
    );
}

/// Review finding A1-3: a regeneration that omits a candidate whose task a person edited in Tasks
/// (Tasks refuses the withdrawal) keeps the item visible and protected, and a later run with the
/// candidate again neither duplicates the item nor the task.
#[tokio::test]
async fn a_tasks_edited_suggestion_survives_a_regeneration_that_omits_it() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    f.tasks
        .dismiss_errors
        .lock()
        .unwrap()
        .push_back(TasksError::SuggestionEdited);
    second(
        &f,
        answer(vec![item(
            "Update the launch checklist",
            "p3",
            "s0003",
            "internal",
        )]),
    )
    .await;
    let a = row(&f, meeting, "Ship the pricing").await;
    assert_ne!(
        a.get::<String, _>("state"),
        "superseded",
        "the edited item stays visible"
    );
    assert!(!a.get::<Vec<String>, _>("edited_fields").is_empty());
    assert!(a.get::<Option<String>, _>("c1_pending").is_none());

    second(
        &f,
        answer(vec![
            item("Ship the pricing page", "p2", "s0002", "internal"),
            item("Update the launch checklist", "p3", "s0003", "internal"),
        ]),
    )
    .await;
    let visible: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1 AND state <> 'superseded'",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(visible, 2, "one action item per candidate");
    assert_eq!(f.tasks.tasks(), 2, "no second task");
}

/// Review finding A1-9: the task of an internal action of a meeting matched to a company carries
/// the company (`custom.company`, only accepted on type `sales`), so the CRM links it. The CRM
/// consumer is not wired into this fixture; the `crm.linked_task` row is not asserted here.
#[tokio::test]
async fn an_action_task_of_a_company_meeting_carries_the_company() {
    let f = Fx::new().await;
    let meeting = f.process(&growth(), growth_insights()).await;
    sqlx::query(
        "INSERT INTO meetings.meeting_company \
         (meeting_id, company_ref, company_id, company_name, relationship, is_primary) \
         VALUES ($1, 'C-1', $2, 'Northwind Example', 'customer', true)",
    )
    .bind(meeting)
    .bind(Uuid::now_v7())
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE meetings.action_item SET task_id = NULL, task_ref = NULL WHERE meeting_id = $1",
    )
    .bind(meeting)
    .execute(f.test.admin())
    .await
    .unwrap();
    let before = f.tasks.create_count();
    wrapt_meetings::suggest_tasks(&f.deps, meeting)
        .await
        .unwrap();
    let new = &f.tasks.created()[before..];
    assert_eq!(new.len(), 2);
    for c in new {
        assert_eq!(c.type_key, "sales", "company is accepted on sales only");
        assert_eq!(c.custom.get("company"), Some(&json!("C-1")));
        assert_eq!(c.source.clone().unwrap().reference, "M-1");
    }
}
