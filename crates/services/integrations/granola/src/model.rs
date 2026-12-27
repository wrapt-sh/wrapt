//! Granola's JSON objects (as `docs.granola.ai` describes them, API v1.6) and their mapping to the
//! domain types of `wrapt_integrations_api::granola`.
//!
//! * **Tolerant (D1).** Unknown fields are ignored; optional fields default. A required field of
//!   the wrong shape fails the parse of that response with
//!   [`ConnectorError::Permanent`] `bad_response` (see `client::Reply::json`); nothing panics.
//!   `SpeakerSource` and `SpeakerAttribution` are the domain types, which already keep unknown
//!   values (`Other`, `None`).
//! * **No private parts (D2).** `private_notes_text`, `private_notes_markdown` and `attachments`
//!   have no field here, so they cannot reach a type, a log line or an event.
//! * **No content in `Debug`.** Titles, names, emails and text never print; ids and counts do.

use std::fmt;

use serde::Deserialize;
use wrapt_core::time::Timestamp;
use wrapt_integrations_api::granola::{
    GranolaCalendarEvent, GranolaFolder, GranolaNote, GranolaPerson, GranolaSpeaker,
    GranolaTranscriptLine,
};
use wrapt_integrations_api::sdk::ConnectorError;

/// `User`: a note's owner or an attendee.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct WireUser {
    /// The display name, when Granola has one.
    #[serde(default)]
    pub name: Option<String>,
    /// The email address.
    pub email: String,
}

impl fmt::Debug for WireUser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WireUser").finish_non_exhaustive()
    }
}

/// An invitee of a calendar event.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct WireInvitee {
    /// The email address.
    pub email: String,
}

/// `calendar_event`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct WireCalendarEvent {
    /// The event's title.
    #[serde(default)]
    pub event_title: Option<String>,
    /// The invitees.
    #[serde(default)]
    pub invitees: Vec<WireInvitee>,
    /// The organiser's email address.
    #[serde(default)]
    pub organiser: Option<String>,
    /// The calendar event id.
    #[serde(default)]
    pub calendar_event_id: Option<String>,
    /// The scheduled start.
    #[serde(default)]
    pub scheduled_start_time: Option<Timestamp>,
    /// The scheduled end.
    #[serde(default)]
    pub scheduled_end_time: Option<Timestamp>,
}

impl fmt::Debug for WireCalendarEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WireCalendarEvent")
            .field("invitees", &self.invitees.len())
            .finish_non_exhaustive()
    }
}

/// A folder a note is in (the list includes the ancestors) or `GET /v1/folders` returns.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WireFolder {
    /// The folder id (`fol_...`).
    pub id: String,
    /// The folder's name.
    pub name: String,
    /// The parent folder, when it has one.
    #[serde(default)]
    pub parent_folder_id: Option<String>,
    /// The space the folder belongs to, when it is in one.
    #[serde(default)]
    pub space_id: Option<String>,
}

/// A space a note is in.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct WireSpace {
    /// The space id (`spa_...`).
    pub id: String,
    /// The space's name.
    #[serde(default)]
    pub name: Option<String>,
}

/// One transcript line. The speaker is the domain type: it already tolerates unknown values.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct WireTranscriptItem {
    /// Who spoke.
    pub speaker: GranolaSpeaker,
    /// What was said.
    pub text: String,
    /// When the line started.
    pub start_time: Timestamp,
    /// When the line ended.
    pub end_time: Timestamp,
}

impl fmt::Debug for WireTranscriptItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WireTranscriptItem")
            .field("text_len", &self.text.len())
            .finish_non_exhaustive()
    }
}

/// An item of `GET /v1/notes`.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct NoteSummary {
    /// The note id (`not_...`).
    pub id: String,
    /// The title.
    #[serde(default)]
    pub title: Option<String>,
    /// The note-taker.
    pub owner: WireUser,
    /// When the note was created.
    pub created_at: Timestamp,
    /// When the note last changed.
    pub updated_at: Timestamp,
    /// When the note was deleted (only keys with access to all workspace notes see it).
    #[serde(default)]
    pub deleted_at: Option<Timestamp>,
}

impl fmt::Debug for NoteSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NoteSummary")
            .field("id", &self.id)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish_non_exhaustive()
    }
}

/// `GET /v1/notes`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct NotesPage {
    /// The notes of this page.
    pub notes: Vec<NoteSummary>,
    /// Whether another page follows.
    #[serde(default, rename = "hasMore")]
    pub has_more: bool,
    /// The cursor of the next page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// `GET /v1/notes/{id}`: a note with its summary, optionally with the transcript. The private
/// parts (`private_notes_*`, `attachments`) have no field.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct Note {
    /// The note id (`not_...`).
    pub id: String,
    /// The title.
    #[serde(default)]
    pub title: Option<String>,
    /// The note-taker.
    pub owner: WireUser,
    /// When the note was created.
    pub created_at: Timestamp,
    /// When the note last changed.
    pub updated_at: Timestamp,
    /// When the note was deleted. A key with access to all workspace notes still gets a deleted
    /// note; the reader answers `NotFound` for it. Not part of the domain note.
    #[serde(default)]
    pub deleted_at: Option<Timestamp>,
    /// The note's web address.
    pub web_url: String,
    /// The calendar event, when the note has one.
    #[serde(default)]
    pub calendar_event: Option<WireCalendarEvent>,
    /// The attendees.
    #[serde(default)]
    pub attendees: Vec<WireUser>,
    /// The folders the note is in, ancestors included.
    #[serde(default)]
    pub folder_membership: Vec<WireFolder>,
    /// The spaces the note is in.
    #[serde(default)]
    pub space_membership: Vec<WireSpace>,
    /// Granola's AI summary as text.
    pub summary_text: String,
    /// Granola's AI summary as Markdown.
    #[serde(default)]
    pub summary_markdown: Option<String>,
    /// The transcript; `None` unless asked for with `include=transcript`.
    #[serde(default)]
    pub transcript: Option<Vec<WireTranscriptItem>>,
}

impl fmt::Debug for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Note")
            .field("id", &self.id)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .field("folders", &self.folder_membership.len())
            .field("transcript_lines", &self.transcript.as_ref().map(Vec::len))
            .finish_non_exhaustive()
    }
}

impl Note {
    /// The domain note: folders from `folder_membership` (`parent_folder_id` becomes `parent_id`),
    /// the calendar times mapped, the transcript in order (empty when it was not requested).
    ///
    /// # Errors
    /// [`ConnectorError::Permanent`] `bad_response` for a note without an id or a web address.
    pub fn into_domain(self) -> Result<GranolaNote, ConnectorError> {
        if self.id.is_empty() || self.web_url.is_empty() {
            return Err(ConnectorError::Permanent {
                code: "bad_response".to_owned(),
                message: "a note without an id or web address".to_owned(),
            });
        }
        Ok(GranolaNote {
            id: self.id,
            title: self.title,
            owner: person(self.owner),
            created_at: self.created_at,
            updated_at: self.updated_at,
            web_url: self.web_url,
            calendar_event: self.calendar_event.map(|e| GranolaCalendarEvent {
                event_title: e.event_title,
                invitees: e.invitees.into_iter().map(|i| i.email).collect(),
                organiser: e.organiser,
                calendar_event_id: e.calendar_event_id,
                scheduled_start: e.scheduled_start_time,
                scheduled_end: e.scheduled_end_time,
            }),
            attendees: self.attendees.into_iter().map(person).collect(),
            folders: self
                .folder_membership
                .into_iter()
                .map(|f| GranolaFolder {
                    id: f.id,
                    name: f.name,
                    parent_id: f.parent_folder_id,
                })
                .collect(),
            summary_text: self.summary_text,
            summary_markdown: self.summary_markdown,
            transcript: self
                .transcript
                .unwrap_or_default()
                .into_iter()
                .map(line)
                .collect(),
        })
    }
}

fn person(u: WireUser) -> GranolaPerson {
    GranolaPerson {
        name: u.name,
        email: u.email,
    }
}

/// A transcript item as a domain line.
#[must_use]
pub fn line(i: WireTranscriptItem) -> GranolaTranscriptLine {
    GranolaTranscriptLine {
        speaker: i.speaker,
        text: i.text,
        start_time: i.start_time,
        end_time: i.end_time,
    }
}

/// `GET /v1/notes/{id}/transcript`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct TranscriptPage {
    /// The lines of this page, in order.
    pub transcript: Vec<WireTranscriptItem>,
    /// Whether another page follows.
    #[serde(default, rename = "hasMore")]
    pub has_more: bool,
    /// The cursor of the next page.
    #[serde(default)]
    pub cursor: Option<String>,
}

/// `GET /v1/folders`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct FoldersPage {
    /// The folders of this page.
    pub folders: Vec<WireFolder>,
    /// Whether another page follows.
    #[serde(default, rename = "hasMore")]
    pub has_more: bool,
    /// The cursor of the next page.
    #[serde(default)]
    pub cursor: Option<String>,
}
