//! Minimisation and bounded size of calendar events (plan D12).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_integrations_api::events::{
    GoogleAttendee, GoogleCalendarEvent, GoogleCalendarEventSyncedV1, GoogleEventTime,
};
use wrapt_integrations_google::fake::Fixtures;
use wrapt_integrations_google::{WireEvent, bounded, map_event};

const LIMIT: usize = 60_000;

fn wire(id: &str) -> WireEvent {
    let event = Fixtures::calendar()
        .events()
        .into_iter()
        .find(|e| e["id"] == id)
        .unwrap_or_else(|| panic!("fixture {id}"));
    serde_json::from_value(event).unwrap()
}

fn payload(event: GoogleCalendarEvent) -> GoogleCalendarEventSyncedV1 {
    GoogleCalendarEventSyncedV1 {
        connection_id: Uuid::nil(),
        owner_user_id: Uuid::nil(),
        account_email: Some("maya@wrapt.example".to_owned()),
        calendar_id: "primary".to_owned(),
        listing_id: None,
        event,
    }
}

fn size(p: &GoogleCalendarEventSyncedV1) -> usize {
    serde_json::to_vec(p).unwrap().len()
}

fn blank(id: &str) -> GoogleCalendarEvent {
    GoogleCalendarEvent::minimized_from(&GoogleCalendarEvent {
        id: id.to_owned(),
        ical_uid: None,
        recurring_event_id: None,
        original_start: None,
        status: "confirmed".to_owned(),
        visibility: "default".to_owned(),
        minimized: false,
        oversized: false,
        start: Some(GoogleEventTime::default()),
        end: None,
        recurrence: vec![],
        updated: None,
        etag: None,
        sequence: None,
        summary: None,
        description: None,
        description_truncated: false,
        location: None,
        organizer: None,
        creator: None,
        attendees: vec![],
        attendees_omitted: false,
        conference: None,
        hangout_link: None,
        event_type: None,
        transparency: None,
    })
}

fn attendee(n: usize, email_bytes: usize) -> GoogleAttendee {
    GoogleAttendee {
        email: Some(format!(
            "{n:04}{}@northwind.example",
            "x".repeat(email_bytes)
        )),
        display_name: Some(format!("Guest {n}")),
        ..GoogleAttendee::default()
    }
}

const MINIMISED_MEMBERS: &[&str] = &[
    "id",
    "ical_uid",
    "recurring_event_id",
    "original_start",
    "status",
    "visibility",
    "minimized",
    "start",
    "end",
    "recurrence",
    "updated",
    "etag",
    "sequence",
];

#[test]
fn private_and_confidential_events_carry_only_the_minimised_members() {
    for (id, visibility) in [
        ("evt-private-1on1", "private"),
        ("evt-confidential-board", "confidential"),
    ] {
        let mapped = map_event(&wire(id));
        assert_eq!(mapped.visibility, visibility);
        assert!(mapped.minimized);
        let json = serde_json::to_value(&mapped).unwrap();
        let object = json.as_object().unwrap();
        for key in object.keys() {
            assert!(
                MINIMISED_MEMBERS.contains(&key.as_str()),
                "{id} leaks member {key}"
            );
        }
        assert!(object.contains_key("start") && object.contains_key("end"));
        let text = json.to_string();
        for secret in [
            "Dentist",
            "Clinic",
            "Sam Secret",
            "sam.secret",
            "Secret private",
            "zzz-zzzz",
            "Acquisition",
            "Boardroom",
            "Chris Confidential",
            "cfo@contoso",
            "Price discussion",
            "maya@wrapt.example",
        ] {
            assert!(!text.contains(secret), "{id} leaks {secret}");
        }
    }
}

#[test]
fn an_ordinary_event_maps_every_member() {
    let e = map_event(&wire("evt-meet-pipeline"));
    assert!(!e.minimized && !e.oversized);
    assert_eq!(e.status, "confirmed");
    assert_eq!(e.visibility, "default", "Google omits it for the default");
    assert_eq!(e.summary.as_deref(), Some("Pipeline review"));
    assert_eq!(
        e.description.as_deref(),
        Some("Walk the open deals with the Northwind team.")
    );
    assert!(!e.description_truncated);
    assert_eq!(
        e.ical_uid.as_deref(),
        Some("evt-meet-pipeline@google.example")
    );
    assert_eq!(
        e.start.as_ref().unwrap().date_time.unwrap().to_string(),
        "2026-11-03T10:00:00Z"
    );
    assert_eq!(e.start.as_ref().unwrap().time_zone.as_deref(), Some("UTC"));
    assert_eq!(e.updated.unwrap().to_string(), "2026-10-30T12:00:00Z");
    assert_eq!(
        e.organizer.as_ref().unwrap().email.as_deref(),
        Some("maya@wrapt.example")
    );
    assert!(e.creator.as_ref().unwrap().is_self);
    assert_eq!(e.attendees.len(), 2);
    assert!(e.attendees[0].is_self && e.attendees[0].organizer);
    assert_eq!(
        e.attendees[1].response_status.as_deref(),
        Some("needsAction")
    );
    assert!(!e.attendees_omitted);
    let conference = e.conference.as_ref().unwrap();
    assert_eq!(conference.solution_type.as_deref(), Some("hangoutsMeet"));
    assert_eq!(conference.conference_id.as_deref(), Some("abc-defg-hij"));
    assert_eq!(conference.entry_points.len(), 2);
    assert_eq!(conference.entry_points[0].entry_point_type, "video");
    assert_eq!(
        conference.entry_points[0].uri,
        "https://meet.google.com/abc-defg-hij"
    );
    assert_eq!(
        conference.entry_points[0].meeting_code.as_deref(),
        Some("abc-defg-hij")
    );
    assert_eq!(
        e.hangout_link.as_deref(),
        Some("https://meet.google.com/abc-defg-hij")
    );
    assert_eq!(e.event_type.as_deref(), Some("default"));
    assert_eq!(e.transparency.as_deref(), Some("opaque"));
}

#[test]
fn zoom_all_day_series_cancelled_and_out_of_office_entries_map() {
    let zoom = map_event(&wire("evt-zoom-addon"));
    let conference = zoom.conference.unwrap();
    assert_eq!(conference.solution_type.as_deref(), Some("addOn"));
    assert_eq!(
        conference.entry_points[0].uri,
        "https://northwind.zoom.us/j/81234567890?pwd=x"
    );
    let pasted = map_event(&wire("evt-zoom-pasted"));
    assert_eq!(
        pasted.location.as_deref(),
        Some("Zoom: https://contoso.zoom.us/j/99887766554?pwd=y")
    );
    assert!(pasted.conference.is_none());

    let allday = map_event(&wire("evt-allday-offsite"));
    assert_eq!(
        allday.start.as_ref().unwrap().date.as_deref(),
        Some("2026-11-05")
    );
    assert!(allday.start.as_ref().unwrap().date_time.is_none());
    assert_eq!(allday.transparency.as_deref(), Some("transparent"));

    let master = map_event(&wire("evt-weekly-sync"));
    assert_eq!(master.recurrence, vec!["RRULE:FREQ=WEEKLY;BYDAY=MO"]);
    let moved = map_event(&wire("evt-weekly-sync_20261109T150000Z"));
    assert_eq!(moved.recurring_event_id.as_deref(), Some("evt-weekly-sync"));
    assert_eq!(
        moved.original_start.unwrap().date_time.unwrap().to_string(),
        "2026-11-09T15:00:00Z"
    );

    let cancelled = map_event(&wire("evt-weekly-sync_20261116T150000Z"));
    assert_eq!(cancelled.status, "cancelled");
    assert!(cancelled.summary.is_none() && cancelled.start.is_none());

    let ooo = map_event(&wire("evt-ooo"));
    assert_eq!(ooo.event_type.as_deref(), Some("outOfOffice"));
}

#[test]
fn a_missing_status_is_confirmed_and_a_missing_visibility_is_default() {
    let e: WireEvent =
        serde_json::from_value(json!({"id": "x", "summary": "Hi", "unknownMember": {"a": 1}}))
            .unwrap();
    let mapped = map_event(&e);
    assert_eq!(mapped.status, "confirmed");
    assert_eq!(mapped.visibility, "default");
}

#[test]
fn the_big_event_is_capped_and_fits() {
    let mapped = map_event(&wire("evt-big-meeting"));
    assert_eq!(mapped.attendees.len(), 200);
    assert!(mapped.attendees_omitted);
    assert!(mapped.description_truncated);
    assert!(mapped.description.as_ref().unwrap().len() <= 8 * 1024);
    let p = bounded(payload(mapped));
    assert!(size(&p) < 64 * 1024, "{}", size(&p));
    assert!(!p.event.minimized);
}

#[test]
fn google_omitting_attendees_sets_attendees_omitted() {
    let e: WireEvent = serde_json::from_value(json!({"id": "x", "attendeesOmitted": true, "attendees": [{"email": "a@northwind.example"}]})).unwrap();
    let mapped = map_event(&e);
    assert!(mapped.attendees_omitted);
    assert_eq!(mapped.attendees.len(), 1);
}

#[test]
fn field_caps_cut_at_character_boundaries() {
    let e: WireEvent = serde_json::from_value(json!({
        "id": "é".repeat(700),
        "summary": "é".repeat(700),
        "location": "ü".repeat(700),
        "description": "ö".repeat(6000),
        "etag": "\"".to_owned() + &"é".repeat(700),
        "start": {"dateTime": "2026-11-02T09:00:00Z", "timeZone": "Z".repeat(100)},
        "organizer": {"email": "e".repeat(400), "displayName": "n".repeat(400)},
        "attendees": [{"email": "é".repeat(200), "displayName": "ü".repeat(300)}],
        "recurrence": (0..30).map(|_| "R".repeat(1500)).collect::<Vec<_>>(),
        "conferenceData": {"entryPoints": (0..15).map(|_| json!({
            "entryPointType": "video", "uri": "u".repeat(3000),
            "label": "l".repeat(400), "meetingCode": "m".repeat(400)})).collect::<Vec<_>>()},
    }))
    .unwrap();
    let m = map_event(&e);
    assert!(m.id.len() <= 1024 && m.id.len() >= 1022 && m.id.is_char_boundary(m.id.len()));
    assert!(m.etag.as_ref().unwrap().len() <= 1024);
    assert!(m.summary.as_ref().unwrap().len() <= 1024);
    assert!(m.location.as_ref().unwrap().len() <= 1024);
    assert_eq!(m.description.as_ref().unwrap().len(), 8 * 1024);
    assert!(m.description_truncated);
    assert!(m.start.unwrap().time_zone.unwrap().len() <= 64);
    let organizer = m.organizer.unwrap();
    assert_eq!(organizer.email.unwrap().len(), 254);
    assert_eq!(organizer.display_name.unwrap().len(), 256);
    let guest = &m.attendees[0];
    assert!(guest.email.as_ref().unwrap().len() <= 254);
    assert!(guest.display_name.as_ref().unwrap().len() <= 256);
    assert_eq!(m.recurrence.len(), 20);
    assert!(m.recurrence.iter().all(|l| l.len() == 1024));
    let points = m.conference.unwrap().entry_points;
    assert_eq!(points.len(), 10);
    assert!(points.iter().all(|p| p.uri.len() == 2048
        && p.label.as_ref().unwrap().len() == 256
        && p.meeting_code.as_ref().unwrap().len() == 256));
}

#[test]
fn a_description_alone_over_the_limit_is_dropped_first() {
    let mut event = blank("a");
    event.minimized = false;
    event.description = Some("d".repeat(70_000));
    event.attendees = (0..3).map(|n| attendee(n, 10)).collect();
    let p = bounded(payload(event));
    assert!(p.event.description.is_none());
    assert!(p.event.description_truncated);
    assert_eq!(
        p.event.attendees.len(),
        3,
        "attendees stay while the description was enough"
    );
    assert!(!p.event.minimized && !p.event.attendees_omitted);
}

#[test]
fn attendees_are_cut_to_100_then_25_then_none() {
    let build = |count: usize, bytes: usize| {
        let mut event = blank("b");
        event.minimized = false;
        event.attendees = (0..count).map(|n| attendee(n, bytes)).collect();
        bounded(payload(event))
    };
    // 400 x ~230 bytes = 92 KB: 100 fit
    let p = build(400, 130);
    assert_eq!(p.event.attendees.len(), 100);
    assert!(p.event.attendees_omitted && !p.event.minimized);
    // 400 x ~900 bytes: 100 = 90 KB too big, 25 fit
    let p = build(400, 800);
    assert_eq!(p.event.attendees.len(), 25);
    assert!(p.event.attendees_omitted && !p.event.minimized);
    // 400 x ~3000 bytes: 25 = 75 KB too big, none left
    let p = build(400, 3000);
    assert!(p.event.attendees.is_empty());
    assert!(p.event.attendees_omitted && !p.event.minimized);
    assert!(size(&p) <= LIMIT);
}

#[test]
fn what_stays_oversized_ends_minimised_with_the_oversized_marker() {
    let mut event = blank("c");
    event.minimized = false;
    event.summary = Some("S".repeat(5_000));
    event.location = Some("L".repeat(70_000));
    event.attendees = (0..10).map(|n| attendee(n, 10)).collect();
    event.description = Some("d".repeat(1_000));
    let p = bounded(payload(event));
    assert!(p.event.minimized && p.event.oversized);
    assert!(
        p.event.summary.is_none() && p.event.location.is_none() && p.event.attendees.is_empty()
    );
    assert!(size(&p) <= LIMIT);
}

#[test]
fn the_oversized_fixture_stays_oversized_after_the_description_and_attendee_steps() {
    let mapped = map_event(&wire_prefix("evt-oversized-"));
    // prove the fixture: dropping the description and every attendee is not enough
    let mut stripped = mapped.clone();
    stripped.description = None;
    stripped.attendees.clear();
    assert!(
        size(&payload(stripped)) > LIMIT,
        "the fixture must stay oversized"
    );
    assert!(size(&payload(mapped.clone())) > 64 * 1024);

    let p = bounded(payload(mapped));
    assert!(p.event.minimized && p.event.oversized);
    assert!(p.event.summary.is_none() && p.event.conference.is_none());
    assert!(size(&p) < 64 * 1024, "{}", size(&p));
    assert_eq!(p.event.id.len(), 1024);
}

fn wire_prefix(prefix: &str) -> WireEvent {
    let event = Fixtures::calendar()
        .events()
        .into_iter()
        .find(|e| e["id"].as_str().is_some_and(|id| id.starts_with(prefix)))
        .unwrap();
    serde_json::from_value(event).unwrap()
}

#[test]
fn every_fixture_event_fits_after_bounding() {
    for raw in Fixtures::calendar().events() {
        let wire: WireEvent = serde_json::from_value(raw).unwrap();
        let p = bounded(payload(map_event(&wire)));
        assert!(size(&p) < 64 * 1024);
    }
}

#[test]
fn debug_output_shows_no_content() {
    let source = Fixtures::calendar()
        .events()
        .into_iter()
        .find(|e| e["id"] == "evt-meet-pipeline")
        .unwrap();
    let wire: WireEvent = serde_json::from_value(source).unwrap();
    let mapped = map_event(&wire);
    let p = payload(mapped.clone());
    for text in [format!("{wire:?}"), format!("{mapped:?}"), format!("{p:?}")] {
        for content in [
            "Pipeline review",
            "Northwind team",
            "jon@northwind",
            "Jon Northwind",
            "meet.google.com",
            "abc-defg-hij",
        ] {
            assert!(!text.contains(content), "Debug leaks {content}: {text}");
        }
    }
    let _: Value = serde_json::to_value(&p).unwrap();
}
