//! Reprocessing against what the meeting already holds (CC2a G4.3, plan D13, ADR-0043 rules 2 to
//! 6): a person's work survives, untouched suggestions follow the new run, nothing is duplicated.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_meetings_api::events::{
    ACTION_ITEM_EXTRACTED, ACTION_ITEM_SUPERSEDED, DECISION_RECORDED,
};

use super::support::ai::{growth_insights, no_topics};
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

fn growth() -> NoteSpec {
    NoteSpec::growth("not_aaa", "evt-1")
}

/// Run one: the standard growth answer (decision D, items A and B).
async fn first(f: &Fx) -> Uuid {
    f.process(&growth(), growth_insights()).await
}

/// Run two over the same talk, re-timed, answering `output`.
async fn second(f: &Fx, output: Value) {
    f.script_run(output, no_topics());
    f.put_and_sync(&Fx::retimed(&growth())).await;
}

fn item(text: &str, who: &str, evidence: &str, side: &str) -> Value {
    json!({
        "text": text, "owner": {"participant": who, "basis": "self_commitment"},
        "due": null, "evidence": [evidence], "kind_hint": null, "refs": [], "owner_side": side
    })
}

fn answer(decisions: Vec<Value>, items: Vec<Value>) -> Value {
    let mut out = growth_insights();
    out["decisions"] = Value::Array(decisions);
    out["action_items"] = Value::Array(items);
    out
}

fn decision(text: &str, evidence: &str) -> Value {
    json!({"text": text, "evidence": [evidence], "refs": []})
}

async fn row(f: &Fx, meeting: Uuid, text_like: &str) -> sqlx::postgres::PgRow {
    sqlx::query("SELECT * FROM meetings.action_item WHERE meeting_id = $1 AND text LIKE $2")
        .bind(meeting)
        .bind(format!("{text_like}%"))
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn set(f: &Fx, meeting: Uuid, text_like: &str, assignment: &str) {
    let sql = format!(
        "UPDATE meetings.action_item SET {assignment} WHERE meeting_id = $1 AND text LIKE $2"
    );
    sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(meeting)
        .bind(format!("{text_like}%"))
        .execute(f.test.admin())
        .await
        .unwrap();
}

async fn second_run(f: &Fx, meeting: Uuid) -> Uuid {
    sqlx::query_scalar(
        "SELECT id FROM meetings.insight_run WHERE meeting_id = $1 AND pass = 'insights' \
         AND status = 'succeeded' ORDER BY started_at DESC, id DESC LIMIT 1",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_second_run_over_a_retimed_transcript_adds_and_supersedes_nothing() {
    let f = Fx::new().await;
    let meeting = first(&f).await;
    let before = f.actions(meeting).await;
    assert_eq!(f.outbox(ACTION_ITEM_EXTRACTED).await.len(), 2);
    second(&f, growth_insights()).await;
    assert_eq!(f.insights_state(meeting).await, "done");
    assert_eq!(f.actions(meeting).await, before, "same items, same states");
    assert_eq!(f.count("action_item").await, 2);
    assert_eq!(f.count("decision").await, 1);
    assert_eq!(
        f.outbox(ACTION_ITEM_EXTRACTED).await.len(),
        2,
        "no new suggestion"
    );
    assert!(f.outbox(ACTION_ITEM_SUPERSEDED).await.is_empty());
    assert_eq!(f.outbox(DECISION_RECORDED).await.len(), 1);
    // The timing follows the new transcript, and the run is recorded as a confirmation.
    let run2 = second_run(&f, meeting).await;
    let a = row(&f, meeting, "Ship the pricing page").await;
    assert_eq!(
        a.get::<Value, _>("evidence_spans"),
        json!([{"start_ms": 19_000, "end_ms": 24_000}])
    );
    assert!(a.get::<Vec<Uuid>, _>("confirmed_run_ids").contains(&run2));
    assert_ne!(a.get::<Option<Uuid>, _>("origin_run_id"), Some(run2));
    let chapters: i64 = f
        .scalar_i64(
            "SELECT count(*) FROM meetings.chapter WHERE meeting_id = $1",
            meeting,
        )
        .await;
    assert_eq!(chapters, 2, "chapters are replaced, not added");
    let c1: i64 = f.scalar_i64("SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1 AND c1_pending IS NOT NULL", meeting).await;
    assert_eq!(c1, 0, "nothing changed, so nothing is owed to Tasks");
}

#[tokio::test]
async fn rules_two_and_six_keep_accepted_dismissed_and_edited_items() {
    let f = Fx::new().await;
    let meeting = first(&f).await;
    // A is accepted with a task; B is edited by a person.
    set(
        &f,
        meeting,
        "Ship the pricing page",
        "state = 'accepted', task_id = gen_random_uuid(), task_ref = 'T-7'",
    )
    .await;
    set(
        &f,
        meeting,
        "Update the launch",
        "text = 'Update the launch checklist (Cleo)', edited_fields = ARRAY['text']",
    )
    .await;
    second(
        &f,
        answer(
            vec![decision("Ship the pricing page this week", "s0002")],
            vec![
                item(
                    "Ship the redesigned pricing page",
                    "p3",
                    "s0002",
                    "internal",
                ),
                item("Refresh the checklist", "p2", "s0003", "internal"),
            ],
        ),
    )
    .await;
    let run2 = second_run(&f, meeting).await;
    let a = row(&f, meeting, "Ship the").await;
    assert_eq!(
        a.get::<String, _>("text"),
        "Ship the pricing page",
        "an accepted item is never edited"
    );
    assert_eq!(a.get::<String, _>("state"), "accepted");
    assert_eq!(
        a.get::<Option<Uuid>, _>("suggested_owner_user_id"),
        Some(user(2).as_uuid())
    );
    assert!(
        a.get::<Option<String>, _>("c1_pending").is_none(),
        "no C1 call for an accepted task"
    );
    assert!(a.get::<Vec<Uuid>, _>("confirmed_run_ids").contains(&run2));
    let b = row(&f, meeting, "Update the launch").await;
    assert_eq!(
        b.get::<String, _>("text"),
        "Update the launch checklist (Cleo)"
    );
    assert_eq!(b.get::<Vec<String>, _>("edited_fields"), ["text"]);
    assert!(b.get::<Vec<Uuid>, _>("confirmed_run_ids").contains(&run2));
    assert!(b.get::<Option<String>, _>("c1_pending").is_none());
    assert_eq!(f.count("action_item").await, 2, "no duplicates");
    assert!(f.outbox(ACTION_ITEM_SUPERSEDED).await.is_empty());
}

#[tokio::test]
async fn a_dismissed_item_stays_dismissed_whether_or_not_the_new_run_finds_it() {
    let f = Fx::new().await;
    let meeting = first(&f).await;
    set(
        &f,
        meeting,
        "Ship the pricing page",
        "state = 'dismissed', dismiss_reason = 'duplicate'",
    )
    .await;
    set(&f, meeting, "Update the launch", "state = 'dismissed'").await;
    // The new run finds A again but not B.
    second(
        &f,
        answer(
            vec![decision("Ship the pricing page this week", "s0002")],
            vec![item("Ship the pricing page", "p2", "s0002", "internal")],
        ),
    )
    .await;
    assert_eq!(
        f.actions(meeting).await,
        [
            (
                "Ship the pricing page".into(),
                "dismissed".into(),
                "internal".into()
            ),
            (
                "Update the launch checklist".into(),
                "dismissed".into(),
                "internal".into()
            ),
        ]
    );
    assert!(f.outbox(ACTION_ITEM_SUPERSEDED).await.is_empty());
}

#[tokio::test]
async fn rule_three_an_untouched_suggestion_takes_the_new_text_owner_and_due_and_owes_tasks_an_update()
 {
    let f = Fx::new().await;
    let meeting = first(&f).await;
    set(
        &f,
        meeting,
        "Ship the pricing page",
        "task_id = gen_random_uuid(), task_ref = 'T-7'",
    )
    .await;
    let mut new = item(
        "Ship the redesigned pricing page",
        "p3",
        "s0002",
        "internal",
    );
    new["due"] = json!({"date": "2026-10-22", "phrase": "Thursday"});
    new["kind_hint"] = json!("marketing");
    second(
        &f,
        answer(
            vec![decision("Ship the pricing page this week", "s0002")],
            vec![
                new,
                item("Update the launch checklist", "p3", "s0003", "internal"),
            ],
        ),
    )
    .await;
    let a = row(&f, meeting, "Ship the").await;
    assert_eq!(
        a.get::<String, _>("text"),
        "Ship the redesigned pricing page"
    );
    assert_eq!(
        a.get::<Option<Uuid>, _>("suggested_owner_user_id"),
        Some(user(3).as_uuid())
    );
    assert_eq!(
        a.get::<Option<String>, _>("due_phrase").as_deref(),
        Some("Thursday")
    );
    assert_eq!(
        a.get::<Option<String>, _>("kind_hint").as_deref(),
        Some("marketing")
    );
    assert_eq!(a.get::<String, _>("state"), "suggested");
    // The suggestion step has told Tasks (G4.6): the flag is spent and one update went out.
    assert!(a.get::<Option<String>, _>("c1_pending").is_none());
    {
        let updates = f.tasks.updates.lock().unwrap();
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].key, "T-7");
        assert_eq!(
            updates[0].input.title.as_deref(),
            Some("Ship the redesigned pricing page")
        );
    }
    assert_eq!(
        a.get::<Option<String>, _>("task_ref").as_deref(),
        Some("T-7")
    );
    assert_eq!(f.count("action_item").await, 2);
    // B had no task: updating it owes nothing; its text did not change.
    let b = row(&f, meeting, "Update the launch").await;
    assert!(b.get::<Option<String>, _>("c1_pending").is_none());
}

#[tokio::test]
async fn rule_four_an_unmatched_suggestion_is_superseded_and_a_task_is_owed_a_dismissal() {
    let f = Fx::new().await;
    let meeting = first(&f).await;
    set(
        &f,
        meeting,
        "Update the launch",
        "task_id = gen_random_uuid(), task_ref = 'T-8'",
    )
    .await;
    // The new run no longer has B (nor anything near it); A stays.
    second(
        &f,
        answer(
            vec![decision("Ship the pricing page this week", "s0002")],
            vec![item("Ship the pricing page", "p2", "s0002", "internal")],
        ),
    )
    .await;
    let b = row(&f, meeting, "Update the launch").await;
    assert_eq!(b.get::<String, _>("state"), "superseded");
    // The suggestion step has withdrawn the task (G4.6) and spent the flag.
    assert!(b.get::<Option<String>, _>("c1_pending").is_none());
    {
        let dismissals = f.tasks.dismissals.lock().unwrap();
        assert_eq!(dismissals.len(), 1);
        assert_eq!(dismissals[0].key, "T-8");
    }
    let a = row(&f, meeting, "Ship the pricing page").await;
    assert_eq!(a.get::<String, _>("state"), "suggested");
    let events = f.outbox(ACTION_ITEM_SUPERSEDED).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["task_ref"], "T-8");
    assert_eq!(events[0]["action_item_id"], json!(b.get::<Uuid, _>("id")));
    // An accepted item that the new run does not find is never superseded (rule 6).
    set(&f, meeting, "Ship the pricing page", "state = 'accepted'").await;
    let mut third = Fx::retimed(&growth());
    third.updated = "2026-10-20T12:30:00Z";
    third.lines[1].at = "2026-10-20T10:00:23Z";
    f.script_run(
        answer(
            vec![decision("Ship the pricing page this week", "s0002")],
            vec![],
        ),
        no_topics(),
    );
    f.put_and_sync(&third).await;
    assert_eq!(
        row(&f, meeting, "Ship the pricing page")
            .await
            .get::<String, _>("state"),
        "accepted"
    );
}

#[tokio::test]
async fn rule_five_new_candidates_are_inserted_internal_as_suggested_external_as_external() {
    let f = Fx::new().await;
    let meeting = first(&f).await;
    second(
        &f,
        answer(
            vec![decision("Ship the pricing page this week", "s0002")],
            vec![
                item("Ship the pricing page", "p2", "s0002", "internal"),
                item("Update the launch checklist", "p3", "s0003", "internal"),
                item("Book the demo room", "p1", "s0004", "internal"),
                item("Send the signed contract", "p1", "s0004", "external"),
                json!({"text": "Share the quarterly numbers", "owner": null, "due": null,
                       "evidence": ["s0004"], "kind_hint": null, "refs": [], "owner_side": "unknown"}),
            ],
        ),
    )
    .await;
    let actions = f.actions(meeting).await;
    assert_eq!(actions.len(), 5);
    let state_of = |t: &str| actions.iter().find(|a| a.0 == t).unwrap().1.clone();
    assert_eq!(state_of("Book the demo room"), "suggested");
    assert_eq!(state_of("Send the signed contract"), "external");
    assert_eq!(state_of("Share the quarterly numbers"), "external");
    let events = f.outbox(ACTION_ITEM_EXTRACTED).await;
    assert_eq!(events.len(), 5, "two from the first run, three new");
    // An external item is a customer's commitment, shown as "they will", never sent as our task.
    let contract = row(&f, meeting, "Send the signed").await;
    assert_eq!(contract.get::<String, _>("owner_side"), "external");
}

#[tokio::test]
async fn an_item_owned_by_an_external_participant_is_external_and_has_no_owner_of_ours() {
    let f = Fx::new().await;
    let mut spec = growth();
    spec.attendees.push(super::support::notes::PAT);
    spec.event
        .as_mut()
        .unwrap()
        .invitees
        .push("pat@northwind.example");
    let mut out = growth_insights();
    out["action_items"][1] = item("Send the signed contract", "p4", "s0003", "internal");
    let meeting = f.process(&spec, out).await;
    let contract = row(&f, meeting, "Send the signed").await;
    assert_eq!(contract.get::<String, _>("owner_side"), "external");
    assert_eq!(contract.get::<String, _>("state"), "external");
    assert!(
        contract
            .get::<Option<Uuid>, _>("suggested_owner_user_id")
            .is_none()
    );
}

#[tokio::test]
async fn a_suggestion_that_turns_external_owes_tasks_a_dismissal_when_it_has_a_task() {
    let f = Fx::new().await;
    let meeting = first(&f).await;
    set(
        &f,
        meeting,
        "Update the launch",
        "task_id = gen_random_uuid(), task_ref = 'T-9'",
    )
    .await;
    second(
        &f,
        answer(
            vec![decision("Ship the pricing page this week", "s0002")],
            vec![
                item("Ship the pricing page", "p2", "s0002", "internal"),
                item("Update the launch checklist", "p3", "s0003", "external"),
            ],
        ),
    )
    .await;
    let b = row(&f, meeting, "Update the launch").await;
    assert_eq!(b.get::<String, _>("state"), "external");
    assert!(b.get::<Option<String>, _>("c1_pending").is_none());
    {
        let dismissals = f.tasks.dismissals.lock().unwrap();
        assert_eq!(dismissals.len(), 1);
        assert_eq!(dismissals[0].key, "T-9");
    }
}

#[tokio::test]
async fn decisions_follow_the_same_matching_without_tasks() {
    let f = Fx::new().await;
    let mut out = growth_insights();
    out["decisions"] = json!([
        decision("Ship the pricing page this week", "s0002"),
        decision("Keep the launch checklist short", "s0003"),
        decision("Skip the webinar", "s0004"),
    ]);
    let meeting = f.process(&growth(), out).await;
    // A person edited the first and dismissed the third.
    sqlx::query("UPDATE meetings.decision SET text = 'Ship the pricing page by Friday', edited = true WHERE text LIKE 'Ship the%'")
        .execute(f.test.admin())
        .await
        .unwrap();
    sqlx::query("UPDATE meetings.decision SET state = 'dismissed' WHERE text LIKE 'Skip%'")
        .execute(f.test.admin())
        .await
        .unwrap();
    second(
        &f,
        answer(
            vec![
                decision("Launch the pricing page", "s0002"),
                decision("Agree a new launch date", "s0001"),
            ],
            vec![],
        ),
    )
    .await;
    let decisions = f.decisions(meeting).await;
    let find = |t: &str| decisions.iter().find(|d| d.0 == t).map(|d| d.1.clone());
    assert_eq!(
        find("Ship the pricing page by Friday").as_deref(),
        Some("active"),
        "edited: kept as written"
    );
    assert!(
        find("Launch the pricing page").is_none(),
        "the matched edited decision keeps its own text"
    );
    assert_eq!(
        find("Keep the launch checklist short").as_deref(),
        Some("superseded")
    );
    assert_eq!(
        find("Skip the webinar").as_deref(),
        Some("dismissed"),
        "dismissed: kept"
    );
    assert_eq!(
        find("Agree a new launch date").as_deref(),
        Some("active"),
        "new"
    );
    assert_eq!(f.outbox(DECISION_RECORDED).await.len(), 4);
}

#[tokio::test]
async fn a_human_edited_summary_is_never_touched() {
    let f = Fx::new().await;
    let meeting = first(&f).await;
    sqlx::query(
        "UPDATE meetings.capture SET summary_edited_md = 'Hand-written notes', \
         summary_edited_by = $2, summary_edited_at = now() WHERE meeting_id = $1",
    )
    .bind(meeting)
    .bind(user(1).as_uuid())
    .execute(f.test.admin())
    .await
    .unwrap();
    let before: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT summary_md, summary_edited_md FROM meetings.capture WHERE meeting_id = $1",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    second(&f, growth_insights()).await;
    let after: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT summary_md, summary_edited_md FROM meetings.capture WHERE meeting_id = $1",
    )
    .bind(meeting)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(after.1.as_deref(), Some("Hand-written notes"));
    assert_eq!(
        before.0, after.0,
        "Granola's summary text is the importer's alone"
    );
}

#[tokio::test]
async fn a_replayed_step_persists_once() {
    // The run's output is applied once: a second persist of the same run changes nothing.
    let f = Fx::new().await;
    let meeting = first(&f).await;
    let run: Uuid = second_run(&f, meeting).await;
    let was: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.insight_run WHERE id = $1 AND applied_at IS NOT NULL",
    )
    .bind(run)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(was, 1, "the run is marked applied by its persist");
    assert_eq!(f.count("action_item").await, 2);
    assert_eq!(f.count("decision").await, 1);
    assert_eq!(f.count("chapter").await, 2);
}
