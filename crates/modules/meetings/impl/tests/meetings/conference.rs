//! Conference detection (plan G6 1, ADR-0046 "Conference detection"): pure.

use serde_json::{Value, json};
use wrapt_integrations_api::events::GoogleCalendarEvent;
use wrapt_meetings::calendar::conference::{Platform, detect};

#[allow(clippy::needless_pass_by_value)]
fn event(extra: Value) -> GoogleCalendarEvent {
    let mut base = json!({"id": "ev1", "status": "confirmed", "visibility": "default"});
    base.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(base).unwrap()
}

#[test]
fn meet_from_conference_data() {
    let e = event(json!({"conference": {
    "solution_type": "hangoutsMeet", "conference_id": "abc-defg-hij",
    "entry_points": [
        {"entry_point_type": "video", "uri": "https://meet.google.com/abc-defg-hij", "meeting_code": "abc-defg-hij"},
        {"entry_point_type": "phone", "uri": "tel:+1-555-0100"}
    ]}}));
    let c = detect(&e).unwrap();
    assert_eq!(c.platform, Platform::Meet);
    assert_eq!(c.key, "meet:abc-defg-hij");
    assert!(!c.multiple_links);
    assert_eq!(
        c.join_url().expose(),
        "https://meet.google.com/abc-defg-hij"
    );
}

#[test]
fn meet_from_the_hangout_link() {
    let e = event(json!({"hangout_link": "https://meet.google.com/xyz-abcd-efg"}));
    let c = detect(&e).unwrap();
    assert_eq!(
        (c.platform, c.key.as_str()),
        (Platform::Meet, "meet:xyz-abcd-efg")
    );
}

#[test]
fn zoom_from_an_add_on_entry_point_keeps_the_password_in_the_join_url() {
    let e = event(json!({"conference": {
        "solution_type": "addOn", "conference_id": "81234567890",
        "entry_points": [{"entry_point_type": "video",
            "uri": "https://acme.zoom.us/j/81234567890?pwd=s3cret"}]}}));
    let c = detect(&e).unwrap();
    assert_eq!(
        (c.platform, c.key.as_str()),
        (Platform::Zoom, "zoom:81234567890")
    );
    assert!(c.join_url().expose().contains("pwd=s3cret"));
}

#[test]
fn a_join_url_never_shows_in_debug_output() {
    let e = event(json!({"location": "https://zoom.us/j/555123456?pwd=topsecret"}));
    let c = detect(&e).unwrap();
    let shown = format!("{c:?} {:?}", c.join_url());
    assert!(
        !shown.contains("topsecret") && !shown.contains("555123456?"),
        "{shown}"
    );
}

#[test]
fn zoom_and_meet_links_in_the_location() {
    let z = detect(&event(
        json!({"location": "Join: https://us02web.zoom.us/j/123456789?pwd=x."}),
    ))
    .unwrap();
    assert_eq!(
        (z.platform, z.key.as_str()),
        (Platform::Zoom, "zoom:123456789")
    );
    let m = detect(&event(
        json!({"location": "https://meet.google.com/aaa-bbbb-ccc"}),
    ))
    .unwrap();
    assert_eq!(m.key, "meet:aaa-bbbb-ccc");
}

#[test]
fn links_in_the_description_are_found_after_stripping_html() {
    let e = event(json!({"description":
        "<p>Agenda</p><br><a href=\"https://zoom.us/j/987654321?pwd=abc\">Join Zoom Meeting</a>&nbsp;ID 987"}));
    let c = detect(&e).unwrap();
    assert_eq!(c.key, "zoom:987654321");
    let t = event(
        json!({"description": "<div>Call: <b>https://meet.google.com/qqq-wwww-eee</b></div>"}),
    );
    assert_eq!(detect(&t).unwrap().key, "meet:qqq-wwww-eee");
}

#[test]
fn personal_room_links_get_a_key_of_their_own() {
    let c = detect(&event(
        json!({"location": "https://zoom.us/my/ada.example"}),
    ))
    .unwrap();
    assert_eq!(
        (c.platform, c.key.as_str()),
        (Platform::Zoom, "zoom:my:ada.example")
    );
}

#[test]
fn several_links_prefer_structured_data_then_the_location_and_flag_multiple() {
    // Structured conference data wins over text.
    let e = event(json!({
        "conference": {"solution_type": "hangoutsMeet", "entry_points": [
            {"entry_point_type": "video", "uri": "https://meet.google.com/aaa-bbbb-ccc", "meeting_code": "aaa-bbbb-ccc"}]},
        "description": "or https://zoom.us/j/111222333"}));
    let c = detect(&e).unwrap();
    assert_eq!(c.key, "meet:aaa-bbbb-ccc");
    assert!(c.multiple_links);
    // No structured data: the first link of the location, then the description.
    let e = event(json!({
        "location": "https://zoom.us/j/444555666",
        "description": "https://meet.google.com/ddd-eeee-fff"}));
    let c = detect(&e).unwrap();
    assert_eq!(c.key, "zoom:444555666");
    assert!(c.multiple_links);
    // Two mentions of one conference are not several links.
    let e = event(json!({
        "location": "https://zoom.us/j/444555666?pwd=a",
        "description": "https://zoom.us/j/444555666?pwd=a"}));
    assert!(!detect(&e).unwrap().multiple_links);
}

#[test]
fn events_without_a_conference_are_not_calendar_meetings() {
    assert!(
        detect(&event(
            json!({"summary": "Lunch", "location": "Cafe, 5 High St"})
        ))
        .is_none()
    );
    assert!(
        detect(&event(
            json!({"location": "https://example.com/zoom.us/j/1"})
        ))
        .is_none()
    );
    // A minimised private event has no content to look at.
    assert!(detect(&event(json!({"minimized": true}))).is_none());
}
