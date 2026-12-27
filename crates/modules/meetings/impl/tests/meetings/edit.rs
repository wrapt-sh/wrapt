//! Edits through the service (CC2a G5.2, plan D13, D16, D17): title, category, summary, speakers,
//! decisions, action items and "accept all". Every searchable change bumps the version and emits
//! `meetings.meeting.updated` with field names only.

use serde_json::Value;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Version;
use wrapt_core::principal::Role;
use wrapt_meetings_api::dto::{
    PatchActionItem, PatchDecision, PatchMeeting, PatchSpeaker, PatchSummary,
};
use wrapt_meetings_api::{
    ActionItemState, MeetingCategory, MeetingKind, MeetingsError, SummarySource,
};
use wrapt_tasks_api::TasksError;

use super::support::ai::{growth_insights, no_topics, quiet_insights};
use super::support::notes::{Line, NoteSpec, Who};
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;
const CLEO: u128 = 3;
const DEV: u128 = 4;

fn growth() -> NoteSpec {
    NoteSpec::growth("not_aaa", "evt-1")
}

async fn processed() -> Fx {
    let f = Fx::new().await;
    f.process(&growth(), growth_insights()).await;
    f
}

async fn version(f: &Fx) -> Version {
    f.svc
        .get(&f.session(ADA, Role::Member), "M-1")
        .await
        .unwrap()
        .row
        .version
}

async fn updated_events(f: &Fx) -> Vec<Value> {
    f.outbox("meetings.meeting.updated").await
}

fn fields_of(payload: &Value) -> Vec<&str> {
    payload["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn a_title_edit_changes_the_row_the_graph_and_the_version_and_emits_names_only() {
    let f = processed().await;
    let id = f.meeting_of_note("not_aaa").await;
    let ben = f.session(BEN, Role::Member);
    let before = version(&f).await;
    let detail = f
        .svc
        .update_meeting(
            &ben,
            "M-1",
            PatchMeeting {
                title: Some("  Fictional growth planning  ".into()),
                ..PatchMeeting::default()
            },
            Some(before),
        )
        .await
        .unwrap();
    assert_eq!(detail.row.title, "Fictional growth planning");
    assert_eq!(detail.row.version.get(), before.get() + 1);
    let title: String = sqlx::query_scalar("SELECT title FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert_eq!(title, "Fictional growth planning");

    let events = updated_events(&f).await;
    assert_eq!(events.len(), 1);
    assert_eq!(fields_of(&events[0]), ["title"]);
    assert_eq!(events[0]["title"], "Fictional growth planning");
    assert_eq!(events[0]["meeting"], "M-1");
    let text = events[0].to_string();
    assert!(!text.contains("pricing"), "no content in {text}");

    // The same version again is stale now.
    let err = f
        .svc
        .update_meeting(
            &ben,
            "M-1",
            PatchMeeting {
                title: Some("Another".into()),
                ..PatchMeeting::default()
            },
            Some(before),
        )
        .await
        .unwrap_err();
    assert_eq!(
        err,
        MeetingsError::VersionConflict {
            current: detail.row.version
        }
    );
}

#[tokio::test]
async fn bad_titles_and_empty_patches_are_invalid() {
    let f = processed().await;
    let ben = f.session(BEN, Role::Member);
    for patch in [
        PatchMeeting::default(),
        PatchMeeting {
            title: Some("   ".into()),
            ..PatchMeeting::default()
        },
        PatchMeeting {
            title: Some("x".repeat(256)),
            ..PatchMeeting::default()
        },
    ] {
        let err = f
            .svc
            .update_meeting(&ben, "M-1", patch, None)
            .await
            .unwrap_err();
        assert!(matches!(err, MeetingsError::Invalid(_)), "{err:?}");
    }
    assert!(updated_events(&f).await.is_empty());
}

#[tokio::test]
async fn a_category_edit_is_kept_across_resyncs_and_refused_for_external_meetings() {
    let f = processed().await;
    let ben = f.session(BEN, Role::Member);
    let detail = f
        .svc
        .update_meeting(
            &ben,
            "M-1",
            PatchMeeting {
                category: Some(MeetingCategory::CompanyWide),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(detail.row.category, MeetingCategory::CompanyWide);
    assert!(detail.category_manual);
    assert_eq!(fields_of(&updated_events(&f).await[0]), ["category"]);

    // The note changes and syncs again: the person's category stays.
    let mut changed = growth();
    changed.updated = "2026-10-20T12:00:00Z";
    changed.summary = "A newer summary of the same talk.";
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&changed).await;
    let again = f.svc.get(&ben, "M-1").await.unwrap();
    assert_eq!(again.row.category, MeetingCategory::CompanyWide);

    // An external meeting has no category to set.
    let mut external = NoteSpec::earlier("not_ext", "evt-ext");
    external.attendees.push(super::support::notes::PAT);
    if let Some(e) = &mut external.event {
        e.invitees.push(super::support::notes::PAT.1);
    }
    f.script_run(quiet_insights(), no_topics());
    f.put_and_sync(&external).await;
    let ext = f.svc.get(&ben, "M-2").await.unwrap();
    assert_eq!(ext.row.kind, MeetingKind::External);
    let err = f
        .svc
        .update_meeting(
            &ben,
            "M-2",
            PatchMeeting {
                category: Some(MeetingCategory::Team),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(err, MeetingsError::Invalid(_)), "{err:?}");
}

#[tokio::test]
async fn an_edited_summary_keeps_its_editor_and_a_resync_does_not_overwrite_it() {
    let f = processed().await;
    let ben = f.session(BEN, Role::Member);
    let detail = f
        .svc
        .edit_summary(
            &ben,
            "M-1",
            PatchSummary {
                markdown: "## Summary\n\nBen corrected the summary.".into(),
            },
            None,
        )
        .await
        .unwrap();
    let summary = detail.summary.unwrap();
    assert_eq!(summary.source, SummarySource::Edited);
    assert_eq!(summary.edited_by.unwrap().name, "Ben Example");
    assert!(summary.markdown.unwrap().contains("Ben corrected"));
    assert_eq!(fields_of(&updated_events(&f).await[0]), ["summary"]);
    let feedback: i64 = f
        .scalar_i64(
            "SELECT count(*) FROM meetings.feedback WHERE meeting_id = $1 \
             AND subject_kind = 'summary' AND action = 'edited'",
            f.meeting_of_note("not_aaa").await,
        )
        .await;
    assert_eq!(feedback, 1);

    // Granola's note changes: its own copy updates, the edit stays.
    let mut changed = growth();
    changed.updated = "2026-10-20T12:00:00Z";
    changed.summary = "Granola rewrote its summary.";
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&changed).await;
    let after = f.svc.get(&ben, "M-1").await.unwrap().summary.unwrap();
    assert_eq!(after.source, SummarySource::Edited);
    assert!(after.markdown.unwrap().contains("Ben corrected"));

    let empty = f
        .svc
        .edit_summary(
            &ben,
            "M-1",
            PatchSummary {
                markdown: "  ".into(),
            },
            None,
        )
        .await
        .unwrap_err();
    assert!(matches!(empty, MeetingsError::Invalid(_)));
}

fn labelled() -> NoteSpec {
    let mut spec = growth();
    spec.lines = vec![
        Line {
            who: Who::Me,
            text: "Welcome everyone.",
            at: "2026-10-20T10:00:05Z",
            secs: 3,
        },
        Line {
            who: Who::Label("Speaker 2"),
            text: "Thanks for having us.",
            at: "2026-10-20T10:00:20Z",
            secs: 3,
        },
        Line {
            who: Who::Named("Ben Example"),
            text: "Happy to be here.",
            at: "2026-10-20T10:00:40Z",
            secs: 3,
        },
    ];
    spec
}

#[tokio::test]
async fn the_owner_renames_an_anonymous_speaker_and_no_one_else_does() {
    let f = Fx::new().await;
    f.process(&labelled(), quiet_insights()).await;
    let ada = f.session(ADA, Role::Member);
    let view = f
        .svc
        .transcript(&ada, "M-1", Default::default())
        .await
        .unwrap();
    let anonymous = view.speakers.iter().find(|s| s.renamable).unwrap().clone();
    assert_eq!(anonymous.label, "Speaker 2");
    let person = view.speakers.iter().find(|s| !s.renamable).unwrap().id;

    let rename = |name: Option<&str>| PatchSpeaker {
        display_name: Some(name.map(str::to_owned)),
    };
    let err = f
        .svc
        .rename_speaker(
            &f.session(BEN, Role::Member),
            "M-1",
            anonymous.id,
            rename(Some("Pat")),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, MeetingsError::Forbidden, "only the owner");
    let err = f
        .svc
        .rename_speaker(&ada, "M-1", person, rename(Some("Someone")), None)
        .await
        .unwrap_err();
    assert!(matches!(err, MeetingsError::Conflict(_)), "{err:?}");
    let err = f
        .svc
        .rename_speaker(&ada, "M-1", Uuid::now_v7(), rename(Some("Someone")), None)
        .await
        .unwrap_err();
    assert_eq!(err, MeetingsError::NotFound);

    f.svc
        .rename_speaker(
            &ada,
            "M-1",
            anonymous.id,
            rename(Some("Pat from Northwind")),
            None,
        )
        .await
        .unwrap();
    let view = f
        .svc
        .transcript(&ada, "M-1", Default::default())
        .await
        .unwrap();
    assert!(
        view.segments
            .iter()
            .any(|s| s.speaker == "Pat from Northwind" && s.text == "Thanks for having us.")
    );
    assert_eq!(fields_of(&updated_events(&f).await[0]), ["speaker"]);

    // Taking the rename back restores the label.
    f.svc
        .rename_speaker(&ada, "M-1", anonymous.id, rename(None), None)
        .await
        .unwrap();
    let view = f
        .svc
        .transcript(&ada, "M-1", Default::default())
        .await
        .unwrap();
    assert!(view.segments.iter().any(|s| s.speaker == "Speaker 2"));
}

#[tokio::test]
async fn decisions_are_edited_and_dismissed_with_feedback() {
    let f = processed().await;
    let id = f.meeting_of_note("not_aaa").await;
    let ben = f.session(BEN, Role::Member);
    let decision = f.svc.get(&ben, "M-1").await.unwrap().decisions[0].id;

    let detail = f
        .svc
        .edit_decision(
            &ben,
            "M-1",
            decision,
            PatchDecision {
                text: "Ship the pricing page on Friday".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(detail.decisions[0].text, "Ship the pricing page on Friday");
    assert!(detail.decisions[0].edited);

    let detail = f
        .svc
        .dismiss_decision(
            &ben,
            "M-1",
            decision,
            Some("Not a decision, a wish".into()),
            None,
        )
        .await
        .unwrap();
    assert_eq!(detail.decisions[0].state.as_str(), "dismissed");
    assert_eq!(
        detail.decisions[0].dismiss_reason.as_deref(),
        Some("Not a decision, a wish")
    );
    let rows = sqlx::query(
        "SELECT action, reason FROM meetings.feedback WHERE meeting_id = $1 \
         AND subject_kind = 'decision' ORDER BY created_at, id",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| (
                r.get::<String, _>("action"),
                r.get::<Option<String>, _>("reason")
            ))
            .collect::<Vec<_>>(),
        [
            ("edited".to_owned(), None),
            (
                "dismissed".to_owned(),
                Some("Not a decision, a wish".to_owned())
            )
        ]
    );
    let events = updated_events(&f).await;
    assert_eq!(events.len(), 2);
    assert!(events.iter().all(|e| fields_of(e) == ["decision"]));

    // A dismissed decision cannot be edited or dismissed again; an unknown one is not found.
    let again = f
        .svc
        .dismiss_decision(&ben, "M-1", decision, None, None)
        .await
        .unwrap_err();
    assert!(matches!(again, MeetingsError::Conflict(_)));
    let missing = f
        .svc
        .dismiss_decision(
            &ben,
            "M-1",
            wrapt_meetings_api::DecisionId::new(),
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(missing, MeetingsError::NotFound);
}

fn item_id(
    detail: &wrapt_meetings_api::dto::MeetingDetail,
    text: &str,
) -> wrapt_meetings_api::ActionItemId {
    detail
        .action_items
        .iter()
        .find(|i| i.text == text)
        .unwrap()
        .id
}

#[tokio::test]
async fn an_inline_edit_goes_to_tasks_as_the_person_and_marks_the_item_edited() {
    let f = processed().await;
    let ben = f.session(BEN, Role::Member);
    let detail = f.svc.get(&ben, "M-1").await.unwrap();
    let item = item_id(&detail, "Ship the pricing page");
    let task = detail
        .action_items
        .iter()
        .find(|i| i.id == item)
        .unwrap()
        .task_ref
        .clone()
        .unwrap();

    // First edit: text and due date.
    let first = f
        .svc
        .edit_action_item(
            &ben,
            "M-1",
            item,
            PatchActionItem {
                text: Some("Ship the new pricing page".into()),
                due_date: Some(Some("2026-10-24".parse().unwrap())),
                ..PatchActionItem::default()
            },
            None,
        )
        .await
        .unwrap();
    let view = first.action_items.iter().find(|i| i.id == item).unwrap();
    assert_eq!(view.text, "Ship the new pricing page");
    assert_eq!(view.due_date.unwrap().to_string(), "2026-10-24");
    assert!(view.edited_fields.contains(&"text".to_owned()));
    assert!(view.edited_fields.contains(&"due".to_owned()));
    assert_eq!(view.state, ActionItemState::Suggested);

    // A second edit by the same non-admin works too: clear the due date, change the owner.
    let second = f
        .svc
        .edit_action_item(
            &ben,
            "M-1",
            item,
            PatchActionItem {
                owner_id: Some(Some(user(CLEO))),
                due_date: Some(None),
                ..PatchActionItem::default()
            },
            None,
        )
        .await
        .unwrap();
    let view = second.action_items.iter().find(|i| i.id == item).unwrap();
    assert!(view.due_date.is_none());
    assert_eq!(view.owner.as_ref().unwrap().name, "Cleo Example");
    assert!(view.edited_fields.contains(&"owner".to_owned()));

    // Tasks saw two human edits, made by a person (the requesting user), not by Meetings.
    let calls = f.tasks.human_updates.lock().unwrap().clone();
    assert_eq!(calls.len(), 2);
    assert!(calls.iter().all(|c| c.key == task && c.actor == "User"));
    assert_eq!(
        calls[0].input.title.as_deref(),
        Some("Ship the new pricing page")
    );
    assert_eq!(f.tasks.update_count(), 0, "not the producer path");

    assert_eq!(updated_events(&f).await.len(), 2);
    assert!(
        updated_events(&f)
            .await
            .iter()
            .all(|e| fields_of(e) == ["action_item"])
    );

    // A later regeneration keeps the edited item as the person left it.
    f.script_run(growth_insights(), no_topics());
    wrapt_meetings::regenerate(&f.deps, &f.session(ADA, Role::Member), "M-1", "again")
        .await
        .unwrap();
    f.drain_jobs().await;
    let kept = f.svc.get(&ben, "M-1").await.unwrap();
    let view = kept.action_items.iter().find(|i| i.id == item).unwrap();
    assert_eq!(view.text, "Ship the new pricing page");
    assert_eq!(view.state, ActionItemState::Suggested);
    assert!(
        f.tasks
            .updates
            .lock()
            .unwrap()
            .iter()
            .all(|u| u.key != task),
        "the producer left the edited task alone"
    );
}

#[tokio::test]
async fn an_inline_edit_follows_what_tasks_allows_and_only_touches_suggestions() {
    let f = processed().await;
    let ben = f.session(BEN, Role::Member);
    let detail = f.svc.get(&ben, "M-1").await.unwrap();
    let item = item_id(&detail, "Ship the pricing page");
    let patch = || PatchActionItem {
        text: Some("Changed".into()),
        ..PatchActionItem::default()
    };

    // Tasks refuses: nothing changes here either.
    f.tasks
        .human_update_errors
        .lock()
        .unwrap()
        .push_back(TasksError::Forbidden);
    let err = f
        .svc
        .edit_action_item(&ben, "M-1", item, patch(), None)
        .await
        .unwrap_err();
    assert_eq!(err, MeetingsError::Forbidden);
    let unchanged = f.svc.get(&ben, "M-1").await.unwrap();
    assert_eq!(
        unchanged
            .action_items
            .iter()
            .find(|i| i.id == item)
            .unwrap()
            .text,
        "Ship the pricing page"
    );

    // Once accepted, the task is edited in Tasks, not here.
    sqlx::query("UPDATE meetings.action_item SET state = 'accepted' WHERE id = $1")
        .bind(item.as_uuid())
        .execute(f.test.admin())
        .await
        .unwrap();
    let err = f
        .svc
        .edit_action_item(&ben, "M-1", item, patch(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, MeetingsError::Conflict(_)), "{err:?}");

    // An unknown item, an empty patch.
    let err = f
        .svc
        .edit_action_item(
            &ben,
            "M-1",
            wrapt_meetings_api::ActionItemId::new(),
            patch(),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(err, MeetingsError::NotFound);
    let err = f
        .svc
        .edit_action_item(&ben, "M-1", item, PatchActionItem::default(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, MeetingsError::Invalid(_)));
}

#[tokio::test]
async fn accept_all_accepts_untouched_suggestions_through_tasks_as_the_caller() {
    let f = processed().await;
    let ben = f.session(BEN, Role::Member);
    let detail = f.svc.get(&ben, "M-1").await.unwrap();
    // One suggestion a person already edited: it is theirs, accept-all leaves it.
    let edited = item_id(&detail, "Update the launch checklist");
    f.svc
        .edit_action_item(
            &ben,
            "M-1",
            edited,
            PatchActionItem {
                text: Some("Update the launch checklist today".into()),
                ..PatchActionItem::default()
            },
            None,
        )
        .await
        .unwrap();
    let untouched = item_id(&detail, "Ship the pricing page");

    let result = f.svc.accept_all(&ben, "M-1", None).await.unwrap();
    assert_eq!(result.accepted.len(), 1);
    assert_eq!(result.accepted[0].item_id, untouched);
    assert_eq!(result.skipped, 1);
    let calls = f.tasks.accepts.lock().unwrap().clone();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].actor, "User");
    assert_eq!(calls[0].key, result.accepted[0].task_ref);
    let after = f.svc.get(&ben, "M-1").await.unwrap();
    let states: Vec<(&str, ActionItemState)> = after
        .action_items
        .iter()
        .map(|i| (i.text.as_str(), i.state))
        .collect();
    assert!(states.contains(&("Ship the pricing page", ActionItemState::Accepted)));
    assert!(states.contains(&(
        "Update the launch checklist today",
        ActionItemState::Suggested
    )));

    // Nothing left to accept: nothing happens and the version stays.
    let version = f.svc.get(&ben, "M-1").await.unwrap().row.version;
    let again = f.svc.accept_all(&ben, "M-1", None).await.unwrap();
    assert!(again.accepted.is_empty());
    assert_eq!(f.svc.get(&ben, "M-1").await.unwrap().row.version, version);
}

#[tokio::test]
async fn agents_get_no_writes_and_the_kill_switch_stops_every_write() {
    let f = processed().await;
    let agent = f.agent(BEN, &["meetings:read", "meetings:write"], &[]);
    let title = || PatchMeeting {
        title: Some("Nope".into()),
        ..PatchMeeting::default()
    };
    assert_eq!(
        f.svc
            .update_meeting(&agent, "M-1", title(), None)
            .await
            .unwrap_err(),
        MeetingsError::Forbidden
    );
    assert_eq!(
        f.svc.accept_all(&agent, "M-1", None).await.unwrap_err(),
        MeetingsError::Forbidden
    );
    // A stranger cannot tell the meeting exists.
    assert_eq!(
        f.svc
            .update_meeting(&f.session(DEV, Role::Member), "M-99", title(), None)
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    f.gate(false).await;
    assert_eq!(
        f.svc
            .update_meeting(&f.session(BEN, Role::Member), "M-1", title(), None)
            .await
            .unwrap_err(),
        MeetingsError::Disabled
    );
}

/// MTG-FR-89: the summary of a note removed from Granola with its content kept can be edited.
#[tokio::test]
async fn the_summary_of_a_note_removed_from_granola_with_content_kept_can_be_edited() {
    let f = processed().await;
    sqlx::query("UPDATE meetings.capture SET status = 'removed', content_kept = true")
        .execute(f.test.admin())
        .await
        .unwrap();
    let detail = f
        .svc
        .edit_summary(
            &f.session(ADA, Role::Member),
            "M-1",
            PatchSummary {
                markdown: "## Summary\n\nEdited after the note left Granola.".into(),
            },
            None,
        )
        .await
        .unwrap();
    assert_eq!(detail.summary.unwrap().source, SummarySource::Edited);
}
