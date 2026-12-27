//! The Recorder's shared-note coverage and media toolchain, and "Removed from Granola" (CC3 plan
//! D16, MTG-FR-86, MTG-FR-89).

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_meetings_api::dto::RecorderStatus;

use super::support::Fx;
use super::support::ai::growth_insights;
use super::support::google::Cal;
use super::support::notes::{Answer, NoteSpec, ts};

const ADA: u128 = 1;

async fn status(f: &Fx) -> RecorderStatus {
    f.svc
        .recorder(&f.session(ADA, Role::Member), None)
        .await
        .unwrap()
}

/// A Granola capture of `meeting`, first imported at `at`.
async fn capture(f: &Fx, meeting: Uuid, note: &str, at: &str) {
    sqlx::query(
        "INSERT INTO meetings.capture (id, meeting_id, provider, provider_ref, status, created_at, updated_at) \
         VALUES ($1, $2, 'granola', $3, 'imported', $4, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(meeting)
    .bind(note)
    .bind(ts(at))
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn meeting_of_event(f: &Fx, event: &str) -> Uuid {
    f.meeting_for_event(event)
        .await
        .unwrap_or_else(|| panic!("no meeting for {event}"))
}

fn day(d: u32) -> (String, String) {
    (
        format!("2026-10-{d:02}T10:00:00Z"),
        format!("2026-10-{d:02}T10:30:00Z"),
    )
}

fn cal(id: &str, d: u32) -> Cal {
    let (start, end) = day(d);
    Cal::new(id, &start, &end)
}

#[tokio::test]
async fn coverage_counts_eligible_and_covered_with_exclusions() {
    // The clock is 20 Oct 13:06. Eligible: ended between 24 hours and 30 days ago.
    let f = Fx::new().await;
    let mut private = cal("evt-private", 9);
    private.visibility = "private";
    let mut ada_ben_declined = cal("evt-declined", 10);
    ada_ben_declined.attendees = vec![
        ("ada@wrapt.example", "declined"),
        ("ben@wrapt.example", "declined"),
        ("pat@northwind.example", "accepted"),
    ];
    let mut partly_declined = cal("evt-partly", 11);
    partly_declined.attendees = vec![
        ("ada@wrapt.example", "declined"),
        ("ben@wrapt.example", "accepted"),
        ("pat@northwind.example", "accepted"),
    ];
    let mut outsiders = cal("evt-outsiders", 12).organised_by("pat@northwind.example");
    outsiders.attendees = vec![
        ("pat@northwind.example", "accepted"),
        ("sam@fabrikam.example", "accepted"),
    ];
    let events = vec![
        cal("evt-covered", 1),
        cal("evt-late", 2),
        cal("evt-none", 3),
        cal("evt-zoom", 4).zoom("123456789"),
        cal("evt-nolink", 5).no_conference(),
        cal("evt-cancelled", 6).cancelled(),
        cal("evt-deleted", 7),
        cal("evt-old", 8),
        private,
        ada_ben_declined,
        partly_declined,
        outsiders,
        {
            // Ended 7 hours ago: too recent to be judged.
            Cal::new("evt-recent", "2026-10-20T05:00:00Z", "2026-10-20T05:30:00Z")
        },
    ];
    for c in &events {
        f.cal(c).await;
    }
    // Nobody inside the company is on "evt-outsiders", whatever the calendar owner did.
    sqlx::query(
        "DELETE FROM meetings.participant WHERE internal \
         AND meeting_id = (SELECT id FROM meetings.meeting WHERE source_event_id = 'evt-outsiders')",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    // "evt-old" ended 40 days ago: move it out of the window.
    sqlx::query(
        "UPDATE meetings.meeting SET scheduled_start = scheduled_start - interval '40 days', \
           scheduled_end = scheduled_end - interval '40 days' WHERE source_event_id = 'evt-old'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();

    // Notes: covered within a day of the end (Meet, Zoom, and the partly declined one), one too
    // late, and notes on meetings that are not eligible do not count.
    capture(
        &f,
        meeting_of_event(&f, "evt-covered").await,
        "not_1",
        "2026-10-01T12:00:00Z",
    )
    .await;
    capture(
        &f,
        meeting_of_event(&f, "evt-late").await,
        "not_2",
        "2026-10-03T11:00:00Z",
    )
    .await;
    capture(
        &f,
        meeting_of_event(&f, "evt-zoom").await,
        "not_4",
        "2026-10-05T09:00:00Z",
    )
    .await;
    capture(
        &f,
        meeting_of_event(&f, "evt-partly").await,
        "not_5",
        "2026-10-11T10:40:00Z",
    )
    .await;
    capture(
        &f,
        meeting_of_event(&f, "evt-private").await,
        "not_6",
        "2026-10-09T10:40:00Z",
    )
    .await;

    let deleted = meeting_of_event(&f, "evt-deleted").await;
    let before = status(&f).await.coverage.expect("coverage");
    // evt-covered, evt-late, evt-none, evt-zoom, evt-deleted, evt-partly = 6 eligible;
    // covered: evt-covered, evt-zoom, evt-partly.
    assert_eq!(before.window_days, 30);
    assert_eq!((before.eligible, before.covered), (6, 3), "{before:?}");
    assert_eq!(before.share, Some(0.5));

    // A deleted meeting is not counted.
    sqlx::query("UPDATE meetings.meeting SET deleted_at = now() WHERE id = $1")
        .bind(deleted)
        .execute(f.test.admin())
        .await
        .unwrap();
    let after = status(&f).await.coverage.unwrap();
    assert_eq!((after.eligible, after.covered), (5, 3));
    assert_eq!(after.share, Some(0.6));

    // Content that left Granola is still content; a failed or skipped capture is not.
    sqlx::query("UPDATE meetings.capture SET status = 'removed', content_kept = true WHERE provider_ref = 'not_1'")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(status(&f).await.coverage.unwrap().covered, 3);
    sqlx::query("UPDATE meetings.capture SET status = 'failed', content_kept = false WHERE provider_ref = 'not_1'")
        .execute(f.test.admin())
        .await
        .unwrap();
    assert_eq!(status(&f).await.coverage.unwrap().covered, 2);

    // No eligible meeting at all: no share.
    sqlx::query("UPDATE meetings.meeting SET deleted_at = now()")
        .execute(f.test.admin())
        .await
        .unwrap();
    let none = status(&f).await.coverage.unwrap();
    assert_eq!((none.eligible, none.covered, none.share), (0, 0, None));
}

#[tokio::test]
async fn recorder_reports_media_toolchain() {
    let f = Fx::new().await;
    let toolchain = |s: RecorderStatus| s.media_toolchain.expect("toolchain");
    let none = toolchain(status(&f).await);
    assert_eq!((none.mode.as_str(), none.available), ("none", false));
    *f.files.toolchain.lock().unwrap() = Some(("docker".into(), true));
    let docker = toolchain(status(&f).await);
    assert_eq!((docker.mode.as_str(), docker.available), ("docker", true));
    *f.files.toolchain.lock().unwrap() = Some(("process".into(), false));
    let process = toolchain(status(&f).await);
    assert_eq!(
        (process.mode.as_str(), process.available),
        ("process", false)
    );
}

#[tokio::test]
async fn detail_source_removed_when_capture_removed_with_content_kept() {
    let f = Fx::new().await;
    let spec = NoteSpec::growth("not_aaa", "evt-1");
    f.process(&spec, growth_insights()).await;
    let ada = f.session(ADA, Role::Member);
    assert_eq!(f.svc.get(&ada, "M-1").await.unwrap().source_removed, None);

    // The note leaves Granola: the content stays, and the meeting says so.
    f.notes.set("not_aaa", Answer::NotFound);
    f.emit_synced_at("not_aaa", ts("2026-10-20T11:30:00Z"))
        .await;
    f.drain_events().await;
    f.drain_jobs().await;
    let at: wrapt_core::Timestamp = sqlx::query(
        "SELECT at FROM meetings.capture_event WHERE status = 'removed' ORDER BY at DESC LIMIT 1",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap()
    .get("at");
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    assert_eq!(detail.source_removed.as_ref().map(|r| r.at), Some(at));

    // Over the wire the member is optional and absent until it applies.
    let json = serde_json::to_value(&detail).unwrap();
    assert!(json["source_removed"]["at"].is_string(), "{json}");

    // A note removed before anything was imported kept no content: nothing to show.
    let g = Fx::new().await;
    g.process(&NoteSpec::growth("not_bbb", "evt-2"), growth_insights())
        .await;
    sqlx::query("UPDATE meetings.capture SET status = 'removed', content_kept = false")
        .execute(g.test.admin())
        .await
        .unwrap();
    let d = g
        .svc
        .get(&g.session(ADA, Role::Member), "M-1")
        .await
        .unwrap();
    assert_eq!(d.source_removed, None);
}

/// MTG-FR-89, review B5: "content is present" is `imported` or `content_kept`, so the reads that
/// need the content answer for a note that left Granola after it was imported.
#[tokio::test]
async fn transcript_readable_after_removed_from_granola_with_content_kept() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    let ada = f.session(ADA, Role::Member);
    let before = f
        .svc
        .transcript(&ada, "M-1", Default::default())
        .await
        .unwrap();
    assert!(!before.segments.is_empty());
    let summary = f.svc.get(&ada, "M-1").await.unwrap().summary;
    assert!(summary.is_some());

    f.notes.set("not_aaa", Answer::NotFound);
    f.emit_synced_at("not_aaa", ts("2026-10-20T11:30:00Z"))
        .await;
    f.drain_events().await;
    f.drain_jobs().await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM meetings.capture WHERE provider_ref = 'not_aaa'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "removed");

    let after = f
        .svc
        .transcript(&ada, "M-1", Default::default())
        .await
        .unwrap();
    assert_eq!(after.segments.len(), before.segments.len());
    // The summary of the kept note is still the meeting's summary.
    let detail = f.svc.get(&ada, "M-1").await.unwrap();
    assert_eq!(detail.summary, summary);

    // A removed note that kept nothing has no transcript to read.
    sqlx::query("UPDATE meetings.capture SET content_kept = false")
        .execute(f.test.admin())
        .await
        .unwrap();
    let err = f
        .svc
        .transcript(&ada, "M-1", Default::default())
        .await
        .unwrap_err();
    assert!(matches!(err, wrapt_meetings_api::MeetingsError::NotFound));
}
