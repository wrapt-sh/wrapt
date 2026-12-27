//! Native recordings move with a merge, inside the merge transaction (CC1b plan D3a, G4). The
//! objection and purge-after-merge cases belong with the purge integration (G5).

use super::support::Fx;
use super::support::google::Cal;
use super::support::notes::NoteSpec;
use uuid::Uuid;

fn event(id: &str, owner: u128) -> Cal {
    Cal::new(id, "2026-10-20T10:00:00Z", "2026-10-20T10:30:00Z")
        .titled("Fictional growth sync")
        .with_attendees(vec![
            ("ada@wrapt.example", "accepted"),
            ("ben@wrapt.example", "accepted"),
            ("cleo@wrapt.example", "accepted"),
        ])
        .by(owner)
}

#[tokio::test]
async fn merge_moves_recordings_in_the_merge_transaction() {
    let f = Fx::new().await;
    f.put_and_sync(&NoteSpec::growth("not_e1", "evt-e1")).await;
    let mut ben = NoteSpec::growth("not_e2", "evt-e2");
    ben.owner = super::support::notes::BEN;
    f.put_and_sync(&ben).await;
    let older = f.meeting_of_note("not_e1").await;
    let newer = f.meeting_of_note("not_e2").await;
    // The newer meeting holds a stored recording and a failed one; the older holds one too.
    let mut ids = Vec::new();
    for (meeting, status, n) in [
        (newer, "stored", 1),
        (newer, "failed", 2),
        (older, "stored", 3),
    ] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO meetings.recording (id, meeting_id, provider, provider_ref, conference_key, \
               started_at, ended_at, provider_file_id, status, first_seen_at, created_at, updated_at) \
             VALUES ($1, $2, 'meet_native', $3, 'meet:abc-defg-hij', now(), now(), 'f', $4, now(), now(), now())",
        )
        .bind(id)
        .bind(meeting)
        .bind(format!("conferenceRecords/c{n}/recordings/r{n}"))
        .bind(status)
        .execute(f.test.admin())
        .await
        .unwrap();
        ids.push(id);
    }
    f.cal(&event("evt-e1", 1)).await;
    f.cal(&event("evt-e2", 2)).await;
    assert_eq!(
        f.live_meetings().await,
        vec![older],
        "the older meeting survives"
    );
    let owners: Vec<Uuid> =
        sqlx::query_scalar("SELECT meeting_id FROM meetings.recording ORDER BY provider_ref")
            .fetch_all(f.test.admin())
            .await
            .unwrap();
    assert_eq!(
        owners,
        vec![older, older, older],
        "every recording follows the survivor"
    );
}
