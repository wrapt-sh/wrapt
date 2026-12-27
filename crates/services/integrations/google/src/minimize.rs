//! Mapping a Google event to the payload and bounding its size (SV3b D12, ADR-0046).
//!
//! A `private` or `confidential` event is mapped to its minimised members only; the content
//! members are never read for it. Other events carry their content under fixed caps. A payload
//! above [`SOFT_LIMIT`] is reduced step by step so the outbox never meets the 64 KB check
//! (ADR-0006).

use wrapt_core::time::Timestamp;
use wrapt_integrations_api::events::{
    GoogleAttendee, GoogleCalendarEvent, GoogleCalendarEventSyncedV1, GoogleConference,
    GoogleEntryPoint, GoogleEventTime, GooglePerson,
};

use crate::model::{WireAttendee, WireEvent, WirePerson, WireTime};

/// A payload above this many bytes is reduced (the hard limit is 64 KiB).
pub const SOFT_LIMIT: usize = 60_000;
const ID_CAP: usize = 1024;
const SUMMARY_CAP: usize = 1024;
const LOCATION_CAP: usize = 1024;
const DESCRIPTION_CAP: usize = 8 * 1024;
const EMAIL_CAP: usize = 254;
const NAME_CAP: usize = 256;
const MAX_ATTENDEES: usize = 200;
const MAX_ENTRY_POINTS: usize = 10;
const URI_CAP: usize = 2048;
const LABEL_CAP: usize = 256;
const MAX_RECURRENCE: usize = 20;
const RECURRENCE_CAP: usize = 1024;
const ZONE_CAP: usize = 64;
const SHORT_CAP: usize = 64;

/// `s` cut to at most `max` bytes at a character boundary.
#[must_use]
pub fn cut(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_owned();
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

fn cut_opt(s: Option<&String>, max: usize) -> Option<String> {
    s.map(|s| cut(s, max))
}

fn time(t: &WireTime) -> GoogleEventTime {
    GoogleEventTime {
        date_time: t
            .date_time
            .as_deref()
            .and_then(|s| s.parse::<Timestamp>().ok()),
        date: cut_opt(t.date.as_ref(), 16),
        time_zone: cut_opt(t.time_zone.as_ref(), ZONE_CAP),
    }
}

fn person(p: &WirePerson) -> GooglePerson {
    GooglePerson {
        email: cut_opt(p.email.as_ref(), EMAIL_CAP),
        display_name: cut_opt(p.display_name.as_ref(), NAME_CAP),
        is_self: p.is_self,
    }
}

fn attendee(a: &WireAttendee) -> GoogleAttendee {
    GoogleAttendee {
        email: cut_opt(a.email.as_ref(), EMAIL_CAP),
        display_name: cut_opt(a.display_name.as_ref(), NAME_CAP),
        response_status: cut_opt(a.response_status.as_ref(), SHORT_CAP),
        organizer: a.organizer,
        resource: a.resource,
        is_self: a.is_self,
        optional: a.optional,
    }
}

/// The members every event keeps, minimised or not.
fn skeleton(wire: &WireEvent) -> GoogleCalendarEvent {
    GoogleCalendarEvent {
        id: cut(&wire.id, ID_CAP),
        ical_uid: cut_opt(wire.ical_uid.as_ref(), ID_CAP),
        recurring_event_id: cut_opt(wire.recurring_event_id.as_ref(), ID_CAP),
        original_start: wire.original_start_time.as_ref().map(time),
        status: wire
            .status
            .as_deref()
            .map_or_else(|| "confirmed".to_owned(), |s| cut(s, SHORT_CAP)),
        visibility: wire
            .visibility
            .as_deref()
            .map_or_else(|| "default".to_owned(), |s| cut(s, SHORT_CAP)),
        minimized: false,
        oversized: false,
        start: wire.start.as_ref().map(time),
        end: wire.end.as_ref().map(time),
        recurrence: wire
            .recurrence
            .iter()
            .take(MAX_RECURRENCE)
            .map(|line| cut(line, RECURRENCE_CAP))
            .collect(),
        updated: wire
            .updated
            .as_deref()
            .and_then(|s| s.parse::<Timestamp>().ok()),
        etag: cut_opt(wire.etag.as_ref(), ID_CAP),
        sequence: wire.sequence,
        summary: None,
        description: None,
        description_truncated: false,
        location: None,
        organizer: None,
        creator: None,
        attendees: Vec::new(),
        attendees_omitted: false,
        conference: None,
        hangout_link: None,
        event_type: None,
        transparency: None,
    }
}

/// The payload member for a Google event (D12).
#[must_use]
pub fn map_event(wire: &WireEvent) -> GoogleCalendarEvent {
    let mut event = skeleton(wire);
    if matches!(event.visibility.as_str(), "private" | "confidential") {
        // Content is never read for these events.
        event.minimized = true;
        return event;
    }
    event.summary = cut_opt(wire.summary.as_ref(), SUMMARY_CAP);
    if let Some(description) = &wire.description {
        event.description_truncated = description.len() > DESCRIPTION_CAP;
        event.description = Some(cut(description, DESCRIPTION_CAP));
    }
    event.location = cut_opt(wire.location.as_ref(), LOCATION_CAP);
    event.organizer = wire.organizer.as_ref().map(person);
    event.creator = wire.creator.as_ref().map(person);
    event.attendees = wire
        .attendees
        .iter()
        .take(MAX_ATTENDEES)
        .map(attendee)
        .collect();
    event.attendees_omitted = wire.attendees_omitted || wire.attendees.len() > MAX_ATTENDEES;
    event.conference = wire.conference_data.as_ref().map(|c| GoogleConference {
        solution_type: cut_opt(c.conference_solution.key.kind.as_ref(), SHORT_CAP),
        conference_id: cut_opt(c.conference_id.as_ref(), ID_CAP),
        entry_points: c
            .entry_points
            .iter()
            .filter_map(|p| {
                Some(GoogleEntryPoint {
                    entry_point_type: cut(
                        p.entry_point_type.as_deref().unwrap_or("more"),
                        SHORT_CAP,
                    ),
                    uri: cut(p.uri.as_ref()?, URI_CAP),
                    meeting_code: cut_opt(p.meeting_code.as_ref(), LABEL_CAP),
                    label: cut_opt(p.label.as_ref(), LABEL_CAP),
                })
            })
            .take(MAX_ENTRY_POINTS)
            .collect(),
    });
    event.hangout_link = cut_opt(wire.hangout_link.as_ref(), URI_CAP);
    event.event_type = cut_opt(wire.event_type.as_ref(), SHORT_CAP);
    event.transparency = cut_opt(wire.transparency.as_ref(), SHORT_CAP);
    event
}

fn measure(payload: &GoogleCalendarEventSyncedV1) -> usize {
    serde_json::to_vec(payload).map_or(usize::MAX, |bytes| bytes.len())
}

/// Reduces `payload` until it serializes to at most [`SOFT_LIMIT`] bytes: drop the description;
/// then cut the attendees to 100, 25 and none (`attendees_omitted`); then emit the minimised form
/// with `oversized` (and, only for adversarial ids, without recurrence either).
#[must_use]
pub fn bounded(mut payload: GoogleCalendarEventSyncedV1) -> GoogleCalendarEventSyncedV1 {
    if measure(&payload) <= SOFT_LIMIT {
        return payload;
    }
    if payload.event.description.take().is_some() {
        payload.event.description_truncated = true;
    }
    if measure(&payload) <= SOFT_LIMIT {
        return payload;
    }
    for keep in [100, 25, 0] {
        if payload.event.attendees.len() > keep {
            payload.event.attendees.truncate(keep);
            payload.event.attendees_omitted = true;
        }
        if measure(&payload) <= SOFT_LIMIT {
            return payload;
        }
    }
    let mut event = GoogleCalendarEvent::minimized_from(&payload.event);
    event.oversized = true;
    payload.event = event;
    if measure(&payload) > SOFT_LIMIT {
        payload.event.recurrence.clear();
    }
    payload
}
