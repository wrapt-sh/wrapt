//! A fixture snapshot, enricher and message builders for the pipeline tests. Fictional data only:
//! `.example` hosts, documentation addresses and invented ids.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use jiff::Timestamp;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics_api::CollectSnapshot;
use wrapt_collect::cookies::RequestCookies;
use wrapt_collect::enrich::geo::Geo;
use wrapt_collect::enrich::{EnrichConfig, Enricher};
use wrapt_collect::pipeline::{Endpoint, Outcome, Pipeline, RequestContext};
use wrapt_collect::testing::{fixture_asn_db, fixture_city_db};

pub const PROPERTY_ID: u16 = 7;
pub const NAMESPACE: &str = "shop.example";
pub const RECEIVED: &str = "2026-10-27T10:00:00Z";
pub const ANON: &str = "0190a3b4-5c6d-7e8f-9a0b-1c2d3e4f5a6b";
pub const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.6099.109 Safari/537.36";
/// Base64 of sixteen bytes `0x01..=0x10`.
pub const SALT_TODAY: &str = "AQIDBAUGBwgJCgsMDQ4PEA==";
/// Base64 of sixteen bytes `0x11..=0x20`.
pub const SALT_OTHER: &str = "ERITFBUWFxgZGhscHR4fIA==";

pub fn ts(s: &str) -> Timestamp {
    s.parse().unwrap()
}

/// The fixture snapshot: one web property, policy DE/GB/US-CA `consent_required`, FR
/// `exempt_measurement`, everything else `full`.
pub fn snapshot() -> CollectSnapshot {
    snapshot_with(
        json!([]),
        json!([{"property_id": 7, "day": "2026-10-27", "salt": SALT_TODAY}]),
    )
}

#[allow(clippy::needless_pass_by_value)]
pub fn snapshot_with(forward_goals: Value, salts: Value) -> CollectSnapshot {
    serde_json::from_value(json!({
        "schema_version": 1,
        "generated_at": "2026-10-27T09:00:00Z",
        "properties": [{
            "id": PROPERTY_ID,
            "slug": "shop",
            "kind": "web",
            "namespace": NAMESPACE,
            "timezone": "Europe/Berlin",
            "cookie_domain": ".shop.example",
            "hosts": [
                {"host": "www.shop.example", "environment": "production"},
                {"host": "staging.shop.example", "environment": "staging"},
                {"host": "*.docs.shop.example", "environment": "production"}
            ],
            "browser_keys": [{"key": "hxk_example", "expires_at": null}],
            "write_key_hashes": [],
            "internal_networks": ["192.0.2.128/25"],
            "consent_policy": {
                "version": 3,
                "default_mode": "full",
                "modes": {
                    "DE": "consent_required",
                    "GB": "consent_required",
                    "US-CA": "consent_required",
                    "FR": "exempt_measurement"
                }
            }
        }],
        "salts": salts,
        "peak_rates": [],
        "forward_goals": forward_goals
    }))
    .unwrap()
}

/// The pipelines are built once per test binary: compiling the user-agent and bot data is slow
/// in a debug build.
pub fn pipeline(trust_country_header: bool) -> &'static Pipeline {
    pipeline_arc(trust_country_header)
}

/// The same shared pipeline as an `Arc` (the HTTP routes hold one).
pub fn pipeline_arc(trust_country_header: bool) -> &'static std::sync::Arc<Pipeline> {
    static TRUSTED: std::sync::OnceLock<std::sync::Arc<Pipeline>> = std::sync::OnceLock::new();
    static UNTRUSTED: std::sync::OnceLock<std::sync::Arc<Pipeline>> = std::sync::OnceLock::new();
    let cell = if trust_country_header {
        &TRUSTED
    } else {
        &UNTRUSTED
    };
    cell.get_or_init(|| std::sync::Arc::new(build_pipeline(trust_country_header)))
}

/// A fresh pipeline (country header trusted) whose registry `hash` rule is keyed with `pepper`.
pub fn pipeline_with_pepper(pepper: &[u8]) -> Pipeline {
    build_pipeline(true).with_pii_pepper(Some(pepper.to_vec()))
}

fn build_pipeline(trust_country_header: bool) -> Pipeline {
    let enricher = Enricher::new(EnrichConfig {
        trust_country_header,
        ..EnrichConfig::default()
    })
    .unwrap()
    .with_geo(Geo::from_bytes(Some(fixture_city_db()), Some(fixture_asn_db())).unwrap());
    Pipeline::new(enricher)
}

/// One request.
#[derive(Clone)]
pub struct Req {
    pub endpoint: Endpoint,
    pub ip: &'static str,
    pub ua: &'static str,
    pub cookies: &'static str,
    pub country: Option<&'static str>,
    pub region: Option<&'static str>,
}

impl Req {
    /// A browser request from `country` (via the trusted country header). One from the US comes
    /// from New York: the policy has an entry for California, so a US visitor without a state
    /// gets that entry's stricter mode.
    pub fn browser(country: &'static str) -> Self {
        Self {
            endpoint: Endpoint::Browser,
            ip: "192.0.2.10",
            ua: UA,
            cookies: "",
            country: Some(country),
            region: (country == "US").then_some("NY"),
        }
    }

    pub fn server() -> Self {
        Self {
            endpoint: Endpoint::Server,
            ip: "203.0.113.5",
            ua: "node",
            cookies: "",
            country: None,
            region: None,
        }
    }

    pub fn cookies(mut self, header: &'static str) -> Self {
        self.cookies = header;
        self
    }

    pub fn region(mut self, region: &'static str) -> Self {
        self.region = Some(region);
        self
    }

    pub fn ip(mut self, ip: &'static str) -> Self {
        self.ip = ip;
        self
    }
}

pub fn run(
    pipeline: &Pipeline,
    snapshot: &CollectSnapshot,
    req: &Req,
    messages: Vec<Value>,
) -> Outcome {
    let cookies = RequestCookies::parse(req.cookies);
    let property = &snapshot.properties[0];
    let ctx = RequestContext {
        endpoint: req.endpoint,
        property,
        snapshot,
        client_ip: Some(req.ip.parse().unwrap()),
        hint_ip: None,
        user_agent: req.ua,
        cookies: &cookies,
        country_header: req.country,
        region_header: req.region,
        received_at: ts(RECEIVED),
        sent_at: Some(ts(RECEIVED)),
        batch_id: Uuid::from_u128(0xBA7C),
    };
    pipeline.process(&ctx, messages)
}

pub fn consent(analytics: &str) -> Value {
    json!({"analytics": analytics, "ad_storage": "unknown", "ad_user_data": "unknown",
           "ad_personalization": "unknown"})
}

pub fn consent_ads(analytics: &str, ad_user_data: &str) -> Value {
    json!({"analytics": analytics, "ad_storage": "unknown", "ad_user_data": ad_user_data,
           "ad_personalization": "unknown"})
}

pub fn msg_id(n: u32) -> String {
    format!("0190a5c0-0000-7000-8000-{n:012x}")
}

#[allow(clippy::needless_pass_by_value)]
fn base(kind: &str, n: u32, consent: Value, page_path: &str) -> Value {
    json!({
        "type": kind,
        "messageId": msg_id(n),
        "timestamp": "2026-10-27T09:59:59Z",
        "context": {
            "library": {"name": "@wrapt/analytics-web", "version": "1.0.0"},
            "harness": {"source": "web", "release": "2026.10.1"},
            "page": {"url": format!("https://www.shop.example{page_path}"), "path": page_path,
                     "search": "", "referrer": "https://www.google.com/", "title": "T"},
            "screen": {"width": 1440, "height": 900},
            "locale": "en-US",
            "consent": consent
        }
    })
}

pub fn page(n: u32, consent: Value) -> Value {
    let mut m = base("page", n, consent, "/pricing");
    m["anonymousId"] = json!(ANON);
    m
}

pub fn page_noid(n: u32, consent: Value) -> Value {
    base("page", n, consent, "/pricing")
}

pub fn track(n: u32, event: &str, consent: Value) -> Value {
    let mut m = base("track", n, consent, "/pricing");
    m["event"] = json!(event);
    m["anonymousId"] = json!(ANON);
    m
}

pub fn identify(n: u32, consent: Value) -> Value {
    let mut m = base("identify", n, consent, "/signup");
    m["anonymousId"] = json!(ANON);
    m["userId"] = json!("user-42");
    m["traits"] = json!({"email": "maya@mail.shop.example", "name": "Maya"});
    m
}

pub fn group(n: u32, consent: Value) -> Value {
    let mut m = base("group", n, consent, "/team");
    m["anonymousId"] = json!(ANON);
    m["groupId"] = json!("acme");
    m["traits"] = json!({"plan": "team"});
    m
}

pub fn alias(n: u32, consent: Value) -> Value {
    let mut m = base("alias", n, consent, "/signup");
    m["userId"] = json!("user-42");
    m["previousId"] = json!(ANON);
    m
}

pub fn set(m: &mut Value, pointer: &str, value: Value) {
    *m.pointer_mut(pointer).unwrap() = value;
}

/// `$consent` evidence as the tracker sends it.
pub fn evidence(n: u32, source: &str) -> Value {
    let mut m = base("track", n, consent("granted"), "/");
    m["event"] = json!("$consent");
    m["anonymousId"] = json!(ANON);
    m["properties"] = json!({
        "previous": {"analytics": "unknown", "ad_storage": "unknown", "ad_user_data": "unknown", "ad_personalization": "unknown"},
        "current": {"analytics": "granted", "ad_storage": "denied", "ad_user_data": "denied", "ad_personalization": "denied"},
        "mode": "consent_required",
        "policy_version": 2,
        "source": source,
        "cmp_version": "banner-7"
    });
    m["context"]["harness"]["evidence"] = json!(true);
    m
}
