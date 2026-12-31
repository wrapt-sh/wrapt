//! Granola notes as modules read them (ADR-0047 section 5): the domain types of
//! [`GranolaNotes`](crate::domain::GranolaNotes).
//!
//! The types tolerate unknown fields and values (Granola's API is young). They carry no
//! `private_notes_*` and no `attachments`: the connector never reads them (ADR-0047 section 5).

use std::fmt;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use wrapt_core::time::Timestamp;

/// A person Granola names: an owner or an attendee.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GranolaPerson {
    /// The display name, when Granola has one.
    #[serde(default)]
    pub name: Option<String>,
    /// The email address.
    pub email: String,
}

impl fmt::Debug for GranolaPerson {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GranolaPerson").finish_non_exhaustive()
    }
}

/// The calendar event a note belongs to.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GranolaCalendarEvent {
    /// The event's title.
    #[serde(default)]
    pub event_title: Option<String>,
    /// The invitees' email addresses.
    #[serde(default)]
    pub invitees: Vec<String>,
    /// The organiser's email address.
    #[serde(default)]
    pub organiser: Option<String>,
    /// The Google Calendar event id (with the instance suffix for recurring occurrences).
    #[serde(default)]
    pub calendar_event_id: Option<String>,
    /// The scheduled start.
    #[serde(default)]
    pub scheduled_start: Option<Timestamp>,
    /// The scheduled end.
    #[serde(default)]
    pub scheduled_end: Option<Timestamp>,
}

impl fmt::Debug for GranolaCalendarEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GranolaCalendarEvent")
            .field("invitees", &self.invitees.len())
            .finish_non_exhaustive()
    }
}

/// A Granola folder a note is in (ancestors included).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GranolaFolder {
    /// The folder id (`fol_...`).
    pub id: String,
    /// The folder's name.
    pub name: String,
    /// The parent folder, when it has one.
    #[serde(default)]
    pub parent_id: Option<String>,
}

/// Where a transcript line was heard. Granola says the set may grow, so an unknown value is kept
/// as [`Other`](Self::Other).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpeakerSource {
    /// The note-taker's microphone.
    Microphone,
    /// The system audio (other participants).
    Speaker,
    /// A value this version does not know.
    Other(String),
}

impl SpeakerSource {
    /// The wire string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match self {
            Self::Microphone => "microphone",
            Self::Speaker => "speaker",
            Self::Other(s) => s,
        }
    }
}

impl Serialize for SpeakerSource {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for SpeakerSource {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Ok(match s.as_str() {
            "microphone" => Self::Microphone,
            "speaker" => Self::Speaker,
            _ => Self::Other(s),
        })
    }
}

/// Granola's attribution of a line to the note-taker or to someone else.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpeakerAttribution {
    /// The note-taker.
    Me,
    /// Another participant.
    Them,
}

/// Parses an optional attribution; an unknown value is `None`.
fn tolerant_attribution<'de, D: Deserializer<'de>>(
    d: D,
) -> Result<Option<SpeakerAttribution>, D::Error> {
    let v = Option::<String>::deserialize(d)?;
    Ok(match v.as_deref() {
        Some("me") => Some(SpeakerAttribution::Me),
        Some("them") => Some(SpeakerAttribution::Them),
        _ => None,
    })
}

/// Who spoke a transcript line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GranolaSpeaker {
    /// Where the line was heard.
    pub source: SpeakerSource,
    /// `me` or `them`, when Granola says; an unknown value reads as `None`.
    #[serde(default, deserialize_with = "tolerant_attribution")]
    pub attribution: Option<SpeakerAttribution>,
    /// An anonymous label such as "Speaker A" (iOS).
    #[serde(default)]
    pub diarization_label: Option<String>,
    /// The speaker's name, only when Granola identified them.
    #[serde(default)]
    pub name: Option<String>,
}

/// One transcript line.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GranolaTranscriptLine {
    /// Who spoke.
    pub speaker: GranolaSpeaker,
    /// What was said.
    pub text: String,
    /// When the line started.
    pub start_time: Timestamp,
    /// When the line ended.
    pub end_time: Timestamp,
}

impl fmt::Debug for GranolaTranscriptLine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GranolaTranscriptLine")
            .field("text_len", &self.text.len())
            .finish_non_exhaustive()
    }
}

/// A full Granola note: summary, transcript, attendees, calendar event and folders.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GranolaNote {
    /// The note id (`not_...`).
    pub id: String,
    /// The title.
    #[serde(default)]
    pub title: Option<String>,
    /// The note-taker.
    pub owner: GranolaPerson,
    /// When the note was created.
    pub created_at: Timestamp,
    /// When the note last changed.
    pub updated_at: Timestamp,
    /// The note's web address.
    pub web_url: String,
    /// The calendar event, when the note has one.
    #[serde(default)]
    pub calendar_event: Option<GranolaCalendarEvent>,
    /// The attendees.
    #[serde(default)]
    pub attendees: Vec<GranolaPerson>,
    /// The folders the note is in, ancestors included.
    #[serde(default)]
    pub folders: Vec<GranolaFolder>,
    /// Granola's AI summary as text.
    pub summary_text: String,
    /// Granola's AI summary as Markdown.
    #[serde(default)]
    pub summary_markdown: Option<String>,
    /// The transcript, in order.
    #[serde(default)]
    pub transcript: Vec<GranolaTranscriptLine>,
}

impl fmt::Debug for GranolaNote {
    /// Prints the id and counts only: no title, names, emails, summary or transcript text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GranolaNote")
            .field("id", &self.id)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("attendees", &self.attendees.len())
            .field("folders", &self.folders.len())
            .field("summary_len", &self.summary_text.len())
            .field("transcript_lines", &self.transcript.len())
            .finish_non_exhaustive()
    }
}

/// The answer to [`GranolaNotes::note`](crate::domain::GranolaNotes::note).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GranolaNoteRead {
    /// The note.
    Found(Box<GranolaNote>),
    /// Deleted, unshared, not yet summarised, or outside the connection's folder.
    NotFound,
    /// No active Granola connection.
    NotConfigured,
}
