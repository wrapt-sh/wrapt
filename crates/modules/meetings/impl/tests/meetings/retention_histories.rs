//! Retention of the personal histories in Meetings (retention plan D6): a purged meeting's
//! participants are blanked, and cached calendar events that no meeting uses go after their
//! window. Fictional people at `.example`.

use serde_json::json;
use sqlx::Row;
use uuid::Uuid;
use wrapt_core::Timestamp;
use wrapt_privacy_api::{Cutoffs, LegalHolds, PrivacyHandler};

use super::support::ai::growth_insights;
use super::support::google::Cal;
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const CALENDAR_EVENT: &str = "meetings.calendar_event";

fn days_before(f: &Fx, days: i64) -> Timestamp {
    Timestamp::from_jiff(f.now().as_jiff() - jiff::SignedDuration::from_hours(24 * days))
}

/// The cutoffs of the default windows, holds as given, and the calendar window when `days` is set.
fn cutoffs(f: &Fx, holds: &[Uuid], calendar_days: Option<i64>) -> Cutoffs {
    let mut c = f.cutoffs();
    c.holds = LegalHolds::new(holds.iter().copied());
    if let Some(days) = calendar_days {
        c.before
            .insert(CALENDAR_EVENT.to_owned(), days_before(f, days));
    }
    c
}

async fn expire(f: &Fx, holds: &[Uuid], calendar_days: Option<i64>) {
    f.handler()
        .expire(&f.pcx(holds), &cutoffs(f, holds, calendar_days))
        .await
        .unwrap();
}

/// A meeting ended 40 months ago, with an internal and an external participant.
async fn old_meeting(f: &Fx, note: &'static str, event: &'static str) -> Uuid {
    let id = f
        .process(&NoteSpec::growth(note, event), growth_insights())
        .await;
    sqlx::query(
        "UPDATE meetings.meeting SET actual_start = $2 - interval '30 minutes', actual_end = $2, \
           scheduled_start = $2 - interval '30 minutes', scheduled_end = $2 WHERE id = $1",
    )
    .bind(id)
    .bind(days_before(f, 40 * 31))
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE meetings.transcript_speaker SET participant_id = NULL WHERE transcript_id IN \
         (SELECT id FROM meetings.transcript WHERE meeting_id = $1)",
    )
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query("DELETE FROM meetings.participant WHERE meeting_id = $1")
        .bind(id)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.add_participant(id, "Ada Example", "ada@wrapt.example", Some(1), true)
        .await;
    f.add_participant(id, "Pat Outsider", "pat@northwind.example", None, false)
        .await;
    sqlx::query(
        "UPDATE meetings.participant SET person_name = 'Pat Outsider', person_ref = 'P-7', \
           external_key = 'k' WHERE meeting_id = $1 AND NOT internal",
    )
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    id
}

struct Person {
    name: String,
    email: Option<String>,
    person_name: Option<String>,
    person_ref: Option<String>,
    external_key: Option<String>,
    user_id: Option<Uuid>,
    internal: bool,
    role: String,
}

async fn people(f: &Fx, id: Uuid) -> Vec<Person> {
    sqlx::query(
        "SELECT display_name, email, person_name, person_ref, external_key, user_id, internal, role \
         FROM meetings.participant WHERE meeting_id = $1 ORDER BY internal DESC",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| Person {
        name: r.get(0),
        email: r.get(1),
        person_name: r.get(2),
        person_ref: r.get(3),
        external_key: r.get(4),
        user_id: r.get(5),
        internal: r.get(6),
        role: r.get(7),
    })
    .collect()
}

fn assert_blank(people: &[Person]) {
    assert_eq!(people.len(), 2);
    for p in people {
        assert!(p.email.is_none() && p.person_name.is_none(), "{}", p.name);
        assert!(p.person_ref.is_none() && p.external_key.is_none());
        assert!(!p.name.contains("Example") && !p.name.contains("Outsider"));
        assert_eq!(p.role, "invitee", "the role stays");
    }
    assert_eq!(people[0].user_id, Some(user(1).as_uuid()), "staff id stays");
    assert!(people[0].internal && !people[1].internal);
}

fn assert_untouched(people: &[Person]) {
    assert_eq!(people.len(), 2);
    assert_eq!(people[0].name, "Ada Example");
    assert_eq!(people[1].email.as_deref(), Some("pat@northwind.example"));
    assert_eq!(people[1].person_ref.as_deref(), Some("P-7"));
    assert_eq!(people[1].external_key.as_deref(), Some("k"));
}

async fn purged(f: &Fx, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT purged_at IS NOT NULL FROM meetings.meeting WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_purged_meetings_participants_are_blanked_and_the_staff_id_stays() {
    let f = Fx::new().await;
    let id = old_meeting(&f, "not_a", "evt-1").await;
    assert_untouched(&people(&f, id).await);
    expire(&f, &[], None).await;
    assert!(purged(&f, id).await);
    assert_blank(&people(&f, id).await);
}

#[tokio::test]
async fn a_meeting_not_yet_purged_keeps_its_participants() {
    let f = Fx::new().await;
    let id = old_meeting(&f, "not_a", "evt-1").await;
    // Young: ended yesterday.
    sqlx::query("UPDATE meetings.meeting SET actual_end = $2, scheduled_end = $2 WHERE id = $1")
        .bind(id)
        .bind(days_before(&f, 1))
        .execute(f.test.admin())
        .await
        .unwrap();
    expire(&f, &[], None).await;
    assert!(!purged(&f, id).await);
    assert_untouched(&people(&f, id).await);
}

#[tokio::test]
async fn a_held_meetings_participants_stay() {
    let f = Fx::new().await;
    let id = old_meeting(&f, "not_a", "evt-1").await;
    expire(&f, &[id], None).await;
    assert!(!purged(&f, id).await);
    assert_untouched(&people(&f, id).await);
    // The catch-up skips a held meeting that was purged earlier.
    sqlx::query("UPDATE meetings.meeting SET purged_at = $2 WHERE id = $1")
        .bind(id)
        .bind(days_before(&f, 5))
        .execute(f.test.admin())
        .await
        .unwrap();
    expire(&f, &[id], None).await;
    assert_untouched(&people(&f, id).await);
    expire(&f, &[], None).await;
    assert_blank(&people(&f, id).await);
}

#[tokio::test]
async fn the_catch_up_blanks_a_meeting_purged_before_the_change_and_is_idempotent() {
    let f = Fx::new().await;
    let id = old_meeting(&f, "not_a", "evt-1").await;
    // Purged by the old code: purged_at set, participants untouched.
    sqlx::query("UPDATE meetings.meeting SET purged_at = $2 WHERE id = $1")
        .bind(id)
        .bind(days_before(&f, 30))
        .execute(f.test.admin())
        .await
        .unwrap();
    expire(&f, &[], None).await;
    assert_blank(&people(&f, id).await);
    let first: Vec<(String, Option<String>)> = people(&f, id)
        .await
        .into_iter()
        .map(|p| (p.name, p.email))
        .collect();
    expire(&f, &[], None).await;
    let second: Vec<(String, Option<String>)> = people(&f, id)
        .await
        .into_iter()
        .map(|p| (p.name, p.email))
        .collect();
    assert_eq!(first, second);
    // A pseudonymized participant keeps its "External participant #n" label.
    sqlx::query(
        "UPDATE meetings.participant SET display_name = 'External participant #3', \
           external_n = 3 WHERE meeting_id = $1 AND NOT internal",
    )
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    expire(&f, &[], None).await;
    let names: Vec<String> = people(&f, id).await.into_iter().map(|p| p.name).collect();
    assert!(names.contains(&"External participant #3".to_owned()));
}

// ---- unlinked calendar events ----

async fn event_count(f: &Fx, event: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM meetings.calendar_event WHERE event_id = $1")
        .bind(event)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

fn event(id: &str, day: &str) -> Cal {
    Cal::new(id, &format!("{day}T10:00:00Z"), &format!("{day}T10:30:00Z")).no_conference()
}

const OLD: &str = "2026-03-02";
const YOUNG: &str = "2026-10-10";

#[tokio::test]
async fn an_old_unlinked_event_goes_and_a_young_one_stays() {
    let f = Fx::new().await;
    f.cal(&event("evt-old", OLD)).await;
    f.cal(&event("evt-young", YOUNG)).await;
    assert_eq!(event_count(&f, "evt-old").await, 1);
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "evt-old").await, 0);
    assert_eq!(event_count(&f, "evt-young").await, 1);
}

#[tokio::test]
async fn an_event_without_an_end_stays() {
    let f = Fx::new().await;
    f.cal(&event("evt-day", OLD)).await;
    sqlx::query("UPDATE meetings.calendar_event SET ends_at = NULL WHERE event_id = 'evt-day'")
        .execute(f.test.admin())
        .await
        .unwrap();
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "evt-day").await, 1);
}

#[tokio::test]
async fn an_old_linked_event_stays() {
    let f = Fx::new().await;
    f.cal(&event("evt-linked", OLD).meet("abc-defg-hij")).await;
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.calendar_event_link l \
         JOIN meetings.calendar_event e ON e.id = l.calendar_event_id WHERE e.event_id = 'evt-linked'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(linked, 1, "the fixture is linked to a meeting");
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "evt-linked").await, 1);
}

#[tokio::test]
async fn an_erasure_locked_event_stays_and_a_resync_keeps_it_erased() {
    let f = Fx::new().await;
    f.cal(&event("evt-erased", OLD).titled("Fictional kickoff"))
        .await;
    sqlx::query(
        "UPDATE meetings.calendar_event SET erasure_locked_at = $1, title = 'Erased', \
           attendees = '[]', organiser_email = NULL WHERE event_id = 'evt-erased'",
    )
    .bind(f.now())
    .execute(f.test.admin())
    .await
    .unwrap();
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "evt-erased").await, 1);
    f.cal(
        &event("evt-erased", OLD)
            .titled("Fictional kickoff again")
            .updated("2026-10-21T08:00:00Z"),
    )
    .await;
    let (title, attendees): (String, serde_json::Value) = sqlx::query_as(
        "SELECT title, attendees FROM meetings.calendar_event WHERE event_id = 'evt-erased'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    assert_eq!(title, "Erased");
    assert_eq!(attendees, json!([]));
}

#[tokio::test]
async fn an_old_active_recurring_master_stays_and_the_series_keeps_expanding() {
    let f = Fx::new().await;
    let instance = |n: u32, day: u32| {
        let start = format!("2026-10-{day:02}T10:00:00Z");
        let end = format!("2026-10-{day:02}T10:30:00Z");
        Cal::new(&format!("evt-m_{n}"), &start, &end)
            .ical("uid-m")
            .instance_of("evt-m", &start)
    };
    f.google
        .set_instances("evt-m", vec![instance(1, 21).event()]);
    f.cal(
        &Cal::new("evt-m", "2026-03-02T10:00:00Z", "2026-03-02T10:30:00Z")
            .ical("uid-m")
            .master(),
    )
    .await;
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "evt-m").await, 1, "the master stays");
    let calls = f.google.calls().len();
    f.clock.advance(jiff::SignedDuration::from_hours(24));
    f.google.set_instances(
        "evt-m",
        vec![instance(1, 21).event(), instance(4, 28).event()],
    );
    f.enqueue(wrapt_meetings::SERIES_HORIZON_KIND, json!({}))
        .await;
    f.drain_jobs_now().await;
    assert!(
        f.google.calls().len() > calls,
        "the nightly run expanded the series"
    );
    assert_eq!(f.live_meetings().await.len(), 2);
}

#[tokio::test]
async fn a_cancelled_old_master_goes() {
    let f = Fx::new().await;
    f.cal(
        &Cal::new("evt-c", "2026-03-02T10:00:00Z", "2026-03-02T10:30:00Z")
            .ical("uid-c")
            .master()
            .no_conference(),
    )
    .await;
    sqlx::query("UPDATE meetings.calendar_event SET status = 'cancelled' WHERE event_id = 'evt-c'")
        .execute(f.test.admin())
        .await
        .unwrap();
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "evt-c").await, 0);
}

#[tokio::test]
async fn zero_days_keeps_every_event() {
    let f = Fx::new().await;
    f.cal(&event("evt-old", OLD)).await;
    // The sweeper hands over no cutoff for a rule whose horizon is "keep".
    expire(&f, &[], None).await;
    assert_eq!(event_count(&f, "evt-old").await, 1);
}

// ---- all-day events: counted from their last day ----

/// The calendar date `days` days before the fixture clock's date (UTC).
fn date_ago(f: &Fx, days: i64) -> jiff::civil::Date {
    let today = f.now().as_jiff().to_zoned(jiff::tz::TimeZone::UTC).date();
    today.checked_sub(jiff::Span::new().days(days)).unwrap()
}

/// An all-day event whose last day is `last_ago` days ago and which spans `span` days.
fn all_day(f: &Fx, id: &str, last_ago: i64, span: i64) -> Cal {
    let last = date_ago(f, last_ago);
    let first = last.checked_sub(jiff::Span::new().days(span - 1)).unwrap();
    let end = last.checked_add(jiff::Span::new().days(1)).unwrap();
    Cal::all_day(id, &first.to_string(), &end.to_string())
}

async fn ends_on(f: &Fx, event: &str) -> Option<jiff::civil::Date> {
    let d: Option<String> =
        sqlx::query_scalar("SELECT ends_on::text FROM meetings.calendar_event WHERE event_id = $1")
            .bind(event)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    d.map(|d| d.parse().unwrap())
}

async fn expire_with(f: &Fx, cutoff: Timestamp) {
    let mut c = f.cutoffs();
    c.before.insert(CALENDAR_EVENT.to_owned(), cutoff);
    f.handler().expire(&f.pcx(&[]), &c).await.unwrap();
}

#[tokio::test]
async fn an_all_day_event_goes_after_its_last_day_and_a_recent_one_stays() {
    let f = Fx::new().await;
    f.cal(&all_day(&f, "ad-old", 182, 1)).await;
    f.cal(&all_day(&f, "ad-young", 179, 1)).await;
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "ad-old").await, 0);
    assert_eq!(event_count(&f, "ad-young").await, 1);
}

#[tokio::test]
async fn an_all_day_event_a_day_past_the_window_goes_with_the_clock_fixed_at_13_06() {
    let f = Fx::new().await;
    f.cal(&all_day(&f, "ad-181", 181, 1)).await;
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "ad-181").await, 0);
}

#[tokio::test]
async fn the_all_day_boundary_is_the_end_of_the_last_day_plus_36_hours() {
    let f = Fx::new().await;
    f.cal(&all_day(&f, "ad-edge", 200, 1)).await;
    let last = ends_on(&f, "ad-edge").await.unwrap();
    let due = last
        .at(0, 0, 0, 0)
        .to_zoned(jiff::tz::TimeZone::UTC)
        .unwrap()
        .timestamp()
        + jiff::SignedDuration::from_hours(36);
    let at = |secs: i64| Timestamp::from_jiff(due + jiff::SignedDuration::from_secs(secs));
    expire_with(&f, at(-60)).await;
    assert_eq!(event_count(&f, "ad-edge").await, 1, "a minute early");
    expire_with(&f, at(0)).await;
    assert_eq!(
        event_count(&f, "ad-edge").await,
        1,
        "the boundary is strict"
    );
    expire_with(&f, at(60)).await;
    assert_eq!(event_count(&f, "ad-edge").await, 0, "a minute late");
}

#[tokio::test]
async fn a_multi_day_all_day_event_counts_from_its_last_day() {
    let f = Fx::new().await;
    // 190 to 182 days ago: the exclusive end date is 181 days ago.
    f.cal(&all_day(&f, "ad-long-old", 182, 9)).await;
    // Started 200 days ago, still ran until 179 days ago.
    f.cal(&all_day(&f, "ad-long-young", 179, 22)).await;
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "ad-long-old").await, 0);
    assert_eq!(event_count(&f, "ad-long-young").await, 1);
}

#[tokio::test]
async fn an_old_all_day_row_with_a_link_a_lock_or_a_live_master_stays() {
    let f = Fx::new().await;
    // An all-day event makes no meeting on its own: link it to the meeting of a recent timed one.
    f.cal(&event("t-meeting", &date_ago(&f, 2).to_string()).meet("abc-defg-hij"))
        .await;
    f.cal(&all_day(&f, "ad-linked", 300, 1)).await;
    sqlx::query(
        "INSERT INTO meetings.calendar_event_link (calendar_event_id, meeting_id) \
         SELECT a.id, l.meeting_id FROM meetings.calendar_event a, meetings.calendar_event t \
           JOIN meetings.calendar_event_link l ON l.calendar_event_id = t.id \
         WHERE a.event_id = 'ad-linked' AND t.event_id = 't-meeting'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    f.cal(&all_day(&f, "ad-locked", 300, 1)).await;
    f.cal(&all_day(&f, "ad-master", 300, 1).ical("uid-ad").master())
        .await;
    f.cal(&all_day(&f, "ad-cmaster", 300, 1).ical("uid-adc").master())
        .await;
    sqlx::query(
        "UPDATE meetings.calendar_event SET erasure_locked_at = $1 WHERE event_id = 'ad-locked'",
    )
    .bind(f.now())
    .execute(f.test.admin())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE meetings.calendar_event SET status = 'cancelled' WHERE event_id = 'ad-cmaster'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "ad-linked").await, 1);
    assert_eq!(event_count(&f, "ad-locked").await, 1);
    assert_eq!(event_count(&f, "ad-master").await, 1);
    assert_eq!(event_count(&f, "ad-cmaster").await, 0);
}

#[tokio::test]
async fn an_old_all_day_row_without_a_date_stays() {
    let f = Fx::new().await;
    f.cal(&all_day(&f, "ad-undated", 300, 1)).await;
    sqlx::query(
        "UPDATE meetings.calendar_event SET ends_on = NULL, ends_on_of = NULL \
         WHERE event_id = 'ad-undated'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "ad-undated").await, 1);
}

#[tokio::test]
async fn the_ingest_stores_the_last_day_and_a_rewrite_follows_the_event() {
    let f = Fx::new().await;
    f.cal(&Cal::all_day("ad-one", "2026-05-04", "2026-05-05"))
        .await;
    assert_eq!(
        ends_on(&f, "ad-one").await,
        Some("2026-05-04".parse().unwrap())
    );
    f.cal(&Cal::all_day("ad-many", "2026-05-04", "2026-05-08"))
        .await;
    assert_eq!(
        ends_on(&f, "ad-many").await,
        Some("2026-05-07".parse().unwrap())
    );
    f.cal(&Cal::all_day("ad-noend", "2026-05-04", "2026-05-05").without_end())
        .await;
    assert_eq!(
        ends_on(&f, "ad-noend").await,
        Some("2026-05-04".parse().unwrap())
    );
    f.cal(&Cal::all_day("ad-bad", "2026-05-04", "not-a-date"))
        .await;
    assert_eq!(ends_on(&f, "ad-bad").await, None);
    f.cal(&Cal::all_day("ad-backwards", "2026-05-04", "2026-05-04"))
        .await;
    assert_eq!(ends_on(&f, "ad-backwards").await, None);
    f.cal(&event("ad-timed", "2026-05-04")).await;
    assert_eq!(ends_on(&f, "ad-timed").await, None);
    // A later version with other dates rewrites it; a timed version clears it.
    f.cal(&Cal::all_day("ad-one", "2026-05-06", "2026-05-09").updated("2026-10-21T08:00:00Z"))
        .await;
    assert_eq!(
        ends_on(&f, "ad-one").await,
        Some("2026-05-08".parse().unwrap())
    );
    f.cal(&event("ad-one", "2026-05-06").updated("2026-10-22T08:00:00Z"))
        .await;
    assert_eq!(ends_on(&f, "ad-one").await, None);
}

#[tokio::test]
async fn a_timed_event_behaves_as_before() {
    let f = Fx::new().await;
    f.cal(&event("t-181", &date_ago(&f, 181).to_string())).await;
    f.cal(&event("t-179", &date_ago(&f, 179).to_string())).await;
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "t-181").await, 0);
    assert_eq!(event_count(&f, "t-179").await, 1);
}

#[tokio::test]
async fn an_n_minus_1_write_never_deletes_on_a_stale_date() {
    let f = Fx::new().await;
    // The previous binary inserts without naming the new columns.
    sqlx::query(
        "INSERT INTO meetings.calendar_event (id, owner_user_id, event_id, status, updated) \
         VALUES ($1, $2, 'n1-row', 'confirmed', $3)",
    )
    .bind(Uuid::now_v7())
    .bind(user(1).as_uuid())
    .bind(days_before(&f, 400))
    .execute(f.test.admin())
    .await
    .unwrap();
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "n1-row").await, 1, "no date, no deletion");
    // New ingest dates the row, then the previous binary reschedules it (a newer `updated`,
    // `ends_on` untouched): the date is stale and the row stays.
    f.cal(&all_day(&f, "n1-ad", 300, 1)).await;
    sqlx::query(
        "UPDATE meetings.calendar_event SET updated = updated + interval '1 second' \
         WHERE event_id = 'n1-ad'",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    expire(&f, &[], Some(180)).await;
    assert_eq!(event_count(&f, "n1-ad").await, 1);
}

// ---- a calendar update does not bring a purged meeting's participants back ----

async fn participant_count(f: &Fx, id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM meetings.participant WHERE meeting_id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

#[tokio::test]
async fn a_calendar_update_does_not_bring_a_purged_meetings_participants_back() {
    let f = Fx::new().await;
    let id = old_meeting(&f, "not_a", "evt-1").await;
    expire(&f, &[], None).await;
    assert!(purged(&f, id).await);
    assert_blank(&people(&f, id).await);
    let count = participant_count(&f, id).await;

    for round in 0..2 {
        let at = format!("2026-10-2{round}T08:00:00Z");
        let cal = event("evt-1", "2026-10-20")
            .titled("Fictional growth sync")
            .with_attendees(vec![
                ("ada@wrapt.example", "accepted"),
                ("pat@northwind.example", "accepted"),
            ])
            .updated(&at);
        f.cal(&cal).await;
        let linked: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM meetings.calendar_event_link l \
             JOIN meetings.calendar_event e ON e.id = l.calendar_event_id \
             WHERE e.event_id = 'evt-1' AND l.meeting_id = $1",
        )
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
        assert_eq!(linked, 1, "the event reconciles with the purged meeting");
        expire(&f, &[], None).await;
        assert_blank(&people(&f, id).await);
        assert_eq!(participant_count(&f, id).await, count, "round {round}");
    }
}

// ---- a merge into a purged meeting does not bring the other meeting's participants in ----

#[tokio::test]
async fn merging_into_a_purged_survivor_leaves_its_participants_blank() {
    let f = Fx::new().await;
    f.process(&NoteSpec::growth("not_m1", "evt-m1"), growth_insights())
        .await;
    let mut ben = NoteSpec::growth("not_m2", "evt-m2");
    ben.owner = super::support::notes::BEN;
    ben.created = "2026-10-20T09:59:00Z";
    f.process(&ben, growth_insights()).await;
    let (a, b) = (
        f.meeting_of_note("not_m1").await,
        f.meeting_of_note("not_m2").await,
    );
    // Purge A only (B is held), with the transcript cutoff past both meetings' end.
    let mut c = cutoffs(&f, &[b], None);
    c.before.insert(
        "meetings.transcripts".to_owned(),
        Timestamp::from_jiff(f.now().as_jiff() + jiff::SignedDuration::from_hours(24)),
    );
    f.handler().expire(&f.pcx(&[b]), &c).await.unwrap();
    assert!(purged(&f, a).await && !purged(&f, b).await);
    assert!(participant_count(&f, b).await > 0);

    // The calendar finds both for one conference and folds the newer into the older (A).
    let team = |c: Cal| {
        c.titled("Fictional growth sync").with_attendees(vec![
            ("ada@wrapt.example", "accepted"),
            ("ben@wrapt.example", "accepted"),
            ("cleo@wrapt.example", "accepted"),
        ])
    };
    let cal = |id: &str| Cal::new(id, "2026-10-20T10:00:00Z", "2026-10-20T10:30:00Z");
    f.cal(&team(cal("evt-m1"))).await;
    f.cal(&team(cal("evt-m2")).by(2)).await;
    let merged: Option<Uuid> =
        sqlx::query_scalar("SELECT merged_into FROM meetings.meeting WHERE id = $1")
            .bind(b)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(merged, Some(a), "the purged meeting is the survivor");

    let rows = sqlx::query(
        "SELECT email, person_name, person_ref, external_key, display_name \
         FROM meetings.participant WHERE meeting_id = $1",
    )
    .bind(a)
    .fetch_all(f.test.admin())
    .await
    .unwrap();
    assert!(!rows.is_empty());
    for r in rows {
        assert!(r.get::<Option<String>, _>(0).is_none(), "email");
        assert!(r.get::<Option<String>, _>(1).is_none(), "person_name");
        assert!(r.get::<Option<String>, _>(2).is_none(), "person_ref");
        assert!(r.get::<Option<String>, _>(3).is_none(), "external_key");
        assert_eq!(r.get::<String, _>(4), "Participant");
    }
}
