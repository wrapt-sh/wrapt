//! Row builders for the batching tests. Fictional data only.

#![allow(dead_code)]

use uuid::Uuid;
use wrapt_analytics_ingest::rows::{
    ConsentRecordRow, EventRow, ForwardContextRow, IdentifyPiiRow, enums::*,
};
use wrapt_collect::batch::Rows;

pub fn id(n: u128) -> Uuid {
    Uuid::from_u128(0x0190_a5c0_0000_7000_8000_0000_0000_0000 + n)
}

/// An event received at `received_ms` (Unix ms).
pub fn event(n: u128, property_id: u16, received_ms: i64) -> EventRow {
    EventRow {
        uuid: id(n),
        property_id,
        namespace: "shop.example".into(),
        event: "$pageview".into(),
        timestamp: received_ms,
        received_at: received_ms,
        batch_id: Uuid::nil(),
        source: SOURCE_WEB,
        environment: "production".into(),
        anonymous_id: "0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b".into(),
        user_id: String::new(),
        person_id: id(900),
        account_id: String::new(),
        session_id: "s-1".into(),
        visitor_hash: 0,
        id_mode: ID_MODE_COOKIE,
        consent_analytics: CONSENT_GRANTED,
        consent_ad_storage: CONSENT_UNKNOWN,
        consent_ad_user_data: CONSENT_UNKNOWN,
        consent_ad_personalization: CONSENT_UNKNOWN,
        host: "www.shop.example".into(),
        path: "/pricing".into(),
        url_query: String::new(),
        referrer: String::new(),
        referrer_domain: String::new(),
        referrer_class: String::new(),
        utm_source: String::new(),
        utm_medium: String::new(),
        utm_campaign: String::new(),
        utm_term: String::new(),
        utm_content: String::new(),
        click_id_type: String::new(),
        click_id: String::new(),
        country: *b"DE",
        region: String::new(),
        city: String::new(),
        asn: 64496,
        browser: "Chrome".into(),
        browser_version: "120".into(),
        os: "Windows".into(),
        device_type: "desktop".into(),
        screen_width: 1440,
        locale: "en".into(),
        app_version: String::new(),
        lib: "web-sdk".into(),
        lib_version: "1.0.0".into(),
        is_bot: 0,
        bot_reason: String::new(),
        is_internal: 0,
        schema_status: SCHEMA_UNPLANNED,
        schema_reason: String::new(),
        properties: r#"{"plan":"team"}"#.into(),
    }
}

pub fn consent(n: u128, property_id: u16, ms: i64) -> ConsentRecordRow {
    ConsentRecordRow {
        property_id,
        anonymous_id: "0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b".into(),
        visitor_hash: 0,
        region: "DE".into(),
        mode: "consent_required".into(),
        policy_version: 3,
        signals_before: r#"{"analytics":"unknown"}"#.into(),
        signals_after: r#"{"analytics":"granted"}"#.into(),
        source: "banner".into(),
        banner_version: "2".into(),
        timestamp: ms,
        uuid: id(n),
        batch_id: Uuid::nil(),
    }
}

pub fn pii(n: u128, ms: i64) -> IdentifyPiiRow {
    IdentifyPiiRow {
        namespace: "shop.example".into(),
        person_id: id(901),
        user_id: "user-42".into(),
        anonymous_id: "0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b".into(),
        traits: r#"{"plan":"team"}"#.into(),
        received_at: ms,
        uuid: id(n),
        batch_id: Uuid::nil(),
    }
}

pub fn forward(n: u128) -> ForwardContextRow {
    ForwardContextRow {
        uuid: id(n),
        property_id: 7,
        user_agent: "Mozilla/5.0 (X11; Linux x86_64) Example/1.0".into(),
    }
}

pub fn rows(events: Vec<EventRow>) -> Rows {
    Rows {
        events,
        ..Rows::default()
    }
}
