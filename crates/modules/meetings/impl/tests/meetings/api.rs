//! Meetings reads through the service (CC2a G5.1, plan D11, D17): the calls list, the meeting,
//! its transcript and the action items across meetings. Authorization cases live in `matrix.rs`.

use uuid::Uuid;
use wrapt_core::page::Cursor;
use wrapt_core::principal::{DataClass, Role};
use wrapt_meetings_api::dto::{
    ActionItemsQuery, ListMeetings, MeetingDetail, MeetingSummary, TranscriptQuery,
};
use wrapt_meetings_api::{
    ActionItemState, MeetingCategory, MeetingKind, MeetingPlatform, MeetingStatus, MeetingsError,
    RecordDecision, SpeakerRule, WhenFilter,
};

use super::support::ai::{growth_insights, quiet_insights};
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const ASK: u128 = 1;
const BEN: u128 = 2;
const DEV: u128 = 4;

fn growth() -> NoteSpec {
    NoteSpec::growth("not_aaa", "evt-1")
}

fn earlier() -> NoteSpec {
    NoteSpec::earlier("not_bbb", "evt-2")
}

/// Imports the growth sync (M-1, 20 October) and an earlier sync (M-2, 19 October).
async fn two_meetings() -> Fx {
    let f = Fx::new().await;
    f.process(&growth(), growth_insights()).await;
    f.process(&earlier(), quiet_insights()).await;
    f
}

async fn list(f: &Fx, who: u128, query: ListMeetings) -> Vec<MeetingSummary> {
    f.svc
        .list(&f.session(who, Role::Member), query)
        .await
        .unwrap()
        .items
}

fn keys(rows: &[MeetingSummary]) -> Vec<&str> {
    rows.iter().map(|r| r.key.as_str()).collect()
}

#[tokio::test]
async fn the_list_is_newest_first_and_each_row_carries_what_the_calls_list_shows() {
    let f = two_meetings().await;
    let rows = list(&f, BEN, ListMeetings::default()).await;
    assert_eq!(keys(&rows), ["M-1", "M-2"], "20 October before 19 October");

    let row = &rows[0];
    assert_eq!(row.title, "Fictional growth sync");
    assert_eq!(row.kind, MeetingKind::Internal);
    assert_eq!(row.category, MeetingCategory::Team);
    assert_eq!(row.platform, MeetingPlatform::Unknown);
    assert!(!row.private);
    assert_eq!(row.import.status, MeetingStatus::Imported);
    assert_eq!(row.import.decision, RecordDecision::Import);
    assert_eq!(row.import.reason, None);
    assert_eq!(row.insights_state.as_str(), "done");
    assert!(row.duration_seconds.is_some_and(|s| s > 0));
    assert!(row.scheduled_start.is_some());
    assert_eq!(row.participants.total, 3);
    assert!(!row.participants.external);
    let names: Vec<&str> = row
        .participants
        .people
        .iter()
        .map(|p| p.name.as_str())
        .collect();
    assert!(names.contains(&"Ada Example") && names.contains(&"Cleo Example"));
    assert!(
        row.participants
            .people
            .iter()
            .all(|p| !p.external && p.user_id.is_some())
    );
}

#[tokio::test]
async fn filters_narrow_the_list_and_a_cursor_pages_through_it() {
    let f = two_meetings().await;
    let q = ListMeetings::default;

    let team = list(
        &f,
        BEN,
        ListMeetings {
            category: vec![MeetingCategory::Team],
            ..q()
        },
    )
    .await;
    assert_eq!(team.len(), 2);
    for (name, query) in [
        (
            "one_on_one",
            ListMeetings {
                category: vec![MeetingCategory::OneOnOne],
                ..q()
            },
        ),
        (
            "external",
            ListMeetings {
                kind: Some(MeetingKind::External),
                ..q()
            },
        ),
        (
            "meet",
            ListMeetings {
                platform: Some(MeetingPlatform::Meet),
                ..q()
            },
        ),
        (
            "upcoming",
            ListMeetings {
                when: Some(WhenFilter::Upcoming),
                ..q()
            },
        ),
    ] {
        assert!(list(&f, BEN, query).await.is_empty(), "{name}");
    }

    // A participant filter: `me` is the caller, an address names someone else.
    let mine = ListMeetings {
        participant: Some("me".into()),
        ..q()
    };
    assert_eq!(list(&f, BEN, mine.clone()).await.len(), 2);
    assert!(
        list(&f, DEV, mine).await.is_empty(),
        "Dev took part in neither"
    );
    let by_mail = ListMeetings {
        participant: Some("cleo@wrapt.example".into()),
        ..q()
    };
    assert_eq!(list(&f, DEV, by_mail).await.len(), 2);

    // Pages of one.
    let first = f
        .svc
        .list(
            &f.session(BEN, Role::Member),
            ListMeetings {
                limit: Some(1),
                ..q()
            },
        )
        .await
        .unwrap();
    assert_eq!(keys(&first.items), ["M-1"]);
    let next = first.next_cursor.expect("another page follows");
    let second = f
        .svc
        .list(
            &f.session(BEN, Role::Member),
            ListMeetings {
                limit: Some(1),
                cursor: Some(next),
                ..q()
            },
        )
        .await
        .unwrap();
    assert_eq!(keys(&second.items), ["M-2"]);
    assert!(second.next_cursor.is_none());

    let bad = f
        .svc
        .list(
            &f.session(BEN, Role::Member),
            ListMeetings {
                cursor: Some(Cursor::new("not a cursor")),
                ..q()
            },
        )
        .await;
    assert!(matches!(bad, Err(MeetingsError::Invalid(_))), "{bad:?}");
}

#[tokio::test]
async fn upcoming_meetings_come_with_when_upcoming_and_not_in_the_past_list() {
    let f = two_meetings().await;
    // A meeting still to come, created from the calendar side, visible to its participants.
    let id = f
        .calendar_meeting("Fictional planning", "2026-10-22T10:00:00Z")
        .await;
    f.add_participant(id, "Ada Example", "ada@wrapt.example", Some(1), true)
        .await;
    let past = list(&f, ASK, ListMeetings::default()).await;
    assert!(!keys(&past).contains(&"M-3"), "{:?}", keys(&past));
    let upcoming = list(
        &f,
        ASK,
        ListMeetings {
            when: Some(WhenFilter::Upcoming),
            ..ListMeetings::default()
        },
    )
    .await;
    assert_eq!(keys(&upcoming), ["M-3"]);
    assert_eq!(upcoming[0].import.status, MeetingStatus::AwaitingNotes);
    // Calendar titles are not shown org-wide before a note is shared (plan D11).
    assert!(
        list(
            &f,
            DEV,
            ListMeetings {
                when: Some(WhenFilter::Upcoming),
                ..ListMeetings::default()
            }
        )
        .await
        .is_empty()
    );
}

#[tokio::test]
async fn a_private_meeting_is_listed_only_for_participants_who_hold_the_class() {
    let f = Fx::new().await;
    f.process(
        &growth().titled("Fictional board prep [no-record]"),
        quiet_insights(),
    )
    .await;
    let listed = |who: u128, classes: &[DataClass]| {
        let cx = f.session_with(who, Role::Member, classes);
        let svc = f.svc.clone();
        async move { svc.list(&cx, ListMeetings::default()).await.unwrap().items }
    };
    assert!(listed(BEN, &[]).await.is_empty(), "no class");
    assert!(
        listed(DEV, &[DataClass::RecordingsPrivate])
            .await
            .is_empty(),
        "not a participant"
    );
    let rows = listed(BEN, &[DataClass::RecordingsPrivate]).await;
    assert_eq!(keys(&rows), ["M-1"]);
    assert!(rows[0].private, "the lock");
    assert_eq!(rows[0].import.decision, RecordDecision::ImportPrivate);
}

#[tokio::test]
async fn the_meeting_has_the_rail_fields_summary_chapters_decisions_items_and_provenance() {
    let f = two_meetings().await;
    let detail = f
        .svc
        .get(&f.session(BEN, Role::Member), "M-1")
        .await
        .unwrap();
    assert_eq!(detail.row.key, "M-1");
    assert_eq!(detail.row.title, "Fictional growth sync");
    assert_eq!(detail.owner.as_ref().unwrap().name, "Ada Example");
    assert!(detail.hosted_by_us);
    assert!(!detail.category_manual);

    // Participants with internal flags and user ids.
    assert_eq!(detail.people.len(), 3);
    let ben = detail
        .people
        .iter()
        .find(|p| p.name == "Ben Example")
        .unwrap();
    assert!(ben.internal);
    assert_eq!(ben.user_id, Some(user(BEN)));
    assert_eq!(ben.email.as_deref(), Some("ben@wrapt.example"));

    // Granola's summary, until someone edits it.
    let summary = detail.summary.as_ref().unwrap();
    assert_eq!(summary.source.as_str(), "granola");
    assert!(
        summary
            .markdown
            .as_deref()
            .unwrap()
            .contains("pricing page")
    );
    assert!(summary.edited_by.is_none());

    assert_eq!(detail.chapters.len(), 2);
    assert_eq!(detail.chapters[0].title, "Pricing page");
    assert_eq!(detail.decisions.len(), 1);
    assert_eq!(detail.decisions[0].text, "Ship the pricing page this week");
    assert_eq!(detail.decisions[0].state.as_str(), "active");
    assert_eq!(detail.action_items.len(), 2);
    let item = detail
        .action_items
        .iter()
        .find(|i| i.text == "Ship the pricing page")
        .unwrap();
    assert_eq!(item.owner.as_ref().unwrap().name, "Ben Example");
    assert_eq!(item.due_date.unwrap().to_string(), "2026-10-23");
    assert_eq!(item.state, ActionItemState::Suggested);
    assert!(
        item.task_ref
            .as_deref()
            .is_some_and(|t| t.starts_with("T-"))
    );
    assert!(item.evidence_ms.is_some());
    assert!(detail.topics.is_empty());

    // The captures and the last run.
    assert_eq!(detail.captures.len(), 1);
    assert!(detail.captures[0].primary);
    assert_eq!(detail.captures[0].note_id, "not_aaa");
    let run = detail.last_run.as_ref().unwrap();
    assert_eq!(run.model.as_deref(), Some("claude-opus-5-5"));
    assert!(!run.prompt_version.is_empty());
    assert_eq!(run.status, "succeeded");

    // The pipeline stage by stage.
    let stages: Vec<(&str, &str)> = detail
        .pipeline
        .iter()
        .map(|s| (s.stage.as_str(), s.state.as_str()))
        .collect();
    assert_eq!(
        stages.iter().map(|s| s.0).collect::<Vec<_>>(),
        ["import", "insights", "topics", "links", "tasks", "search"]
    );
    assert_eq!(stages[0].1, "done");
    assert_eq!(stages[1].1, "done");

    assert!(detail.capabilities.edit);
    assert!(!detail.capabilities.owner, "Ben is not the owner");
    let owner_view = f
        .svc
        .get(&f.session(ASK, Role::Member), "M-1")
        .await
        .unwrap();
    assert!(owner_view.capabilities.owner && owner_view.capabilities.skip);
}

#[tokio::test]
async fn join_links_never_leave_the_module() {
    let f = two_meetings().await;
    let id = f.meeting_of_note("not_aaa").await;
    sqlx::query("UPDATE meetings.meeting SET join_url_enc = $2 WHERE id = $1")
        .bind(id)
        .bind(b"https://meet.example/secret-room".as_slice())
        .execute(f.test.admin())
        .await
        .unwrap();
    for cx in [
        f.session(BEN, Role::Member),
        f.session(ASK, Role::Admin),
        f.agent(BEN, &["meetings:read"], &[]),
    ] {
        let detail: MeetingDetail = f.svc.get(&cx, "M-1").await.unwrap();
        let json = serde_json::to_string(&detail).unwrap();
        assert!(!json.contains("secret-room"), "{json}");
        assert!(!json.to_lowercase().contains("join"), "{json}");
    }
}

#[tokio::test]
async fn an_unreadable_or_missing_meeting_is_not_found() {
    let f = two_meetings().await;
    let cx = f.session(BEN, Role::Member);
    for key in ["M-99", "M-0", "T-1", "nonsense"] {
        assert_eq!(
            f.svc.get(&cx, key).await.unwrap_err(),
            MeetingsError::NotFound,
            "{key}"
        );
    }
}

#[tokio::test]
async fn the_transcript_has_names_rules_and_windows() {
    let f = two_meetings().await;
    let cx = f.session(BEN, Role::Member);
    let all = f
        .svc
        .transcript(&cx, "M-1", TranscriptQuery::default())
        .await
        .unwrap();
    assert_eq!(all.segments.len(), 4);
    assert_eq!(all.segments[0].speaker, "Ada Example");
    assert_eq!(all.segments[0].rule, SpeakerRule::GranolaMe);
    assert_eq!(all.segments[1].speaker, "Ben Example");
    assert_eq!(all.segments[3].speaker, "Other participant");
    assert_eq!(all.segments[3].rule, SpeakerRule::Other);
    assert!(all.segments[0].start_ms < all.segments[1].start_ms);
    assert_eq!(all.speakers.len(), 4);
    assert_eq!(all.next_from_ms, None);

    // A window, in milliseconds from the start of the transcript.
    let from = all.segments[1].start_ms;
    let to = all.segments[2].end_ms;
    let window = f
        .svc
        .transcript(
            &cx,
            "M-1",
            TranscriptQuery {
                from_ms: Some(from),
                to_ms: Some(to),
                ..TranscriptQuery::default()
            },
        )
        .await
        .unwrap();
    let texts: Vec<&str> = window.segments.iter().map(|s| s.text.as_str()).collect();
    assert_eq!(
        texts,
        [
            "I can ship the pricing page by Friday.",
            "Then I will update the launch checklist."
        ]
    );

    // One speaker.
    let ben = all.segments[1].speaker_id.unwrap();
    let only = f
        .svc
        .transcript(
            &cx,
            "M-1",
            TranscriptQuery {
                speaker: Some(ben),
                ..TranscriptQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(only.segments.len(), 1);

    // A limit cuts the window and says where to go on.
    let cut = f
        .svc
        .transcript(
            &cx,
            "M-1",
            TranscriptQuery {
                limit: Some(2),
                ..TranscriptQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(cut.segments.len(), 2);
    assert_eq!(cut.next_from_ms, Some(all.segments[2].start_ms));
}

#[tokio::test]
async fn an_alternative_capture_has_its_own_transcript() {
    let f = Fx::new().await;
    f.process(&growth(), growth_insights()).await;
    // A second note of the same calendar event, taken by Ben.
    let mut second = NoteSpec::growth("not_ccc", "evt-1");
    second.owner = super::support::notes::BEN;
    second.summary = "Ben's own notes.";
    second.lines = vec![super::support::notes::Line {
        who: super::support::notes::Who::Me,
        text: "Ben's private recollection of the call.",
        at: "2026-10-20T10:00:10Z",
        secs: 3,
    }];
    f.put_and_sync(&second).await;
    let detail = f
        .svc
        .get(&f.session(BEN, Role::Member), "M-1")
        .await
        .unwrap();
    assert_eq!(detail.captures.len(), 2);
    assert!(detail.captures[0].primary, "the primary comes first");
    assert_eq!(
        detail.captures[0].note_id, "not_aaa",
        "the owner's note is primary"
    );
    let other = detail.captures.iter().find(|c| !c.primary).unwrap();
    let view = f
        .svc
        .transcript(
            &f.session(BEN, Role::Member),
            "M-1",
            TranscriptQuery {
                capture: Some(other.id),
                ..TranscriptQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(view.segments.len(), 1);
    assert_eq!(
        view.segments[0].text,
        "Ben's private recollection of the call."
    );
    assert_eq!(view.capture_id, other.id);
    // The default stays the primary.
    let primary = f
        .svc
        .transcript(
            &f.session(BEN, Role::Member),
            "M-1",
            TranscriptQuery::default(),
        )
        .await
        .unwrap();
    assert_eq!(primary.segments.len(), 4);
}

#[tokio::test]
async fn action_items_across_meetings_put_the_ones_without_a_task_first() {
    let f = two_meetings().await;
    // The ordinary run gave every item a task; take one back so the order shows.
    sqlx::query(
        "UPDATE meetings.action_item SET task_id = NULL, task_ref = NULL \
         WHERE text = 'Update the launch checklist'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    let cx = f.session(BEN, Role::Member);
    let all = f
        .svc
        .action_items(&cx, ActionItemsQuery::default())
        .await
        .unwrap()
        .items;
    assert_eq!(all.len(), 2);
    assert_eq!(
        all[0].item.text, "Update the launch checklist",
        "not yet a task"
    );
    assert_eq!(all[0].meeting, "M-1");
    assert_eq!(all[0].meeting_title, "Fictional growth sync");
    assert!(all[1].item.task_ref.is_some());

    // `me` resolves to the caller.
    let mine = f
        .svc
        .action_items(
            &cx,
            ActionItemsQuery {
                owner: Some("me".into()),
                ..ActionItemsQuery::default()
            },
        )
        .await
        .unwrap()
        .items;
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].item.text, "Ship the pricing page");
    let cleo = f
        .svc
        .action_items(
            &f.session(DEV, Role::Member),
            ActionItemsQuery {
                owner: Some(user(3).as_uuid().to_string()),
                ..ActionItemsQuery::default()
            },
        )
        .await
        .unwrap()
        .items;
    assert_eq!(cleo.len(), 1);
    assert_eq!(cleo[0].item.text, "Update the launch checklist");

    // By state, by meeting, by date.
    let accepted = f
        .svc
        .action_items(
            &cx,
            ActionItemsQuery {
                state: Some(ActionItemState::Accepted),
                ..ActionItemsQuery::default()
            },
        )
        .await
        .unwrap();
    assert!(accepted.items.is_empty());
    let of = |meeting: &str| ActionItemsQuery {
        meeting: Some(meeting.into()),
        ..ActionItemsQuery::default()
    };
    assert_eq!(
        f.svc
            .action_items(&cx, of("M-1"))
            .await
            .unwrap()
            .items
            .len(),
        2
    );
    assert!(
        f.svc
            .action_items(&cx, of("M-2"))
            .await
            .unwrap()
            .items
            .is_empty()
    );
    assert_eq!(
        f.svc.action_items(&cx, of("M-99")).await.unwrap_err(),
        MeetingsError::NotFound
    );
    let from_21 = ActionItemsQuery {
        from: Some("2026-10-21".parse().unwrap()),
        ..ActionItemsQuery::default()
    };
    assert!(
        f.svc
            .action_items(&cx, from_21)
            .await
            .unwrap()
            .items
            .is_empty()
    );
    let until_20 = ActionItemsQuery {
        to: Some("2026-10-20".parse().unwrap()),
        ..ActionItemsQuery::default()
    };
    assert_eq!(
        f.svc.action_items(&cx, until_20).await.unwrap().items.len(),
        2
    );

    // Pages of one keep the order.
    let page = f
        .svc
        .action_items(
            &cx,
            ActionItemsQuery {
                limit: Some(1),
                ..ActionItemsQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(page.items[0].item.text, "Update the launch checklist");
    let rest = f
        .svc
        .action_items(
            &cx,
            ActionItemsQuery {
                limit: Some(1),
                cursor: page.next_cursor,
                ..ActionItemsQuery::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(rest.items[0].item.text, "Ship the pricing page");
    assert!(rest.next_cursor.is_none());
}

#[tokio::test]
async fn the_kill_switch_turns_every_read_off() {
    let f = two_meetings().await;
    f.gate(false).await;
    let cx = f.session(BEN, Role::Member);
    assert_eq!(
        f.svc.list(&cx, ListMeetings::default()).await.unwrap_err(),
        MeetingsError::Disabled
    );
    assert_eq!(
        f.svc.get(&cx, "M-1").await.unwrap_err(),
        MeetingsError::Disabled
    );
    let _ = Uuid::nil();
}

#[tokio::test]
async fn the_recorder_status_reports_connections_rules_and_the_last_thirty_days() {
    use super::support::integrations::connection;
    let f = two_meetings().await;
    {
        let mut all = f.integrations.connections.lock().unwrap();
        all.push(connection("granola", None, "active"));
        all.push(connection("google", Some(user(BEN).as_uuid()), "active"));
        all.push(connection(
            "google",
            Some(user(3).as_uuid()),
            "needs_reauth",
        ));
        all.push(connection("github", None, "active"));
    }
    let status = |who: u128| {
        let cx = f.session(who, Role::Member);
        let svc = f.svc.clone();
        async move { svc.recorder(&cx, None).await.unwrap() }
    };
    let health = |s: &wrapt_meetings_api::dto::RecorderStatus| {
        s.connections
            .iter()
            .map(|c| (c.provider.as_str().to_owned(), c.status.clone()))
            .collect::<Vec<_>>()
    };
    let ben = status(BEN).await;
    assert_eq!(
        health(&ben),
        [
            ("granola".into(), "connected".into()),
            ("google".into(), "connected".into()),
            ("zoom".into(), "not_connected".into())
        ]
    );
    assert_eq!(
        health(&status(3).await)[1].1,
        "attention",
        "Cleo's Google needs her"
    );
    assert_eq!(
        health(&status(ASK).await)[1].1,
        "not_connected",
        "Ada never connected"
    );

    // Rules as configured, and what the last 30 days brought.
    assert_eq!(ben.rules.opt_out_markers, ["[no-record]", "#norecord"]);
    assert_eq!(ben.rules.opt_out_action, "private");
    assert!(ben.rules.import_hosted_by_others);
    assert_eq!(
        (ben.imported_30d, ben.failed_30d, ben.skipped_30d),
        (2, 0, 0)
    );
    f.set_setting(
        "meetings.rules.import_hosted_by_others",
        serde_json::json!(false),
    )
    .await;
    sqlx::query(
        "UPDATE meetings.capture SET status = 'failed', failure_reason = 'provider_rejected' \
         WHERE provider_ref = 'not_bbb'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query("UPDATE meetings.meeting SET record_decision = 'skip' WHERE title = 'Fictional growth sync'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let later = status(BEN).await;
    assert!(!later.rules.import_hosted_by_others);
    assert_eq!(
        (later.imported_30d, later.failed_30d, later.skipped_30d),
        (1, 1, 1)
    );

    // Old news is not counted, and the answer holds no account names or secrets.
    sqlx::query("UPDATE meetings.capture SET created_at = created_at - interval '40 days', updated_at = updated_at - interval '40 days'")
        .execute(f.test.admin())
        .await
        .unwrap();
    let old = status(BEN).await;
    assert_eq!((old.imported_30d, old.failed_30d), (0, 0));
    let json = serde_json::to_string(&old).unwrap();
    assert!(
        !json.contains("acct-1") && !json.contains("Fictional account"),
        "{json}"
    );

    // Guests and agents do not see the recorder.
    for cx in [
        f.session(5, Role::Guest),
        f.agent(BEN, &["meetings:read"], &[]),
    ] {
        assert_eq!(
            f.svc.recorder(&cx, None).await.unwrap_err(),
            MeetingsError::Forbidden
        );
    }
}

#[tokio::test]
async fn the_meeting_lists_what_it_was_discussed_with_to_those_who_can_see_it() {
    use wrapt_graph::{Access, LinkSource, NewLink};
    let f = two_meetings().await;
    let (m1, m2) = (
        f.meeting_of_note("not_aaa").await,
        f.meeting_of_note("not_bbb").await,
    );
    // The earlier sync "discusses" the growth sync: a `discussed_in` link from it to M-1.
    let cx = f.cx();
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, wrapt_db::Schema::new("meetings"), &cx)
        .await
        .unwrap();
    f.graph
        .link(
            &mut tx,
            Access::System,
            NewLink {
                from: m2,
                to: m1,
                kind: "discussed_in".to_owned(),
                source: LinkSource::System,
                anchor: None,
            },
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let detail = f
        .svc
        .get(&f.session(BEN, Role::Member), "M-1")
        .await
        .unwrap();
    assert_eq!(detail.discussed_in.len(), 1);
    assert_eq!(detail.discussed_in[0].reference, "M-2");
    assert_eq!(detail.discussed_in[0].title, "Fictional earlier sync");
}
