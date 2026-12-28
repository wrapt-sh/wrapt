//! A9: identity at ingest (plan DT3 D10, ADR-0062): person IDs and the daily visitor hash.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use base64::Engine as _;
use jiff::civil::Date;
use serde_json::json;
use support::fixtures::*;
use wrapt_analytics_ingest::ids;
use wrapt_analytics_ingest::rows::enums;
use wrapt_collect::consent::DropReason;
use wrapt_collect::identity::{find_salt, local_day, property_tz, visitor_hash};

fn salt(b64: &str) -> [u8; 16] {
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .unwrap()
        .try_into()
        .unwrap()
}

fn ip(text: &str) -> std::net::IpAddr {
    text.parse().unwrap()
}

#[test]
fn person_ids_for_user_anonymous_and_cookieless_messages() {
    let p = pipeline(true);
    let s = snapshot();

    // a signed-in user: UUIDv5(ns_users(namespace), user_id), even with an anonymous id present
    let out = run(
        p,
        &s,
        &Req::browser("US"),
        vec![identify(1, consent("not_required"))],
    );
    assert_eq!(
        out.events[0].person_id,
        ids::person_id_for_user(NAMESPACE, "user-42")
    );

    // an anonymous visitor: UUIDv5(ns_anon(namespace), anonymous_id)
    let out = run(
        p,
        &s,
        &Req::browser("US"),
        vec![page(2, consent("not_required"))],
    );
    assert_eq!(
        out.events[0].person_id,
        ids::person_id_for_anonymous(NAMESPACE, ANON)
    );

    // an alias carries its user id
    let out = run(
        p,
        &s,
        &Req::browser("US"),
        vec![alias(3, consent("not_required"))],
    );
    assert_eq!(
        out.events[0].person_id,
        ids::person_id_for_user(NAMESPACE, "user-42")
    );
    assert_eq!(out.events[0].anonymous_id, ANON, "previousId");

    // a cookieless visitor: UUIDv5(NS_COOKIELESS, property_id || day || visitor_hash)
    let out = run(p, &s, &Req::browser("FR"), vec![page(4, consent("exempt"))]);
    let e = &out.events[0];
    let day = Date::constant(2026, 10, 27);
    assert_eq!(
        e.person_id,
        ids::person_id_for_cookieless(PROPERTY_ID, day, e.visitor_hash)
    );
    let expected = visitor_hash(&salt(SALT_TODAY), PROPERTY_ID, ip("192.0.2.10"), UA);
    assert_eq!(e.visitor_hash, expected);
    assert_eq!(e.id_mode, enums::ID_MODE_COOKIELESS);
}

#[test]
fn a_server_message_uses_its_user_or_anonymous_id() {
    let p = pipeline(true);
    let s = snapshot();
    let mut m = json!({"type": "track", "event": "e", "messageId": msg_id(1), "anonymousId": "svc-1", "context": {}});
    let out = run(p, &s, &Req::server(), vec![m.clone()]);
    assert_eq!(
        out.events[0].person_id,
        ids::person_id_for_anonymous(NAMESPACE, "svc-1")
    );
    m["userId"] = json!("user-9");
    let out = run(p, &s, &Req::server(), vec![m]);
    assert_eq!(
        out.events[0].person_id,
        ids::person_id_for_user(NAMESPACE, "user-9")
    );
}

#[test]
fn the_visitor_hash_is_stable_within_a_day_and_differs_otherwise() {
    let today = salt(SALT_TODAY);
    let tomorrow = salt(SALT_OTHER);
    let base = visitor_hash(&today, 7, ip("192.0.2.10"), UA);
    assert_eq!(
        base,
        visitor_hash(&today, 7, ip("192.0.2.10"), UA),
        "stable"
    );
    assert_ne!(
        base,
        visitor_hash(&tomorrow, 7, ip("192.0.2.10"), UA),
        "another day's salt"
    );
    assert_ne!(
        base,
        visitor_hash(&today, 8, ip("192.0.2.10"), UA),
        "another property"
    );
    assert_ne!(
        base,
        visitor_hash(&today, 7, ip("192.0.2.11"), UA),
        "another address"
    );
    assert_ne!(
        base,
        visitor_hash(&today, 7, ip("192.0.2.10"), "curl/8"),
        "another user agent"
    );
    assert_ne!(base, 0);
    // an IPv4-mapped IPv6 address is the same visitor as its IPv4 form
    assert_eq!(base, visitor_hash(&today, 7, ip("::ffff:192.0.2.10"), UA));
    // IPv6
    assert_ne!(base, visitor_hash(&today, 7, ip("2001:db8::10"), UA));
}

#[test]
fn the_visitor_hash_follows_the_salt_of_the_events_day_through_the_pipeline() {
    let p = pipeline(true);
    let two_days = snapshot_with(
        json!([]),
        json!([
            {"property_id": 7, "day": "2026-10-27", "salt": SALT_TODAY},
            {"property_id": 7, "day": "2026-10-26", "salt": SALT_OTHER}
        ]),
    );
    let today = run(
        p,
        &two_days,
        &Req::browser("FR"),
        vec![page(1, consent("exempt"))],
    );
    // an event stamped 2026-10-26T18:00Z (19:00 in Berlin the day before) takes yesterday's salt
    let mut yesterday_msg = page(2, consent("exempt"));
    yesterday_msg["timestamp"] = json!("2026-10-26T18:00:00Z");
    let mut req = Req::browser("FR");
    req.ip = "192.0.2.10";
    let yesterday = run(p, &two_days, &req, vec![yesterday_msg]);
    let (a, b) = (&today.events[0], &yesterday.events[0]);
    assert_ne!(
        a.visitor_hash, b.visitor_hash,
        "different days, different hashes"
    );
    assert_ne!(
        a.person_id, b.person_id,
        "so the cookieless person does not carry over"
    );
    assert_eq!(
        b.visitor_hash,
        visitor_hash(&salt(SALT_OTHER), 7, ip("192.0.2.10"), UA)
    );
}

#[test]
fn the_cookieless_person_differs_across_visitors_but_not_within_a_day() {
    let p = pipeline(true);
    let s = snapshot();
    let run_ip = |ip: &'static str| {
        run(
            p,
            &s,
            &Req::browser("FR").ip(ip),
            vec![page(1, consent("exempt")), page(2, consent("exempt"))],
        )
    };
    let a = run_ip("192.0.2.10");
    let b = run_ip("192.0.2.11");
    assert_eq!(a.events[0].person_id, a.events[1].person_id);
    assert_ne!(a.events[0].person_id, b.events[0].person_id);
}

#[test]
fn a_missing_salt_drops_the_cookieless_message() {
    let p = pipeline(true);
    // no salts at all
    let none = snapshot_with(json!([]), json!([]));
    let out = run(
        p,
        &none,
        &Req::browser("FR"),
        vec![page(1, consent("exempt"))],
    );
    assert!(out.events.is_empty());
    assert_eq!(out.dropped[&DropReason::NoSalt], 1);
    assert_eq!(out.accepted(), 1, "a drop is counted, not refused");

    // a salt for another day or another property is no salt
    let wrong = snapshot_with(
        json!([]),
        json!([
            {"property_id": 7, "day": "2026-10-28", "salt": SALT_TODAY},
            {"property_id": 8, "day": "2026-10-27", "salt": SALT_TODAY}
        ]),
    );
    let out = run(
        p,
        &wrong,
        &Req::browser("FR"),
        vec![page(1, consent("exempt"))],
    );
    assert_eq!(out.dropped[&DropReason::NoSalt], 1);

    // a broken salt is no salt
    let broken = snapshot_with(
        json!([]),
        json!([{"property_id": 7, "day": "2026-10-27", "salt": "not base64!"}]),
    );
    let out = run(
        p,
        &broken,
        &Req::browser("FR"),
        vec![page(1, consent("exempt"))],
    );
    assert_eq!(out.dropped[&DropReason::NoSalt], 1);

    // cookie-mode messages do not need a salt
    let out = run(
        p,
        &none,
        &Req::browser("US"),
        vec![page(1, consent("not_required"))],
    );
    assert_eq!(out.events.len(), 1);
}

#[test]
fn a_cookieless_message_with_no_client_address_is_dropped() {
    use wrapt_collect::cookies::RequestCookies;
    use wrapt_collect::pipeline::{Endpoint, RequestContext};
    let s = snapshot();
    let cookies = RequestCookies::default();
    let ctx = RequestContext {
        endpoint: Endpoint::Browser,
        property: &s.properties[0],
        snapshot: &s,
        client_ip: None,
        hint_ip: None,
        user_agent: UA,
        cookies: &cookies,
        country_header: Some("FR"),
        region_header: None,
        received_at: ts(RECEIVED),
        sent_at: None,
        batch_id: uuid::Uuid::nil(),
    };
    let out = pipeline(true).process(&ctx, vec![page(1, consent("exempt"))]);
    assert!(out.events.is_empty());
    assert_eq!(out.dropped[&DropReason::NoClientIp], 1);
}

#[test]
fn salts_are_found_by_property_and_local_day() {
    let s = snapshot();
    let property = &s.properties[0];
    let tz = property_tz(property);
    assert_eq!(
        local_day(ts("2026-10-26T23:30:00Z"), &tz),
        Date::constant(2026, 10, 27),
        "Berlin is UTC+1 after the clocks change"
    );
    assert_eq!(
        find_salt(&s, 7, Date::constant(2026, 10, 27)),
        Some(salt(SALT_TODAY))
    );
    assert_eq!(find_salt(&s, 7, Date::constant(2026, 10, 26)), None);
    assert_eq!(find_salt(&s, 8, Date::constant(2026, 10, 27)), None);
}
