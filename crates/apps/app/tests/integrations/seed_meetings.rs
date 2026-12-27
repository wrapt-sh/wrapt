//! The development seed of Meetings (CC2a G5.7, plan D21): fictional meetings that match the
//! mockup, created through the real import and C1, and safe to run twice. Needs
//! `WRAPT_TEST_DATABASE_URL`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use support::integrations::Api;
use wrapt_app::seed::{self, Dataset};

async fn counts(api: &Api) -> Vec<(String, i64)> {
    let mut out = Vec::new();
    for (name, sql) in [
        ("meetings", "SELECT count(*) FROM meetings.meeting"),
        ("captures", "SELECT count(*) FROM meetings.capture"),
        (
            "segments",
            "SELECT count(*) FROM meetings.transcript_segment",
        ),
        ("chapters", "SELECT count(*) FROM meetings.chapter"),
        ("decisions", "SELECT count(*) FROM meetings.decision"),
        ("items", "SELECT count(*) FROM meetings.action_item"),
        ("tasks", "SELECT count(*) FROM tasks.task"),
        (
            "grants",
            "SELECT count(*) FROM identity.\"grant\" WHERE revoked_at IS NULL AND data_class = 'recordings.private'",
        ),
    ] {
        let n: i64 = sqlx::query_scalar(sql)
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
        out.push((name.to_owned(), n));
    }
    out
}

#[tokio::test]
async fn the_seed_creates_the_mockups_meetings_and_runs_twice_without_duplicates() {
    let api = Api::new(&[]).await;
    seed::run(&api.t.app, Dataset::Sample).await.unwrap();
    let first = counts(&api).await;
    let get = |name: &str| first.iter().find(|c| c.0 == name).unwrap().1;
    assert_eq!(get("meetings"), 4);
    assert_eq!(get("captures"), 4);
    assert_eq!(get("chapters"), 7);
    assert_eq!(get("decisions"), 4);
    assert_eq!(get("items"), 5);
    assert_eq!(get("grants"), 2, "Maya and Tom may read private recordings");

    // The shapes: a growth sync with insights, a private 1:1 without, a skipped meeting.
    let rows: Vec<(String, String, String, String)> = sqlx::query_as(
        "SELECT title, kind, record_decision, insights_state FROM meetings.meeting ORDER BY number",
    )
    .fetch_all(api.t.test.admin())
    .await
    .unwrap();
    let by = |t: &str| rows.iter().find(|r| r.0 == t).unwrap().clone();
    assert_eq!(by("Growth sync").3, "done");
    assert_eq!(by("Northwind: pilot week 3 check-in").1, "external");
    assert_eq!(by("Maya and Tom: 1:1").2, "import_private");
    let skipped = by("Vendor negotiation prep");
    assert_eq!(skipped.2, "skip");
    let reason: Option<String> = sqlx::query_scalar(
        "SELECT decision_reason FROM meetings.meeting WHERE title = 'Vendor negotiation prep'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(reason.as_deref(), Some("manual_skip"));
    let segments: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.transcript_segment s JOIN meetings.transcript t \
         ON t.id = s.transcript_id JOIN meetings.meeting m ON m.id = t.meeting_id \
         WHERE m.title = 'Vendor negotiation prep'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(segments, 0, "a skipped meeting keeps no content");
    // Suggested tasks through C1, with the meeting as their source.
    let linked: i64 =
        sqlx::query_scalar("SELECT count(*) FROM meetings.action_item WHERE task_ref IS NOT NULL")
            .fetch_one(api.t.test.admin())
            .await
            .unwrap();
    assert_eq!(
        linked, 5,
        "every action item of the two standard meetings is a suggested task"
    );
    // Only fictional domains.
    let real: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM meetings.participant WHERE email NOT LIKE '%.example'",
    )
    .fetch_one(api.t.test.admin())
    .await
    .unwrap();
    assert_eq!(real, 0);

    seed::run(&api.t.app, Dataset::Sample).await.unwrap();
    assert_eq!(counts(&api).await, first, "a second run changes nothing");
}
