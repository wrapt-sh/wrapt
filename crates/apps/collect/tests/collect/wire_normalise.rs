//! A6: wire parsing and normalisation (plan DT3 D7, D6 per-message limit).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use crate::support;

use jiff::Timestamp;
use serde_json::{Value, json};
use support::vectors;
use wrapt_analytics_ingest::ids;
use wrapt_analytics_ingest::rows::enums;
use wrapt_collect::normalise::{NormaliseCtx, Normalised, RejectReason, Rejection, normalise};
use wrapt_collect::wire::{self, BodyError, MessageType};

const PROPERTY: u16 = 7;

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

fn ctx(sent_at: Option<&str>) -> NormaliseCtx {
    NormaliseCtx {
        property_id: PROPERTY,
        received_at: ts("2026-10-27T10:00:00Z"),
        sent_at: sent_at.map(ts),
        default_source: enums::SOURCE_WEB,
    }
}

fn run(raw: Value) -> Result<Normalised, Rejection> {
    normalise(0, raw, &ctx(None))
}

#[allow(clippy::needless_pass_by_value)]
fn track(extra: Value) -> Value {
    let mut base = json!({
        "type": "track",
        "messageId": "0190a5c0-0000-7000-8000-000000000001",
        "timestamp": "2026-10-27T09:59:59Z",
        "event": "signup",
        "context": {}
    });
    for (k, v) in extra.as_object().unwrap() {
        base[k] = v.clone();
    }
    base
}

#[test]
fn the_dt1_browser_body_parses() {
    let mut count = 0;
    for (name, vector) in vectors::load("web") {
        let messages = vectors::messages(&vector);
        let body = json!({"writeKey": "hxk_example", "sentAt": "2026-10-27T10:00:00.000Z", "batch": messages});
        let parsed = wire::parse_browser_body(body.to_string().as_bytes())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(parsed.write_key, "hxk_example");
        assert_eq!(parsed.batch.len(), messages.len(), "{name}");
        for (i, raw) in parsed.batch.into_iter().enumerate() {
            normalise(i, raw, &ctx(Some("2026-10-27T10:00:00.000Z")))
                .unwrap_or_else(|e| panic!("{name}[{i}]: {e:?}"));
            count += 1;
        }
    }
    assert!(count >= 4);
}

#[test]
fn the_dt1_server_body_parses() {
    let mut count = 0;
    for (name, vector) in vectors::load("server") {
        let messages = vectors::messages(&vector);
        let body = json!({"batch": messages, "sentAt": "2026-10-27T10:00:00.000Z"});
        let parsed = wire::parse_server_body(body.to_string().as_bytes())
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        for (i, raw) in parsed.batch.into_iter().enumerate() {
            let n = normalise(
                i,
                raw,
                &NormaliseCtx {
                    default_source: enums::SOURCE_SERVER,
                    ..ctx(Some("2026-10-27T10:00:00.000Z"))
                },
            );
            let n = match n {
                Ok(n) => n,
                // the vector pins an explicit old timestamp: the live endpoint refuses it
                Err(r) if name == "explicit-id-timestamp" => {
                    assert_eq!(r.reason, RejectReason::TimestampTooOld);
                    count += 1;
                    continue;
                }
                Err(r) => panic!("{name}[{i}]: {r:?}"),
            };
            assert_eq!(n.source, enums::SOURCE_SERVER, "{name}");
            count += 1;
        }
    }
    assert!(count >= 10);
}

#[test]
fn bodies_are_bounded() {
    let big = vec![b' '; wire::MAX_BROWSER_REQUEST_BYTES + 1];
    assert_eq!(
        wire::parse_browser_body(&big).unwrap_err(),
        BodyError::TooLarge
    );
    let many: Vec<Value> = (0..2_501).map(|_| json!({})).collect();
    let body = json!({"batch": many, "sentAt": "2026-10-27T10:00:00Z"}).to_string();
    assert_eq!(
        wire::parse_server_body(body.as_bytes()).unwrap_err(),
        BodyError::TooManyMessages
    );
    assert!(matches!(
        wire::parse_server_body(b"not json").unwrap_err(),
        BodyError::Malformed(_)
    ));
    assert!(matches!(
        wire::parse_browser_body(br#"{"batch": []}"#).unwrap_err(),
        BodyError::Malformed(_)
    ));
}

#[test]
fn types_map_to_events() {
    for (kind, expected) in [
        ("page", "$pageview"),
        ("screen", "$screen"),
        ("identify", "$identify"),
        ("group", "$groupidentify"),
    ] {
        let n = run(json!({"type": kind, "messageId": "0190a5c0-0000-7000-8000-000000000001"}))
            .unwrap();
        assert_eq!(n.event, expected);
    }
    assert_eq!(run(track(json!({}))).unwrap().event, "signup");
    let alias = run(
        json!({"type": "alias", "userId": "user-1", "previousId": "anon-9",
                           "anonymousId": "ignored"}),
    )
    .unwrap();
    assert_eq!(alias.event, "$alias");
    assert_eq!(alias.kind, MessageType::Alias);
    assert_eq!(alias.anonymous_id, "anon-9");
    assert_eq!(alias.user_id, "user-1");
}

#[test]
fn a_track_without_a_name_is_rejected() {
    let r = run(json!({"type": "track", "messageId": "m1"})).unwrap_err();
    assert_eq!(r.reason, RejectReason::MissingEvent);
    assert_eq!(r.message_id, "m1");
}

#[test]
fn an_unknown_type_is_invalid() {
    let r = run(json!({"type": "banana"})).unwrap_err();
    assert_eq!(r.reason, RejectReason::InvalidMessage);
    let r = run(json!("just a string")).unwrap_err();
    assert_eq!(r.reason, RejectReason::InvalidMessage);
}

#[test]
fn the_timestamp_is_skew_corrected() {
    // The client clock is 5 minutes slow: its sentAt and the event are both behind.
    // sentAt 09:55:00, event 09:54:30 (30 s before sending) -> received 10:00:00 - 30 s.
    let n = normalise(
        0,
        track(json!({"timestamp": "2026-10-27T09:54:30Z"})),
        &ctx(Some("2026-10-27T09:55:00Z")),
    )
    .unwrap();
    assert_eq!(n.timestamp, ts("2026-10-27T09:59:30Z"));
}

#[test]
fn without_sent_at_the_client_time_is_used_and_without_both_the_receive_time() {
    let n = run(track(json!({"timestamp": "2026-10-27T09:00:00Z"}))).unwrap();
    assert_eq!(n.timestamp, ts("2026-10-27T09:00:00Z"));
    let n = run(json!({"type": "page"})).unwrap();
    assert_eq!(n.timestamp, ts("2026-10-27T10:00:00Z"));
}

#[test]
fn far_future_and_old_events_are_rejected_with_reasons() {
    let r = run(track(json!({"timestamp": "2026-10-27T11:00:01Z"}))).unwrap_err();
    assert_eq!(r.reason, RejectReason::TimestampInFuture);
    assert!(run(track(json!({"timestamp": "2026-10-27T10:59:59Z"}))).is_ok());
    let r = run(track(json!({"timestamp": "2026-09-27T09:59:59Z"}))).unwrap_err();
    assert_eq!(r.reason, RejectReason::TimestampTooOld);
    assert!(run(track(json!({"timestamp": "2026-09-27T10:00:01Z"}))).is_ok());
    let r = run(track(json!({"timestamp": "yesterday"}))).unwrap_err();
    assert_eq!(r.reason, RejectReason::InvalidTimestamp);
}

#[test]
fn skew_correction_can_bring_a_future_clock_back() {
    // The client clock is two hours fast; after correction the event is 1 s old.
    let n = normalise(
        0,
        track(json!({"timestamp": "2026-10-27T11:59:59Z"})),
        &ctx(Some("2026-10-27T12:00:00Z")),
    )
    .unwrap();
    assert_eq!(n.timestamp, ts("2026-10-27T09:59:59Z"));
}

#[test]
fn message_ids_become_stable_uuids() {
    let n = run(json!({"type": "page"})).unwrap();
    assert_eq!(n.uuid.get_version_num(), 7);
    assert_eq!(n.client_message_id, "");

    let given = "0190a5c0-0000-7000-8000-00000000abcd";
    assert_eq!(
        run(json!({"type": "page", "messageId": given}))
            .unwrap()
            .uuid
            .to_string(),
        given
    );

    let a = run(json!({"type": "page", "messageId": "seg-123"})).unwrap();
    let b = run(json!({"type": "page", "messageId": "seg-123"})).unwrap();
    assert_eq!(a.uuid, b.uuid);
    assert_eq!(a.uuid, ids::message_uuid(PROPERTY, "seg-123"));
    assert_eq!(a.uuid.get_version_num(), 5);
    assert_ne!(
        a.uuid,
        run(json!({"type": "page", "messageId": "seg-124"}))
            .unwrap()
            .uuid
    );
}

#[test]
fn a_message_over_32000_bytes_is_rejected_per_message() {
    let blob = "x".repeat(40_000);
    let r = run(track(json!({"properties": {"blob": blob}}))).unwrap_err();
    assert_eq!(r.reason, RejectReason::TooLarge);
    assert_eq!(r.message_id, "0190a5c0-0000-7000-8000-000000000001");

    let fits = "x".repeat(31_000);
    assert!(run(track(json!({"properties": {"blob": fits}}))).is_ok());
}

#[test]
fn wrapt_context_fields_map_to_columns() {
    let n = run(json!({
        "type": "page",
        "messageId": "0190a5c0-0000-7000-8000-000000000001",
        "anonymousId": "0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b",
        "properties": {"plan": "pro"},
        "context": {
            "library": {"name": "@wrapt/analytics-web", "version": "1.2.3"},
            "harness": {"source": "web", "release": "2026.10.1", "environment": "staging",
                        "debug": true, "webdriver": true, "namespace": "evil.example"},
            "groupId": "acme",
            "page": {"url": "https://www.shop.example/pricing?plan=pro&email=a%40b.example&utm_source=news",
                     "path": "/pricing", "search": "?plan=pro&email=a%40b.example&utm_source=news",
                     "referrer": "https://www.google.com/", "title": "Pricing"},
            "screen": {"width": 1440.4, "height": 900},
            "locale": "de-DE",
            "campaign": {"source": "newsletter", "medium": "email", "name": "oct", "term": "t",
                         "content": "c", "ref": "friend",
                         "click_ids": {"fbclid": "FB1", "gclid": "G1"}}
        }
    }))
    .unwrap();
    assert_eq!(n.source, enums::SOURCE_WEB);
    assert_eq!(n.app_version, "2026.10.1");
    assert_eq!(n.environment.as_deref(), Some("staging"));
    assert!(n.debug && n.webdriver && !n.evidence);
    assert_eq!(n.lib, "@wrapt/analytics-web");
    assert_eq!(n.lib_version, "1.2.3");
    assert_eq!(n.account_id, "acme");
    assert_eq!(n.page.host, "www.shop.example");
    assert_eq!(n.page.path, "/pricing");
    // the deny-listed email and the UTM parameter leave the stored query
    assert_eq!(n.page.query, "plan=pro");
    assert_eq!(n.removed_params, vec!["email"]);
    assert_eq!(n.page.referrer, "https://www.google.com/");
    assert_eq!(n.screen_width, 1440);
    assert_eq!(n.locale, "de-DE");
    // the campaign context wins; gclid ranks before fbclid
    assert_eq!(n.campaign.utm_source, "newsletter");
    assert_eq!(n.campaign.utm_medium, "email");
    assert_eq!(n.campaign.utm_campaign, "oct");
    assert_eq!(n.campaign.utm_term, "t");
    assert_eq!(n.campaign.utm_content, "c");
    assert_eq!(n.campaign.click_id_type, "gclid");
    assert_eq!(n.campaign.click_id, "G1");
    assert_eq!(n.campaign.referral, "friend");
    // the title is a property of a page view, the URL parts are not
    assert_eq!(n.properties["title"], "Pricing");
    assert_eq!(n.properties["plan"], "pro");
}

#[test]
fn the_url_query_fills_the_campaign_when_the_context_has_none() {
    let n = run(json!({
        "type": "page",
        "properties": {"url": "https://www.shop.example/p?utm_source=a&ttclid=T9&x=1",
                       "referrer": "https://news.example/"}
    }))
    .unwrap();
    assert_eq!(n.page.host, "www.shop.example");
    assert_eq!(n.page.path, "/p");
    assert_eq!(n.page.query, "x=1");
    assert_eq!(n.campaign.utm_source, "a");
    assert_eq!(n.campaign.click_id_type, "ttclid");
    assert_eq!(n.campaign.click_id, "T9");
    assert_eq!(n.page.referrer, "https://news.example/");
    assert!(!n.properties.contains_key("url"));
}

#[test]
fn only_an_account_group_sets_the_account_id() {
    // Our SDKs name the group type in `context.groups` (DT1 vector `group-other-type`): a team is
    // not the account, so the `$groupidentify` carries no account id.
    let team = run(json!({"type": "group", "groupId": "core",
        "context": {"groups": {"team": "core"}}}))
    .unwrap();
    assert_eq!(team.account_id, "");
    // The account type (and `context.groupId`, as in vector `group-then-track`) is the account.
    let account = run(json!({"type": "group", "groupId": "acme",
        "context": {"groupId": "acme", "groups": {"account": "acme"}}}))
    .unwrap();
    assert_eq!(account.account_id, "acme");
    // A plain Segment library has no `groups`: its group id is the account.
    let plain = run(json!({"type": "group", "groupId": "acme"})).unwrap();
    assert_eq!(plain.account_id, "acme");
}

#[test]
fn the_group_id_comes_from_the_group_message_or_the_context() {
    let g =
        run(json!({"type": "group", "groupId": "acme", "context": {"groupId": "other"}})).unwrap();
    assert_eq!(g.account_id, "acme");
    let t = run(track(json!({"context": {"groupId": "acme"}}))).unwrap();
    assert_eq!(t.account_id, "acme");
}

#[test]
fn server_messages_default_to_the_server_source() {
    let n = normalise(
        0,
        track(json!({"userId": "user-1"})),
        &NormaliseCtx {
            default_source: enums::SOURCE_SERVER,
            ..ctx(None)
        },
    )
    .unwrap();
    assert_eq!(n.source, enums::SOURCE_SERVER);
    let cli = normalise(
        0,
        track(json!({"context": {"harness": {"source": "cli"}}})),
        &ctx(None),
    )
    .unwrap();
    assert_eq!(cli.source, enums::SOURCE_CLI);
}

#[test]
fn consent_signals_are_read_from_the_context() {
    let n = run(track(
        json!({"context": {"consent": {"analytics": "granted", "ad_storage": "denied",
        "ad_user_data": "granted", "ad_personalization": "unknown", "basis": "form"}}}),
    ))
    .unwrap();
    assert_eq!(n.consent.analytics, enums::CONSENT_GRANTED);
    assert_eq!(n.consent.ad_storage, enums::CONSENT_DENIED);
    assert_eq!(n.consent.ad_user_data, enums::CONSENT_GRANTED);
    assert_eq!(n.consent.ad_personalization, enums::CONSENT_UNKNOWN);
    assert!(n.consent.form_basis);
    // a form basis without a grant is nothing
    let n = run(track(
        json!({"context": {"consent": {"analytics": "denied", "basis": "form"}}}),
    ))
    .unwrap();
    assert!(!n.consent.form_basis);
    // absent consent is unknown
    assert_eq!(
        run(track(json!({}))).unwrap().consent.analytics,
        enums::CONSENT_UNKNOWN
    );
}
