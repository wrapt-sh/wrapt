//! Deleting a meeting (CC3 G4, plan D10): owner or admin only, refused under a legal hold, the
//! content, recordings, participants and links go and a tombstone stays, Tasks is told, the event
//! drops the search documents, and a re-import never brings the meeting back.

use sqlx::Row;
use uuid::Uuid;
use wrapt_core::ErrorCode;
use wrapt_core::HasErrorCode;
use wrapt_core::principal::Role;
use wrapt_meetings_api::dto::{SkipRequest, TranscriptQuery};
use wrapt_meetings_api::{MeetingsError, SkipReason};

use super::support::ai::{growth_insights, no_topics};
use super::support::notes::NoteSpec;
use super::support::{Fx, user};

const ADA: u128 = 1;
const BEN: u128 = 2;
const DEV: u128 = 4;

async fn growth() -> (Fx, Uuid) {
    let f = Fx::new().await;
    let id = f
        .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
        .await;
    (f, id)
}

async fn deleted_at(f: &Fx, id: Uuid) -> Option<wrapt_core::Timestamp> {
    f.meeting(id).await.get("deleted_at")
}

fn objection() -> SkipRequest {
    SkipRequest {
        reason: SkipReason::Objection,
        objector_participant_id: None,
    }
}

#[tokio::test]
async fn delete_by_owner_or_admin_only() {
    let (f, id) = growth().await;
    // Ben may read the meeting, not delete it.
    assert_eq!(
        f.svc
            .delete(&f.session(BEN, Role::Member), "M-1", None)
            .await,
        Err(MeetingsError::Forbidden)
    );
    // A person who cannot see it does not learn it exists.
    assert!(deleted_at(&f, id).await.is_none());
    // An admin may.
    f.svc
        .delete(&f.session(DEV, Role::Admin), "M-1", None)
        .await
        .unwrap();
    let row = f.meeting(id).await;
    assert!(
        row.get::<Option<wrapt_core::Timestamp>, _>("deleted_at")
            .is_some()
    );
    assert_eq!(
        row.get::<Option<String>, _>("deletion_reason").as_deref(),
        Some("admin")
    );
    assert_eq!(
        row.get::<Option<Uuid>, _>("deleted_by"),
        Some(user(DEV).as_uuid())
    );

    // The owner may, with the version.
    let (f, id) = growth().await;
    let version = f.meeting(id).await.get::<i64, _>("version");
    assert!(matches!(
        f.svc
            .delete(
                &f.session(ADA, Role::Member),
                "M-1",
                wrapt_core::Version::try_from(version + 5).ok()
            )
            .await,
        Err(MeetingsError::VersionConflict { .. })
    ));
    f.svc
        .delete(
            &f.session(ADA, Role::Member),
            "M-1",
            wrapt_core::Version::try_from(version).ok(),
        )
        .await
        .unwrap();
    assert_eq!(
        f.meeting(id)
            .await
            .get::<Option<String>, _>("deletion_reason")
            .as_deref(),
        Some("owner")
    );
}

#[tokio::test]
async fn delete_held_meeting_409() {
    let (f, id) = growth().await;
    f.privacy.held_ids.lock().unwrap().push(id);
    let err = f
        .svc
        .delete(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap_err();
    assert_eq!(err, MeetingsError::LegalHold);
    assert_eq!(err.error_code(), ErrorCode::Conflict);
    assert!(deleted_at(&f, id).await.is_none());
    assert!(
        f.count("transcript_segment").await > 0,
        "nothing was removed"
    );

    // A hold on a company the meeting is linked to holds it too.
    f.privacy.held_ids.lock().unwrap().clear();
    let company = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO meetings.meeting_company (meeting_id, company_ref, company_id, company_name) \
         VALUES ($1, 'C-3', $2, 'Northwind Example')",
    )
    .bind(id)
    .bind(company)
    .execute(f.test.admin())
    .await
    .unwrap();
    f.privacy.held_ids.lock().unwrap().push(company);
    assert_eq!(
        f.svc
            .delete(&f.session(ADA, Role::Member), "M-1", None)
            .await,
        Err(MeetingsError::LegalHold)
    );
    // Released: the delete goes through.
    f.privacy.held_ids.lock().unwrap().clear();
    f.svc
        .delete(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap();
}

#[tokio::test]
async fn skip_and_objection_on_held_meeting_409() {
    let (f, id) = growth().await;
    f.privacy.held_ids.lock().unwrap().push(id);
    for request in [
        SkipRequest {
            reason: SkipReason::ManualSkip,
            objector_participant_id: None,
        },
        objection(),
    ] {
        assert_eq!(
            f.svc
                .skip(&f.session(ADA, Role::Member), "M-1", request, None)
                .await
                .unwrap_err(),
            MeetingsError::LegalHold
        );
    }
    let row = f.meeting(id).await;
    assert_eq!(row.get::<String, _>("record_decision"), "import");
    assert!(
        f.count("transcript_segment").await > 0,
        "the content stays under a hold"
    );
    assert!(
        f.privacy.consents.lock().unwrap().is_empty(),
        "no objection was recorded"
    );
}

#[tokio::test]
async fn delete_purges_content_media_links_participants_keeps_tombstone() {
    let (f, id) = growth().await;
    let file = Uuid::now_v7();
    let rec = f
        .insert_recording(id, 1, "stored", Some(file), "2026-10-20T10:30:00Z")
        .await;
    sqlx::query(
        "UPDATE meetings.recording SET package_state = 'ready', \
           package_prefix = 'meetings/meeting/M-1/package/a1/' WHERE id = $1",
    )
    .bind(rec)
    .execute(f.test.admin())
    .await
    .unwrap();
    let title: String = f.meeting(id).await.get("title");
    f.insert_draft(id, "Follow-up", "Thanks for joining.").await;
    assert_eq!(f.count("meeting_draft").await, 1);
    f.svc
        .delete(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap();
    // The drafts go with the content.
    assert_eq!(f.count("meeting_draft").await, 0);

    // The tombstone: key, title, date, who and why.
    let row = f.meeting(id).await;
    assert_eq!(row.get::<i64, _>("number"), 1);
    assert_eq!(row.get::<String, _>("title"), title);
    assert!(
        row.get::<Option<wrapt_core::Timestamp>, _>("scheduled_start")
            .is_some()
    );
    assert_eq!(
        row.get::<Option<Uuid>, _>("deleted_by"),
        Some(user(ADA).as_uuid())
    );
    // Everything else is gone.
    for table in [
        "transcript_segment",
        "transcript_speaker",
        "chapter",
        "decision",
        "participant",
        "calendar_event_link",
        "meeting_company",
    ] {
        assert_eq!(f.count(table).await, 0, "{table}");
    }
    let summary: Option<String> =
        sqlx::query_scalar("SELECT summary_md FROM meetings.capture WHERE meeting_id = $1")
            .bind(id)
            .fetch_one(f.test.admin())
            .await
            .unwrap();
    assert_eq!(summary, None);
    let texts: Vec<String> =
        sqlx::query_scalar("SELECT text FROM meetings.action_item WHERE meeting_id = $1")
            .bind(id)
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert!(texts.iter().all(String::is_empty), "{texts:?}");
    // The video: grants end, then the bytes.
    let r = f.rec("conferenceRecords/c1/recordings/r1").await;
    assert_eq!(r.status, "purged");
    assert_eq!(r.purge_reason.as_deref(), Some("retention"));
    assert!(f.files.purged_ids().contains(&file));
    assert!(
        f.files
            .revoked_prefixes()
            .contains(&"meetings/meeting/M-1/package/a1/".to_owned())
    );
    // The graph entity is out of reach.
    let state: String = sqlx::query_scalar("SELECT state FROM graph.entity WHERE id = $1")
        .bind(id)
        .fetch_one(f.test.admin())
        .await
        .unwrap();
    assert!(matches!(state.as_str(), "deleted" | "purged"), "{state}");
    // Reads answer 404.
    let reader = f.session(ADA, Role::Member);
    assert_eq!(
        f.svc.get(&reader, "M-1").await.unwrap_err(),
        MeetingsError::NotFound
    );
    assert_eq!(
        f.svc
            .transcript(&reader, "M-1", TranscriptQuery::default())
            .await
            .unwrap_err(),
        MeetingsError::NotFound
    );
    assert!(f.live_meetings().await.is_empty());
}

#[tokio::test]
async fn delete_withdraws_suggested_and_clears_accepted_excerpts() {
    let (f, id) = growth().await;
    let items: Vec<(String, String)> = sqlx::query(
        "SELECT text, task_ref FROM meetings.action_item WHERE meeting_id = $1 ORDER BY created_at, id",
    )
    .bind(id)
    .fetch_all(f.test.admin())
    .await
    .unwrap()
    .iter()
    .map(|r| (r.get(0), r.get(1)))
    .collect();
    let (suggested, accepted) = (items[0].1.clone(), items[1].1.clone());
    sqlx::query("UPDATE meetings.action_item SET state = 'accepted' WHERE task_ref = $1")
        .bind(&accepted)
        .execute(f.test.admin())
        .await
        .unwrap();
    f.svc
        .delete(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap();
    let withdrawn: Vec<String> = f
        .tasks
        .dismissals
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.key.clone())
        .collect();
    assert_eq!(withdrawn, vec![suggested], "the suggestion was withdrawn");
    assert_eq!(
        f.tasks.cleared.lock().unwrap().clone(),
        vec![accepted],
        "the accepted task lost its excerpt"
    );
    let pending: Vec<Option<String>> =
        sqlx::query_scalar("SELECT c1_pending FROM meetings.action_item WHERE meeting_id = $1")
            .bind(id)
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert!(
        pending.iter().all(Option::is_none),
        "nothing is owed any more"
    );
}

#[tokio::test]
async fn delete_keeps_a_withdrawal_already_owed() {
    let (f, id) = growth().await;
    let task_ref: String = sqlx::query_scalar(
        "SELECT task_ref FROM meetings.action_item WHERE meeting_id = $1 ORDER BY created_at, id LIMIT 1",
    )
    .bind(id)
    .fetch_one(f.test.admin())
    .await
    .unwrap();
    // A dismissal whose withdrawal Tasks has not yet received.
    sqlx::query(
        "UPDATE meetings.action_item SET state = 'dismissed', c1_pending = 'dismiss' WHERE task_ref = $1",
    )
    .bind(&task_ref)
    .execute(f.test.admin())
    .await
    .unwrap();
    f.svc
        .delete(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap();
    let withdrawn: Vec<String> = f
        .tasks
        .dismissals
        .lock()
        .unwrap()
        .iter()
        .map(|c| c.key.clone())
        .collect();
    assert!(withdrawn.contains(&task_ref), "{withdrawn:?}");
}

#[tokio::test]
async fn delete_emits_deleted_and_drops_search_docs() {
    let (f, id) = growth().await;
    let provider = wrapt_meetings::search_provider(f.test.db().clone());
    assert!(provider.documents(&f.cx(), id).await.unwrap().is_some());
    f.svc
        .delete(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap();
    let events = f.outbox("meetings.meeting.deleted").await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["ref"], "M-1");
    assert_eq!(events[0]["meeting_id"], id.to_string());
    assert_eq!(events[0]["deleted_by"], user(ADA).as_uuid().to_string());
    assert_eq!(events[0]["reason"], "owner");
    assert!(wrapt_meetings::SEARCH_TRIGGERS.contains(&"meetings.meeting.deleted"));
    assert!(wrapt_meetings::FEED_TRIGGERS.contains(&"meetings.meeting.deleted"));
    assert!(
        provider.documents(&f.cx(), id).await.unwrap().is_none(),
        "the documents are dropped"
    );
}

#[tokio::test]
async fn reimport_of_deleted_meeting_does_not_resurrect() {
    let (f, id) = growth().await;
    f.svc
        .delete(&f.session(ADA, Role::Member), "M-1", None)
        .await
        .unwrap();
    // The same note again, newer; and the same calendar event.
    let mut later = NoteSpec::growth("not_aaa", "evt-1");
    later.updated = "2026-10-20T12:00:00Z";
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&later).await;
    f.cal(&super::support::google::Cal::new(
        "evt-1",
        "2026-10-20T10:00:00Z",
        "2026-10-20T10:30:00Z",
    ))
    .await;
    assert_eq!(f.live_meetings().await.len(), 0, "no meeting came back");
    assert_eq!(f.count("meeting").await, 1, "and no second one was made");
    assert_eq!(f.count("transcript_segment").await, 0);
    assert_eq!(f.count("participant").await, 0);
    assert!(deleted_at(&f, id).await.is_some());
    // A different note of the same calendar event does not revive it either.
    let mut other = NoteSpec::growth("not_bbb", "evt-1");
    other.updated = "2026-10-20T12:30:00Z";
    f.script_run(growth_insights(), no_topics());
    f.put_and_sync(&other).await;
    assert_eq!(f.count("meeting").await, 1);
    assert_eq!(f.count("transcript_segment").await, 0);
}
