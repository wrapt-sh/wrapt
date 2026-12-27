//! Fixtures of the Meetings privacy tests (CC3 G4): a growth sync with an external guest, Pat
//! Example, who is the data subject; the handler as the privacy service calls it.
#![allow(dead_code, clippy::unwrap_used)]

use std::sync::Arc;

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_meetings::MeetingsPrivacy;
use wrapt_privacy_api::{LegalHolds, PrivacyCtx, SubjectIdentifiers, SubjectKind};

use super::Fx;
use super::notes::{Line, NoteSpec, PAT, Who};

pub const PAT_EMAIL: &str = "pat@northwind.example";
pub const PAT_NAME: &str = "Pat Example";

/// Pat Example, by address and by name.
pub fn pat() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec![PAT_EMAIL.to_owned()];
    s.names = vec![PAT_NAME.to_owned()];
    s
}

/// Pat by address only.
pub fn pat_email_only() -> SubjectIdentifiers {
    let mut s = SubjectIdentifiers::new(SubjectKind::ExternalPerson);
    s.emails = vec![PAT_EMAIL.to_owned()];
    s
}

/// The growth sync with Pat among the invitees: s0001 Ada, s0002 Ben (names Pat), s0003 Pat,
/// s0004 Cleo (names Pat).
pub fn pat_spec(note: &'static str, event: &'static str) -> NoteSpec {
    let mut spec = NoteSpec::growth(note, event);
    spec.attendees.push(PAT);
    if let Some(e) = &mut spec.event {
        e.invitees.push(PAT.1);
    }
    spec.summary = "Pat Example will send the contract; reach pat@northwind.example.";
    spec.lines = vec![
        Line {
            who: Who::Me,
            text: "Welcome everyone, let us start.",
            at: "2026-10-20T10:00:05Z",
            secs: 4,
        },
        Line {
            who: Who::Named("Ben Example"),
            text: "Pat Example asked about the pricing page.",
            at: "2026-10-20T10:00:20Z",
            secs: 5,
        },
        Line {
            who: Who::Named(PAT_NAME),
            text: "I will send the contract by Monday.",
            at: "2026-10-20T10:00:40Z",
            secs: 5,
        },
        Line {
            who: Who::Named("Cleo Example"),
            text: "Thanks Pat Example, that helps.",
            at: "2026-10-20T10:01:10Z",
            secs: 3,
        },
    ];
    spec
}

/// Insights for [`pat_spec`]: a decision and an action item that name Pat, one item citing Pat's
/// own words (s0003) and one citing Ben's (s0002).
pub fn pat_insights() -> Value {
    json!({
        "language": "en",
        "chapters": [
            {"start_segment": "s0001", "title": "Pat Example and pricing"},
            {"start_segment": "s0003", "title": "The contract"}
        ],
        "decisions": [
            {"text": "Pat Example approves the pricing page", "evidence": ["s0003"], "refs": []}
        ],
        "action_items": [
            {"text": "Send the contract promised by Pat Example", "owner": null,
             "due": {"date": "2026-10-26", "phrase": "by Monday"}, "evidence": ["s0003"],
             "kind_hint": null, "refs": [], "owner_side": "internal"},
            {"text": "Review the pricing page", "owner": null,
             "due": null, "evidence": ["s0002"],
             "kind_hint": null, "refs": [], "owner_side": "internal"}
        ],
        "mentions": [],
        "salient_terms": ["contract"]
    })
}

impl Fx {
    /// Imports the Pat sync as `note` / `event` and returns its meeting.
    pub async fn pat_meeting(&self, note: &'static str, event: &'static str) -> Uuid {
        self.process(&pat_spec(note, event), pat_insights()).await
    }

    pub fn handler(&self) -> Arc<MeetingsPrivacy> {
        Arc::new(MeetingsPrivacy::new(self.deps.clone()))
    }

    /// The handler's context: a system context with the given holds.
    pub fn pcx(&self, holds: &[Uuid]) -> PrivacyCtx {
        PrivacyCtx::system(
            "meetings",
            self.clock.clone(),
            LegalHolds::new(holds.iter().copied()),
            None,
        )
    }

    /// One text column of the meeting's table.
    pub async fn text_of(&self, sql: &str, id: Uuid) -> Option<String> {
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql.to_owned()))
            .bind(id)
            .fetch_one(self.test.admin())
            .await
            .unwrap()
    }

    /// Every text of the meeting that a person could read, joined: the title, summaries, lines,
    /// speakers, participants, chapters, decisions, items and the stored model answers.
    pub async fn everything_of(&self, id: Uuid) -> String {
        let parts: Vec<String> = sqlx::query_scalar(
            "SELECT t FROM ( \
               SELECT title AS t FROM meetings.meeting WHERE id = $1 \
               UNION ALL SELECT summary_md FROM meetings.capture WHERE meeting_id = $1 \
               UNION ALL SELECT summary_edited_md FROM meetings.capture WHERE meeting_id = $1 \
               UNION ALL SELECT s.text FROM meetings.transcript_segment s \
                  JOIN meetings.transcript x ON x.id = s.transcript_id WHERE x.meeting_id = $1 \
               UNION ALL SELECT sp.label FROM meetings.transcript_speaker sp \
                  JOIN meetings.transcript x ON x.id = sp.transcript_id WHERE x.meeting_id = $1 \
               UNION ALL SELECT display_name FROM meetings.participant WHERE meeting_id = $1 \
               UNION ALL SELECT email FROM meetings.participant WHERE meeting_id = $1 \
               UNION ALL SELECT title FROM meetings.chapter WHERE meeting_id = $1 \
               UNION ALL SELECT text FROM meetings.decision WHERE meeting_id = $1 \
               UNION ALL SELECT text FROM meetings.action_item WHERE meeting_id = $1 \
               UNION ALL SELECT output::text FROM meetings.insight_run WHERE meeting_id = $1 \
               UNION ALL SELECT e.title || ' ' || e.attendees::text FROM meetings.calendar_event e \
                  JOIN meetings.calendar_event_link l ON l.calendar_event_id = e.id \
                  WHERE l.meeting_id = $1 \
             ) q WHERE t IS NOT NULL",
        )
        .bind(id)
        .fetch_all(self.test.admin())
        .await
        .unwrap();
        parts.join("\n")
    }
}
