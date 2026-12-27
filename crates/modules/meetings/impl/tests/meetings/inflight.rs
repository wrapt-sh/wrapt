//! A model answer that returns after the meeting was skipped, purged by retention or made
//! private must write nothing: the step rechecks the meeting under its lock in
//! the transaction that writes. The scripted model is held mid-call while the change happens.

use serde_json::json;
use sqlx::Row;
use wrapt_core::principal::Role;
use wrapt_meetings_api::dto::{PatchMeeting, SkipRequest};
use wrapt_meetings_api::{MeetingVisibility, SkipReason};

use super::support::Fx;
use super::support::ai::{growth_insights, no_topics};
use super::support::notes::NoteSpec;

const INSIGHTS: &str = "meetings.insights";
const TOPICS: &str = "meetings.topics";
const ADA: u128 = 1;

fn growth() -> NoteSpec {
    NoteSpec::growth("not_aaa", "evt-1")
}

#[derive(Clone, Copy)]
enum Change {
    Skip,
    Purge,
    Private,
}

async fn change(f: &Fx, what: Change) {
    match what {
        Change::Skip => {
            f.svc
                .skip(
                    &f.session(ADA, Role::Member),
                    "M-1",
                    SkipRequest {
                        reason: SkipReason::ManualSkip,
                        objector_participant_id: None,
                    },
                    None,
                )
                .await
                .unwrap();
        }
        Change::Private => {
            f.svc
                .update_meeting(
                    &f.session(ADA, Role::Member),
                    "M-1",
                    PatchMeeting {
                        visibility: Some(MeetingVisibility::Private),
                        ..PatchMeeting::default()
                    },
                    None,
                )
                .await
                .unwrap();
        }
        Change::Purge => {
            sqlx::query(
                "UPDATE meetings.meeting SET actual_start = now() - interval '5 years', \
                   actual_end = now() - interval '5 years' + interval '30 minutes', \
                   scheduled_start = now() - interval '5 years', \
                   scheduled_end = now() - interval '5 years' + interval '30 minutes'",
            )
            .execute(f.test.admin())
            .await
            .unwrap();
            assert_eq!(f.expire_batch(200).await, 1);
        }
    }
}

async fn count(f: &Fx, table: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM meetings.{table}"
    )))
    .fetch_one(f.test.admin())
    .await
    .unwrap()
}

/// `earlier`: the content an earlier step stored legitimately stays, unless a purge removed it.
async fn assert_nothing_came_back(f: &Fx, what: &str, earlier: Option<Change>) {
    let mut tables = vec!["meeting_topic"];
    if !matches!(earlier, Some(Change::Private)) {
        tables.extend(["decision", "chapter", "mention"]);
    }
    for table in tables {
        assert_eq!(count(f, table).await, 0, "{what}: {table} came back");
    }
    if !matches!(earlier, Some(Change::Private)) {
        let texts: i64 =
            sqlx::query_scalar("SELECT count(*) FROM meetings.action_item WHERE text <> ''")
                .fetch_one(f.test.admin())
                .await
                .unwrap();
        assert_eq!(texts, 0, "{what}: action item text came back");
    }
    let outputs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM meetings.insight_run WHERE output IS NOT NULL")
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    if earlier.is_none() {
        assert_eq!(outputs, 0, "{what}: a model output was stored");
        assert_eq!(count(f, "action_item").await, 0, "{what}: items came back");
    }
    assert_eq!(f.tasks.create_count(), 0, "{what}: a task was suggested");
}

async fn insights_in_flight(what: Change) {
    let f = Fx::new().await;
    f.script_run(growth_insights(), no_topics());
    let release = f.hold.hold(INSIGHTS);
    let spec = growth();
    let work = f.put_and_sync_now(&spec);
    let act = async {
        f.hold.entered.notified().await;
        change(&f, what).await;
        release.notify_one();
    };
    tokio::join!(work, act);
    f.drain_jobs_now().await;
    assert_nothing_came_back(&f, "insights", None).await;
}

#[tokio::test]
async fn an_insights_answer_returning_after_a_skip_writes_nothing() {
    insights_in_flight(Change::Skip).await;
}

#[tokio::test]
async fn an_insights_answer_returning_after_a_retention_purge_writes_nothing() {
    insights_in_flight(Change::Purge).await;
}

#[tokio::test]
async fn an_insights_answer_returning_after_a_switch_to_private_writes_nothing() {
    insights_in_flight(Change::Private).await;
}

async fn topics_in_flight(what: Change) {
    let f = Fx::new().await;
    f.script_run(
        growth_insights(),
        json!({"themes": [], "topics": [{"name": "Pricing page", "description": "launch"}]}),
    );
    let release = f.hold.hold(TOPICS);
    let spec = growth();
    let work = f.put_and_sync_now(&spec);
    let act = async {
        f.hold.entered.notified().await;
        change(&f, what).await;
        release.notify_one();
    };
    tokio::join!(work, act);
    f.drain_jobs_now().await;
    assert_nothing_came_back(&f, "topics", Some(what)).await;
    let topic_runs: i64 = sqlx::query(
        "SELECT count(*) AS n FROM meetings.insight_run WHERE pass = 'topics' AND status = 'succeeded'",
    )
    .fetch_one(f.test.admin())
    .await
    .unwrap()
    .get("n");
    assert_eq!(topic_runs, 0, "a topics run was recorded");
}

#[tokio::test]
async fn a_topics_answer_returning_after_a_skip_writes_nothing() {
    topics_in_flight(Change::Skip).await;
}

#[tokio::test]
async fn a_topics_answer_returning_after_a_retention_purge_writes_nothing() {
    topics_in_flight(Change::Purge).await;
}

#[tokio::test]
async fn a_topics_answer_returning_after_a_switch_to_private_writes_nothing() {
    topics_in_flight(Change::Private).await;
}
