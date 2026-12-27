//! Helpers for the packaging and playback tests (CC3 G2).
#![allow(dead_code, clippy::unwrap_used)]

use uuid::Uuid;
use wrapt_core::time::Timestamp;

use super::Fx;
use super::google::connection_of;
use super::recordings::{MeetRec, ts};

pub const CODE: &str = "abc-defg-hij";
pub const REC: &str = "conferenceRecords/c1/recordings/r1";
pub const REC2: &str = "conferenceRecords/c2/recordings/r2";

/// The packaging columns of one recording.
#[derive(Debug, sqlx::FromRow)]
pub struct Pkg {
    pub id: Uuid,
    pub status: String,
    pub generation: i64,
    pub file_id: Option<Uuid>,
    pub duration_ms: Option<i64>,
    pub package_state: String,
    pub package_file_id: Option<Uuid>,
    pub package_prefix: Option<String>,
    pub package_version: Option<i32>,
    pub probe: Option<serde_json::Value>,
    pub packaged_at: Option<Timestamp>,
    pub package_attempts: i32,
    pub package_error: Option<String>,
    pub purge_due_at: Option<Timestamp>,
    pub raw_purge_due_at: Option<Timestamp>,
    pub raw_purge_next_at: Option<Timestamp>,
    pub raw_purged_at: Option<Timestamp>,
    pub package_purge_due_at: Option<Timestamp>,
    pub package_purge_next_at: Option<Timestamp>,
}

impl Fx {
    pub async fn pkg(&self, provider_ref: &str) -> Pkg {
        sqlx::query_as(
            "SELECT id, status, generation, file_id, duration_ms, package_state, package_file_id, \
               package_prefix, package_version, probe, packaged_at, package_attempts, package_error, \
               purge_due_at, raw_purge_due_at, raw_purge_next_at, raw_purged_at, \
               package_purge_due_at, package_purge_next_at \
             FROM meetings.recording WHERE provider_ref = $1",
        )
        .bind(provider_ref)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    /// A room meeting (Ada's, restricted to her) for the Meet code.
    pub async fn room(&self) -> Uuid {
        self.recording_meeting(
            &format!("meet:{CODE}"),
            "2026-10-20T10:00:00Z",
            "2026-10-20T10:30:00Z",
        )
        .await
    }

    /// Recording `n` of the room, with a Drive file Ada's connection can read.
    pub async fn put_meet(&self, n: u32, start: &str, end: &str) -> MeetRec {
        let rec = MeetRec::new(n, CODE, start, end);
        self.meet
            .put(connection_of(1), &rec.file, 64 * 1024, Some(600_000));
        self.emit_meet(1, &rec).await;
        rec
    }

    /// A room meeting with one stored and packaged recording (10:02 to 10:12). Returns the
    /// meeting and the recording id.
    pub async fn packaged_room(&self) -> (Uuid, Uuid) {
        let meeting = self.room().await;
        self.put_meet(1, "2026-10-20T10:02:00Z", "2026-10-20T10:12:00Z")
            .await;
        self.pump().await;
        let rec = self.pkg(REC).await;
        assert_eq!(rec.status, "stored");
        assert_eq!(rec.package_state, "ready", "{rec:?}");
        (meeting, rec.id)
    }

    /// The audit entries of `action` about `subject_ref`.
    pub async fn audited(&self, action: &str, subject_ref: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM audit.entry WHERE category = 'sensitive_read' \
             AND action = $1 AND subject_ref = $2",
        )
        .bind(action)
        .bind(subject_ref)
        .fetch_one(self.test.admin())
        .await
        .unwrap()
    }

    pub fn at(&self, s: &str) -> Timestamp {
        ts(s)
    }
}

use super::ai::growth_insights;
use super::notes::NoteSpec;

impl Fx {
    /// M-1 from a Granola note (growth sync; its first transcript line is at 10:00:05) with a
    /// stored and packaged Meet recording from 10:00:30 to 10:10:30 (600 s).
    pub async fn transcript_room(&self) -> Uuid {
        let id = self
            .process(&NoteSpec::growth("not_aaa", "evt-1"), growth_insights())
            .await;
        sqlx::query(
            "UPDATE meetings.meeting SET conference_key = $2, scheduled_start = $3, \
               scheduled_end = $4, actual_start = $3, actual_end = $4, \
               organiser_email = 'ada@wrapt.example' WHERE id = $1",
        )
        .bind(id)
        .bind(format!("meet:{CODE}"))
        .bind(ts("2026-10-20T10:00:00Z"))
        .bind(ts("2026-10-20T10:30:00Z"))
        .execute(self.test.admin())
        .await
        .unwrap();
        self.put_meet(1, "2026-10-20T10:00:30Z", "2026-10-20T10:10:30Z")
            .await;
        self.pump().await;
        assert_eq!(self.pkg(REC).await.package_state, "ready");
        id
    }

    /// Replaces the chapters with `(title, start_ms)` on the transcript clock.
    pub async fn set_chapters(&self, meeting: Uuid, chapters: &[(&str, i64)]) {
        sqlx::query("DELETE FROM meetings.chapter WHERE meeting_id = $1")
            .bind(meeting)
            .execute(self.test.admin())
            .await
            .unwrap();
        for (seq, (title, start)) in (0_i64..).zip(chapters) {
            sqlx::query(
                "INSERT INTO meetings.chapter (id, meeting_id, transcript_id, seq, title, start_ms) \
                 SELECT $1, $2, t.id, $3, $4, $5 FROM meetings.transcript t \
                 WHERE t.meeting_id = $2 AND t.is_current",
            )
            .bind(Uuid::now_v7())
            .bind(meeting)
            .bind(seq)
            .bind(title)
            .bind(start)
            .execute(self.test.admin())
            .await
            .unwrap();
        }
    }
}
