//! Retention (CC2a G5.8, plan D19): a daily job purges the content of meetings past their window,
//! keeping a tombstone, with a shorter window for candidate interviews.

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_meetings_api::MeetingsError;
use wrapt_meetings_api::dto::{ListMeetings, TranscriptQuery};

use super::support::ai::{growth_insights, no_topics, quiet_insights};
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;

/// Moves the meeting `months` months into the past (its end, the date retention counts from).
async fn age(f: &Fx, id: Uuid, months: i32) {
    sqlx::query(
        "UPDATE meetings.meeting SET \
           actual_start = $2::timestamptz - interval '30 minutes', actual_end = $2::timestamptz, \
           scheduled_start = $2::timestamptz - interval '30 minutes', scheduled_end = $2::timestamptz \
         WHERE id = $1",
    )
    .bind(id)
    .bind(wrapt_core::Timestamp::from_jiff(
        f.now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .checked_sub(jiff::Span::new().months(months))
            .unwrap()
            .timestamp(),
    ))
    .execute(f.test.admin())
    .await
    .unwrap();
}

async fn run(f: &Fx) -> u32 {
    f.expire_batch(200).await
}

/// The cutoffs of the sweeper rules with some windows changed: `(rule, months)`.
fn windows(f: &Fx, changes: &[(&str, i32)]) -> wrapt_privacy_api::Cutoffs {
    let mut cutoffs = f.cutoffs();
    for (rule, months) in changes {
        let before = f
            .now()
            .as_jiff()
            .to_zoned(jiff::tz::TimeZone::UTC)
            .checked_sub(jiff::Span::new().months(*months))
            .unwrap()
            .timestamp();
        cutoffs
            .before
            .insert((*rule).to_owned(), wrapt_core::Timestamp::from_jiff(before));
    }
    cutoffs
}

async fn two() -> (Fx, Uuid, Uuid) {
    let f = Fx::new().await;
    let old = f
        .process(&NoteSpec::growth("not_old", "evt-1"), growth_insights())
        .await;
    let recent = f
        .process(&NoteSpec::earlier("not_new", "evt-2"), quiet_insights())
        .await;
    (f, old, recent)
}

#[tokio::test]
async fn a_meeting_past_the_window_is_purged_and_kept_as_a_tombstone() {
    let (f, old, recent) = two().await;
    age(&f, old, 37).await;
    age(&f, recent, 35).await;
    assert_eq!(run(&f).await, 1);

    // The tombstone: the row, its title and date; no content.
    let row = f.meeting(old).await;
    assert_eq!(row.get::<String, _>("title"), "Fictional growth sync");
    assert!(
        row.get::<Option<wrapt_core::Timestamp>, _>("purged_at")
            .is_some()
    );
    assert!(
        row.get::<Option<wrapt_core::Timestamp>, _>("actual_end")
            .is_some()
    );
    let segments: i64 = f
        .scalar_i64(
            "SELECT count(*) FROM meetings.transcript_segment s JOIN meetings.transcript t \
             ON t.id = s.transcript_id WHERE t.meeting_id = $1",
            old,
        )
        .await;
    assert_eq!(segments, 0);
    assert_eq!(
        f.scalar_i64(
            "SELECT count(*) FROM meetings.decision WHERE meeting_id = $1",
            old
        )
        .await,
        0
    );
    assert_eq!(
        f.scalar_i64(
            "SELECT count(*) FROM meetings.action_item WHERE meeting_id = $1 AND text <> ''",
            old
        )
        .await,
        0
    );
    // The newer one is untouched.
    assert_eq!(
        f.meeting(recent)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("purged_at"),
        None
    );
    assert_eq!(
        f.scalar_i64(
            "SELECT count(*) FROM meetings.transcript_segment s JOIN meetings.transcript t \
             ON t.id = s.transcript_id WHERE t.meeting_id = $1",
            recent
        )
        .await,
        2
    );

    // What readers see: the title and date, no transcript; the event names no content.
    let ada = f.session(ADA, Role::Member);
    let listed = f.svc.list(&ada, ListMeetings::default()).await.unwrap();
    assert!(
        listed
            .items
            .iter()
            .any(|m| m.title == "Fictional growth sync")
    );
    assert_eq!(
        f.svc
            .transcript(&ada, "M-1", TranscriptQuery::default())
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    let events = f.outbox("meetings.meeting.updated").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["fields"], serde_json::json!(["expired"]));
    assert!(!events[0].to_string().to_lowercase().contains("pricing"));

    // Suggested tasks are withdrawn like after a skip.
    assert_eq!(f.tasks.dismissals.lock().unwrap().len(), 2);

    // A second run finds nothing to do, and a changed note does not bring the content back.
    assert_eq!(run(&f).await, 0);
    let mut again = NoteSpec::growth("not_old", "evt-1");
    again.updated = "2026-10-20T12:30:00Z";
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&again).await;
    assert_eq!(
        f.scalar_i64(
            "SELECT count(*) FROM meetings.transcript_segment s JOIN meetings.transcript t \
             ON t.id = s.transcript_id WHERE t.meeting_id = $1",
            old
        )
        .await,
        0
    );
    let _ = user(BEN);
}

#[tokio::test]
async fn a_candidate_interview_has_a_shorter_window_than_an_ordinary_meeting() {
    let (f, candidate, ordinary) = two().await;
    sqlx::query("UPDATE meetings.meeting SET category = 'candidate' WHERE id = $1")
        .bind(candidate)
        .execute(f.test.admin())
        .await
        .unwrap();
    age(&f, candidate, 7).await;
    age(&f, ordinary, 7).await;
    assert_eq!(run(&f).await, 1);
    assert!(
        f.meeting(candidate)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("purged_at")
            .is_some()
    );
    assert!(
        f.meeting(ordinary)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("purged_at")
            .is_none()
    );

    // At five months neither goes.
    let (f, candidate, _) = two().await;
    sqlx::query("UPDATE meetings.meeting SET category = 'candidate' WHERE id = $1")
        .bind(candidate)
        .execute(f.test.admin())
        .await
        .unwrap();
    age(&f, candidate, 5).await;
    assert_eq!(run(&f).await, 0);
}

#[tokio::test]
async fn the_windows_are_the_sweeper_cutoffs() {
    let (f, old, recent) = two().await;
    age(&f, old, 13).await;
    age(&f, recent, 11).await;
    assert_eq!(run(&f).await, 0, "the default is 36 months");
    let done = f
        .expire_with(windows(&f, &[("meetings.transcripts", 12)]))
        .await;
    assert_eq!(done.meetings_total(), 1);
    assert!(
        f.meeting(old)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("purged_at")
            .is_some()
    );
    assert!(
        f.meeting(recent)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("purged_at")
            .is_none()
    );
}

#[tokio::test]
async fn a_private_meeting_follows_its_own_window() {
    let f = Fx::new().await;
    let id = f
        .process(
            &NoteSpec::growth("not_p", "evt-1").titled("Fictional board prep [no-record]"),
            quiet_insights(),
        )
        .await;
    age(&f, id, 20).await;
    let done = f
        .expire_with(windows(&f, &[("meetings.private_transcripts", 18)]))
        .await;
    assert_eq!(done.meetings_total(), 1, "private: 18 months, standard: 36");
}

#[tokio::test]
async fn meetings_expire_job_removed_and_retention_settings_removed() {
    let f = Fx::new().await;
    // The privacy sweeper owns the schedule now: Meetings has no daily retention job and no
    // retention settings; the windows are the privacy retention overrides.
    let cx = f.cx();
    let mut tx = wrapt_db::Tx::begin(&f.deps.db, wrapt_db::Schema::new("meetings"), &cx)
        .await
        .unwrap();
    let queued = f
        .jobs
        .enqueue(
            &mut tx,
            wrapt_jobs::JobDraft::new("meetings.expire", &serde_json::json!({})),
        )
        .await;
    assert!(queued.is_err(), "the job kind meetings.expire is gone");
    tx.rollback().await.unwrap();
    for setting in wrapt_meetings::settings() {
        assert!(
            !setting.key().starts_with("meetings.retention."),
            "{}",
            setting.key()
        );
    }
}

#[tokio::test]
async fn a_removed_but_retained_meeting_is_purged_at_its_window_and_loses_its_class() {
    let f = Fx::new().await;
    let id = f
        .process(&NoteSpec::growth("not_old", "evt-1"), growth_insights())
        .await;
    f.svc
        .update_meeting(
            &f.session(ADA, Role::Member),
            "M-1",
            wrapt_meetings_api::dto::PatchMeeting {
                visibility: Some(wrapt_meetings_api::MeetingVisibility::Private),
                ..Default::default()
            },
            None,
        )
        .await
        .unwrap();
    f.notes
        .set("not_old", super::support::notes::Answer::NotFound);
    f.emit_synced_at("not_old", super::support::notes::ts("2026-10-20T11:30:00Z"))
        .await;
    f.drain_events().await;
    f.drain_jobs().await;
    age(&f, id, 37).await;
    assert_eq!(run(&f).await, 1, "the removed copy still counts as content");
    assert!(
        f.meeting(id)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("purged_at")
            .is_some()
    );
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!((visibility.as_str(), class), ("restricted", None));
    let counted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.capture WHERE status IN ('imported', 'removed')",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(counted, 0, "a purged meeting holds no content capture");
}

#[tokio::test]
async fn a_private_meeting_is_examined_although_the_batch_is_full_of_standard_ones_not_yet_due() {
    let f = Fx::new().await;
    let private = f
        .process(&NoteSpec::growth("not_priv", "evt-1"), growth_insights())
        .await;
    let standard: Vec<Uuid> = {
        let mut ids = Vec::new();
        for n in 0..3 {
            ids.push(
                f.process(
                    &NoteSpec::earlier(
                        Box::leak(format!("not_std{n}").into_boxed_str()),
                        Box::leak(format!("evt-{}", n + 2).into_boxed_str()),
                    ),
                    quiet_insights(),
                )
                .await,
            );
        }
        ids
    };
    let cutoffs = windows(
        &f,
        &[
            ("meetings.transcripts", 36),
            ("meetings.private_transcripts", 6),
        ],
    );
    sqlx::query(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
    )
    .bind(private)
    .execute(f.test.admin())
    .await
    .unwrap();
    age(&f, private, 12).await;
    for (i, id) in standard.iter().enumerate() {
        // Older than the private one, not yet past the standard window.
        age(&f, *id, 24 + i32::try_from(i).unwrap()).await;
    }
    let purged = wrapt_meetings::expire_with(&f.deps, &f.cx(), &cutoffs, 3)
        .await
        .unwrap()
        .meetings_total();
    assert_eq!(purged, 1);
    assert!(
        f.meeting(private)
            .await
            .get::<Option<wrapt_core::Timestamp>, _>("purged_at")
            .is_some()
    );
    for id in standard {
        assert!(
            f.meeting(id)
                .await
                .get::<Option<wrapt_core::Timestamp>, _>("purged_at")
                .is_none()
        );
    }
}
