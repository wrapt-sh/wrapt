//! "Don't import" and objection (CC2a G5.3, plan D12): who may skip when, the purge of everything
//! a recording exposes, the withdrawal of derived tasks, and that later syncs bring nothing back.

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_meetings_api::dto::{
    ActionItemsQuery, ListMeetings, PatchDecision, SkipRequest, TranscriptQuery,
};
use wrapt_meetings_api::{DecisionReason, MeetingsError, RecordDecision, SkipReason};
use wrapt_tasks_api::CancelReason;

use super::support::ai::{growth_insights, no_topics};
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;
const CLEO: u128 = 3;
const DEV: u128 = 4;

fn growth() -> NoteSpec {
    NoteSpec::growth("not_aaa", "evt-1")
}

fn skip(reason: SkipReason) -> SkipRequest {
    SkipRequest {
        reason,
        objector_participant_id: None,
    }
}

/// The words of the fixture's content, which must not survive a purge.
const PURGED_WORDS: [&str; 6] = [
    "pricing",
    "checklist",
    "welcome",
    "sounds good",
    "agreed",
    "friday",
];

fn assert_no_purged_text(what: &str, value: &impl serde::Serialize) {
    let text = serde_json::to_string(value).unwrap().to_lowercase();
    for word in PURGED_WORDS {
        assert!(!text.contains(word), "{what} still holds {word:?}: {text}");
    }
}

/// A calendar meeting of event `evt-1` with Ada (owner), Ben and Cleo on the invitation, whose
/// note has not been imported yet.
async fn awaiting() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = f
        .calendar_meeting_for(
            "Fictional growth sync",
            "2026-10-20T10:00:00Z",
            Some("evt-1"),
        )
        .await;
    for (name, email, n) in [
        ("Ben Example", "ben@wrapt.example", BEN),
        ("Cleo Example", "cleo@wrapt.example", CLEO),
    ] {
        f.add_participant(id, name, email, Some(n), true).await;
    }
    f.add_participant(id, "Ada Example", "ada@wrapt.example", Some(ADA), true)
        .await;
    // The invitation is complete: the calendar meeting is shared with those three people.
    let people = vec![
        user(ADA).as_uuid(),
        user(BEN).as_uuid(),
        user(CLEO).as_uuid(),
    ];
    for sql in [
        "UPDATE meetings.meeting SET acl_principals = $2 WHERE id = $1",
        "UPDATE graph.entity SET acl_principals = $2 WHERE id = $1",
    ] {
        sqlx::query(sql)
            .bind(id)
            .bind(&people)
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    (f, id)
}

#[tokio::test]
async fn a_participant_skips_before_the_import_and_later_notes_are_not_imported() {
    let (f, id) = awaiting().await;
    // A person outside the invitation cannot even see the meeting.
    assert_eq!(
        f.svc
            .skip(
                &f.session(DEV, Role::Member),
                "M-1",
                skip(SkipReason::ManualSkip),
                None
            )
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );

    let detail = f
        .svc
        .skip(
            &f.session(BEN, Role::Member),
            "M-1",
            skip(SkipReason::ManualSkip),
            None,
        )
        .await
        .unwrap();
    assert_eq!(detail.row.import.decision, RecordDecision::Skip);
    assert_eq!(detail.row.import.reason, Some(DecisionReason::ManualSkip));
    let row = f.meeting(id).await;
    assert_eq!(row.get::<String, _>("record_decision"), "skip");
    assert_eq!(
        row.get::<Option<Uuid>, _>("decision_by"),
        Some(user(BEN).as_uuid())
    );

    // The note arrives afterwards: its capture is recorded as skipped and nothing is imported.
    f.put_and_sync(&growth()).await;
    assert_eq!(f.count("transcript").await, 0);
    assert_eq!(f.count("transcript_segment").await, 0);
    let capture: (String, Option<String>) = sqlx::query_as(
        "SELECT status, summary_md FROM meetings.capture WHERE provider_ref = 'not_aaa'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(capture, ("skipped".to_owned(), None));
    assert_eq!(f.tasks.create_count(), 0);
    assert_eq!(f.ai.calls().len(), 0, "no model call");
    assert_eq!(
        f.meeting(id).await.get::<String, _>("record_decision"),
        "skip",
        "the person's decision wins over the rules"
    );

    // One `recording_skipped`, for the skip itself; no objection event.
    let skipped = f.outbox("meetings.meeting.recording_skipped").await;
    assert_eq!(skipped[0]["reason"], "manual_skip");
    assert!(f.outbox("meetings.consent.objected").await.is_empty());
}

#[tokio::test]
async fn an_objection_before_the_import_emits_the_consent_event() {
    let (f, _) = awaiting().await;
    f.svc
        .skip(
            &f.session(CLEO, Role::Member),
            "M-1",
            skip(SkipReason::Objection),
            None,
        )
        .await
        .unwrap();
    let objected = f.outbox("meetings.consent.objected").await;
    assert_eq!(objected.len(), 1);
    assert_eq!(objected[0]["objected_by"], user(CLEO).as_uuid().to_string());
    assert_eq!(objected[0]["purged"], false);
    assert_eq!(
        f.outbox("meetings.meeting.recording_skipped").await[0]["reason"],
        "objection"
    );
}

async fn imported() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = f.process(&growth(), growth_insights()).await;
    (f, id)
}

#[tokio::test]
async fn after_the_import_only_the_meeting_owner_skips() {
    let (f, _) = imported().await;
    for who in [BEN, DEV] {
        assert_eq!(
            f.svc
                .skip(
                    &f.session(who, Role::Member),
                    "M-1",
                    skip(SkipReason::Objection),
                    None
                )
                .await
                .unwrap_err(),
            MeetingsError::Forbidden,
            "user {who}"
        );
    }
    assert_eq!(f.count("transcript_segment").await, 4, "nothing was purged");
    assert_eq!(
        f.svc
            .skip(
                &f.agent(ADA, &["meetings:read"], &[]),
                "M-1",
                skip(SkipReason::ManualSkip),
                None
            )
            .await
            .unwrap_err(),
        MeetingsError::Forbidden
    );
}

#[tokio::test]
async fn skipping_after_the_import_purges_exactly_the_content_and_withdraws_the_tasks() {
    let (f, id) = imported().await;
    let ben = f.session(BEN, Role::Member);
    // Material for every kind of content the purge must reach.
    let detail = f.svc.get(&ben, "M-1").await.unwrap();
    let decision = detail.decisions[0].id;
    f.svc
        .dismiss_decision(
            &ben,
            "M-1",
            decision,
            Some("a reason in words".into()),
            None,
        )
        .await
        .unwrap();
    f.svc
        .edit_summary(
            &ben,
            "M-1",
            wrapt_meetings_api::dto::PatchSummary {
                markdown: "Edited: the pricing page ships Friday.".into(),
            },
            None,
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO meetings.meeting_topic (meeting_id, topic_id) \
         SELECT $1, id FROM meetings.topic WHERE slug = 'pricing'",
    )
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO meetings.mention (meeting_id, entity_id, ref, evidence_spans, linked) \
         VALUES ($1, $2, 'T-1', '[{\"start_ms\": 0, \"end_ms\": 1000}]', false)",
    )
    .bind(id)
    .bind(Uuid::now_v7())
    .execute(f.test.admin())
    .await
    .unwrap();
    // One suggestion was accepted in Tasks; the other is still a suggestion.
    let accepted_task: String = sqlx::query_scalar(
        "UPDATE meetings.action_item SET state = 'accepted' \
         WHERE text = 'Ship the pricing page' RETURNING task_ref",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    let suggested_task: String = sqlx::query_scalar(
        "SELECT task_ref FROM meetings.action_item WHERE text = 'Update the launch checklist'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    let items_before: Vec<(Uuid, Option<String>)> = sqlx::query_as(
        "SELECT id, task_ref FROM meetings.action_item WHERE meeting_id = $1 ORDER BY id",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap();

    let owner = f.session(ADA, Role::Member);
    let after = f
        .svc
        .skip(&owner, "M-1", skip(SkipReason::Objection), None)
        .await
        .unwrap();
    assert_eq!(after.row.import.decision, RecordDecision::Skip);
    assert_eq!(after.row.import.reason, Some(DecisionReason::Objection));

    // The store: the D12 list is gone, the ids, task refs and states stay.
    for (table, sql) in [
        (
            "transcript_segment",
            "SELECT count(*) FROM meetings.transcript_segment",
        ),
        (
            "transcript_speaker",
            "SELECT count(*) FROM meetings.transcript_speaker",
        ),
        ("chapter", "SELECT count(*) FROM meetings.chapter"),
        ("decision", "SELECT count(*) FROM meetings.decision"),
        (
            "meeting_topic",
            "SELECT count(*) FROM meetings.meeting_topic",
        ),
        ("mention", "SELECT count(*) FROM meetings.mention"),
    ] {
        let n: i64 = sqlx::query_scalar(sql)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
        assert_eq!(n, 0, "{table}");
    }
    let capture = sqlx::query(
        "SELECT status, summary_md, summary_edited_md, summary_edited_by, web_url \
         FROM meetings.capture WHERE meeting_id = $1",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(capture.get::<String, _>("status"), "skipped");
    assert!(capture.get::<Option<String>, _>("summary_md").is_none());
    assert!(
        capture
            .get::<Option<String>, _>("summary_edited_md")
            .is_none()
    );
    assert!(
        capture
            .get::<Option<Uuid>, _>("summary_edited_by")
            .is_none()
    );
    assert!(capture.get::<Option<String>, _>("web_url").is_none());
    let items = sqlx::query(
        "SELECT id, task_ref, state, text, due_phrase, evidence_spans, dismiss_reason \
         FROM meetings.action_item WHERE meeting_id = $1 ORDER BY id",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(items.len(), 2);
    for (row, (before_id, before_ref)) in items.iter().zip(&items_before) {
        assert_eq!(row.get::<Uuid, _>("id"), *before_id, "ids stay");
        assert_eq!(
            row.get::<Option<String>, _>("task_ref"),
            *before_ref,
            "task refs stay"
        );
        assert_eq!(row.get::<String, _>("text"), "");
        assert!(row.get::<Option<String>, _>("due_phrase").is_none());
        assert_eq!(row.get::<Value, _>("evidence_spans"), serde_json::json!([]));
    }
    let states: Vec<String> = items.iter().map(|r| r.get("state")).collect();
    assert!(
        states.contains(&"accepted".to_owned()),
        "an accepted item keeps its state"
    );
    assert!(
        states.contains(&"superseded".to_owned()),
        "a suggestion is withdrawn"
    );
    let feedback = sqlx::query("SELECT reason, note FROM meetings.feedback WHERE meeting_id = $1")
        .bind(id)
        .fetch_all(f.test.admin())
        .await
        .unwrap();
    assert!(!feedback.is_empty());
    assert!(feedback.iter().all(|r| {
        r.get::<Option<String>, _>("reason").is_none()
            && r.get::<Option<String>, _>("note").is_none()
    }));
    let runs =
        sqlx::query("SELECT output, error_code FROM meetings.insight_run WHERE meeting_id = $1")
            .bind(id)
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert!(
        runs.iter()
            .all(|r| r.get::<Option<Value>, _>("output").is_none())
    );

    // Tasks: the suggested task is withdrawn as superseded, the accepted one loses its excerpt.
    let dismissals = f.tasks.dismissals.lock().unwrap().clone();
    assert_eq!(dismissals.len(), 1);
    assert_eq!(dismissals[0].key, suggested_task);
    assert_eq!(dismissals[0].input.reason, CancelReason::Superseded);
    assert_eq!(f.tasks.cleared.lock().unwrap().as_slice(), [accepted_task]);
    let pending: i64 = f
        .scalar_i64(
            "SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1 AND c1_pending IS NOT NULL",
            id,
        )
        .await;
    assert_eq!(pending, 0, "Tasks answered, nothing is owed");

    // The ACL is the no-content one; the events carry no text.
    let (visibility, principals, class) = f.graph_acl(id).await;
    assert_eq!((visibility.as_str(), class), ("restricted", None));
    assert_eq!(principals.len(), 3);
    let skipped = f.outbox("meetings.meeting.recording_skipped").await;
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0]["reason"], "objection");
    let objected = f.outbox("meetings.consent.objected").await;
    assert_eq!(objected.len(), 1);
    assert_eq!(objected[0]["purged"], true);
    assert_eq!(objected[0]["objected_by"], user(ADA).as_uuid().to_string());
    assert_no_purged_text("the events", &(skipped, objected));
}

#[tokio::test]
async fn after_a_purge_every_read_returns_none_of_the_purged_text() {
    let (f, _) = imported().await;
    f.svc
        .skip(
            &f.session(ADA, Role::Member),
            "M-1",
            skip(SkipReason::ManualSkip),
            None,
        )
        .await
        .unwrap();
    for (who, cx) in [
        ("owner", f.session(ADA, Role::Member)),
        ("participant", f.session(BEN, Role::Member)),
    ] {
        let detail = f.svc.get(&cx, "M-1").await.unwrap();
        assert!(detail.summary.is_none(), "{who}");
        assert!(
            detail.chapters.is_empty() && detail.decisions.is_empty(),
            "{who}"
        );
        assert!(
            detail.action_items.is_empty() && detail.topics.is_empty(),
            "{who}"
        );
        assert!(
            detail
                .captures
                .iter()
                .all(|c| c.status.as_str() == "skipped"),
            "{who}"
        );
        assert_no_purged_text("the meeting", &detail);
        assert_eq!(
            f.svc
                .transcript(&cx, "M-1", TranscriptQuery::default())
                .await
                .unwrap_err(),
            MeetingsError::NotFound,
            "{who}"
        );
        let items = f
            .svc
            .action_items(&cx, ActionItemsQuery::default())
            .await
            .unwrap();
        assert!(items.items.is_empty(), "{who}");
        let listed = f.svc.list(&cx, ListMeetings::default()).await.unwrap();
        assert_eq!(listed.items.len(), 1);
        assert_eq!(
            listed.items[0].title, "Fictional growth sync",
            "the title is the tombstone"
        );
        assert_eq!(listed.items[0].import.decision, RecordDecision::Skip);
        assert_no_purged_text("the list", &listed);
    }
    // Not a participant: the meeting is no longer shared with the workspace.
    let dev = f.session(DEV, Role::Member);
    assert_eq!(
        f.svc.get(&dev, "M-1").await.unwrap_err(),
        MeetingsError::NotFound
    );
    assert!(
        f.svc
            .list(&dev, ListMeetings::default())
            .await
            .unwrap()
            .items
            .is_empty()
    );

    // Editing what is gone is refused.
    let decision = wrapt_meetings_api::DecisionId::new();
    assert_eq!(
        f.svc
            .edit_decision(
                &f.session(ADA, Role::Member),
                "M-1",
                decision,
                PatchDecision { text: "x".into() },
                None
            )
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
}

#[tokio::test]
async fn later_syncs_of_the_same_note_bring_nothing_back() {
    let (f, id) = imported().await;
    f.svc
        .skip(
            &f.session(ADA, Role::Member),
            "M-1",
            skip(SkipReason::Objection),
            None,
        )
        .await
        .unwrap();
    let mut again = growth();
    again.updated = "2026-10-20T12:30:00Z";
    again.summary = "Granola summarises the pricing page again.";
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&again).await;
    assert_eq!(f.count("transcript_segment").await, 0);
    assert_eq!(f.count("decision").await, 0);
    let summary: Option<String> =
        sqlx::query_scalar("SELECT summary_md FROM meetings.capture WHERE meeting_id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert!(summary.is_none());
    let state = f.meeting(id).await;
    assert_eq!(state.get::<String, _>("record_decision"), "skip");
    assert_eq!(
        state.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("objection")
    );
    assert_eq!(f.tasks.create_count(), 2, "no new suggestions");
    assert_eq!(
        f.calls_of("meetings.insights").len(),
        1,
        "no new model call"
    );
}

#[tokio::test]
async fn unskip_is_for_the_person_who_skipped_or_the_owner_and_reads_the_note_again() {
    let (f, id) = imported().await;
    f.svc
        .skip(
            &f.session(ADA, Role::Member),
            "M-1",
            skip(SkipReason::ManualSkip),
            None,
        )
        .await
        .unwrap();
    // Ben took part but did not skip; he is not the owner.
    assert_eq!(
        f.svc
            .unskip(&f.session(BEN, Role::Member), "M-1", None)
            .await
            .unwrap_err(),
        MeetingsError::Forbidden
    );
    // The owner takes it back; the importer reads the note again.
    f.script_run(growth_insights(), no_topics());
    let detail = f
        .svc
        .unskip(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap();
    assert_eq!(detail.row.import.decision, RecordDecision::Import);
    f.drain_jobs().await;
    let capture: String =
        sqlx::query_scalar("SELECT status FROM meetings.capture WHERE meeting_id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(capture, "imported");
    let back = f
        .svc
        .get(&f.session(DEV, Role::Member), "M-1")
        .await
        .unwrap();
    assert!(
        back.summary
            .unwrap()
            .markdown
            .unwrap()
            .contains("pricing page")
    );
    let segments = f
        .svc
        .transcript(
            &f.session(DEV, Role::Member),
            "M-1",
            TranscriptQuery::default(),
        )
        .await
        .unwrap();
    assert_eq!(segments.segments.len(), 4);
    assert!(segments.version >= 2, "numbering goes on after the purge");

    // Unskipping a meeting that is not skipped is a conflict.
    let err = f
        .svc
        .unskip(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap_err();
    assert!(matches!(err, MeetingsError::Conflict(_)), "{err:?}");
}

#[tokio::test]
async fn the_person_who_skipped_can_take_it_back_and_a_rule_skip_is_not_theirs_to_undo() {
    let (f, _) = awaiting().await;
    let ben = f.session(BEN, Role::Member);
    f.svc
        .skip(&ben, "M-1", skip(SkipReason::ManualSkip), None)
        .await
        .unwrap();
    // Cleo neither skipped nor owns the meeting.
    assert_eq!(
        f.svc
            .unskip(&f.session(CLEO, Role::Member), "M-1", None)
            .await
            .unwrap_err(),
        MeetingsError::Forbidden
    );
    let detail = f.svc.unskip(&ben, "M-1", None).await.unwrap();
    assert_eq!(detail.row.import.decision, RecordDecision::Import);

    // A skip the rules made is not a person's decision.
    let f = Fx::new().await;
    f.put_and_sync(&growth().titled("Fictional board prep [no-record]"))
        .await;
    f.set_setting("meetings.rules.opt_out_action", serde_json::json!("skip"))
        .await;
    let mut again = growth().titled("Fictional board prep [no-record]");
    again.updated = "2026-10-20T11:00:00Z";
    f.put_and_sync(&again).await;
    let row = sqlx::query("SELECT record_decision, decision_reason FROM meetings.meeting")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("record_decision"), "skip");
    assert_eq!(
        row.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("opt_out_marker")
    );
    // The rule's skip after an import purges as well (plan D6, D12).
    assert_eq!(f.count("transcript_segment").await, 0);
    let summary: Option<String> = sqlx::query_scalar("SELECT summary_md FROM meetings.capture")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(summary.is_none());
    let err = f
        .svc
        .unskip(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap_err();
    assert!(matches!(err, MeetingsError::Conflict(_)), "{err:?}");
}

#[tokio::test]
async fn skipping_twice_changes_nothing() {
    let (f, _) = imported().await;
    let owner = f.session(ADA, Role::Member);
    let first = f
        .svc
        .skip(&owner, "M-1", skip(SkipReason::Objection), None)
        .await
        .unwrap();
    let second = f
        .svc
        .skip(&owner, "M-1", skip(SkipReason::Objection), None)
        .await
        .unwrap();
    assert_eq!(first.row.version, second.row.version);
    assert_eq!(f.outbox("meetings.consent.objected").await.len(), 1);
}
