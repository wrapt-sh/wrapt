//! Native recordings: when the fetch job may download, and the private class that media earns a
//! meeting (CC1b plan D4, D4a, G4).

use std::sync::{Arc, Mutex};

use serde_json::json;
use uuid::Uuid;
use wrapt_core::principal::Role;
use wrapt_meetings::FETCH_RECORDING_KIND;
use wrapt_meetings_api::MeetingVisibility;
use wrapt_meetings_api::dto::PatchMeeting;

use super::support::Fx;
use super::support::google::connection_of;
use super::support::recordings::MeetRec;

const CODE: &str = "abc-defg-hij";
const FILE: &str = "drive-file-1";
const REC: &str = "conferenceRecords/c1/recordings/r1";

/// A meeting of the room with one recording that Ada's connection can read, ingested but not
/// fetched.
async fn setup() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = f
        .recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await;
    f.meet
        .put(connection_of(1), FILE, 64 * 1024, Some(1_560_000));
    f.emit_meet(
        1,
        &MeetRec::new(1, CODE, "2026-10-20T10:02:00Z", "2026-10-20T10:28:00Z"),
    )
    .await;
    (f, id)
}

#[tokio::test]
async fn skipped_meeting_marks_recording_skipped_with_reason() {
    let (f, id) = setup().await;
    f.sql(
        "UPDATE meetings.meeting SET record_decision = 'skip', decision_reason = 'manual_skip' WHERE id = $1",
        id,
    )
    .await;
    f.pump().await;
    let rec = f.rec(REC).await;
    assert_eq!(rec.status, "skipped");
    assert_eq!(rec.skip_reason.as_deref(), Some("manual_skip"));
    assert_eq!(f.meet.download_count(), 0);
    assert_eq!(f.files.attempt_count(), 0);
}

#[tokio::test]
async fn awaiting_classification_waits() {
    let (f, id) = setup().await;
    f.sql(
        "UPDATE meetings.meeting SET insights_state = 'awaiting_classification' WHERE id = $1",
        id,
    )
    .await;
    let report = f.pump_report().await;
    assert!(
        report.retried == 0 && report.discarded == 0,
        "waiting is not a failure"
    );
    assert_eq!(f.rec(REC).await.status, "discovered");
    assert_eq!(f.meet.download_count(), 0);
    // The calendar settles; the job runs again (the sweep does this in production, G5).
    f.sql(
        "UPDATE meetings.meeting SET insights_state = 'none' WHERE id = $1",
        id,
    )
    .await;
    let rec = f.rec(REC).await;
    f.enqueue(FETCH_RECORDING_KIND, json!({"recording_id": rec.id}))
        .await;
    f.drain_jobs_now().await;
    assert_eq!(f.rec(REC).await.status, "stored");
}

#[tokio::test]
async fn meetings_disabled_waits() {
    let (f, _) = setup().await;
    f.gate(false).await;
    f.pump().await;
    assert_eq!(f.rec(REC).await.status, "discovered");
    assert_eq!(f.meet.download_count(), 0);
    f.gate(true).await;
    let rec = f.rec(REC).await;
    f.enqueue(FETCH_RECORDING_KIND, json!({"recording_id": rec.id}))
        .await;
    f.drain_jobs_now().await;
    assert_eq!(f.rec(REC).await.status, "stored");
}

#[tokio::test]
async fn native_only_private_meeting_gets_class_before_bytes() {
    let (f, id) = setup().await;
    f.sql(
        "UPDATE meetings.meeting SET privacy = 'private', privacy_manual = true WHERE id = $1",
        id,
    )
    .await;
    // A calendar-only private meeting has no class yet (ADR-0045 "As built (CC2a)").
    assert_eq!(f.graph_acl(id).await.2, None);
    type Seen = Arc<Mutex<Option<(Option<String>, Option<String>)>>>;
    let seen: Seen = Arc::default();
    let pool = f.test.admin().clone();
    let probe = seen.clone();
    *f.files.before.lock().unwrap() = Some(Box::new(move || {
        Box::pin(async move {
            let row: (String, Option<String>) =
                sqlx::query_as("SELECT visibility, data_class FROM graph.entity WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            let own: Option<String> =
                sqlx::query_scalar("SELECT data_class FROM meetings.meeting WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap();
            *probe.lock().unwrap() = Some((row.1, own));
        })
    }));
    f.pump().await;
    let (graph_class, row_class) = seen.lock().unwrap().clone().expect("ingest was called");
    assert_eq!(
        graph_class.as_deref(),
        Some("recordings.private"),
        "the class is on the graph entity at the moment the bytes are registered"
    );
    assert_eq!(row_class.as_deref(), Some("recordings.private"));
    assert_eq!(f.rec(REC).await.status, "stored");
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(visibility, "restricted");
    assert_eq!(class.as_deref(), Some("recordings.private"));
}

#[tokio::test]
async fn standard_meeting_made_private_after_store_gets_class() {
    let (f, id) = setup().await;
    f.pump().await;
    assert_eq!(f.rec(REC).await.status, "stored");
    assert_eq!(f.graph_acl(id).await.2, None, "standard: no class");
    f.svc
        .update_meeting(
            &f.session(1, Role::Member),
            "M-1",
            PatchMeeting {
                visibility: Some(MeetingVisibility::Private),
                ..PatchMeeting::default()
            },
            None,
        )
        .await
        .ok();
    let (visibility, _, class) = f.graph_acl(id).await;
    assert_eq!(visibility, "restricted");
    assert_eq!(
        class.as_deref(),
        Some("recordings.private"),
        "a stored video earns the class once the meeting is private"
    );
}

#[tokio::test]
async fn media_never_makes_meeting_org_visible_or_searchable() {
    let (f, id) = setup().await;
    f.pump().await;
    assert_eq!(f.rec(REC).await.status, "stored");
    let (visibility, principals, class) = f.graph_acl(id).await;
    assert_eq!(visibility, "restricted");
    assert!(!principals.is_empty());
    assert_eq!(class, None);
    let row = f.meeting(id).await;
    assert_eq!(
        sqlx::Row::get::<String, _>(&row, "visibility"),
        "restricted"
    );
    // Search documents stay text-only: no content, no documents.
    let docs = wrapt_meetings::search_provider(f.test.db().clone())
        .documents(&f.cx(), id)
        .await
        .unwrap();
    assert!(docs.is_none());
}
