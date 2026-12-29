//! Matching through the Directory while the CRM cannot answer (DR4 task 3): the known
//! organizations and people are linked, the meeting stays `disabled` so the daily re-match hands it
//! to the CRM, and what only the CRM knows (relationship, category, suggestions) is left as it was.
//! Synthetic people at `.example`.

use serde_json::json;
use uuid::Uuid;
use wrapt_crm_api::{CrmError, Relationship};
use wrapt_meetings::{CRM_REMATCH_KIND, DirectoryLinkError};

use super::support::Fx;
use super::support::crm::{matches, matches_with_persons};
use super::support::google::Cal;

const FUT_START: &str = "2026-10-21T10:00:00Z";
const FUT_END: &str = "2026-10-21T10:30:00Z";

const NORTHWIND: (&str, &str, Option<Relationship>, u32) =
    ("C-1", "Northwind", Some(Relationship::Customer), 1);
/// The same organization as the Directory gives it: no relationship.
const NORTHWIND_PLAIN: (&str, &str, Option<Relationship>, u32) = ("C-1", "Northwind", None, 1);

fn future(id: &str) -> Cal {
    Cal::new(id, FUT_START, FUT_END)
}

async fn text(f: &Fx, sql: &str, id: Uuid) -> String {
    sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap()
}

async fn crm_state(f: &Fx, id: Uuid) -> String {
    text(
        f,
        "SELECT crm_state FROM meetings.meeting WHERE id = $1",
        id,
    )
    .await
}

async fn category(f: &Fx, id: Uuid) -> String {
    text(f, "SELECT category FROM meetings.meeting WHERE id = $1", id).await
}

async fn companies(f: &Fx, id: Uuid) -> Vec<(String, Option<String>, bool)> {
    sqlx::query_as(
        "SELECT company_ref, relationship, is_primary FROM meetings.meeting_company \
         WHERE meeting_id = $1 ORDER BY is_primary DESC, company_ref",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

async fn linked(f: &Fx, id: Uuid) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT email, person_ref FROM meetings.participant \
         WHERE meeting_id = $1 AND person_ref IS NOT NULL ORDER BY email",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
}

fn attendees(extra: &[&'static str]) -> Vec<(&'static str, &'static str)> {
    let mut a = vec![
        ("ada@wrapt.example", "accepted"),
        ("ben@wrapt.example", "needsAction"),
        ("pat@northwind.example", "accepted"),
    ];
    a.extend(extra.iter().map(|e| (*e, "accepted")));
    a
}

#[tokio::test]
async fn the_directory_links_what_it_knows_while_the_crm_plugin_is_off_and_the_crm_catches_up() {
    let f = Fx::new().await;
    f.availability.set_crm(false);
    f.directory.serve(true);
    f.directory.answer(
        matches_with_persons(&[("P-1", "Pat Example")], &[NORTHWIND_PLAIN]),
        &[("pat@northwind.example", "P-1", "Pat Example")],
    );
    f.cal(&future("evt1").with_attendees(attendees(&[]))).await;
    let id = f.live_meetings().await[0];

    assert_eq!(f.crm.requests().len(), 0, "the CRM was not asked");
    assert_eq!(f.directory.requests().len(), 1);
    assert_eq!(
        companies(&f, id).await,
        vec![("C-1".to_owned(), None, true)]
    );
    assert_eq!(
        linked(&f, id).await,
        vec![("pat@northwind.example".to_owned(), "P-1".to_owned())]
    );
    assert_eq!(
        category(&f, id).await,
        "unknown",
        "the category is a CRM facet"
    );
    assert_eq!(
        crm_state(&f, id).await,
        "disabled",
        "the meeting stays eligible for the CRM"
    );

    // The CRM is back: the daily re-match matches it there, with the relationship and category.
    f.availability.set_crm(true);
    f.crm.person("pat@northwind.example", "P-1", "Pat Example");
    f.crm.answer(Ok(matches_with_persons(
        &[("P-1", "Pat Example")],
        &[NORTHWIND],
    )));
    f.enqueue(CRM_REMATCH_KIND, json!({})).await;
    f.drain_jobs_now().await;
    assert_eq!(crm_state(&f, id).await, "matched");
    assert_eq!(category(&f, id).await, "customer");
    assert_eq!(
        companies(&f, id).await,
        vec![("C-1".to_owned(), Some("customer".to_owned()), true)]
    );
    assert_eq!(
        f.directory.requests().len(),
        1,
        "the Directory is not asked again"
    );
}

#[tokio::test]
async fn the_directory_links_when_the_crm_kill_switch_answers_disabled() {
    let f = Fx::new().await;
    // The plugin is enabled, but the CRM answers `Disabled` (its kill switch is off).
    f.crm.answer(Err(CrmError::Disabled));
    f.directory.serve(true);
    f.directory.answer(matches(&[NORTHWIND_PLAIN]), &[]);
    f.cal(&future("evt1").with_attendees(attendees(&[]))).await;
    let id = f.live_meetings().await[0];
    assert_eq!(f.crm.requests().len(), 1, "the CRM was asked first");
    assert_eq!(companies(&f, id).await.len(), 1);
    assert_eq!(crm_state(&f, id).await, "disabled");
}

#[tokio::test]
async fn a_meeting_waits_for_the_crm_when_the_directory_does_not_serve() {
    let f = Fx::new().await;
    f.availability.set_crm(false);
    f.directory.answer(matches(&[NORTHWIND_PLAIN]), &[]);
    f.cal(&future("evt1").with_attendees(attendees(&[]))).await;
    let id = f.live_meetings().await[0];
    assert_eq!(
        f.directory.requests().len(),
        0,
        "a Directory that does not serve is not asked"
    );
    assert!(companies(&f, id).await.is_empty());
    assert_eq!(crm_state(&f, id).await, "disabled");
}

#[tokio::test]
async fn the_directory_keeps_the_crm_facets_of_a_meeting_the_crm_matched() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.cal(&future("evt1").with_attendees(attendees(&[]))).await;
    let id = f.live_meetings().await[0];
    assert_eq!(crm_state(&f, id).await, "matched");
    assert_eq!(category(&f, id).await, "customer");
    let suggestions = text(
        &f,
        "SELECT crm_suggestions::text FROM meetings.meeting WHERE id = $1",
        id,
    )
    .await;

    // The CRM goes off; a participant joins; the Directory links what it knows.
    f.availability.set_crm(false);
    f.directory.serve(true);
    f.directory.answer(matches(&[NORTHWIND_PLAIN]), &[]);
    f.cal(
        &future("evt1")
            .with_attendees(attendees(&["quinn@northwind.example"]))
            .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    assert_eq!(f.directory.requests().len(), 1);
    assert_eq!(crm_state(&f, id).await, "disabled");
    assert_eq!(category(&f, id).await, "customer", "the category stays");
    assert_eq!(
        companies(&f, id).await,
        vec![("C-1".to_owned(), Some("customer".to_owned()), true)],
        "the relationship stays"
    );
    assert_eq!(
        text(
            &f,
            "SELECT crm_suggestions::text FROM meetings.meeting WHERE id = $1",
            id
        )
        .await,
        suggestions,
        "the suggestions stay"
    );
}

#[tokio::test]
async fn a_failing_directory_retries_and_a_refusing_one_marks_the_match_failed() {
    let f = Fx::new().await;
    f.availability.set_crm(false);
    f.directory.serve(true);
    f.directory.fail(DirectoryLinkError::Unavailable);
    f.cal(&future("evt1").with_attendees(attendees(&[]))).await;
    let id = f.live_meetings().await[0];
    assert!(companies(&f, id).await.is_empty());
    assert_ne!(crm_state(&f, id).await, "failed", "a failure is retried");
    f.directory.fail(DirectoryLinkError::Forbidden);
    f.drain_jobs().await;
    assert_eq!(crm_state(&f, id).await, "failed");
}

/// With the CRM answering, the CRM matches as before and Meetings then records itself as a source
/// of the people the CRM matched, in the Directory (release R2): only when the Directory serves,
/// and only for the people matched.
#[tokio::test]
async fn people_the_crm_matched_record_meetings_as_a_source() {
    let matched = |f: &Fx| {
        f.crm.person("pat@northwind.example", "P-1", "Pat Example");
        f.crm.answer(Ok(matches_with_persons(
            &[("P-1", "Pat Example")],
            &[NORTHWIND],
        )));
    };
    // The Directory does not serve yet: nothing is asserted.
    let f = Fx::new().await;
    matched(&f);
    f.cal(&future("evt1").with_attendees(attendees(&[]))).await;
    assert_eq!(f.crm.requests().len(), 1);
    assert_eq!(f.directory.asserted().len(), 0);

    let f = Fx::new().await;
    matched(&f);
    f.directory.serve(true);
    f.cal(&future("evt2").with_attendees(attendees(&[]))).await;
    assert_eq!(
        f.directory.asserted(),
        vec![vec!["pat@northwind.example".to_owned()]],
        "the matched person's address"
    );
    assert_eq!(
        f.directory.requests().len(),
        0,
        "the CRM matched, not the Directory"
    );
}

/// The guests of a matched meeting are offered to the Directory's creation source once the match
/// is stored: the external ones with the meeting's key and start, never those of a private
/// meeting, and a failure there costs the match nothing.
#[tokio::test]
async fn the_guests_of_a_matched_meeting_are_offered_after_the_match_is_stored() {
    let f = Fx::new().await;
    f.crm.answer(Ok(matches(&[NORTHWIND])));
    f.directory.refuse_guests(DirectoryLinkError::Unavailable);
    f.cal(&future("evt1").with_attendees(attendees(&["sam@stranger.example"])))
        .await;
    let id = f.live_meetings().await[0];
    assert_eq!(crm_state(&f, id).await, "matched");
    assert_eq!(companies(&f, id).await.len(), 1);
    f.clock.advance(jiff::SignedDuration::from_mins(30));
    f.drain_jobs_now().await;
    let offered = f.directory.offered();
    assert_eq!(offered.len(), 2, "asked again after the failure");
    assert_eq!(offered[0], offered[1]);
    let key = text(
        &f,
        "SELECT 'M-' || number FROM meetings.meeting WHERE id = $1",
        id,
    )
    .await;
    assert_eq!(offered[0].meeting_ref, key);
    assert_eq!(offered[0].start, FUT_START.parse().unwrap());
    let guests: Vec<&str> = offered[0].guests.iter().map(|g| g.email.as_str()).collect();
    assert_eq!(guests, ["pat@northwind.example", "sam@stranger.example"]);

    // The owner makes it private: the match runs again and offers nobody.
    sqlx::query("UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true")
        .execute(f.test.admin())
        .await
        .unwrap();
    f.enqueue(wrapt_meetings::CRM_MATCH_KIND, json!({"meeting_id": id}))
        .await;
    f.drain_jobs_now().await;
    assert_eq!(f.directory.offered().len(), 2);
}

/// Without an answer about the meeting nobody is offered: it was not matched.
#[tokio::test]
async fn a_meeting_that_waits_for_the_crm_offers_no_guests() {
    let f = Fx::new().await;
    f.availability.set_crm(false);
    f.cal(&future("evt1").with_attendees(attendees(&[]))).await;
    assert!(f.directory.offered().is_empty());
}
