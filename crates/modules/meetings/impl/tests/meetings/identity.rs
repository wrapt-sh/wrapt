//! Meetings from notes (CC2a G3 tasks 2 and 3a): identity, participants, kind, category, owner
//! and classification before exposure. Fictional notes only.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Ctx;

use super::support::notes::{ADA, BEN, CLEO, Line, NoteSpec, PAT, Who, ts};
use super::support::{Fx, user};

async fn participants(f: &Fx, meeting: Uuid) -> Vec<sqlx::postgres::PgRow> {
    sqlx::query(
        "SELECT email, display_name, user_id, internal, role, attended FROM meetings.participant \
         WHERE meeting_id = $1 ORDER BY email NULLS LAST, display_name",
    )
    .bind(meeting)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

#[tokio::test]
async fn a_note_with_a_calendar_event_creates_a_meeting_with_its_source_event_id() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt-1")).await;
    assert_eq!(f.count("meeting").await, 1);
    let id = f.meeting_for_event("evt-1").await.unwrap();
    let row = f.meeting(id).await;
    assert_eq!(row.get::<String, _>("title"), "Fictional growth sync");
    assert_eq!(row.get::<String, _>("created_from"), "granola");
    assert_eq!(row.get::<String, _>("status"), "imported");
    assert_eq!(
        row.get::<Option<String>, _>("organiser_email").as_deref(),
        Some("ada@wrapt.example")
    );
    assert_eq!(
        row.get::<Option<String>, _>("source_event_id").as_deref(),
        Some("evt-1")
    );
    assert_eq!(
        row.get::<Option<wrapt_core::Timestamp>, _>("scheduled_start"),
        Some(ts("2026-10-20T10:00:00Z"))
    );
    assert_eq!(
        row.get::<Option<wrapt_core::Timestamp>, _>("scheduled_end"),
        Some(ts("2026-10-20T10:30:00Z"))
    );
    assert_eq!(row.get::<String, _>("visibility"), "org");
    let (visibility, principals, class) = f.graph_acl(id).await;
    assert_eq!((visibility.as_str(), class), ("org", None));
    assert!(principals.is_empty());
    let key: String =
        sqlx::query_scalar("SELECT prefix || '-' || number FROM graph.entity WHERE id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(key, "M-1");
}

#[tokio::test]
async fn a_second_note_of_the_same_event_attaches_to_the_meeting() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt-1")).await;
    let mut ben = NoteSpec::growth("not_bbb", "evt-1");
    ben.owner = BEN;
    f.put_and_sync(&ben).await;
    assert_eq!(f.count("meeting").await, 1);
    assert_eq!(f.count("capture").await, 2);
    assert_eq!(
        f.meeting_of_note("not_aaa").await,
        f.meeting_of_note("not_bbb").await
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_notes_of_one_event_imported_at_once_make_one_meeting() {
    let f = Fx::new().await;
    let a = NoteSpec::growth("not_aaa", "evt-1");
    let mut b = NoteSpec::growth("not_bbb", "evt-1");
    b.owner = BEN;
    f.notes.put(a.build());
    f.notes.put(b.build());
    let cx = Ctx::system("meetings.tests.race", f.clock.clone());
    let (ra, rb) = tokio::join!(
        wrapt_meetings::import_note_now(&f.deps, &cx, "not_aaa", 1),
        wrapt_meetings::import_note_now(&f.deps, &cx, "not_bbb", 1),
    );
    ra.unwrap();
    rb.unwrap();
    assert_eq!(f.count("meeting").await, 1);
    assert_eq!(f.count("capture").await, 2);
    let participants: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.participant WHERE email = 'ada@wrapt.example'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(participants, 1);
}

#[tokio::test]
async fn an_ad_hoc_note_creates_a_meeting_with_times_from_its_lines() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::adhoc("not_adhoc");
    spec.attendees = vec![ADA, BEN, CLEO];
    f.put_and_sync(&spec).await;
    assert_eq!(f.count("meeting").await, 1);
    let id = f.meeting_of_note("not_adhoc").await;
    let row = f.meeting(id).await;
    assert_eq!(row.get::<Option<String>, _>("source_event_id"), None);
    assert_eq!(row.get::<String, _>("created_from"), "granola");
    let ts_col = |c: &str| row.get::<Option<wrapt_core::Timestamp>, _>(c);
    assert_eq!(ts_col("scheduled_start"), Some(ts("2026-10-20T11:02:00Z")));
    assert_eq!(ts_col("scheduled_end"), Some(ts("2026-10-20T11:12:33Z")));
    assert_eq!(ts_col("actual_start"), Some(ts("2026-10-20T11:02:00Z")));
    assert_eq!(ts_col("actual_end"), Some(ts("2026-10-20T11:12:33Z")));
}

#[tokio::test]
async fn later_versions_and_retries_of_an_ad_hoc_note_keep_one_meeting() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::adhoc("not_adhoc");
    spec.attendees = vec![ADA, BEN, CLEO];
    f.put_and_sync(&spec).await;
    // A later version with more lines (so the first line may differ in a re-synced note).
    spec.updated = "2026-10-20T11:40:00Z";
    spec.lines.push(Line {
        who: Who::Named("Ben Example"),
        text: "One more thought.",
        at: "2026-10-20T11:30:00Z",
        secs: 3,
    });
    f.put_and_sync(&spec).await;
    // A retry of the same version (direct call, as a lost lease would run it again).
    let cx = Ctx::system("meetings.tests.retry", f.clock.clone());
    wrapt_meetings::import_note_now(&f.deps, &cx, "not_adhoc", 1)
        .await
        .unwrap();
    assert_eq!(f.count("meeting").await, 1);
    assert_eq!(f.count("capture").await, 1);
    let id = f.meeting_of_note("not_adhoc").await;
    let end: Option<wrapt_core::Timestamp> = f.meeting(id).await.get("actual_end");
    assert_eq!(
        end,
        Some(ts("2026-10-20T11:30:03Z")),
        "the span grows with the lines"
    );
}

#[tokio::test]
async fn participants_come_from_invitees_attendees_and_speakers() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.event.as_mut().unwrap().invitees = vec![ADA.1, BEN.1, CLEO.1, PAT.1];
    spec.attendees = vec![ADA, BEN, PAT];
    spec.lines.push(Line {
        who: Who::Named("Zed Unknown"),
        text: "I joined late.",
        at: "2026-10-20T10:02:00Z",
        secs: 2,
    });
    f.put_and_sync(&spec).await;
    let id = f.meeting_of_note("not_aaa").await;
    let rows = participants(&f, id).await;
    let who: Vec<(Option<String>, String, bool, String, bool)> = rows
        .iter()
        .map(|r| {
            (
                r.get("email"),
                r.get("display_name"),
                r.get("internal"),
                r.get("role"),
                r.get("attended"),
            )
        })
        .collect();
    let find = |email: &str| {
        who.iter()
            .find(|w| w.0.as_deref() == Some(email))
            .unwrap()
            .clone()
    };
    assert_eq!(find("ada@wrapt.example").3, "organiser");
    assert!(find("ada@wrapt.example").2 && find("ada@wrapt.example").4);
    assert_eq!(find("cleo@wrapt.example").3, "invitee");
    assert!(!find("cleo@wrapt.example").4, "invited, not an attendee");
    assert_eq!(find("ben@wrapt.example").3, "invitee");
    assert!(find("ben@wrapt.example").4);
    let pat = find("pat@northwind.example");
    assert!(!pat.2 && pat.4);
    let zed = who.iter().find(|w| w.1 == "Zed Unknown").unwrap();
    assert_eq!(zed.0, None, "an unmatched speaker name is kept as text");
    // Users are linked by email.
    let ada = rows
        .iter()
        .find(|r| r.get::<Option<String>, _>("email").as_deref() == Some("ada@wrapt.example"))
        .unwrap();
    assert_eq!(
        ada.get::<Option<Uuid>, _>("user_id"),
        Some(user(1).as_uuid())
    );
    // The unmatched name does not make an internal meeting external; Pat does.
    let row = f.meeting(id).await;
    assert_eq!(row.get::<String, _>("kind"), "external");
    assert_eq!(row.get::<String, _>("category"), "unknown");
    // Re-importing keeps one row per person.
    spec.updated = "2026-10-20T10:50:00Z";
    f.put_and_sync(&spec).await;
    assert_eq!(participants(&f, id).await.len(), rows.len());
}

#[tokio::test]
async fn kind_category_and_owner_follow_the_participants() {
    // A team meeting of three colleagues, owned by the internal organiser.
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt-1")).await;
    let row = f.meeting(f.meeting_of_note("not_aaa").await).await;
    assert_eq!(row.get::<String, _>("kind"), "internal");
    assert_eq!(row.get::<String, _>("category"), "team");
    assert_eq!(
        row.get::<Option<Uuid>, _>("owner_user_id"),
        Some(user(1).as_uuid())
    );
    assert!(row.get::<bool, _>("hosted_by_us"));

    // A company-wide meeting: every active staff user is an invitee.
    let f = Fx::new().await;
    let mut all = NoteSpec::growth("not_all", "evt-2");
    all.event.as_mut().unwrap().invitees = vec![ADA.1, BEN.1, CLEO.1, "dev@wrapt.example"];
    all.attendees = vec![ADA, BEN, CLEO, ("Dev Example", "dev@wrapt.example")];
    f.put_and_sync(&all).await;
    let row = f.meeting(f.meeting_of_note("not_all").await).await;
    assert_eq!(row.get::<String, _>("category"), "company_wide");

    // An ad-hoc note has no organiser: the note owner owns the meeting.
    let f = Fx::new().await;
    let mut adhoc = NoteSpec::adhoc("not_adhoc");
    adhoc.owner = BEN;
    adhoc.attendees = vec![ADA, BEN, CLEO];
    f.put_and_sync(&adhoc).await;
    let row = f.meeting(f.meeting_of_note("not_adhoc").await).await;
    assert_eq!(
        row.get::<Option<Uuid>, _>("owner_user_id"),
        Some(user(2).as_uuid())
    );
}

#[tokio::test]
async fn an_internal_one_to_one_is_a_private_import_with_category_one_on_one() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.event.as_mut().unwrap().invitees = vec![ADA.1, BEN.1];
    spec.attendees = vec![ADA, BEN];
    f.put_and_sync(&spec).await;
    let id = f.meeting_of_note("not_aaa").await;
    let row = f.meeting(id).await;
    assert_eq!(row.get::<String, _>("category"), "one_on_one");
    assert_eq!(row.get::<String, _>("record_decision"), "import_private");
    assert_eq!(
        row.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("one_on_one")
    );
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(
        (visibility.as_str(), class.as_deref()),
        ("restricted", Some("recordings.private"))
    );
}

#[tokio::test]
async fn a_manual_category_is_kept_across_imports() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    f.put_and_sync(&spec).await;
    let id = f.meeting_of_note("not_aaa").await;
    sqlx::query("UPDATE meetings.meeting SET category = 'company_wide', category_manual = true")
        .execute(f.test.admin())
        .await
        .unwrap();
    spec.updated = "2026-10-20T10:50:00Z";
    f.put_and_sync(&spec).await;
    assert_eq!(
        f.meeting(id).await.get::<String, _>("category"),
        "company_wide"
    );
}

#[tokio::test]
async fn speakers_are_attributed_by_the_adr_rules_and_linked_to_participants() {
    let f = Fx::new().await;
    let mut spec = NoteSpec::growth("not_aaa", "evt-1");
    spec.lines = vec![
        Line {
            who: Who::Mic,
            text: "Microphone line of the note-taker.",
            at: "2026-10-20T10:00:05Z",
            secs: 4,
        },
        Line {
            who: Who::Label("Speaker A"),
            text: "An anonymous voice.",
            at: "2026-10-20T10:00:15Z",
            secs: 4,
        },
        Line {
            who: Who::Named("Ben"),
            text: "First name only.",
            at: "2026-10-20T10:00:25Z",
            secs: 4,
        },
    ];
    f.put_and_sync(&spec).await;
    let rows = sqlx::query(
        "SELECT label, rule, participant_id FROM meetings.transcript_speaker ORDER BY label",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    let got: Vec<(String, String, bool)> = rows
        .iter()
        .map(|r| {
            (
                r.get("label"),
                r.get("rule"),
                r.get::<Option<Uuid>, _>("participant_id").is_some(),
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("Ada Example".to_owned(), "microphone".to_owned(), true),
            ("Ben Example".to_owned(), "granola_name".to_owned(), true),
            ("Speaker A".to_owned(), "label".to_owned(), false),
        ]
    );
}

// ---- classification before exposure (D3a) -----------------------------------------------------

async fn insights_state(f: &Fx, note: &str) -> String {
    f.meeting(f.meeting_of_note(note).await)
        .await
        .get("insights_state")
}

#[tokio::test]
async fn a_calendar_linked_note_with_no_connected_invitee_is_classified_at_once() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt-1")).await;
    let id = f.meeting_of_note("not_aaa").await;
    assert_ne!(
        insights_state(&f, "not_aaa").await,
        "awaiting_classification"
    );
    let (visibility, ..) = f.graph_acl(id).await;
    assert_eq!(visibility, "org");
    assert_eq!(f.count("process_run").await, 1);
}

#[tokio::test]
async fn a_connected_invitee_without_the_event_keeps_the_meeting_restricted_until_classified() {
    let f = Fx::new().await;
    f.presence.connect(true);
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt-1"))
        .await;
    let id = f.meeting_of_note("not_aaa").await;
    assert_eq!(
        insights_state(&f, "not_aaa").await,
        "awaiting_classification"
    );
    let (visibility, principals, class) = f.graph_acl(id).await;
    assert_eq!((visibility.as_str(), class), ("restricted", None));
    for u in [1, 2, 3] {
        assert!(principals.contains(&user(u).as_uuid()));
    }
    assert_eq!(f.count("process_run").await, 0, "no workflow while pending");
    assert_eq!(f.jobs_of("meetings.classify").await.len(), 1);
    // The held event still names no title while the meeting is pending.
    let held = &f.outbox("meetings.meeting.held").await[0];
    assert!(held.get("title").is_none_or(serde_json::Value::is_null));

    // The calendar event arrives: the classify job classifies it.
    f.presence.cache("evt-1");
    f.clock.advance(jiff::SignedDuration::from_mins(10));
    f.drain_jobs().await;
    assert_ne!(
        insights_state(&f, "not_aaa").await,
        "awaiting_classification"
    );
    let (visibility, principals, _) = f.graph_acl(id).await;
    assert_eq!(visibility, "org");
    assert!(principals.is_empty());
    assert_eq!(
        f.count("process_run").await,
        1,
        "the workflow starts once classified"
    );
}

#[tokio::test]
async fn a_pending_meeting_is_classified_from_the_note_alone_after_sixty_minutes() {
    let f = Fx::new().await;
    f.presence.connect(true);
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt-1"))
        .await;
    assert_eq!(
        insights_state(&f, "not_aaa").await,
        "awaiting_classification"
    );
    // The classify job snoozes every ten minutes; the drain moves the clock through them.
    f.drain_jobs().await;
    let id = f.meeting_of_note("not_aaa").await;
    assert_ne!(
        insights_state(&f, "not_aaa").await,
        "awaiting_classification"
    );
    let (visibility, ..) = f.graph_acl(id).await;
    assert_eq!(visibility, "org");
    let jobs = f.jobs_of("meetings.classify").await;
    assert_eq!(jobs.len(), 1);
    assert!(jobs[0].finished_at.is_some());
    let elapsed = jobs[0].finished_at.unwrap().as_jiff().as_second()
        - ts("2026-10-20T13:06:11Z").as_jiff().as_second();
    assert!(
        elapsed >= 3600,
        "classified only after the bound ({elapsed}s)"
    );
}

#[tokio::test]
async fn an_ad_hoc_note_is_classified_at_once_even_with_connected_calendars() {
    let f = Fx::new().await;
    f.presence.connect(true);
    let mut spec = NoteSpec::adhoc("not_adhoc");
    spec.attendees = vec![ADA, BEN, CLEO];
    f.put_and_sync(&spec).await;
    assert_ne!(
        insights_state(&f, "not_adhoc").await,
        "awaiting_classification"
    );
    assert!(f.jobs_of("meetings.classify").await.is_empty());
}

#[tokio::test]
async fn a_pending_meeting_stays_restricted_when_a_second_note_arrives() {
    let f = Fx::new().await;
    f.presence.connect(true);
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt-1"))
        .await;
    let mut ben = NoteSpec::growth("not_bbb", "evt-1");
    ben.owner = BEN;
    f.put_and_sync_now(&ben).await;
    assert_eq!(f.count("meeting").await, 1);
    assert_eq!(
        insights_state(&f, "not_aaa").await,
        "awaiting_classification"
    );
    assert_eq!(
        f.jobs_of("meetings.classify").await.len(),
        1,
        "one classify job per meeting"
    );
    let _ = json!(null);
}
