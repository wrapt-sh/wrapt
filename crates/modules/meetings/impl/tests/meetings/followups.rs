//! Follow-ups of a series (CC3 G5, plan D12; MTG-FR-36): Pass A is given the previous
//! occurrence's open action items when its audience covers the current meeting's, its
//! `carried_over` answer is validated and stored, and the meeting shows the previous items with
//! the AI's status and the task's status.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::{DataClass, Role};
use wrapt_meetings_api::{ActionTaskStatus, FollowUpStatus};

use super::support::ai::growth_insights;
use super::support::google::Cal;
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const TEAM: [(&str, &str); 3] = [
    ("ada@wrapt.example", "accepted"),
    ("ben@wrapt.example", "accepted"),
    ("cleo@wrapt.example", "accepted"),
];

fn occurrence(n: u32, day: u32) -> Cal {
    let start = format!("2026-10-{day:02}T10:00:00Z");
    let end = format!("2026-10-{day:02}T10:30:00Z");
    Cal::new(&format!("evt-m_{n}"), &start, &end)
        .ical("uid-m")
        .instance_of("evt-m", &start)
        .titled("Weekly growth")
        .with_attendees(TEAM.to_vec())
}

/// The weekly series with the 19 and the 20 October occurrences.
async fn weekly(f: &Fx) {
    f.google.set_instances(
        "evt-m",
        vec![occurrence(1, 19).event(), occurrence(2, 20).event()],
    );
    f.cal(
        &Cal::new("evt-m", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z")
            .ical("uid-m")
            .master()
            .titled("Weekly growth"),
    )
    .await;
    f.drain_jobs().await;
}

fn item(text: &str, who: &str, evidence: &str) -> Value {
    json!({
        "text": text, "owner": {"participant": who, "basis": "self_commitment"},
        "due": null, "evidence": [evidence], "kind_hint": null, "refs": [], "owner_side": "internal"
    })
}

/// The 19 October answer: two items for Ben and Cleo.
fn previous_answer() -> Value {
    json!({
        "language": "en",
        "chapters": [{"start_segment": "s0001", "title": "Weekly review"}],
        "decisions": [],
        "action_items": [
            item("Draft the pricing copy", "p2", "s0002"),
            item("Review the launch plan", "p3", "s0002")
        ],
        "mentions": [],
        "salient_terms": []
    })
}

fn previous_note() -> NoteSpec {
    NoteSpec::earlier("not_prev", "evt-m_1")
}

fn current_note() -> NoteSpec {
    NoteSpec::growth("not_cur", "evt-m_2")
}

async fn item_id(f: &Fx, text: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM meetings.action_item WHERE text = $1")
        .bind(text)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn current_with(carried: Value) -> Value {
    let mut out = growth_insights();
    out["carried_over"] = carried;
    out
}

async fn followups(f: &Fx, meeting: Uuid) -> Vec<(Uuid, String, Value, String)> {
    sqlx::query(
        "SELECT previous_action_item_id, status, evidence_spans, prompt_version \
         FROM meetings.action_item_followup WHERE meeting_id = $1 ORDER BY status",
    )
    .bind(meeting)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| {
        (
            r.get("previous_action_item_id"),
            r.get("status"),
            r.get("evidence_spans"),
            r.get("prompt_version"),
        )
    })
    .collect()
}

#[tokio::test]
async fn pass_a_context_includes_previous_open_items_when_audience_covered() {
    let f = Fx::new().await;
    weekly(&f).await;
    f.process(&previous_note(), previous_answer()).await;
    let a = item_id(&f, "Draft the pricing copy").await;
    f.process(&current_note(), growth_insights()).await;

    let calls = f.calls_of("meetings.insights");
    assert_eq!(calls.len(), 2);
    let first = calls[0]["previous_items"].as_str().unwrap();
    assert!(!first.contains("Draft the pricing copy"), "{first}");
    let context = calls[1]["previous_items"].as_str().unwrap();
    assert!(context.contains("Draft the pricing copy"), "{context}");
    assert!(context.contains("Review the launch plan"));
    assert!(
        context.contains(&a.to_string()),
        "the id the model answers with"
    );

    // An item whose task is finished is not open any more.
    let g = Fx::new().await;
    weekly(&g).await;
    g.process(&previous_note(), previous_answer()).await;
    sqlx::query("UPDATE meetings.action_item SET task_status = 'done' WHERE text LIKE 'Draft%'")
        .execute(g.test.admin())
        .await
        .unwrap();
    g.process(&current_note(), growth_insights()).await;
    let context = g.calls_of("meetings.insights")[1]["previous_items"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!context.contains("Draft the pricing copy"), "{context}");
    assert!(context.contains("Review the launch plan"));

    // A previous meeting whose audience does not cover this one adds nothing.
    let h = Fx::new().await;
    weekly(&h).await;
    h.process(&previous_note(), previous_answer()).await;
    sqlx::query(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true \
         WHERE source_event_id = 'evt-m_1'",
    )
    .execute(h.test.admin())
    .await
    .unwrap();
    h.process(&current_note(), growth_insights()).await;
    let context = h.calls_of("meetings.insights")[1]["previous_items"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!context.contains("Draft the pricing copy"), "{context}");
}

#[tokio::test]
async fn carried_over_validated_and_persisted() {
    let f = Fx::new().await;
    weekly(&f).await;
    f.process(&previous_note(), previous_answer()).await;
    let a = item_id(&f, "Draft the pricing copy").await;
    let b = item_id(&f, "Review the launch plan").await;
    let stranger = Uuid::now_v7();
    let meeting = f
        .process(
            &current_note(),
            current_with(json!([
                {"previous_action_item_id": a, "status": "done", "evidence": ["s0002"]},
                {"previous_action_item_id": b, "status": "still_open", "evidence": []},
                {"previous_action_item_id": stranger, "status": "done", "evidence": ["s0002"]}
            ])),
        )
        .await;
    assert_eq!(f.insights_state(meeting).await, "done");
    let rows = followups(&f, meeting).await;
    assert_eq!(
        rows.len(),
        2,
        "the id Pass A was not given is dropped: {rows:?}"
    );
    let done = rows.iter().find(|r| r.1 == "done").unwrap();
    assert_eq!(done.0, a);
    assert_eq!(
        done.2.as_array().unwrap().len(),
        1,
        "evidence is stored as time spans"
    );
    assert!(done.2[0]["start_ms"].is_i64());
    assert_eq!(done.3, "meetings.insights@2");
    let open = rows.iter().find(|r| r.1 == "still_open").unwrap();
    assert_eq!((open.0, open.2.as_array().unwrap().len()), (b, 0));

    // A second answer for the same meeting replaces the first.
    f.ai.push_call(super::support::ai::ok(current_with(json!([
        {"previous_action_item_id": a, "status": "dropped", "evidence": ["s0003"]}
    ]))));
    f.ai.push_call(super::support::ai::ok(super::support::ai::no_topics()));
    let key = format!("M-{}", number_of(&f, meeting).await);
    f.svc
        .regenerate(&f.session(1, Role::Member), &key, None)
        .await
        .unwrap();
    f.drain_jobs().await;
    let rows = followups(&f, meeting).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!((rows[0].0, rows[0].1.as_str()), (a, "dropped"));

    // A status the schema does not know, or evidence the transcript lacks, fails validation.
    let g = Fx::new().await;
    weekly(&g).await;
    g.process(&previous_note(), previous_answer()).await;
    let a = item_id(&g, "Draft the pricing copy").await;
    let bad = json!([{"previous_action_item_id": a, "status": "done", "evidence": ["s0099"]}]);
    g.ai.push_call(super::support::ai::ok(current_with(bad.clone())));
    g.ai.push_call(super::support::ai::ok(current_with(bad)));
    g.put_and_sync(&current_note()).await;
    let m = g.meeting_of_note("not_cur").await;
    assert_eq!(g.insights_state(m).await, "failed");
    assert!(followups(&g, m).await.is_empty());
}

#[tokio::test]
async fn follow_ups_listed_with_ai_status_and_task_status() {
    let f = Fx::new().await;
    weekly(&f).await;
    f.process(&previous_note(), previous_answer()).await;
    let a = item_id(&f, "Draft the pricing copy").await;
    let b = item_id(&f, "Review the launch plan").await;
    let meeting = f
        .process(
            &current_note(),
            current_with(json!([
                {"previous_action_item_id": a, "status": "done", "evidence": ["s0002"]}
            ])),
        )
        .await;
    let cx = f.session(1, Role::Member);
    let key = format!("M-{}", number_of(&f, meeting).await);
    let detail = f.svc.get(&cx, &key).await.unwrap();
    assert_eq!(detail.follow_ups.len(), 2);
    let first = &detail.follow_ups[0];
    assert_eq!(first.action_item_id.as_uuid(), a);
    assert_eq!(first.text, "Draft the pricing copy");
    assert_eq!(first.owner.as_ref().unwrap().name, "Ben Example");
    assert_eq!(first.ai_status, Some(FollowUpStatus::Done));
    assert!(first.task_ref.is_some());
    assert_eq!(first.task_status, Some(ActionTaskStatus::Open));
    let previous = f.meeting_for_event("evt-m_1").await.unwrap();
    let previous_key = format!("M-{}", number_of(&f, previous).await);
    assert_eq!(first.meeting, previous_key);
    let second = &detail.follow_ups[1];
    assert_eq!(second.action_item_id.as_uuid(), b);
    assert_eq!(second.ai_status, None, "the AI said nothing about it");
    assert_eq!(second.owner.as_ref().unwrap().name, "Cleo Example");

    // A finished task leaves the list; the previous meeting itself has no follow-ups.
    sqlx::query("UPDATE meetings.action_item SET task_status = 'done' WHERE id = $1")
        .bind(b)
        .execute(f.test.admin())
        .await
        .unwrap();
    let detail = f.svc.get(&cx, &key).await.unwrap();
    assert_eq!(detail.follow_ups.len(), 1);
    assert!(
        f.svc
            .get(&cx, &previous_key)
            .await
            .unwrap()
            .follow_ups
            .is_empty()
    );

    // Someone who cannot read the previous meeting sees none of its items.
    sqlx::query(
        "UPDATE meetings.meeting SET visibility = 'restricted', acl_principals = $1 \
         WHERE source_event_id = 'evt-m_1'",
    )
    .bind(vec![user(1).as_uuid()])
    .execute(f.test.admin())
    .await
    .unwrap();
    let ben = f.svc.get(&f.session(2, Role::Member), &key).await.unwrap();
    assert!(ben.follow_ups.is_empty());
    assert_eq!(f.svc.get(&cx, &key).await.unwrap().follow_ups.len(), 1);
}

#[tokio::test]
async fn private_meeting_follow_ups_without_ai_status() {
    let f = Fx::new().await;
    weekly(&f).await;
    f.process(&previous_note(), previous_answer()).await;
    // A private meeting runs no insights, so the AI has no status for the items.
    let private = NoteSpec::growth("not_cur", "evt-m_2").titled("Weekly growth [no-record]");
    let meeting = f.process(&private, growth_insights()).await;
    let key = format!("M-{}", number_of(&f, meeting).await);
    let cx = f.session_with(1, Role::Member, &[DataClass::RecordingsPrivate]);
    let detail = f.svc.get(&cx, &key).await.unwrap();
    assert!(detail.row.private);
    assert_eq!(detail.follow_ups.len(), 2);
    assert!(detail.follow_ups.iter().all(|u| u.ai_status.is_none()));
    assert!(followups(&f, meeting).await.is_empty());
}

async fn number_of(f: &Fx, meeting: Uuid) -> i64 {
    f.meeting(meeting).await.get("number")
}
