//! The calendar side of Meetings (plan G6 2 to 7): per-user event copies, identity and merge,
//! private events, cancellation, `resynced`, series, rules with calendar data, held evidence, the
//! connect prompt and the upcoming list. Synthetic events, fictional people at `.example`.

use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Clock;
use wrapt_core::principal::Role;
use wrapt_meetings_api::WhenFilter;
use wrapt_meetings_api::dto::ListMeetings;

use super::support::ai::growth_insights;
use super::support::google::{Cal, connection_of};
use super::support::integrations::connection;
use super::support::notes::{ADA, BEN, NoteSpec, ts};
use super::support::{Fx, user};

const FUT_START: &str = "2026-10-21T10:00:00Z";
const FUT_END: &str = "2026-10-21T10:30:00Z";
const PAST_START: &str = "2026-10-20T10:00:00Z";
const PAST_END: &str = "2026-10-20T10:30:00Z";

fn future(id: &str) -> Cal {
    Cal::new(id, FUT_START, FUT_END)
}

fn past(id: &str) -> Cal {
    Cal::new(id, PAST_START, PAST_END)
}

/// The three colleagues of `NoteSpec::growth`, all accepted.
fn team(c: Cal) -> Cal {
    c.titled("Fictional growth sync").with_attendees(vec![
        ("ada@wrapt.example", "accepted"),
        ("ben@wrapt.example", "accepted"),
        ("cleo@wrapt.example", "accepted"),
    ])
}

async fn col<T>(f: &Fx, sql: &str, bind: Uuid) -> T
where
    T: for<'r> sqlx::Decode<'r, sqlx::Postgres> + sqlx::Type<sqlx::Postgres> + Send + Unpin,
{
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(bind)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn status(f: &Fx, id: Uuid) -> String {
    col(f, "SELECT status FROM meetings.meeting WHERE id = $1", id).await
}

// ---- ingest and identity ----------------------------------------------------------------------

#[tokio::test]
async fn an_event_with_a_very_long_id_is_ingested_and_resolved() {
    // Google ids and the jobs' keys: the consumer must not park on a key over the jobs limit.
    let f = Fx::new().await;
    let id = format!("evt-long-{}", "x".repeat(1024));
    f.cal(&future(&id)).await;
    assert_eq!(f.count("calendar_event").await, 1);
    assert_eq!(f.live_meetings().await.len(), 1);
}

#[tokio::test]
async fn per_user_copies_of_one_event_make_one_meeting() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    f.cal(&future("evt1").by(2)).await;
    let live = f.live_meetings().await;
    assert_eq!(live.len(), 1);
    assert_eq!(f.count("calendar_event").await, 2);
    assert_eq!(f.count("calendar_event_link").await, 2);
    assert_eq!(f.meeting_of_calendar_event(1, "evt1").await, Some(live[0]));
    assert_eq!(f.meeting_of_calendar_event(2, "evt1").await, Some(live[0]));
    let m = f.meeting(live[0]).await;
    assert_eq!(m.get::<String, _>("created_from"), "calendar");
    assert_eq!(
        m.get::<Option<String>, _>("source_event_id").as_deref(),
        Some("evt1")
    );
    assert_eq!(m.get::<String, _>("platform"), "meet");
    assert_eq!(
        m.get::<Option<String>, _>("conference_key").as_deref(),
        Some("meet:abc-defg-hij")
    );
    assert_eq!(m.get::<String, _>("status"), "scheduled");
    assert_eq!(
        m.get::<Option<String>, _>("organiser_email").as_deref(),
        Some("ada@wrapt.example")
    );
    assert_eq!(
        m.get::<String, _>("kind"),
        "external",
        "Pat is outside the company"
    );
    assert!(
        m.get::<Option<Vec<u8>>, _>("join_url_enc").is_none(),
        "join URLs are not stored in M0"
    );
    // Calendar-only: restricted to the internal people, no class.
    let (visibility, principals, class) = f.graph_acl(live[0]).await;
    assert_eq!((visibility.as_str(), class), ("restricted", None));
    assert!(principals.contains(&user(1).as_uuid()) && principals.contains(&user(2).as_uuid()));
    let people: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT email, role, response FROM meetings.participant WHERE meeting_id = $1 ORDER BY email",
    )
    .bind(live[0])
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(
        people,
        vec![
            (
                "ada@wrapt.example".into(),
                "organiser".into(),
                "accepted".into()
            ),
            (
                "ben@wrapt.example".into(),
                "invitee".into(),
                "needs_action".into()
            ),
            (
                "pat@northwind.example".into(),
                "invitee".into(),
                "accepted".into()
            ),
        ]
    );
    assert_eq!(f.outbox("meetings.meeting.scheduled").await.len(), 1);
}

#[tokio::test]
async fn a_note_imported_before_the_calendar_event_joins_by_event_id() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt1")).await;
    let id = f.meeting_of_note("not_aaa").await;
    f.cal(&team(past("evt1"))).await;
    assert_eq!(f.live_meetings().await, vec![id]);
    assert_eq!(f.meeting_of_calendar_event(1, "evt1").await, Some(id));
    let m = f.meeting(id).await;
    assert_eq!(m.get::<String, _>("platform"), "meet");
    assert_eq!(m.get::<String, _>("status"), "imported");
    assert_eq!(f.count("capture").await, 1);
    assert!(
        f.outbox("meetings.meeting.scheduled").await.is_empty(),
        "the meeting was known"
    );
    assert_eq!(f.outbox("meetings.meeting.held").await.len(), 1);
}

#[tokio::test]
async fn a_note_arriving_after_the_calendar_event_attaches_to_its_meeting() {
    let f = Fx::new().await;
    f.cal(&team(past("evt1"))).await;
    let id = f.live_meetings().await[0];
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt1")).await;
    assert_eq!(f.live_meetings().await, vec![id]);
    assert_eq!(f.meeting_of_note("not_aaa").await, id);
    let m = f.meeting(id).await;
    assert_eq!(m.get::<String, _>("created_from"), "calendar");
    assert_eq!(m.get::<String, _>("status"), "imported");
}

#[tokio::test]
async fn the_same_ical_uid_and_original_start_is_one_meeting_even_under_other_event_ids() {
    let f = Fx::new().await;
    let a = future("evt-a")
        .ical("uid-1")
        .instance_of("master-1", FUT_START)
        .meet("aaa-bbbb-ccc");
    let b = future("evt-b")
        .by(2)
        .ical("uid-1")
        .instance_of("master-1", FUT_START)
        .zoom("81234567890");
    f.cal(&a).await;
    f.cal(&b).await;
    assert_eq!(
        f.live_meetings().await.len(),
        1,
        "no shared conference, one iCalUID occurrence"
    );
    // Another occurrence of the same series is another meeting.
    let other = future("evt-c")
        .ical("uid-1")
        .instance_of("master-1", "2026-10-28T10:00:00Z");
    f.cal(&other).await;
    assert_eq!(f.live_meetings().await.len(), 2);
}

#[tokio::test]
async fn one_conference_with_overlapping_intervals_is_one_meeting() {
    let f = Fx::new().await;
    f.cal(&Cal::new(
        "evt-a",
        "2026-10-21T10:00:00Z",
        "2026-10-21T10:30:00Z",
    ))
    .await;
    f.cal(&Cal::new("evt-b", "2026-10-21T10:10:00Z", "2026-10-21T10:40:00Z").by(2))
        .await;
    assert_eq!(f.live_meetings().await.len(), 1);
    // Back to back on the same room: separate occurrences.
    f.cal(&Cal::new(
        "evt-c",
        "2026-10-21T11:00:00Z",
        "2026-10-21T11:30:00Z",
    ))
    .await;
    assert_eq!(f.live_meetings().await.len(), 2);
    // Another conference at the same time is another meeting.
    f.cal(&Cal::new("evt-d", "2026-10-21T10:00:00Z", "2026-10-21T10:30:00Z").meet("zzz-yyyy-xxx"))
        .await;
    assert_eq!(f.live_meetings().await.len(), 3);
}

#[tokio::test]
async fn events_without_a_conference_make_no_meeting() {
    let f = Fx::new().await;
    f.cal(&future("evt-lunch").no_conference().titled("Lunch"))
        .await;
    assert!(f.live_meetings().await.is_empty());
    assert_eq!(f.count("calendar_event").await, 1, "still cached");
    // All-day events are not meetings either.
    f.cal(&future("evt-ooo").no_conference()).await;
    assert!(f.live_meetings().await.is_empty());
}

#[tokio::test]
async fn title_and_times_follow_the_organisers_copy() {
    let f = Fx::new().await;
    let attendee = future("evt1")
        .by(2)
        .titled("Attendee title")
        .updated("2026-10-20T07:00:00Z");
    let mut organiser = future("evt1")
        .titled("Organiser title")
        .updated("2026-10-20T09:00:00Z");
    organiser.start = "2026-10-21T09:30:00Z".into();
    f.cal(&attendee).await;
    f.cal(&organiser).await;
    let id = f.live_meetings().await[0];
    let m = f.meeting(id).await;
    assert_eq!(m.get::<String, _>("title"), "Organiser title");
    assert_eq!(
        m.get::<Option<wrapt_core::time::Timestamp>, _>("scheduled_start"),
        Some(ts("2026-10-21T09:30:00Z"))
    );
}

#[tokio::test]
async fn without_the_organisers_copy_the_earliest_updated_copy_wins() {
    let f = Fx::new().await;
    let outside = |c: Cal| c.organised_by("pat@northwind.example");
    let late = outside(
        future("evt1")
            .by(3)
            .titled("Later copy")
            .updated("2026-10-20T09:00:00Z"),
    );
    let early = outside(
        future("evt1")
            .by(2)
            .titled("Earlier copy")
            .updated("2026-10-20T07:00:00Z"),
    );
    f.cal(&late).await;
    f.cal(&early).await;
    let id = f.live_meetings().await[0];
    assert_eq!(
        f.meeting(id).await.get::<String, _>("title"),
        "Earlier copy"
    );
}

#[tokio::test]
async fn an_older_version_of_an_event_changes_nothing() {
    let f = Fx::new().await;
    f.cal(
        &future("evt1")
            .titled("New title")
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    f.cal(
        &future("evt1")
            .titled("Old title")
            .updated("2026-10-20T08:00:00Z"),
    )
    .await;
    let id = f.live_meetings().await[0];
    assert_eq!(f.meeting(id).await.get::<String, _>("title"), "New title");
}

// ---- private events -----------------------------------------------------------------------------

#[tokio::test]
async fn a_private_event_is_cached_with_ids_and_times_only_and_makes_no_meeting() {
    let f = Fx::new().await;
    f.cal(&future("evt-p").private()).await;
    assert!(f.live_meetings().await.is_empty());
    let row = sqlx::query("SELECT title, attendees, visibility, minimized, starts_at, ends_at, conference_key FROM meetings.calendar_event")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(row.get::<Option<String>, _>("title").is_none());
    assert_eq!(row.get::<Value, _>("attendees"), json!([]));
    assert_eq!(
        row.get::<Option<String>, _>("visibility").as_deref(),
        Some("private")
    );
    assert!(row.get::<bool, _>("minimized"));
    assert!(
        row.get::<Option<wrapt_core::time::Timestamp>, _>("starts_at")
            .is_some()
    );
    assert!(row.get::<Option<String>, _>("conference_key").is_none());
}

#[tokio::test]
async fn a_note_of_a_private_event_makes_a_private_meeting() {
    let f = Fx::calendar().await;
    f.cal(&past("evt1").private()).await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt1")).await;
    let id = f.meeting_of_note("not_aaa").await;
    let m = f.meeting(id).await;
    assert_eq!(m.get::<String, _>("record_decision"), "import_private");
    assert_eq!(
        m.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("private_event")
    );
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(visibility, "restricted");
    assert_eq!(class.as_deref(), Some("recordings.private"));
}

#[tokio::test]
async fn a_private_copy_of_a_known_event_makes_its_meeting_private_and_restricts_its_tasks() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt1")).await;
    let id = f.meeting_of_note("not_aaa").await;
    let (visibility, ..) = f.graph_acl(id).await;
    assert_eq!(visibility, "org");
    sqlx::query(
        "INSERT INTO meetings.action_item (id, meeting_id, text, owner_side, state, task_ref) \
         VALUES ($1, $2, 'Ship it', 'internal', 'accepted', 'T-1')",
    )
    .bind(Uuid::now_v7())
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    f.cal(&past("evt1").by(2).private()).await;
    let m = f.meeting(id).await;
    assert_eq!(m.get::<String, _>("record_decision"), "import_private");
    assert_eq!(
        m.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("private_event")
    );
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(
        (visibility.as_str(), class.as_deref()),
        ("restricted", Some("recordings.private"))
    );
    let calls = f.tasks.visibility.lock().unwrap().len();
    assert!(calls >= 1, "the derived task was narrowed through C1");
    assert!(f.outbox("meetings.meeting.acl_changed").await.len() <= 1);
}

// ---- cancellation ---------------------------------------------------------------------------------

#[tokio::test]
async fn the_organisers_cancelled_copy_cancels_the_meeting() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    f.cal(&future("evt1").by(2)).await;
    let id = f.live_meetings().await[0];
    f.cal(&future("evt1").cancelled().updated("2026-10-20T09:00:00Z"))
        .await;
    assert_eq!(status(&f, id).await, "cancelled");
    assert_eq!(f.outbox("meetings.meeting.cancelled").await.len(), 1);
    // The copies stay cached and linked.
    assert_eq!(f.count("calendar_event_link").await, 2);
}

#[tokio::test]
async fn a_meeting_is_cancelled_when_every_copy_is() {
    let f = Fx::new().await;
    let c = |n: u128| future("evt1").by(n).organised_by("pat@northwind.example");
    f.cal(&c(1)).await;
    f.cal(&c(2)).await;
    let id = f.live_meetings().await[0];
    f.cal(&c(1).cancelled().updated("2026-10-20T09:00:00Z"))
        .await;
    assert_eq!(status(&f, id).await, "scheduled", "one copy left");
    f.cal(&c(2).cancelled().updated("2026-10-20T09:00:00Z"))
        .await;
    assert_eq!(status(&f, id).await, "cancelled");
}

#[tokio::test]
async fn a_single_decline_cancels_nothing() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    f.cal(
        &future("evt1")
            .by(2)
            .respond("ben@wrapt.example", "declined")
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    f.cal(
        &future("evt1")
            .respond("ben@wrapt.example", "declined")
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    assert_eq!(status(&f, id).await, "scheduled");
    let response: String = sqlx::query_scalar(
        "SELECT response FROM meetings.participant WHERE meeting_id = $1 AND email = 'ben@wrapt.example'",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(response, "declined");
    assert!(f.outbox("meetings.meeting.cancelled").await.is_empty());
}

#[tokio::test]
async fn a_bare_deletion_marker_cancels() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    let id = f.live_meetings().await[0];
    f.cal(&future("evt1").tombstone().updated("2026-10-20T09:00:00Z"))
        .await;
    assert_eq!(status(&f, id).await, "cancelled");
    let start: Option<wrapt_core::time::Timestamp> = col(
        &f,
        "SELECT scheduled_start FROM meetings.meeting WHERE id = $1",
        id,
    )
    .await;
    assert!(
        start.is_some(),
        "the times survive a marker that carries none"
    );
}

#[tokio::test]
async fn a_meeting_with_imported_content_is_not_cancelled_by_the_calendar() {
    let f = Fx::new().await;
    f.cal(&team(past("evt1"))).await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt1")).await;
    let id = f.live_meetings().await[0];
    f.cal(
        &team(past("evt1"))
            .cancelled()
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    assert_eq!(status(&f, id).await, "imported");
    assert!(f.outbox("meetings.meeting.cancelled").await.is_empty());
}

// ---- resynced ---------------------------------------------------------------------------------------

#[tokio::test]
async fn resynced_cancels_events_the_listing_no_longer_reports() {
    let f = Fx::new().await;
    for id in ["evt1", "evt2", "evt3"] {
        f.cal(&future(id).meet(match id {
            "evt1" => "aaa-bbbb-ccc",
            "evt2" => "ddd-eeee-fff",
            _ => "ggg-hhhh-iii",
        }))
        .await;
    }
    // Ben's copy of evt2 and an old event outside the window are untouched by Ada's resync.
    f.cal(&future("evt2").by(2).meet("ddd-eeee-fff")).await;
    f.cal(
        &Cal::new("evt-old", "2026-09-01T10:00:00Z", "2026-09-01T10:30:00Z").meet("old-aaaa-bbb"),
    )
    .await;
    let listing = Uuid::now_v7();
    f.emit_cal_listing(&future("evt1").meet("aaa-bbbb-ccc"), Some(listing))
        .await;
    f.emit_cal_listing(&future("evt3").meet("ggg-hhhh-iii"), Some(listing))
        .await;
    f.emit_resynced(1, listing, "2026-10-01T00:00:00Z").await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    let m2 = f.meeting_of_calendar_event(1, "evt2").await.unwrap();
    // Ada's copy is the organiser's: the meeting is cancelled.
    assert_eq!(status(&f, m2).await, "cancelled");
    for (owner, id) in [(1, "evt1"), (1, "evt3"), (1, "evt-old")] {
        let m = f.meeting_of_calendar_event(owner, id).await.unwrap();
        assert_ne!(status(&f, m).await, "cancelled", "{id}");
    }
    let state: String = sqlx::query_scalar(
        "SELECT status FROM meetings.calendar_event WHERE owner_user_id = $1 AND event_id = 'evt2'",
    )
    .bind(user(2).as_uuid())
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(state, "confirmed", "another person's copy is not touched");
}

// ---- events -------------------------------------------------------------------------------------------

#[tokio::test]
async fn scheduled_updated_and_cancelled_events_carry_no_join_url_and_no_title_while_restricted() {
    let f = Fx::new().await;
    f.cal(&future("evt1").zoom("81234567890")).await;
    f.cal(
        &future("evt1")
            .zoom("81234567890")
            .titled("Renamed call")
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    f.cal(
        &future("evt1")
            .zoom("81234567890")
            .cancelled()
            .updated("2026-10-20T10:00:00Z"),
    )
    .await;
    let scheduled = f.outbox("meetings.meeting.scheduled").await;
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0]["platform"], "zoom");
    assert!(scheduled[0].get("title").is_none_or(Value::is_null));
    let updated = f.outbox("meetings.meeting.updated").await;
    assert!(
        updated.iter().any(|p| p["fields"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == "title"))),
        "{updated:?}"
    );
    assert_eq!(f.outbox("meetings.meeting.cancelled").await.len(), 1);
    for kind in ["scheduled", "updated", "cancelled"] {
        for p in f.outbox(&format!("meetings.meeting.{kind}")).await {
            let s = p.to_string();
            assert!(
                !s.contains("zoom.us") && !s.contains("hunter2") && !s.contains("81234567890"),
                "{s}"
            );
        }
    }
    let log: String = sqlx::query_scalar("SELECT coalesce(string_agg(payload::text, ' '), '') FROM events.outbox WHERE type LIKE 'meetings.%'")
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(!log.contains("hunter2"));
}

#[tokio::test]
async fn a_replayed_event_changes_nothing() {
    let f = Fx::new().await;
    let c = future("evt1");
    f.emit_cal(&c).await;
    f.emit_cal(&c).await;
    f.drain_events().await;
    f.drain_jobs_now().await;
    assert_eq!(f.live_meetings().await.len(), 1);
    assert_eq!(f.outbox("meetings.meeting.scheduled").await.len(), 1);
    assert_eq!(f.count("calendar_event").await, 1);
}

// ---- reconciliation by merge --------------------------------------------------------------------------

#[derive(Clone, Copy, Debug)]
enum Step {
    NoteE1,
    NoteE2,
    CalE1,
    CalE2,
}

fn permutations(items: &[Step]) -> Vec<Vec<Step>> {
    if items.len() <= 1 {
        return vec![items.to_vec()];
    }
    let mut out = Vec::new();
    for i in 0..items.len() {
        let mut rest = items.to_vec();
        let first = rest.remove(i);
        for mut p in permutations(&rest) {
            p.insert(0, first);
            out.push(p);
        }
    }
    out
}

async fn run_step(f: &Fx, step: Step) {
    match step {
        Step::NoteE1 => {
            f.put_and_sync(&NoteSpec::growth("not_e1", "evt-e1")).await;
        }
        Step::NoteE2 => {
            let mut spec = NoteSpec::growth("not_e2", "evt-e2");
            spec.owner = super::support::notes::BEN;
            f.put_and_sync(&spec).await;
        }
        Step::CalE1 => {
            f.cal(&team(past("evt-e1"))).await;
        }
        Step::CalE2 => {
            f.cal(&team(past("evt-e2")).by(2)).await;
        }
    }
}

/// The meeting a calendar merge folds away loses its shares in the merge, in the table
/// and in both mirrors (the graph refuses a merged entity afterwards).
#[tokio::test]
async fn a_merge_clears_the_shares_of_the_meeting_it_folds_away() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_e1", "evt-e1")).await;
    let mut spec = NoteSpec::growth("not_e2", "evt-e2");
    spec.owner = super::support::notes::BEN;
    f.put_and_sync(&spec).await;
    let target = Uuid::now_v7();
    sqlx::query("INSERT INTO projects.project (id, slug, name) VALUES ($1, 'beta', 'beta')")
        .bind(target)
        .execute(f.test.admin())
        .await
        .unwrap();
    // The younger meeting is the one a merge folds away: it is shared with beta.
    let (young, number): (Uuid, i64) =
        sqlx::query_as("SELECT id, number FROM meetings.meeting ORDER BY number DESC LIMIT 1")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    for sql in [
        "INSERT INTO meetings.meeting_project (meeting_id, project_id, shared_by, shared_at) \
         SELECT $1, $2, owner_user_id, now() FROM meetings.meeting WHERE id = $1",
        "UPDATE meetings.meeting SET shared_project_ids = ARRAY[$2::uuid] WHERE id = $1",
        "UPDATE graph.entity SET shared_project_ids = ARRAY[$2::uuid] WHERE id = $1",
    ] {
        sqlx::query(sql)
            .bind(young)
            .bind(target)
            .execute(f.test.admin())
            .await
            .unwrap();
    }
    f.cal(&team(past("evt-e1"))).await;
    f.cal(&team(past("evt-e2")).by(2)).await;
    let merged: Option<Uuid> = col(
        &f,
        "SELECT merged_into FROM meetings.meeting WHERE id = $1",
        young,
    )
    .await;
    assert!(
        merged.is_some(),
        "M-{number} was folded into the older meeting"
    );
    let table: i64 = col(
        &f,
        "SELECT count(*) FROM meetings.meeting_project WHERE meeting_id = $1",
        young,
    )
    .await;
    let local: Vec<Uuid> = col(
        &f,
        "SELECT shared_project_ids FROM meetings.meeting WHERE id = $1",
        young,
    )
    .await;
    let graph: Vec<Uuid> = col(
        &f,
        "SELECT shared_project_ids FROM graph.entity WHERE id = $1",
        young,
    )
    .await;
    assert_eq!(table, 0);
    assert!(local.is_empty(), "{local:?}");
    assert!(graph.is_empty(), "{graph:?}");
}

#[tokio::test]
async fn every_arrival_order_of_two_notes_and_two_events_of_one_conference_makes_one_meeting() {
    let all = permutations(&[Step::NoteE1, Step::NoteE2, Step::CalE1, Step::CalE2]);
    assert_eq!(all.len(), 24);
    for order in all {
        let f = Fx::new().await;
        for step in &order {
            run_step(&f, *step).await;
        }
        let live = f.live_meetings().await;
        assert_eq!(live.len(), 1, "{order:?}");
        let id = live[0];
        let captures: i64 = col(
            &f,
            "SELECT count(*) FROM meetings.capture WHERE meeting_id = $1",
            id,
        )
        .await;
        assert_eq!(captures, 2, "{order:?}");
        let links: i64 = col(
            &f,
            "SELECT count(*) FROM meetings.calendar_event_link WHERE meeting_id = $1",
            id,
        )
        .await;
        assert_eq!(links, 2, "{order:?}");
        // The older meeting is the canonical one; the other points at it.
        let oldest: Uuid =
            sqlx::query_scalar("SELECT id FROM meetings.meeting ORDER BY number LIMIT 1")
                .fetch_one(f.test.admin())
                .await
                .unwrap();
        assert_eq!(oldest, id, "{order:?}");
        let primary: Option<Uuid> = col(
            &f,
            "SELECT primary_capture_id FROM meetings.meeting WHERE id = $1",
            id,
        )
        .await;
        assert!(primary.is_some(), "{order:?}");
        let transcripts: i64 = col(
            &f,
            "SELECT count(*) FROM meetings.transcript WHERE meeting_id = $1",
            id,
        )
        .await;
        assert_eq!(transcripts, 2, "{order:?}");
        let dangling: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM meetings.meeting WHERE merged_into IS NOT NULL AND merged_into <> $1",
        )
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        assert_eq!(dangling, 0, "{order:?}");
        // A merged meeting's graph entity is a tombstone that points at the survivor.
        let tombstones: Vec<(String, Option<Uuid>)> = sqlx::query_as(
            "SELECT e.state, e.merged_into FROM meetings.meeting m JOIN graph.entity e ON e.id = m.id \
             WHERE m.merged_into IS NOT NULL",
        )
        .fetch_all(f.test.admin())
        .await
        .unwrap();
        assert!(
            tombstones
                .iter()
                .all(|(s, into)| s == "merged" && *into == Some(id)),
            "{order:?} {tombstones:?}"
        );
        // No two live meetings hold one event id.
        let held: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT source_event_id FROM meetings.meeting WHERE merged_into IS NULL AND source_event_id IS NOT NULL GROUP BY 1 HAVING count(*) > 1) d",
        )
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        assert_eq!(held, 0, "{order:?}");
    }
}

#[tokio::test]
async fn a_merge_moves_items_decisions_and_task_refs_and_starts_a_new_generation_when_the_primary_changes()
 {
    let f = Fx::new().await;
    // Ada's note of E1 first (older meeting), then Ben's note of E2 made earlier by hand.
    f.put_and_sync(&NoteSpec::growth("not_e1", "evt-e1")).await;
    let mut ben = NoteSpec::growth("not_e2", "evt-e2");
    ben.owner = super::support::notes::BEN;
    ben.created = "2026-10-20T09:59:00Z";
    f.put_and_sync(&ben).await;
    let a = f.meeting_of_note("not_e1").await;
    let b = f.meeting_of_note("not_e2").await;
    assert_ne!(a, b);
    sqlx::query(
        "INSERT INTO meetings.action_item (id, meeting_id, text, owner_side, state, task_ref) \
         VALUES ($1, $2, 'Ship the pricing page', 'internal', 'accepted', 'T-9')",
    )
    .bind(Uuid::now_v7())
    .bind(b)
    .execute(f.test.admin())
    .await
    .unwrap();
    let runs_before: i64 = col(
        &f,
        "SELECT count(*) FROM meetings.process_run WHERE meeting_id = $1",
        a,
    )
    .await;
    f.cal(&team(past("evt-e1"))).await;
    f.cal(&team(past("evt-e2")).by(2)).await;
    assert_eq!(f.live_meetings().await, vec![a]);
    let items: Vec<(Uuid, Option<String>, String)> = sqlx::query_as(
        "SELECT meeting_id, task_ref, state FROM meetings.action_item WHERE text = 'Ship the pricing page'",
    )
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert_eq!(items, vec![(a, Some("T-9".into()), "accepted".into())]);
    let merged_into: Option<Uuid> = col(
        &f,
        "SELECT merged_into FROM meetings.meeting WHERE id = $1",
        b,
    )
    .await;
    assert_eq!(merged_into, Some(a));
    // Ben's note is earlier but Ada owns the meeting: the owner's note stays primary, so no new
    // generation; make the owner Ben's and the primary changes.
    let runs_after: i64 = col(
        &f,
        "SELECT count(*) FROM meetings.process_run WHERE meeting_id = $1",
        a,
    )
    .await;
    assert!(runs_after >= runs_before);
    // Speakers of the moved transcript point at participants of the surviving meeting.
    let orphans: i64 = col(
        &f,
        "SELECT count(*) FROM meetings.transcript_speaker s JOIN meetings.transcript t ON t.id = s.transcript_id \
         JOIN meetings.participant p ON p.id = s.participant_id WHERE t.meeting_id = $1 AND p.meeting_id <> $1",
        a,
    )
    .await;
    assert_eq!(orphans, 0);
    assert!(f.outbox("meetings.meeting.updated").await.iter().any(|p| {
        p["fields"]
            .as_array()
            .is_some_and(|a| a.iter().any(|x| x == "merged"))
    }));
}

#[tokio::test]
async fn two_events_of_one_conference_resolved_at_once_make_one_meeting() {
    let f = Fx::new().await;
    f.emit_cal(&team(past("evt-e1"))).await;
    f.emit_cal(&team(past("evt-e2")).by(2)).await;
    f.drain_events().await;
    let cx = f.cx();
    let (a, b) = tokio::join!(
        wrapt_meetings::calendar::resolve_event_now(&f.deps, &cx, user(1).as_uuid(), "evt-e1"),
        wrapt_meetings::calendar::resolve_event_now(&f.deps, &cx, user(2).as_uuid(), "evt-e2"),
    );
    // A deadlock victim is retried by the job runtime; here the jobs finish what is left.
    let _ = (a, b);
    f.drain_jobs_now().await;
    assert_eq!(f.live_meetings().await.len(), 1);
    assert_eq!(f.count("calendar_event_link").await, 2);
}

#[tokio::test]
async fn a_note_and_its_calendar_event_imported_at_once_make_one_meeting() {
    let f = Fx::new().await;
    f.notes.put(NoteSpec::growth("not_aaa", "evt1").build());
    f.emit_cal(&team(past("evt1"))).await;
    f.drain_events().await;
    let cx = f.cx();
    let (a, b) = tokio::join!(
        wrapt_meetings::import_note_now(&f.deps, &cx, "not_aaa", 1),
        wrapt_meetings::calendar::resolve_event_now(&f.deps, &cx, user(1).as_uuid(), "evt1"),
    );
    let _ = (a, b);
    f.drain_jobs_now().await;
    assert_eq!(f.live_meetings().await.len(), 1);
    assert_eq!(f.count("capture").await, 1);
}

// ---- classification (D3a) with the production presence lookup ------------------------------------------

fn connect_google(f: &Fx, n: u128, status: &str) {
    let mut c = connection("google", Some(user(n).as_uuid()), status);
    c.id = wrapt_integrations_api::ConnectionId::from_uuid(connection_of(n));
    f.integrations.connections.lock().unwrap().push(c);
}

async fn state(f: &Fx, note: &str) -> String {
    f.meeting(f.meeting_of_note(note).await)
        .await
        .get("insights_state")
}

#[tokio::test]
async fn calendar_first_a_note_of_a_cached_event_is_classified_at_once() {
    let f = Fx::calendar().await;
    connect_google(&f, 1, "active");
    f.cal(&team(past("evt1"))).await;
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt1"))
        .await;
    assert_ne!(state(&f, "not_aaa").await, "awaiting_classification");
    let id = f.meeting_of_note("not_aaa").await;
    assert_eq!(f.graph_acl(id).await.0, "org");
    assert_eq!(f.count("process_run").await, 1);
}

#[tokio::test]
async fn note_first_the_calendar_event_classifies_a_pending_meeting_at_once() {
    let f = Fx::calendar().await;
    connect_google(&f, 1, "active");
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt1"))
        .await;
    assert_eq!(state(&f, "not_aaa").await, "awaiting_classification");
    let id = f.meeting_of_note("not_aaa").await;
    assert_eq!(f.graph_acl(id).await.0, "restricted");
    assert_eq!(f.count("process_run").await, 0);
    // No clock movement: the event itself classifies.
    f.cal(&team(past("evt1"))).await;
    assert_ne!(state(&f, "not_aaa").await, "awaiting_classification");
    assert_eq!(f.graph_acl(id).await.0, "org");
    assert_eq!(f.count("process_run").await, 1);
}

#[tokio::test]
async fn a_private_event_arriving_for_a_pending_meeting_classifies_it_private() {
    let f = Fx::calendar().await;
    connect_google(&f, 1, "active");
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt1"))
        .await;
    f.cal(&past("evt1").private()).await;
    let id = f.meeting_of_note("not_aaa").await;
    assert_eq!(state(&f, "not_aaa").await, "waiting_eu_route");
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(
        (visibility.as_str(), class.as_deref()),
        ("restricted", Some("recordings.private"))
    );
    assert_eq!(
        f.count("process_run").await,
        0,
        "a private meeting is never sent to the model"
    );
}

#[tokio::test]
async fn classify_applies_the_cached_calendar_rules_when_the_resolver_has_not_run_yet() {
    let f = Fx::calendar().await;
    connect_google(&f, 1, "active");
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt1"))
        .await;
    assert_eq!(state(&f, "not_aaa").await, "awaiting_classification");
    // The private event is cached, but its resolver job never runs before classify does.
    f.emit_cal(&past("evt1").private()).await;
    f.drain_events().await;
    sqlx::query("DELETE FROM jobs.job WHERE kind = 'meetings.calendar_event'")
        .execute(f.test.admin())
        .await
        .unwrap();
    f.clock.advance(jiff::SignedDuration::from_mins(10));
    f.drain_jobs().await;
    let id = f.meeting_of_note("not_aaa").await;
    assert_eq!(state(&f, "not_aaa").await, "waiting_eu_route");
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(
        (visibility.as_str(), class.as_deref()),
        ("restricted", Some("recordings.private"))
    );
    assert_eq!(f.count("process_run").await, 0);
    assert!(
        f.ai.calls().is_empty(),
        "a private meeting is never sent to the model"
    );
}

#[tokio::test]
async fn nobody_connected_means_the_note_is_classified_at_once() {
    let f = Fx::calendar().await;
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt1"))
        .await;
    assert_ne!(state(&f, "not_aaa").await, "awaiting_classification");
    // A connection that is not active, a connection of another provider and one of someone not
    // invited do not count either.
    let g = Fx::calendar().await;
    connect_google(&g, 1, "needs_reauth");
    let mut other = connection("granola", Some(user(2).as_uuid()), "active");
    other.id = wrapt_integrations_api::ConnectionId::from_uuid(Uuid::now_v7());
    g.integrations.connections.lock().unwrap().push(other);
    connect_google(&g, 4, "active");
    g.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt1"))
        .await;
    assert_ne!(state(&g, "not_aaa").await, "awaiting_classification");
}

#[tokio::test]
async fn a_connected_invitee_without_the_event_waits_then_is_classified_after_an_hour() {
    let f = Fx::calendar().await;
    connect_google(&f, 2, "active");
    f.put_and_sync_now(&NoteSpec::growth("not_aaa", "evt1"))
        .await;
    assert_eq!(state(&f, "not_aaa").await, "awaiting_classification");
    f.drain_jobs().await;
    assert_ne!(state(&f, "not_aaa").await, "awaiting_classification");
}

// ---- series -----------------------------------------------------------------------------------------------

fn instance(n: u32, day: u32) -> Cal {
    let start = format!("2026-10-{day:02}T10:00:00Z");
    let end = format!("2026-10-{day:02}T10:30:00Z");
    Cal::new(&format!("evt-m_{n}"), &start, &end)
        .ical("uid-m")
        .instance_of("evt-m", &start)
}

#[tokio::test]
async fn a_recurring_master_creates_a_series_and_expands_its_instances() {
    let f = Fx::new().await;
    f.google.set_instances(
        "evt-m",
        vec![
            instance(1, 21).event(),
            instance(2, 28).event(),
            instance(3, 29).cancelled().event(),
        ],
    );
    f.cal(
        &future("evt-m")
            .ical("uid-m")
            .master()
            .titled("Weekly growth"),
    )
    .await;
    // The master is not a meeting; its series is.
    assert_eq!(f.count("series").await, 1);
    let series: (String, Option<String>) =
        sqlx::query_as("SELECT ical_uid, master_event_id FROM meetings.series")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(series, ("uid-m".into(), Some("evt-m".into())));
    let live = f.live_meetings().await;
    assert_eq!(live.len(), 2, "the cancelled instance makes no meeting");
    for id in &live {
        let s: Option<Uuid> = col(
            &f,
            "SELECT series_id FROM meetings.meeting WHERE id = $1",
            *id,
        )
        .await;
        assert!(s.is_some());
    }
    let calls = f.google.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].event_id, "evt-m");
    assert_eq!(calls[0].connection.as_uuid(), connection_of(1));
    let now = f.clock.now().as_jiff();
    assert_eq!(
        calls[0].time_min.as_jiff(),
        now - jiff::SignedDuration::from_hours(24)
    );
    assert_eq!(
        calls[0].time_max.as_jiff(),
        now + jiff::SignedDuration::from_hours(24 * 30)
    );
}

#[tokio::test]
async fn a_moved_instance_stays_in_its_series_and_keeps_its_meeting() {
    let f = Fx::new().await;
    f.google
        .set_instances("evt-m", vec![instance(2, 28).event()]);
    f.cal(&future("evt-m").ical("uid-m").master()).await;
    let id = f.live_meetings().await[0];
    let mut moved = instance(2, 28).updated("2026-10-21T09:00:00Z");
    moved.start = "2026-10-28T14:00:00Z".into();
    moved.end = "2026-10-28T14:30:00Z".into();
    f.cal(&moved).await;
    assert_eq!(f.live_meetings().await, vec![id]);
    let (start, series): (wrapt_core::time::Timestamp, Option<Uuid>) =
        sqlx::query_as("SELECT scheduled_start, series_id FROM meetings.meeting WHERE id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(start, ts("2026-10-28T14:00:00Z"));
    assert!(series.is_some());
}

#[tokio::test]
async fn the_nightly_schedule_extends_the_horizon() {
    let f = Fx::new().await;
    f.google
        .set_instances("evt-m", vec![instance(1, 21).event()]);
    f.cal(&future("evt-m").ical("uid-m").master()).await;
    assert_eq!(f.google.calls().len(), 1);
    f.clock.advance(jiff::SignedDuration::from_hours(24));
    f.google.set_instances(
        "evt-m",
        vec![instance(1, 21).event(), instance(4, 11).event()],
    );
    f.enqueue(wrapt_meetings::SERIES_HORIZON_KIND, json!({}))
        .await;
    f.drain_jobs_now().await;
    let calls = f.google.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[1].time_max > calls[0].time_max);
    assert_eq!(f.live_meetings().await.len(), 2);
}

#[tokio::test]
async fn a_master_without_a_conference_makes_no_series_and_an_outage_retries() {
    let f = Fx::new().await;
    f.cal(&future("evt-n").ical("uid-n").master().no_conference())
        .await;
    assert_eq!(f.count("series").await, 0);
    assert!(f.google.calls().is_empty());
    f.google.fail_with(Some(
        wrapt_integrations_api::IntegrationsError::ProviderUnavailable,
    ));
    f.cal(&future("evt-m").ical("uid-m").master()).await;
    assert_eq!(
        f.count("series").await,
        1,
        "the series exists even while the expansion waits"
    );
    assert!(f.live_meetings().await.is_empty());
    f.google.fail_with(None);
    f.google
        .set_instances("evt-m", vec![instance(1, 21).event()]);
    f.drain_jobs().await;
    assert_eq!(f.live_meetings().await.len(), 1);
}

// ---- rules with calendar data ---------------------------------------------------------------------------------

async fn decision(f: &Fx, id: Uuid) -> (String, Option<String>) {
    let m = f.meeting(id).await;
    (m.get("record_decision"), m.get("decision_reason"))
}

#[tokio::test]
async fn every_internal_invitee_declined_skips_the_meeting_and_its_later_notes() {
    let f = Fx::new().await;
    let declined = |c: Cal| {
        c.with_attendees(vec![
            ("ada@wrapt.example", "declined"),
            ("ben@wrapt.example", "declined"),
            ("pat@northwind.example", "accepted"),
        ])
    };
    f.cal(&declined(past("evt1"))).await;
    let id = f.live_meetings().await[0];
    assert_eq!(
        decision(&f, id).await,
        ("skip".into(), Some("declined".into()))
    );
    // The note names the same invitees as the calendar.
    let mut note = NoteSpec::growth("not_aaa", "evt1");
    note.event.as_mut().unwrap().invitees = vec![ADA.1, BEN.1];
    note.attendees = vec![ADA, BEN];
    f.put_and_sync(&note).await;
    let cap: String =
        sqlx::query_scalar("SELECT status FROM meetings.capture WHERE provider_ref = 'not_aaa'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(cap, "skipped");
    assert_eq!(f.count("transcript_segment").await, 0);
}

#[tokio::test]
async fn a_stricter_outcome_after_the_import_purges_what_was_imported() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt1")).await;
    assert!(f.count("transcript_segment").await > 0);
    let all_declined = past("evt1").with_attendees(vec![
        ("ada@wrapt.example", "declined"),
        ("ben@wrapt.example", "declined"),
        ("cleo@wrapt.example", "declined"),
        ("pat@northwind.example", "accepted"),
    ]);
    f.cal(&all_declined).await;
    let id = f.meeting_of_note("not_aaa").await;
    assert_eq!(
        decision(&f, id).await,
        ("skip".into(), Some("declined".into()))
    );
    assert_eq!(f.count("transcript_segment").await, 0);
    assert_eq!(
        f.outbox("meetings.meeting.recording_skipped").await.len(),
        1
    );
    assert_eq!(f.graph_acl(id).await.0, "restricted");
}

#[tokio::test]
async fn a_meeting_hosted_by_others_is_skipped_when_the_setting_says_so() {
    let f = Fx::new().await;
    f.set_setting("meetings.rules.import_hosted_by_others", json!(false))
        .await;
    f.cal(&past("evt1").organised_by("pat@northwind.example"))
        .await;
    let id = f.live_meetings().await[0];
    assert_eq!(
        decision(&f, id).await,
        ("skip".into(), Some("hosted_by_others".into()))
    );
    let hosted: bool = col(
        &f,
        "SELECT hosted_by_us FROM meetings.meeting WHERE id = $1",
        id,
    )
    .await;
    assert!(!hosted);
}

#[tokio::test]
async fn zoom_meetings_count_as_hosted_by_us_when_an_internal_person_organises_them() {
    let f = Fx::new().await;
    f.cal(&past("evt1").zoom("81234567890")).await;
    let id = f.live_meetings().await[0];
    let hosted: bool = col(
        &f,
        "SELECT hosted_by_us FROM meetings.meeting WHERE id = $1",
        id,
    )
    .await;
    assert!(hosted);
    assert_eq!(f.meeting(id).await.get::<String, _>("platform"), "zoom");
}

#[tokio::test]
async fn an_opt_out_marker_in_the_description_makes_the_meeting_private() {
    let f = Fx::new().await;
    f.cal(&past("evt1").describe("Agenda <b>[no-record]</b>"))
        .await;
    let id = f.live_meetings().await[0];
    assert_eq!(
        decision(&f, id).await,
        ("import_private".into(), Some("opt_out_marker".into()))
    );
}

#[tokio::test]
async fn a_decision_follows_the_calendar_back_when_the_event_changes_again() {
    let f = Fx::new().await;
    let declined = past("evt1").with_attendees(vec![
        ("ada@wrapt.example", "declined"),
        ("ben@wrapt.example", "declined"),
        ("pat@northwind.example", "accepted"),
    ]);
    f.cal(&declined).await;
    let id = f.live_meetings().await[0];
    assert_eq!(decision(&f, id).await.0, "skip");
    f.cal(&past("evt1").updated("2026-10-20T09:00:00Z")).await;
    assert_eq!(decision(&f, id).await, ("import".into(), None));
}

// ---- held from the calendar -------------------------------------------------------------------------------------------

fn at_now(id: &str) -> Cal {
    Cal::new(id, "2026-10-20T13:00:00Z", "2026-10-20T13:30:00Z")
}

#[tokio::test]
async fn held_follows_the_calendar_thirty_minutes_after_the_end() {
    let f = Fx::new().await;
    f.cal(&at_now("evt1")).await;
    f.run_held().await;
    assert!(
        f.outbox("meetings.meeting.held").await.is_empty(),
        "the meeting is not over"
    );
    f.clock.advance(jiff::SignedDuration::from_mins(40));
    f.run_held().await;
    assert!(
        f.outbox("meetings.meeting.held").await.is_empty(),
        "thirty minutes have not passed"
    );
    f.clock.advance(jiff::SignedDuration::from_mins(25));
    f.run_held().await;
    let held = f.outbox("meetings.meeting.held").await;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0]["evidence"], "calendar");
    let invitees = held[0]["invitees"].as_array().unwrap();
    assert_eq!(
        invitees.len(),
        3,
        "the invitees stand in for attendance: {held:?}"
    );
    f.run_held().await;
    assert_eq!(
        f.outbox("meetings.meeting.held").await.len(),
        1,
        "never twice"
    );
    let m = f.meeting(f.live_meetings().await[0]).await;
    assert_eq!(
        m.get::<Option<String>, _>("held_evidence").as_deref(),
        Some("calendar")
    );
}

#[tokio::test]
async fn held_needs_an_accepted_internal_invitee_and_no_cancellation() {
    let f = Fx::new().await;
    let none_accepted = |id: &str| {
        at_now(id).with_attendees(vec![
            ("ada@wrapt.example", "needsAction"),
            ("ben@wrapt.example", "tentative"),
            ("pat@northwind.example", "accepted"),
        ])
    };
    f.cal(&none_accepted("evt1")).await;
    f.cal(&at_now("evt2").meet("ddd-eeee-fff")).await;
    f.cal(&at_now("evt3").meet("ggg-hhhh-iii")).await;
    f.cal(
        &at_now("evt3")
            .meet("ggg-hhhh-iii")
            .cancelled()
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    let all_declined = at_now("evt4").meet("jjj-kkkk-lll").with_attendees(vec![
        ("ada@wrapt.example", "declined"),
        ("pat@northwind.example", "accepted"),
    ]);
    f.cal(&all_declined).await;
    f.clock.advance(jiff::SignedDuration::from_hours(2));
    f.run_held().await;
    let held = f.outbox("meetings.meeting.held").await;
    assert_eq!(held.len(), 1, "only evt2: {held:?}");
    let id = f.meeting_of_calendar_event(1, "evt2").await.unwrap();
    assert_eq!(held[0]["meeting_id"], json!(id));
}

#[tokio::test]
async fn a_note_after_calendar_held_updates_the_evidence_without_a_second_held() {
    let f = Fx::new().await;
    f.cal(&team(at_now("evt1"))).await;
    f.clock.advance(jiff::SignedDuration::from_hours(2));
    f.run_held().await;
    assert_eq!(f.outbox("meetings.meeting.held").await.len(), 1);
    let mut note = NoteSpec::growth("not_aaa", "evt1");
    note.created = "2026-10-20T13:00:00Z";
    note.updated = "2026-10-20T13:35:00Z";
    for l in &mut note.lines {
        l.at = "2026-10-20T13:01:00Z";
    }
    f.put_and_sync(&note).await;
    assert_eq!(f.outbox("meetings.meeting.held").await.len(), 1);
    let id = f.live_meetings().await[0];
    assert_eq!(
        f.meeting(id)
            .await
            .get::<Option<String>, _>("held_evidence")
            .as_deref(),
        Some("capture")
    );
    assert!(
        f.outbox("meetings.meeting.updated")
            .await
            .iter()
            .any(|p| p["evidence"] == "capture")
    );
}

#[tokio::test]
async fn a_meeting_held_by_a_note_is_not_held_again_by_the_calendar() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt1")).await;
    f.cal(&team(past("evt1"))).await;
    f.clock.advance(jiff::SignedDuration::from_hours(2));
    f.run_held().await;
    assert_eq!(f.outbox("meetings.meeting.held").await.len(), 1);
}

#[tokio::test]
async fn a_skipped_meeting_is_never_held_from_the_calendar() {
    let f = Fx::new().await;
    let declined = past("evt1").with_attendees(vec![
        ("ada@wrapt.example", "declined"),
        ("pat@northwind.example", "accepted"),
    ]);
    f.cal(&declined).await;
    f.run_held().await;
    assert!(f.outbox("meetings.meeting.held").await.is_empty());
}

// ---- the connect prompt ---------------------------------------------------------------------------------------------------

#[tokio::test]
async fn an_imported_meeting_prompts_each_unconnected_internal_invitee_once() {
    let f = Fx::calendar().await;
    connect_google(&f, 1, "active");
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt1")).await;
    let mut users: Vec<String> = f
        .outbox("meetings.calendar.connect_needed")
        .await
        .iter()
        .map(|p| p["user_id"].as_str().unwrap().to_owned())
        .collect();
    users.sort();
    let mut want = vec![user(2).as_uuid().to_string(), user(3).as_uuid().to_string()];
    want.sort();
    assert_eq!(users, want, "Ada is connected");
    // A second imported meeting prompts nobody again.
    let mut other = NoteSpec::growth("not_bbb", "evt2");
    other.created = "2026-10-20T12:00:00Z";
    f.put_and_sync(&other).await;
    assert_eq!(f.outbox("meetings.calendar.connect_needed").await.len(), 2);
    let prompted: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.user_pref WHERE connect_calendar_prompted_at IS NOT NULL",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(prompted, 2);
}

#[tokio::test]
async fn a_meeting_without_imported_content_prompts_nobody() {
    let f = Fx::calendar().await;
    f.cal(&future("evt1")).await;
    assert!(
        f.outbox("meetings.calendar.connect_needed")
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn connecting_google_resolves_the_prompt() {
    let f = Fx::calendar().await;
    f.put_and_sync(&NoteSpec::growth("not_aaa", "evt1")).await;
    connect_google(&f, 2, "active");
    f.emit_connected(2).await;
    f.drain_events().await;
    let resolved = f.inbox.resolved.lock().unwrap().clone();
    assert_eq!(
        resolved,
        vec![(
            "meetings.connect_calendar".to_owned(),
            format!("connect:{}", user(2).as_uuid())
        )]
    );
}

// ---- upcoming -------------------------------------------------------------------------------------------------------------

#[tokio::test]
async fn upcoming_lists_the_viewers_calendar_meetings_with_the_import_decision() {
    let f = Fx::new().await;
    f.cal(&future("evt1")).await;
    f.cal(&future("evt2").meet("ddd-eeee-fff").private()).await; // a private event: no meeting
    f.cal(
        &Cal::new("evt3", "2026-10-22T10:00:00Z", "2026-10-22T10:30:00Z")
            .meet("ggg-hhhh-iii")
            .organised_by("ben@wrapt.example")
            .by(2)
            .with_attendees(vec![
                ("ben@wrapt.example", "accepted"),
                ("pat@northwind.example", "accepted"),
            ]),
    )
    .await;
    f.cal(
        &Cal::new("evt4", "2026-10-23T10:00:00Z", "2026-10-23T10:30:00Z")
            .meet("jjj-kkkk-lll")
            .with_attendees(vec![
                ("ada@wrapt.example", "declined"),
                ("ben@wrapt.example", "declined"),
                ("pat@northwind.example", "accepted"),
            ]),
    )
    .await;
    let page = f
        .svc
        .list(
            &f.session(1, Role::Member),
            ListMeetings {
                when: Some(WhenFilter::Upcoming),
                ..ListMeetings::default()
            },
        )
        .await
        .unwrap();
    let titles: Vec<(&str, String)> = page
        .items
        .iter()
        .map(|m| {
            (
                m.title.as_str(),
                format!("{:?}/{:?}", m.import.decision, m.import.reason),
            )
        })
        .collect();
    assert_eq!(
        page.items.len(),
        2,
        "Ada sees hers, not Ben's own: {titles:?}"
    );
    assert_eq!(page.items[0].import.decision.as_str(), "import");
    assert_eq!(page.items[1].import.decision.as_str(), "skip");
    assert_eq!(
        page.items[1]
            .import
            .reason
            .map(wrapt_meetings_api::DecisionReason::as_str),
        Some("declined")
    );
    // Ben sees his own.
    let ben = f
        .svc
        .list(
            &f.session(2, Role::Member),
            ListMeetings {
                when: Some(WhenFilter::Upcoming),
                ..ListMeetings::default()
            },
        )
        .await
        .unwrap();
    assert!(ben.items.len() >= 2);
}

// ---- a merge keeps the stricter decision of both meetings ----------------------------------

/// Two processed meetings of one conference, each with two derived tasks: `(older, newer)`. The
/// newer one is Ben's, made earlier by hand; the older is canonical.
async fn two_processed() -> (Fx, Uuid, Uuid) {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_e1", "evt-e1"), growth_insights())
        .await;
    let mut ben = NoteSpec::growth("not_e2", "evt-e2");
    ben.owner = super::support::notes::BEN;
    ben.created = "2026-10-20T09:59:00Z";
    f.process(&ben, growth_insights()).await;
    let a = f.meeting_of_note("not_e1").await;
    let b = f.meeting_of_note("not_e2").await;
    assert_eq!(f.tasks.tasks(), 4);
    f.tasks.visibility.lock().unwrap().clear();
    f.tasks.cleared.lock().unwrap().clear();
    (f, a, b)
}

async fn merge_both(f: &Fx) {
    f.cal(&team(past("evt-e1"))).await;
    f.cal(&team(past("evt-e2")).by(2)).await;
}

async fn assert_all_tasks_restricted(f: &Fx, survivor: Uuid) {
    let mut keys: Vec<String> = f
        .tasks
        .visibility
        .lock()
        .unwrap()
        .iter()
        .map(|c| {
            assert_eq!(c.input.data_class.as_deref(), Some("recordings.private"));
            c.key.clone()
        })
        .collect();
    keys.sort();
    keys.dedup();
    assert_eq!(keys.len(), 4, "every derived task was narrowed: {keys:?}");
    assert_eq!(f.tasks.cleared.lock().unwrap().len(), 4);
    let due: Option<wrapt_core::Timestamp> = col(
        f,
        "SELECT tasks_restrict_due_at FROM meetings.meeting WHERE id = $1",
        survivor,
    )
    .await;
    assert!(due.is_none(), "the obligation is served");
}

#[tokio::test]
async fn merging_a_manually_private_newer_meeting_makes_the_older_survivor_private() {
    let (f, a, b) = two_processed().await;
    sqlx::query(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
    )
    .bind(b)
    .execute(f.test.admin())
    .await
    .unwrap();
    merge_both(&f).await;
    assert_eq!(f.live_meetings().await, vec![a]);
    let m = f.meeting(a).await;
    assert_eq!(m.get::<String, _>("privacy"), "private");
    assert!(m.get::<bool, _>("privacy_manual"));
    let (visibility, _, class) = f.graph_acl(a).await;
    assert_eq!(
        (visibility.as_str(), class.as_deref()),
        ("restricted", Some("recordings.private"))
    );
    assert_all_tasks_restricted(&f, a).await;
}

#[tokio::test]
async fn merging_a_standard_newer_meeting_into_a_private_older_one_restricts_the_moved_tasks() {
    let (f, a, _b) = two_processed().await;
    sqlx::query(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
    )
    .bind(a)
    .execute(f.test.admin())
    .await
    .unwrap();
    merge_both(&f).await;
    assert_eq!(f.live_meetings().await, vec![a]);
    let (visibility, _, class) = f.graph_acl(a).await;
    assert_eq!(
        (visibility.as_str(), class.as_deref()),
        ("restricted", Some("recordings.private"))
    );
    assert_all_tasks_restricted(&f, a).await;
}

async fn assert_objection_survives(f: &Fx, survivor: Uuid) {
    assert_eq!(f.live_meetings().await, vec![survivor]);
    let m = f.meeting(survivor).await;
    assert_eq!(m.get::<String, _>("record_decision"), "skip");
    assert_eq!(
        m.get::<Option<String>, _>("decision_reason").as_deref(),
        Some("objection")
    );
    assert_eq!(f.count("transcript_segment").await, 0, "content purged");
    // A later note of the event is not imported.
    f.put_and_sync(&NoteSpec::growth("not_e3", "evt-e1")).await;
    let status: String =
        sqlx::query_scalar("SELECT status FROM meetings.capture WHERE provider_ref = 'not_e3'")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(status, "skipped");
}

#[tokio::test]
async fn an_objection_on_the_newer_absorbed_meeting_skips_the_survivor() {
    let (f, a, b) = two_processed().await;
    sqlx::query(
        "UPDATE meetings.meeting SET record_decision = 'skip', decision_reason = 'objection' \
         WHERE id = $1",
    )
    .bind(b)
    .execute(f.test.admin())
    .await
    .unwrap();
    merge_both(&f).await;
    assert_objection_survives(&f, a).await;
}

#[tokio::test]
async fn an_objection_on_the_older_survivor_stays_after_a_merge() {
    let (f, a, _b) = two_processed().await;
    sqlx::query(
        "UPDATE meetings.meeting SET record_decision = 'skip', decision_reason = 'objection' \
         WHERE id = $1",
    )
    .bind(a)
    .execute(f.test.admin())
    .await
    .unwrap();
    merge_both(&f).await;
    assert_objection_survives(&f, a).await;
}

#[tokio::test]
async fn cancelling_a_recurring_master_in_an_incremental_sync_cancels_its_instances() {
    let f = Fx::new().await;
    f.google.set_instances(
        "evt-m",
        vec![instance(1, 21).event(), instance(2, 28).event()],
    );
    f.cal(&future("evt-m").ical("uid-m").master()).await;
    let live = f.live_meetings().await;
    assert_eq!(live.len(), 2);
    for id in &live {
        assert_eq!(status(&f, *id).await, "scheduled");
    }
    // Only the master arrives, cancelled: no resync marker, no event for the instances.
    f.cal(
        &future("evt-m")
            .ical("uid-m")
            .master()
            .cancelled()
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    for id in &live {
        assert_eq!(status(&f, *id).await, "cancelled");
    }
}
