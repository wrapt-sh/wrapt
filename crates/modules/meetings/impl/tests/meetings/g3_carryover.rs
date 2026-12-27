//! Two carry-overs from G2 (CC3 plan G3): grants are revoked within seconds whoever changed the
//! audience, and `:retry` packages failed recordings again.

use wrapt_core::principal::Role;
use wrapt_meetings::PACKAGE_RECORDING_KIND;

use super::support::Fx;
use super::support::google::Cal;
use super::support::media::{CODE, REC};

fn room_event(attendees: Vec<(&'static str, &'static str)>) -> Cal {
    Cal::new("evt1", "2026-10-20T10:00:00Z", "2026-10-20T10:30:00Z")
        .meet(CODE)
        .with_attendees(attendees)
}

#[tokio::test]
async fn calendar_participant_removal_revokes_grants_without_sweep() {
    let f = Fx::new().await;
    f.cal(&room_event(vec![
        ("ada@wrapt.example", "accepted"),
        ("ben@wrapt.example", "accepted"),
        ("pat@northwind.example", "accepted"),
    ]))
    .await;
    f.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
        .await;
    f.pump().await;
    let rec = f.pkg(REC).await;
    assert_eq!(rec.package_state, "ready", "{rec:?}");
    let prefix = rec.package_prefix.unwrap();
    assert!(f.files.revoked_prefixes().is_empty());

    // The calendar sync takes Ben off the invitation: the audience of the meeting shrinks.
    let id = f.live_meetings().await[0];
    sqlx::query(
        "DELETE FROM meetings.participant WHERE meeting_id = $1 AND email = 'ben@wrapt.example'",
    )
    .bind(id)
    .execute(f.test.admin())
    .await
    .unwrap();
    f.cal(
        &room_event(vec![
            ("ada@wrapt.example", "accepted"),
            ("pat@northwind.example", "accepted"),
        ])
        .updated("2026-10-20T09:00:00Z"),
    )
    .await;
    // No update_meeting, no settle, no sweep: the job did it.
    assert_eq!(f.files.revoked_prefixes(), vec![prefix]);
    assert_eq!(
        f.count_where("meeting", "media_revoke_due_at IS NOT NULL")
            .await,
        0
    );
}

#[tokio::test]
async fn retry_reenqueues_failed_packaging() {
    let f = Fx::new().await;
    f.packaged_room().await;
    sqlx::query(
        "UPDATE meetings.recording SET package_state = 'failed', package_error = 'unsupported_media', \
           package_file_id = NULL, package_prefix = NULL, probe = NULL, packaged_at = NULL, \
           raw_purge_due_at = NULL",
    )
    .execute(f.test.admin())
    .await
    .unwrap();
    let jobs = f.jobs_of(PACKAGE_RECORDING_KIND).await.len();
    let ada = f.session(1, Role::Member);
    f.svc.retry(&ada, "M-1", "insights").await.unwrap();
    let rec = f.pkg(REC).await;
    assert_eq!(rec.package_state, "pending", "{rec:?}");
    assert_eq!(rec.package_attempts, 0);
    assert_eq!(f.jobs_of(PACKAGE_RECORDING_KIND).await.len(), jobs + 1);
    f.pump().await;
    assert_eq!(f.pkg(REC).await.package_state, "ready");
}
