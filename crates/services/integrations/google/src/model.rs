//! Google's wire shapes, tolerant on purpose: unknown members are ignored and nearly every member
//! is optional, so a change on Google's side cannot fail a sync.

use std::fmt;

use serde::Deserialize;
use serde_json::Value;

/// A moment or a date, as Google sends it.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireTime {
    /// RFC 3339 for a timed event.
    pub date_time: Option<String>,
    /// `YYYY-MM-DD` for an all-day event.
    pub date: Option<String>,
    /// The IANA time zone.
    pub time_zone: Option<String>,
}

/// An organizer or creator.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WirePerson {
    /// The email address.
    pub email: Option<String>,
    /// The display name.
    pub display_name: Option<String>,
    /// Whether this is the connected account.
    #[serde(rename = "self")]
    pub is_self: bool,
}

/// An attendee.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireAttendee {
    /// The email address.
    pub email: Option<String>,
    /// The display name.
    pub display_name: Option<String>,
    /// The response.
    pub response_status: Option<String>,
    /// Whether the attendee organizes the event.
    pub organizer: bool,
    /// Whether the attendee is a resource.
    pub resource: bool,
    /// Whether this is the connected account.
    #[serde(rename = "self")]
    pub is_self: bool,
    /// Whether attendance is optional.
    pub optional: bool,
}

/// One way to join.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireEntryPoint {
    /// `video`, `phone`, `sip` or `more`.
    pub entry_point_type: Option<String>,
    /// The URI.
    pub uri: Option<String>,
    /// The meeting code.
    pub meeting_code: Option<String>,
    /// The label.
    pub label: Option<String>,
}

/// The key of a conference solution.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct WireSolutionKey {
    /// For example `hangoutsMeet` or `addOn`.
    #[serde(rename = "type")]
    pub kind: Option<String>,
}

/// A conference solution.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct WireSolution {
    /// The solution's key.
    pub key: WireSolutionKey,
}

/// The conference data of an event.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireConference {
    /// The conference id.
    pub conference_id: Option<String>,
    /// The solution.
    pub conference_solution: WireSolution,
    /// How to join.
    pub entry_points: Vec<WireEntryPoint>,
}

/// One event of the Calendar API (`events` resource), the members the connector reads. A
/// cancelled entry of a sync listing may carry only `id` and `status`.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireEvent {
    /// The event id.
    pub id: String,
    /// `confirmed`, `tentative` or `cancelled`.
    pub status: Option<String>,
    /// `default`, `public`, `private` or `confidential`.
    pub visibility: Option<String>,
    /// The iCalendar UID.
    #[serde(rename = "iCalUID")]
    pub ical_uid: Option<String>,
    /// The series an instance belongs to.
    pub recurring_event_id: Option<String>,
    /// An instance's start in the series' schedule.
    pub original_start_time: Option<WireTime>,
    /// The start.
    pub start: Option<WireTime>,
    /// The end.
    pub end: Option<WireTime>,
    /// The recurrence lines.
    pub recurrence: Vec<String>,
    /// Last modification (RFC 3339).
    pub updated: Option<String>,
    /// The entity tag.
    pub etag: Option<String>,
    /// The sequence number.
    pub sequence: Option<i64>,
    /// The title.
    pub summary: Option<String>,
    /// The description.
    pub description: Option<String>,
    /// The location.
    pub location: Option<String>,
    /// The organizer.
    pub organizer: Option<WirePerson>,
    /// The creator.
    pub creator: Option<WirePerson>,
    /// The attendees.
    pub attendees: Vec<WireAttendee>,
    /// Whether Google left attendees out.
    pub attendees_omitted: bool,
    /// The conference data.
    pub conference_data: Option<WireConference>,
    /// The classic Meet link.
    pub hangout_link: Option<String>,
    /// `default`, `outOfOffice`, `focusTime`, ...
    pub event_type: Option<String>,
    /// `opaque` or `transparent`.
    pub transparency: Option<String>,
}

/// Prints ids and flags only: titles, people and links are never printed.
impl fmt::Debug for WireEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WireEvent")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("visibility", &self.visibility)
            .field("attendees", &self.attendees.len())
            .finish_non_exhaustive()
    }
}

/// One page of an events listing.
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EventsPage {
    /// The entries, left raw so one odd entry cannot fail the page (see [`Self::events`]).
    pub items: Vec<Value>,
    /// The token of the next page.
    pub next_page_token: Option<String>,
    /// The sync token, on the last page.
    pub next_sync_token: Option<String>,
}

impl EventsPage {
    /// The entries that parse as events; others are skipped with a warning (no content logged).
    #[must_use]
    pub fn events(&self) -> Vec<WireEvent> {
        self.items
            .iter()
            .filter_map(
                |item| match serde_json::from_value::<WireEvent>(item.clone()) {
                    Ok(event) if !event.id.is_empty() => Some(event),
                    _ => {
                        tracing::warn!("skipping a calendar entry without a usable id");
                        None
                    }
                },
            )
            .collect()
    }
}

/// The `userinfo` answer.
#[derive(Clone, Default, Deserialize)]
#[serde(default)]
pub struct UserInfo {
    /// The stable account id.
    pub sub: String,
    /// The email address.
    pub email: Option<String>,
    /// Whether the address is verified.
    pub email_verified: Option<bool>,
    /// The Workspace domain, if any.
    pub hd: Option<String>,
}

impl fmt::Debug for UserInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserInfo").finish_non_exhaustive()
    }
}

/// A page of `conferenceRecords.list`.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireRecordsPage {
    /// The records.
    pub conference_records: Vec<WireConferenceRecord>,
    /// The next page.
    pub next_page_token: Option<String>,
}

/// A conference record: the names and times only are read.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireConferenceRecord {
    /// `conferenceRecords/{id}`.
    pub name: String,
    /// RFC 3339.
    pub start_time: Option<String>,
    /// RFC 3339; absent while the conference runs.
    pub end_time: Option<String>,
    /// `spaces/{id}`.
    pub space: Option<String>,
}

/// A page of `recordings.list`.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireRecordingsPage {
    /// The recordings.
    pub recordings: Vec<WireRecording>,
    /// The next page.
    pub next_page_token: Option<String>,
}

/// A recording.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireRecording {
    /// `conferenceRecords/{id}/recordings/{id}`.
    pub name: String,
    /// `STARTED`, `ENDED` or `FILE_GENERATED`.
    pub state: Option<String>,
    /// RFC 3339.
    pub start_time: Option<String>,
    /// RFC 3339.
    pub end_time: Option<String>,
    /// Where the file is.
    pub drive_destination: Option<WireDriveDestination>,
}

/// A recording's Drive destination.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireDriveDestination {
    /// The Drive file id (Google may prefix it with `files/`).
    pub file: Option<String>,
}

/// A meeting space: only the meeting code is read.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WireSpace {
    /// `abc-mnop-xyz`.
    pub meeting_code: Option<String>,
}
