//! A8: consent, cookies and privacy at the edge (plan DT3 D9, D10, D12), through the pipeline.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use proptest::prelude::*;
use serde_json::{Value, json};
use support::fixtures::*;
use wrapt_analytics_api::{ConsentMode, SnapshotConsentPolicy};
use wrapt_analytics_ingest::rows::enums;
use wrapt_collect::consent::{DropReason, UNKNOWN, resolve_mode};
use wrapt_collect::enrich::country_code;
use wrapt_collect::pipeline::Endpoint;

fn one(country: &'static str, message: Value) -> wrapt_collect::pipeline::Outcome {
    run(
        pipeline(true),
        &snapshot(),
        &Req::browser(country),
        vec![message],
    )
}

fn dropped(out: &wrapt_collect::pipeline::Outcome, reason: DropReason) -> u64 {
    out.dropped.get(&reason).copied().unwrap_or(0)
}

fn nothing_stored(out: &wrapt_collect::pipeline::Outcome) -> bool {
    out.events.is_empty()
        && out.consent_records.is_empty()
        && out.identify_rows.is_empty()
        && out.forward_rows.is_empty()
        && out.set_id.is_none()
        && out.set_sid.is_none()
}

// ---- the region mode x consent matrix (D9) ----

#[test]
fn consent_required_stores_only_granted() {
    let out = one("DE", page(1, consent("granted")));
    assert_eq!(out.events.len(), 1);
    let e = &out.events[0];
    assert_eq!(e.consent_analytics, enums::CONSENT_GRANTED);
    assert_eq!(e.id_mode, enums::ID_MODE_COOKIE);
    assert_eq!(e.anonymous_id, ANON);

    for (value, reason) in [
        ("unknown", DropReason::ConsentNotGranted),
        ("not_required", DropReason::ConsentNotGranted),
        ("exempt", DropReason::ConsentNotGranted),
        ("denied", DropReason::ConsentDenied),
    ] {
        let out = one("DE", page(1, consent(value)));
        assert!(nothing_stored(&out), "{value}");
        assert_eq!(dropped(&out, reason), 1, "{value}");
        assert_eq!(out.accepted(), 1, "a drop is not a rejection");
    }
    // absent consent is unknown
    let mut m = page(1, json!(null));
    m["context"].as_object_mut().unwrap().remove("consent");
    assert!(nothing_stored(&one("DE", m)));
}

#[test]
fn exempt_measurement_is_cookieless_until_decided() {
    // granted: full, cookie mode
    let out = one("FR", page(1, consent("granted")));
    let e = &out.events[0];
    assert_eq!(e.id_mode, enums::ID_MODE_COOKIE);
    assert_eq!(e.consent_analytics, enums::CONSENT_GRANTED);
    assert_eq!(e.anonymous_id, ANON);

    // denied: dropped
    let out = one("FR", page(1, consent("denied")));
    assert!(nothing_stored(&out));
    assert_eq!(dropped(&out, DropReason::ConsentDenied), 1);

    // undecided (the tracker says exempt; a plain unknown is treated the same)
    for value in ["exempt", "unknown"] {
        let out = one("FR", page(1, consent(value)));
        assert_eq!(out.events.len(), 1, "{value}");
        let e = &out.events[0];
        assert_eq!(e.id_mode, enums::ID_MODE_COOKIELESS);
        assert_eq!(e.consent_analytics, enums::CONSENT_EXEMPT);
        assert_eq!(e.anonymous_id, "", "the body's id is cleared");
        assert_eq!(e.user_id, "");
        assert_eq!(e.session_id, "");
        assert_ne!(e.visitor_hash, 0);
        assert!(out.set_id.is_none() && out.set_sid.is_none(), "no cookies");
        assert!(out.identify_rows.is_empty() && out.forward_rows.is_empty());
    }
    // track keeps working cookieless
    assert_eq!(
        one("FR", track(1, "signup_click", consent("exempt")))
            .events
            .len(),
        1
    );

    // identify, group and alias are dropped, and their traits go nowhere
    for m in [
        identify(1, consent("exempt")),
        group(2, consent("exempt")),
        alias(3, consent("exempt")),
    ] {
        let out = one("FR", m);
        assert!(nothing_stored(&out));
        assert_eq!(dropped(&out, DropReason::IdentityNotAllowed), 1);
    }
}

#[test]
fn exempt_events_carry_no_ad_signals() {
    let out = one("FR", page(1, consent_ads("exempt", "granted")));
    let e = &out.events[0];
    assert_eq!(e.consent_ad_user_data, enums::CONSENT_UNKNOWN);
    assert_eq!(e.consent_ad_storage, enums::CONSENT_UNKNOWN);
}

#[test]
fn full_mode_drops_denied_and_otherwise_uses_cookies() {
    let out = one("US", page(1, consent("denied")));
    assert!(nothing_stored(&out));
    assert_eq!(dropped(&out, DropReason::ConsentDenied), 1);

    for (value, expected) in [
        ("not_required", enums::CONSENT_NOT_REQUIRED),
        ("unknown", enums::CONSENT_NOT_REQUIRED),
        ("granted", enums::CONSENT_GRANTED),
    ] {
        let out = one("US", page(1, consent(value)));
        let e = &out.events[0];
        assert_eq!(e.consent_analytics, expected, "{value}");
        assert_eq!(e.id_mode, enums::ID_MODE_COOKIE);
        assert_eq!(e.anonymous_id, ANON);
    }
    // identify works in full mode
    let out = one("US", identify(1, consent("not_required")));
    assert_eq!(out.events.len(), 1);
    assert_eq!(out.identify_rows.len(), 1);
}

#[test]
fn the_policy_lookup_is_subdivision_then_country_then_default() {
    let p = pipeline(true);
    let s = snapshot();
    let mode_of = |country: &'static str, region: Option<&'static str>| {
        let mut req = Req::browser(country);
        req.region = region;
        // unknown consent: consent_required drops, exempt is cookieless, full stores as cookie
        let out = run(p, &s, &req, vec![page(1, consent("unknown"))]);
        match out.events.first() {
            None => "consent_required",
            Some(e) if e.id_mode == enums::ID_MODE_COOKIELESS => "exempt_measurement",
            Some(_) => "full",
        }
    };
    assert_eq!(
        mode_of("US", Some("CA")),
        "consent_required",
        "US-CA subdivision entry"
    );
    assert_eq!(
        mode_of("US", Some("NY")),
        "full",
        "no entry: the country, then the default"
    );
    assert_eq!(
        mode_of("US", None),
        "consent_required",
        "no state: the strictest mode the country could have"
    );
    assert_eq!(
        mode_of("DE", Some("BY")),
        "consent_required",
        "country entry"
    );
    assert_eq!(mode_of("FR", None), "exempt_measurement");
    assert_eq!(mode_of("JP", None), "full", "the default");
}

#[test]
fn without_a_trusted_header_the_region_comes_from_geo() {
    // 192.0.2.10 is Germany in the fixture database; the header claims the US and is ignored
    let p = pipeline(false);
    let out = run(
        p,
        &snapshot(),
        &Req::browser("US"),
        vec![page(1, consent("unknown"))],
    );
    assert!(nothing_stored(&out), "Germany is consent_required");
    // 198.51.100.7 is US-CA (subdivision entry)
    let out = run(
        p,
        &snapshot(),
        &Req::browser("DE").ip("198.51.100.7"),
        vec![page(1, consent("unknown"))],
    );
    assert!(nothing_stored(&out), "US-CA is consent_required");
    // 2001:db8::1 is France: exempt
    let out = run(
        p,
        &snapshot(),
        &Req::browser("US").ip("2001:db8::1"),
        vec![page(1, consent("unknown"))],
    );
    assert_eq!(out.events[0].id_mode, enums::ID_MODE_COOKIELESS);
    assert_eq!(out.events[0].country, *b"FR");
}

// ---- consent evidence (D9) ----

#[test]
fn evidence_is_accepted_in_every_mode_and_only_becomes_a_consent_record() {
    for country in ["DE", "FR", "US"] {
        let out = one(country, evidence(9, "banner"));
        assert!(out.events.is_empty(), "{country}");
        assert!(
            out.identify_rows.is_empty() && out.forward_rows.is_empty(),
            "{country}"
        );
        assert!(out.set_id.is_none() && out.set_sid.is_none(), "{country}");
        assert_eq!(out.consent_records.len(), 1, "{country}");
        assert!(
            out.dropped.is_empty() && out.rejected.is_empty(),
            "{country}"
        );
    }
}

#[test]
fn a_consent_record_has_the_evidence_fields() {
    let out = one("DE", evidence(9, "banner"));
    let r = &out.consent_records[0];
    assert_eq!(r.property_id, PROPERTY_ID);
    assert_eq!(r.anonymous_id, ANON);
    assert_eq!(r.visitor_hash, 0);
    assert_eq!(r.region, "DE");
    assert_eq!(r.mode, "consent_required");
    assert_eq!(r.policy_version, 2, "the version the visitor saw");
    assert_eq!(r.source, "banner");
    assert_eq!(r.banner_version, "banner-7");
    assert_eq!(r.uuid.to_string(), msg_id(9));
    assert_eq!(r.batch_id, uuid::Uuid::from_u128(0xBA7C));
    assert_eq!(r.timestamp, ts("2026-10-27T09:59:59Z").as_millisecond());
    let before: Value = serde_json::from_str(&r.signals_before).unwrap();
    let after: Value = serde_json::from_str(&r.signals_after).unwrap();
    assert_eq!(before["analytics"], "unknown");
    assert_eq!(after["analytics"], "granted");
    assert_eq!(after["ad_storage"], "denied");

    // the subdivision entry names the region; a default-matched region records the country
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US").region("CA"),
        vec![evidence(9, "api")],
    );
    assert_eq!(out.consent_records[0].region, "US-CA");
    let out = one("US", evidence(9, "api"));
    assert_eq!(out.consent_records[0].region, "US");
    assert_eq!(out.consent_records[0].mode, "full");
}

#[test]
fn evidence_without_an_anonymous_id_records_the_visitor_hash() {
    let mut m = evidence(9, "form");
    m.as_object_mut().unwrap().remove("anonymousId");
    let out = one("FR", m);
    let r = &out.consent_records[0];
    assert_eq!(r.anonymous_id, "");
    assert_ne!(r.visitor_hash, 0);
}

#[test]
fn a_consent_event_without_the_evidence_flag_is_refused() {
    let mut m = evidence(9, "api");
    m["context"]["harness"]
        .as_object_mut()
        .unwrap()
        .remove("evidence");
    let out = one("US", m);
    assert!(nothing_stored(&out));
    assert_eq!(out.rejected.len(), 1);
    // and the flag on another event does not smuggle it past the gate
    let mut m = page(1, consent("unknown"));
    m["context"]["harness"]["evidence"] = json!(true);
    assert!(nothing_stored(&one("DE", m)));
}

// ---- form consent (D9) ----

fn form_identify() -> Value {
    let mut m = identify(
        1,
        json!({"analytics": "granted", "basis": "form", "ad_storage": "denied",
        "ad_user_data": "denied", "ad_personalization": "denied"}),
    );
    m["anonymousId"] = json!("0190a5c0-0000-7000-8000-aaaaaaaaaaaa");
    m
}

#[test]
fn a_form_identify_is_stored_for_identification_without_issuing_cookies() {
    for country in ["DE", "FR", "US"] {
        let out = run(
            pipeline(true),
            &snapshot(),
            &Req::browser(country),
            vec![form_identify(), evidence(2, "form")],
        );
        assert_eq!(out.events.len(), 1, "{country}");
        let e = &out.events[0];
        assert_eq!(e.event, "$identify");
        assert_eq!(e.consent_analytics, enums::CONSENT_GRANTED);
        let props: Value = serde_json::from_str(&e.properties).unwrap();
        assert_eq!(props["$consent_basis"], "form");
        assert_eq!(out.identify_rows.len(), 1);
        assert_eq!(out.consent_records.len(), 1);
        assert!(
            out.set_id.is_none(),
            "{country}: form-only requests never get _hx_id"
        );
        assert!(out.set_sid.is_none(), "{country}");
        assert_eq!(e.session_id, "");
    }
}

#[test]
fn an_evidence_only_request_never_gets_an_id_even_in_full_mode() {
    let out = one("US", evidence(1, "api"));
    assert!(out.set_id.is_none() && out.set_sid.is_none());
}

// ---- the issuer rule and issuance (D10) ----

const COOKIE_ID: &str = "0190a3b4-aaaa-7bbb-8ccc-1c2d3e4f5a6b";

#[test]
fn an_id_cookie_from_a_consent_required_region_without_a_grant_mirror_is_ignored() {
    // the message is granted but carries no id, the cookie is not honoured
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("DE").cookies("_hx_id=0190a3b4-aaaa-7bbb-8ccc-1c2d3e4f5a6b"),
        vec![page_noid(1, consent("granted"))],
    );
    assert_eq!(out.events.len(), 1);
    let e = &out.events[0];
    assert_eq!(e.anonymous_id, "", "the cookie id is ignored");
    assert_eq!(e.id_mode, enums::ID_MODE_COOKIELESS, "as if no id existed");
    assert_eq!(e.consent_analytics, enums::CONSENT_GRANTED);
    assert!(out.set_id.is_none() && out.set_sid.is_none());
}

#[test]
fn the_grant_mirror_lets_the_cookie_be_honoured() {
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("DE").cookies(
            "_hx_id=0190a3b4-aaaa-7bbb-8ccc-1c2d3e4f5a6b; _hx_consent=a%3D1%3Bas%3D0%3Bv%3D3",
        ),
        vec![page_noid(1, consent("granted"))],
    );
    let e = &out.events[0];
    assert_eq!(e.anonymous_id, COOKIE_ID);
    assert_eq!(e.id_mode, enums::ID_MODE_COOKIE);
    assert!(out.set_id.is_none(), "an existing cookie is not re-issued");
    assert!(out.set_sid.is_some());
    // a mirror that says a=0, or a malformed one, does not
    for mirror in ["a%3D0%3Bv%3D3", "garbage", "as%3D1%3Bv%3D3", "a%3D1"] {
        let cookies: &'static str =
            Box::leak(format!("_hx_id={COOKIE_ID}; _hx_consent={mirror}").into_boxed_str());
        let out = run(
            pipeline(true),
            &snapshot(),
            &Req::browser("DE").cookies(cookies),
            vec![page_noid(1, consent("granted"))],
        );
        assert_eq!(out.events[0].anonymous_id, "", "{mirror}");
    }
}

#[test]
fn the_mirror_also_authorises_issuing_in_a_gated_region() {
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("DE").cookies("_hx_consent=a%3D1%3Bv%3D3"),
        vec![page_noid(1, consent("granted"))],
    );
    let set = out.set_id.expect("an id is issued");
    assert_eq!(out.events[0].anonymous_id, set.value);
}

#[test]
fn a_valid_uuidv7_body_id_is_adopted_and_other_ids_are_not() {
    // adopted (linker hand-off)
    let out = one("US", page(1, consent("not_required")));
    let set = out.set_id.expect("the id cookie");
    assert_eq!(set.value, ANON);
    assert_eq!(
        set.header_value(),
        format!(
            "_hx_id={ANON}; Domain=.shop.example; Path=/; Max-Age=34128000; Secure; SameSite=Lax"
        )
    );
    assert!(!set.header_value().contains("HttpOnly"));
    assert_eq!(out.events[0].anonymous_id, ANON);

    // not a UUIDv7: a new one is issued and the ID-less messages get it; the message that
    // brought its own plain id keeps it
    let mut other = page(1, consent("not_required"));
    other["anonymousId"] = json!("anon-9");
    let idless = page_noid(2, consent("not_required"));
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US"),
        vec![other, idless],
    );
    let set = out.set_id.expect("a new id");
    assert_ne!(set.value, "anon-9");
    let parsed = uuid::Uuid::parse_str(&set.value).unwrap();
    assert_eq!(parsed.get_version_num(), 7);
    assert_eq!(out.events[0].anonymous_id, "anon-9");
    assert_eq!(out.events[1].anonymous_id, set.value);

    // a UUIDv4 body id is not adopted either
    let mut v4 = page(1, consent("not_required"));
    v4["anonymousId"] = json!("5f0b6d1e-8c3a-4f27-9b14-7e2a9c40d5b3");
    let out = run(pipeline(true), &snapshot(), &Req::browser("US"), vec![v4]);
    assert_ne!(
        out.set_id.unwrap().value,
        "5f0b6d1e-8c3a-4f27-9b14-7e2a9c40d5b3"
    );
}

#[test]
fn an_existing_id_cookie_wins_for_id_less_messages() {
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US").cookies("_hx_id=0190a3b4-aaaa-7bbb-8ccc-1c2d3e4f5a6b"),
        vec![
            page_noid(1, consent("not_required")),
            page(2, consent("not_required")),
        ],
    );
    assert!(out.set_id.is_none());
    assert_eq!(out.events[0].anonymous_id, COOKIE_ID);
    assert_eq!(
        out.events[1].anonymous_id, ANON,
        "a message's own id is kept"
    );
}

#[test]
fn an_exempt_region_issues_nothing_before_a_decision() {
    let out = one("FR", page(1, consent("exempt")));
    assert!(out.set_id.is_none() && out.set_sid.is_none());
}

// ---- sessions (D10, WEB-FR-22) ----

fn with_campaign(mut m: Value, source: &str, name: &str) -> Value {
    m["context"]["campaign"] = json!({"source": source, "name": name});
    m
}

#[test]
fn a_session_is_issued_and_stamped() {
    let out = one("US", page(1, consent("not_required")));
    let sid = out.set_sid.expect("the session cookie");
    assert_eq!(sid.max_age, 1800);
    let (id, hash) = sid.value.split_once('.').unwrap();
    assert_eq!(uuid::Uuid::parse_str(id).unwrap().get_version_num(), 7);
    assert_eq!(hash, "", "no campaign");
    assert!(
        sid.header_value()
            .contains("Max-Age=1800; Secure; SameSite=Lax")
    );
    assert!(sid.header_value().contains("Domain=.shop.example"));
    assert_eq!(out.events[0].session_id, id);
}

fn session_cookie(started: &str, hash: &str) -> &'static str {
    let id = wrapt_collect::cookies::new_uuid_v7(ts(started));
    Box::leak(format!("_hx_sid={id}.{hash}").into_boxed_str())
}

#[test]
fn the_session_slides_and_keeps_its_id() {
    let cookie = session_cookie("2026-10-27T09:40:00Z", "");
    let id = cookie
        .trim_start_matches("_hx_sid=")
        .split('.')
        .next()
        .unwrap();
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US").cookies(cookie),
        vec![page(1, consent("not_required"))],
    );
    assert_eq!(out.events[0].session_id, id);
    let sid = out.set_sid.unwrap();
    assert!(
        sid.value.starts_with(id),
        "the same session, a fresh Max-Age"
    );
    assert_eq!(sid.max_age, 1800);
}

#[test]
fn a_different_landing_campaign_starts_a_new_session() {
    let first = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US"),
        vec![with_campaign(
            page(1, consent("not_required")),
            "newsletter",
            "oct",
        )],
    );
    let cookie_value = first.set_sid.unwrap().value;
    let old_id = cookie_value.split('.').next().unwrap().to_owned();
    let cookie: &'static str = Box::leak(format!("_hx_sid={cookie_value}").into_boxed_str());

    // the same campaign continues the session
    let same = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US").cookies(cookie),
        vec![with_campaign(
            page(2, consent("not_required")),
            "newsletter",
            "oct",
        )],
    );
    assert_eq!(same.events[0].session_id, old_id);

    // a request without a campaign continues it too
    let none = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US").cookies(cookie),
        vec![page(3, consent("not_required"))],
    );
    assert_eq!(none.events[0].session_id, old_id);

    // another campaign splits it
    let other = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US").cookies(cookie),
        vec![with_campaign(
            page(4, consent("not_required")),
            "ads",
            "winter",
        )],
    );
    assert_ne!(other.events[0].session_id, old_id);
    assert_ne!(other.set_sid.unwrap().value.split_once('.').unwrap().1, "");
}

#[test]
fn a_click_id_alone_is_a_campaign() {
    let mut m = page(1, consent("not_required"));
    m["context"]["campaign"] = json!({"click_ids": {"gclid": "G1"}});
    let first = run(pipeline(true), &snapshot(), &Req::browser("US"), vec![m]);
    let hash = first.set_sid.unwrap().value;
    assert!(!hash.ends_with('.'));
}

#[test]
fn a_session_started_on_an_earlier_local_day_is_replaced() {
    // 2026-10-26T22:30Z is 23:30 in Berlin on the 26th; now is 11:00 Berlin on the 27th
    let cookie = session_cookie("2026-10-26T22:30:00Z", "");
    let old = cookie
        .trim_start_matches("_hx_sid=")
        .split('.')
        .next()
        .unwrap();
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US").cookies(cookie),
        vec![page(1, consent("not_required"))],
    );
    assert_ne!(out.events[0].session_id, old);

    // 2026-10-26T23:30Z is 00:30 on the 27th in Berlin: the same local day as now
    let cookie = session_cookie("2026-10-26T23:30:00Z", "");
    let same = cookie
        .trim_start_matches("_hx_sid=")
        .split('.')
        .next()
        .unwrap();
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US").cookies(cookie),
        vec![page(1, consent("not_required"))],
    );
    assert_eq!(out.events[0].session_id, same);
}

#[test]
fn a_broken_session_cookie_is_replaced() {
    for cookie in [
        "_hx_sid=garbage",
        "_hx_sid=5f0b6d1e-8c3a-4f27-9b14-7e2a9c40d5b3.",
    ] {
        let out = run(
            pipeline(true),
            &snapshot(),
            &Req::browser("US").cookies(cookie),
            vec![page(1, consent("not_required"))],
        );
        assert!(!out.events[0].session_id.is_empty());
        assert!(out.set_sid.is_some());
    }
}

// ---- host allow list, environment, internal traffic ----

#[test]
fn events_from_unlisted_hosts_are_dropped_and_counted() {
    let mut m = page(1, consent("not_required"));
    m["context"]["page"]["url"] = json!("https://evil.example/pricing");
    let out = one("US", m);
    assert!(nothing_stored(&out));
    assert_eq!(dropped(&out, DropReason::HostNotAllowed), 1);
    // evidence from an unlisted host is dropped too
    let mut e = evidence(2, "api");
    e["context"]["page"]["url"] = json!("https://evil.example/");
    assert!(nothing_stored(&one("US", e)));
    // a message without a page host is not from our site
    let mut m = page(3, consent("not_required"));
    m["context"].as_object_mut().unwrap().remove("page");
    assert!(nothing_stored(&one("US", m)));
}

#[test]
fn the_host_maps_to_an_environment() {
    let mut staging = page(1, consent("not_required"));
    staging["context"]["page"]["url"] = json!("https://staging.shop.example/x");
    staging["context"]["harness"]["environment"] = json!("production");
    let mut docs = page(2, consent("not_required"));
    docs["context"]["page"]["url"] = json!("https://a.docs.shop.example/x");
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US"),
        vec![staging, docs, page(3, consent("not_required"))],
    );
    assert_eq!(
        out.events[0].environment, "staging",
        "the host mapping wins over the client's value"
    );
    assert_eq!(out.events[1].environment, "production");
    assert_eq!(out.events[2].environment, "production");
    assert_eq!(out.events[0].host, "staging.shop.example");
}

#[test]
fn internal_traffic_is_marked() {
    let p = pipeline(true);
    let s = snapshot();
    let m = || vec![page(1, consent("not_required"))];
    assert_eq!(
        run(p, &s, &Req::browser("US"), m()).events[0].is_internal,
        0
    );
    assert_eq!(
        run(p, &s, &Req::browser("US").cookies("hx_internal=1"), m()).events[0].is_internal,
        1
    );
    assert_eq!(
        run(p, &s, &Req::browser("US").ip("192.0.2.200"), m()).events[0].is_internal,
        1,
        "192.0.2.128/25"
    );
    assert_eq!(
        run(p, &s, &Req::browser("US").ip("192.0.2.127"), m()).events[0].is_internal,
        0
    );
}

// ---- PII and URLs (D12) ----

#[test]
fn string_properties_urls_and_the_referrer_are_redacted_with_counts() {
    let mut m = track(1, "form_error", consent("not_required"));
    m["properties"] = json!({
        "note": "mail maya@mail.shop.example now",
        "nested": {"phones": ["call +44 20 7946 0958"]},
        "count": 3,
        "link": "https://partner.example/cb?token=abc&x=1#frag"
    });
    m["context"]["page"]["referrer"] =
        json!("https://news.example/a?email=maya%40mail.shop.example&q=1");
    m["context"]["page"]["path"] = json!("/u/maya@mail.shop.example");
    let out = one("US", m);
    let e = &out.events[0];
    let props: Value = serde_json::from_str(&e.properties).unwrap();
    assert_eq!(props["note"], "mail [redacted:email] now");
    assert_eq!(props["nested"]["phones"][0], "call [redacted:phone]");
    assert_eq!(props["count"], 3);
    assert_eq!(
        props["link"], "https://partner.example/cb?x=1",
        "deny-listed param and fragment gone"
    );
    assert_eq!(e.referrer, "https://news.example/a?q=1");
    assert_eq!(e.referrer_domain, "news.example");
    assert_eq!(e.referrer_class, "other");
    assert_eq!(e.path, "/u/[redacted:email]");
    assert_eq!(out.pii_redactions["email"], 2);
    assert_eq!(out.pii_redactions["phone"], 1);
}

#[test]
fn the_url_is_stripped_of_campaign_and_deny_listed_parameters() {
    let mut m = page(1, consent("not_required"));
    m["context"]["page"]["url"] = json!(
        "https://www.shop.example/p?q=shoes&utm_source=news&gclid=G1&password=hunter2&page=2"
    );
    m["context"]["page"]["search"] =
        json!("?q=shoes&utm_source=news&gclid=G1&password=hunter2&page=2");
    let out = one("US", m);
    let e = &out.events[0];
    assert_eq!(e.url_query, "q=shoes&page=2");
    assert_eq!(e.utm_source, "news");
    assert_eq!(e.click_id_type, "gclid");
    assert_eq!(e.click_id, "G1");
    assert!(!e.properties.contains("hunter2"));
    assert_eq!(out.params_removed, 1);
}

#[test]
fn the_path_is_cut_to_1024_characters() {
    let mut m = page(1, consent("not_required"));
    m["context"]["page"]["path"] = json!(format!("/{}", "a".repeat(5_000)));
    m["context"]["page"]["url"] = json!("https://www.shop.example/x");
    // the whole message stays under 32,000 bytes
    let out = one("US", m);
    assert_eq!(out.events[0].path.chars().count(), 1024);
}

#[test]
fn properties_over_32_kb_after_redaction_are_refused() {
    // a message is limited to 32,000 bytes, but redaction can lengthen text: every short email
    // becomes the 16-character `[redacted:email]`
    let mut m = track(1, "blob", consent("not_required"));
    m["properties"] = json!({"blob": "a@b.co ".repeat(4_000)});
    let out = one("US", m);
    assert!(out.events.is_empty());
    assert_eq!(out.rejected.len(), 1);
    assert_eq!(out.rejected[0].reason.as_str(), "properties_too_large");

    let mut m = group(1, consent("not_required"));
    m["traits"] = json!({"blob": "x".repeat(30_000)});
    assert_eq!(one("US", m).events.len(), 1, "30 KB of plain traits fit");
}

#[test]
fn identify_traits_go_to_the_pii_queue_and_not_to_the_event() {
    let out = one("US", identify(1, consent("not_required")));
    let e = &out.events[0];
    assert_eq!(e.event, "$identify");
    assert!(!e.properties.contains("maya"));
    assert!(!e.properties.contains("email"));
    assert_eq!(out.identify_rows.len(), 1);
    let row = &out.identify_rows[0];
    let traits: Value = serde_json::from_str(&row.traits).unwrap();
    assert_eq!(traits["email"], "maya@mail.shop.example");
    assert_eq!(row.user_id, "user-42");
    assert_eq!(row.person_id, e.person_id);
    assert_eq!(row.uuid, e.uuid);
    assert_eq!(row.namespace, NAMESPACE);
    assert_eq!(row.batch_id, e.batch_id);
    assert_eq!(row.received_at, ts(RECEIVED).as_millisecond());
}

#[test]
fn events_are_unplanned_and_enriched() {
    let out = run(
        pipeline(false),
        &snapshot(),
        &Req::browser("US").ip("198.51.100.7"),
        vec![page(1, consent("denied")), page(2, consent("granted"))],
    );
    assert_eq!(out.events.len(), 1);
    let e = &out.events[0];
    assert_eq!(e.schema_status, enums::SCHEMA_UNPLANNED);
    assert_eq!(e.namespace, NAMESPACE);
    assert_eq!(e.country, *b"US");
    assert_eq!(e.region, "US-CA");
    assert_eq!(e.city, "San Francisco");
    assert_eq!(e.asn, 64497);
    assert_eq!(e.browser, "Chrome");
    assert_eq!(e.os, "Windows");
    assert_eq!(e.device_type, "desktop");
    assert_eq!(e.referrer_class, "search");
    assert_eq!(e.referrer_domain, "google.com");
    assert_eq!(e.source, enums::SOURCE_WEB);
    assert_eq!(e.screen_width, 1440);
    assert_eq!(e.is_bot, 0);
    assert_eq!(e.lib, "@wrapt/analytics-web");
    assert_eq!(e.app_version, "2026.10.1");
}

// ---- forwarding context (D12) ----

fn goals() -> Value {
    json!([
        {"property_id": 7, "kind": "event", "pattern": "purchase"},
        {"property_id": 7, "kind": "path", "pattern": "/thank-you*"},
        {"property_id": 8, "kind": "event", "pattern": "other_property_goal"}
    ])
}

fn goal_snapshot() -> wrapt_analytics_api::CollectSnapshot {
    snapshot_with(
        goals(),
        json!([{"property_id": 7, "day": "2026-10-27", "salt": SALT_TODAY}]),
    )
}

#[test]
fn a_forward_context_row_needs_a_matching_goal_and_ad_user_data() {
    let p = pipeline(true);
    let s = goal_snapshot();
    let req = Req::browser("US");

    let granted = run(
        p,
        &s,
        &req,
        vec![track(1, "purchase", consent_ads("not_required", "granted"))],
    );
    assert_eq!(granted.forward_rows.len(), 1);
    assert_eq!(granted.forward_rows[0].uuid, granted.events[0].uuid);
    assert_eq!(granted.forward_rows[0].property_id, PROPERTY_ID);
    assert_eq!(granted.forward_rows[0].user_agent, UA);

    for ad in ["unknown", "denied"] {
        let out = run(
            p,
            &s,
            &req,
            vec![track(1, "purchase", consent_ads("not_required", ad))],
        );
        assert!(out.forward_rows.is_empty(), "ad_user_data {ad}");
        assert_eq!(out.events.len(), 1);
    }
    let no_goal = run(
        p,
        &s,
        &req,
        vec![track(
            1,
            "page_scrolled",
            consent_ads("not_required", "granted"),
        )],
    );
    assert!(no_goal.forward_rows.is_empty());
    let other_property = run(
        p,
        &s,
        &req,
        vec![track(
            1,
            "other_property_goal",
            consent_ads("not_required", "granted"),
        )],
    );
    assert!(other_property.forward_rows.is_empty());
    // no goals configured: never
    let none = run(
        p,
        &snapshot(),
        &req,
        vec![track(1, "purchase", consent_ads("not_required", "granted"))],
    );
    assert!(none.forward_rows.is_empty());
}

#[test]
fn a_pageview_path_goal_matches_by_pattern() {
    let p = pipeline(true);
    let s = goal_snapshot();
    let mut hit = page(1, consent_ads("granted", "granted"));
    hit["context"]["page"]["path"] = json!("/thank-you/order-9");
    let mut miss = page(2, consent_ads("granted", "granted"));
    miss["context"]["page"]["path"] = json!("/pricing");
    let out = run(
        p,
        &s,
        &Req::browser("DE").cookies("_hx_consent=a%3D1%3Bv%3D3"),
        vec![hit, miss],
    );
    assert_eq!(out.events.len(), 2);
    assert_eq!(out.forward_rows.len(), 1);
    assert_eq!(out.forward_rows[0].uuid, out.events[0].uuid);
}

#[test]
fn an_exempt_event_never_forwards_even_when_it_claims_ad_consent() {
    let p = pipeline(true);
    let s = goal_snapshot();
    let out = run(
        p,
        &s,
        &Req::browser("FR"),
        vec![track(1, "purchase", consent_ads("exempt", "granted"))],
    );
    assert_eq!(out.events.len(), 1);
    assert!(out.forward_rows.is_empty());
    let out = run(
        p,
        &s,
        &Req::browser("DE"),
        vec![track(1, "purchase", consent_ads("denied", "granted"))],
    );
    assert!(nothing_stored(&out));
}

// ---- server and CLI messages ----

fn server_track(n: u32, consent: Option<Value>) -> Value {
    let mut m = json!({
        "type": "track", "messageId": msg_id(n), "timestamp": "2026-10-27T09:59:00Z",
        "userId": "user-9", "event": "invoice_paid",
        "properties": {"amount": 12},
        "context": {"library": {"name": "@wrapt/analytics-node", "version": "1"},
                    "harness": {"source": "server", "environment": "staging", "release": "r1", "namespace": "ignored.example"}}
    });
    if let Some(c) = consent {
        m["context"]["consent"] = c;
    }
    m
}

#[test]
fn server_messages_pass_their_consent_through() {
    let p = pipeline(true);
    let s = snapshot();
    let out = run(p, &s, &Req::server(), vec![server_track(1, None)]);
    let e = &out.events[0];
    assert_eq!(e.consent_analytics, enums::CONSENT_UNKNOWN);
    assert_eq!(e.id_mode, enums::ID_MODE_SERVER);
    assert_eq!(e.source, enums::SOURCE_SERVER);
    assert_eq!(e.user_id, "user-9");
    assert_eq!(e.namespace, NAMESPACE, "the property's namespace wins");
    assert_eq!(e.environment, "staging");
    assert_eq!(e.browser, "");
    assert_eq!(e.is_internal, 0);
    assert_eq!(e.country, *b"ZZ");
    assert!(out.set_id.is_none() && out.set_sid.is_none());

    let granted = run(
        p,
        &s,
        &Req::server(),
        vec![server_track(1, Some(consent("granted")))],
    );
    assert_eq!(granted.events[0].consent_analytics, enums::CONSENT_GRANTED);
    let denied = run(
        p,
        &s,
        &Req::server(),
        vec![server_track(1, Some(consent("denied")))],
    );
    assert!(nothing_stored(&denied));
    assert_eq!(dropped(&denied, DropReason::ConsentDenied), 1);
}

#[test]
fn a_server_message_without_any_identity_is_refused() {
    let mut m = server_track(1, None);
    m.as_object_mut().unwrap().remove("userId");
    let out = run(pipeline(true), &snapshot(), &Req::server(), vec![m]);
    assert_eq!(out.rejected.len(), 1);
    assert_eq!(out.rejected[0].reason.as_str(), "missing_identity");
}

#[test]
fn a_server_message_whose_only_identity_is_over_long_is_refused() {
    let mut m = server_track(1, None);
    m["userId"] = json!("u".repeat(200));
    let out = run(pipeline(true), &snapshot(), &Req::server(), vec![m]);
    assert!(out.events.is_empty(), "no event with an empty identity");
    assert_eq!(out.rejected.len(), 1);
    assert_eq!(out.rejected[0].reason.as_str(), "missing_identity");
}

#[test]
fn server_evidence_is_a_consent_record() {
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::server(),
        vec![evidence(1, "api")],
    );
    assert_eq!(out.consent_records.len(), 1);
    assert!(out.events.is_empty());
    assert_eq!(out.consent_records[0].region, "");
    assert_eq!(
        out.consent_records[0].mode, "consent_required",
        "the client's mode text"
    );
}

#[test]
fn rejections_are_reported_with_their_index() {
    let bad = json!({"type": "track", "messageId": "m-bad"});
    let out = run(
        pipeline(true),
        &snapshot(),
        &Req::browser("US"),
        vec![
            page(1, consent("not_required")),
            bad,
            page(3, consent("not_required")),
        ],
    );
    assert_eq!(out.events.len(), 2);
    assert_eq!(out.rejected.len(), 1);
    assert_eq!(out.rejected[0].index, 1);
    assert_eq!(out.rejected[0].message_id, "m-bad");
    assert_eq!(out.accepted(), 2);
    assert_eq!(out.received, 3);
}

// ---- the invariant (property test) ----

fn kind_message(kind: u8, n: u32, c: Value) -> Value {
    match kind {
        0 => page(n, c),
        1 => track(n, "signup_click", c),
        2 => identify(n, c),
        3 => group(n, c),
        _ => alias(n, c),
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 512, failure_persistence: None, ..ProptestConfig::default() })]

    /// No message whose effective consent is `exempt` or `denied` yields a forward-context
    /// row, a stored anonymous or user identifier, or an identify row; a denied message
    /// yields nothing at all.
    #[test]
    fn exempt_and_denied_never_identify_or_forward(
        country in prop::sample::select(vec!["DE", "FR", "US", "GB", "JP"]),
        region in prop::sample::select(vec![None, Some("CA"), Some("NY")]),
        analytics in prop::sample::select(vec!["granted", "denied", "unknown", "not_required", "exempt"]),
        ad_user_data in prop::sample::select(vec!["granted", "denied", "unknown"]),
        form in any::<bool>(),
        kind in 0u8..5,
        with_ids in any::<bool>(),
        with_cookie in any::<bool>(),
        with_mirror in any::<bool>(),
    ) {
        let mut c = consent_ads(analytics, ad_user_data);
        if form {
            c["basis"] = json!("form");
        }
        let mut m = kind_message(kind, 1, c);
        if !with_ids {
            m.as_object_mut().unwrap().remove("anonymousId");
        }
        let cookies: &'static str = match (with_cookie, with_mirror) {
            (true, true) => "_hx_id=0190a3b4-aaaa-7bbb-8ccc-1c2d3e4f5a6b; _hx_consent=a%3D1%3Bv%3D3",
            (true, false) => "_hx_id=0190a3b4-aaaa-7bbb-8ccc-1c2d3e4f5a6b",
            (false, true) => "_hx_consent=a%3D1%3Bv%3D3",
            (false, false) => "",
        };
        let mut req = Req::browser(country).cookies(cookies);
        req.region = region;
        let s = goal_snapshot_for_all();
        let out = run(pipeline(true), &s, &req, vec![m]);

        for e in &out.events {
            if e.consent_analytics == enums::CONSENT_EXEMPT {
                prop_assert_eq!(&e.anonymous_id, "");
                prop_assert_eq!(&e.user_id, "");
                prop_assert_eq!(&e.session_id, "");
                prop_assert_eq!(e.id_mode, enums::ID_MODE_COOKIELESS);
                prop_assert!(out.identify_rows.is_empty());
                prop_assert!(out.forward_rows.is_empty());
                prop_assert!(out.set_id.is_none() && out.set_sid.is_none());
            }
            prop_assert_ne!(e.consent_analytics, enums::CONSENT_DENIED);
        }
        if analytics == "denied" && !form {
            prop_assert!(nothing_stored(&out));
        }
        if analytics == "exempt" && out.events.iter().any(|e| e.consent_analytics == enums::CONSENT_EXEMPT) {
            prop_assert!(out.forward_rows.is_empty());
            prop_assert!(out.identify_rows.is_empty());
        }
        // forwarding always needs a granted ad_user_data and a stored identified event
        if !out.forward_rows.is_empty() {
            prop_assert_eq!(ad_user_data, "granted");
            prop_assert!(out.events.iter().any(|e| out.forward_rows[0].uuid == e.uuid
                && (e.consent_analytics == enums::CONSENT_GRANTED
                    || e.consent_analytics == enums::CONSENT_NOT_REQUIRED)));
        }
        // identify rows never exist without a stored cookie-mode identify event
        for row in &out.identify_rows {
            prop_assert!(out.events.iter().any(|e| e.uuid == row.uuid && e.id_mode != enums::ID_MODE_COOKIELESS));
        }
    }
}

fn goal_snapshot_for_all() -> wrapt_analytics_api::CollectSnapshot {
    snapshot_with(
        json!([
            {"property_id": 7, "kind": "path", "pattern": "*"},
            {"property_id": 7, "kind": "event", "pattern": "signup_click"}
        ]),
        json!([{"property_id": 7, "day": "2026-10-27", "salt": SALT_TODAY}]),
    )
}

#[test]
fn endpoint_kind_is_distinct() {
    assert_ne!(Endpoint::Browser, Endpoint::Server);
}

// ---------------------------------------------------------------------------------------------
// What cannot be told (ADR-0133 section 4)

fn policy_of(default_mode: ConsentMode, modes: &[(&str, ConsentMode)]) -> SnapshotConsentPolicy {
    SnapshotConsentPolicy {
        version: 1,
        default_mode,
        modes: modes.iter().map(|(k, m)| ((*k).to_owned(), *m)).collect(),
    }
}

#[test]
fn an_unknown_country_gets_the_strictest_mode_of_the_policy() {
    use ConsentMode::{ConsentRequired, ExemptMeasurement, Full};
    let cases = [
        (policy_of(Full, &[]), Full),
        (
            policy_of(Full, &[("FR", ExemptMeasurement)]),
            ExemptMeasurement,
        ),
        (
            policy_of(Full, &[("FR", ExemptMeasurement), ("DE", ConsentRequired)]),
            ConsentRequired,
        ),
        (
            policy_of(Full, &[("US-CA", ConsentRequired)]),
            ConsentRequired,
        ),
        (policy_of(ConsentRequired, &[("US", Full)]), ConsentRequired),
        (
            policy_of(ExemptMeasurement, &[("US", Full)]),
            ExemptMeasurement,
        ),
    ];
    for (policy, mode) in cases {
        let region = resolve_mode(&policy, None, None);
        assert_eq!(region.mode, mode, "{policy:?}");
        assert_eq!(region.key, UNKNOWN);
        // A known country without an entry still gets the default.
        assert_eq!(
            resolve_mode(&policy, Some("JP"), None).mode,
            policy.default_mode
        );
    }
}

#[test]
fn an_unknown_state_gets_the_strictest_mode_of_its_country() {
    use ConsentMode::{ConsentRequired, ExemptMeasurement, Full};
    let policy = policy_of(
        Full,
        &[
            ("US-CA", ConsentRequired),
            ("CA", ExemptMeasurement),
            ("CA-ON", Full),
        ],
    );
    let mode = |country, state| resolve_mode(&policy, Some(country), state).mode;
    assert_eq!(mode("US", None), ConsentRequired);
    assert_eq!(mode("US", Some("US-CA")), ConsentRequired);
    assert_eq!(mode("US", Some("US-NY")), Full);
    // The country's own mode counts too, and `CA` is Canada here, never California.
    assert_eq!(mode("CA", None), ExemptMeasurement);
    assert_eq!(mode("CA", Some("CA-ON")), Full);
    assert_eq!(mode("CA", Some("CA-QC")), ExemptMeasurement);
}

#[test]
fn a_visitor_from_nowhere_is_not_stored_without_consent() {
    let messages = || vec![page(1, consent("unknown"))];
    for country in ["XX", "ZZ", "T1", ""] {
        // An address that is not in the table.
        let req = Req::browser(country).ip("10.0.0.7");
        let out = run(pipeline(true), &snapshot(), &req, messages());
        assert!(nothing_stored(&out), "{country:?}");
    }
    let req = Req::browser("JP").ip("10.0.0.7");
    let out = run(pipeline(true), &snapshot(), &req, messages());
    assert_eq!(out.events.len(), 1, "the default is for a known country");
}

/// The cases the SDKs run too: which mode a policy gives for the value of a country header.
#[test]
fn the_collector_and_the_sdks_agree_on_the_mode_of_every_country_value() {
    #[derive(serde::Deserialize)]
    struct Policy {
        default_mode: String,
        modes: std::collections::BTreeMap<String, String>,
    }
    #[derive(serde::Deserialize)]
    struct Case {
        name: String,
        policy: Policy,
        country: Option<String>,
        mode: String,
    }
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../sdks/conformance/vectors/flags/policy/modes.json"
    );
    let cases: Vec<Case> = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    assert!(cases.len() > 40, "{}", cases.len());
    let parse = |mode: &str| ConsentMode::parse(mode).unwrap();
    for case in cases {
        let policy = SnapshotConsentPolicy {
            version: 1,
            default_mode: parse(&case.policy.default_mode),
            modes: case
                .policy
                .modes
                .iter()
                .map(|(country, mode)| (country.clone(), parse(mode)))
                .collect(),
        };
        let country = country_code(case.country.as_deref());
        let region = resolve_mode(&policy, country.as_deref(), None);
        assert_eq!(region.mode.as_str(), case.mode, "{}", case.name);
    }
}
