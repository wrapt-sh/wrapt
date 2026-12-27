//! The pure parts: exact money, config, the base URL rule, Rest.li argument formats, URNs, the
//! reach clamp, the day chunker and the status normaliser.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use serde_json::json;
use url::Url;
use wrapt_core::time::Date;
use wrapt_integrations_linkedin_ads::api::{
    DAILY_CHUNK_DAYS, LINKEDIN_VERSION, REACH_MAX_DAYS, REACH_RETENTION_DAYS, account_urn,
    campaign_id_of_urn, campaign_urn, chunks, clamp_reach, date_arg, date_range, element_text,
    normalise_status, reach_in_retention,
};
use wrapt_integrations_linkedin_ads::config::{LinkedinConfig, validate_base_url};
use wrapt_integrations_linkedin_ads::money::parse_minor;

fn d(s: &str) -> Date {
    s.parse().unwrap()
}

#[test]
fn money_parses_exactly_without_floats() {
    assert_eq!(parse_minor("0.0", "USD"), Some(0));
    assert_eq!(parse_minor("19.91833", "USD"), Some(1992));
    assert_eq!(parse_minor("19.914", "USD"), Some(1991));
    assert_eq!(parse_minor("0.005", "USD"), Some(1));
    assert_eq!(parse_minor("1234.5", "JPY"), Some(1235));
    assert_eq!(parse_minor("1.2345", "KWD"), Some(1235));
    assert_eq!(parse_minor("12", "EUR"), Some(1200));
    assert_eq!(
        parse_minor("90071992547409.93", "USD"),
        Some(9_007_199_254_740_993),
        "beyond f64's exact range"
    );
}

#[test]
fn money_refuses_what_is_not_a_plain_decimal() {
    for bad in ["", " ", "abc", "1e3", "1,5", "--1", "1.2.3", "+1", " 1"] {
        assert_eq!(parse_minor(bad, "USD"), None, "{bad:?}");
    }
    assert_eq!(parse_minor("99999999999999999999.00", "USD"), None);
}

#[test]
fn config_reads_the_documented_keys_and_refuses_the_rest() {
    let c = LinkedinConfig::parse(&json!({})).unwrap();
    assert!(c.enabled_accounts.is_empty());
    assert!(c.access_token_expires_at.is_none() && c.refresh_token_expires_at.is_none());
    assert!(c.allows("5100000001"));

    let c = LinkedinConfig::parse(&json!({
        "enabled_accounts": ["5100000001", " 5100000002 "],
        "access_token_expires_at": "2027-01-15T10:00:00Z",
        "refresh_token_expires_at": "2027-11-29T10:00:00Z",
    }))
    .unwrap();
    assert_eq!(c.enabled_accounts, vec!["5100000001", "5100000002"]);
    assert_eq!(
        c.access_token_expires_at.unwrap().to_string(),
        "2027-01-15T10:00:00Z"
    );
    assert!(c.allows("5100000002") && !c.allows("5100000003"));

    for bad in [
        json!({"unknown": 1}),
        json!({"enabled_accounts": "5100000001"}),
        json!({"enabled_accounts": ["act_5100000001"]}),
        json!({"enabled_accounts": ["urn:li:sponsoredAccount:5"]}),
        json!({"access_token_expires_at": "tomorrow"}),
        json!({"access_token_expires_at": 5}),
        json!([]),
    ] {
        assert!(LinkedinConfig::parse(&bad).is_err(), "{bad}");
    }
}

#[test]
fn base_url_is_https_or_loopback_without_credentials() {
    for good in [
        "https://api.linkedin.com",
        "http://127.0.0.1:4010",
        "http://localhost:4010",
        "http://[::1]:4010",
    ] {
        assert!(
            validate_base_url(&Url::parse(good).unwrap()).is_ok(),
            "{good}"
        );
    }
    for bad in [
        "http://api.linkedin.com",
        "http://10.0.0.5",
        "ftp://127.0.0.1",
        "https://user:pw@api.linkedin.com",
        "mailto:a@b.example",
    ] {
        assert!(
            validate_base_url(&Url::parse(bad).unwrap()).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn the_version_is_pinned_in_one_constant() {
    assert_eq!(LINKEDIN_VERSION, "202611");
}

#[test]
fn dates_use_the_restli_format() {
    assert_eq!(date_arg(d("2026-11-09")), "(year:2026,month:11,day:9)");
    assert_eq!(
        date_range(d("2026-11-01"), d("2026-11-30")),
        "(start:(year:2026,month:11,day:1),end:(year:2026,month:11,day:30))"
    );
}

#[test]
fn urns_are_built_and_parsed() {
    assert_eq!(
        account_urn("5100000001"),
        "urn:li:sponsoredAccount:5100000001"
    );
    assert_eq!(
        campaign_urn("7100000001"),
        "urn:li:sponsoredCampaign:7100000001"
    );
    assert_eq!(
        campaign_id_of_urn("urn:li:sponsoredCampaign:123"),
        Some("123")
    );
    for bad in [
        "urn:li:sponsoredAccount:123",
        "urn:li:sponsoredCampaign:",
        "urn:li:sponsoredCampaign:12x",
        "123",
    ] {
        assert_eq!(campaign_id_of_urn(bad), None, "{bad}");
    }
}

#[test]
fn element_text_reads_numbers_and_strings() {
    let row = json!({"id": 7_100_000_001_u64, "name": "x", "empty": ""});
    assert_eq!(element_text(&row, "id").as_deref(), Some("7100000001"));
    assert_eq!(element_text(&row, "name").as_deref(), Some("x"));
    assert_eq!(element_text(&row, "empty"), None);
    assert_eq!(element_text(&row, "nope"), None);
}

#[test]
fn reach_is_clamped_to_the_latest_92_days() {
    assert_eq!(REACH_MAX_DAYS, 92);
    // 120 days: the latest 92 ending at `to`.
    let (from, to) = clamp_reach(d("2026-08-01"), d("2026-11-28"));
    assert_eq!(to, d("2026-11-28"));
    assert_eq!(from, d("2026-08-29"), "92 days inclusive");
    // Exactly 92 and shorter are kept.
    assert_eq!(
        clamp_reach(d("2026-08-29"), d("2026-11-28")),
        (d("2026-08-29"), d("2026-11-28"))
    );
    assert_eq!(
        clamp_reach(d("2026-11-01"), d("2026-11-28")),
        (d("2026-11-01"), d("2026-11-28"))
    );
}

#[test]
fn reach_is_asked_only_within_the_daily_retention() {
    assert_eq!(REACH_RETENTION_DAYS, 180);
    let today = d("2026-11-29");
    assert!(reach_in_retention(d("2026-06-02"), today), "180 days back");
    assert!(!reach_in_retention(d("2026-06-01"), today), "181 days back");
    assert!(reach_in_retention(d("2026-11-01"), today));
}

#[test]
fn a_window_is_read_in_chunks_of_at_most_31_days() {
    assert_eq!(DAILY_CHUNK_DAYS, 31);
    assert_eq!(
        chunks(d("2026-11-01"), d("2026-11-01")),
        vec![(d("2026-11-01"), d("2026-11-01"))]
    );
    let ninety = chunks(d("2026-09-01"), d("2026-11-29"));
    assert_eq!(
        ninety,
        vec![
            (d("2026-09-01"), d("2026-10-01")),
            (d("2026-10-02"), d("2026-11-01")),
            (d("2026-11-02"), d("2026-11-29")),
        ]
    );
    assert!(chunks(d("2026-11-02"), d("2026-11-01")).is_empty());
    // No gap and no overlap.
    for pair in ninety.windows(2) {
        assert_eq!(pair[0].1.as_jiff().tomorrow().unwrap(), pair[1].0.as_jiff());
    }
}

#[test]
fn account_status_is_normalised() {
    assert_eq!(normalise_status("ACTIVE"), "active");
    for s in ["CANCELED", "REMOVED", "PENDING_DELETION"] {
        assert_eq!(normalise_status(s), "disabled", "{s}");
    }
    for s in ["DRAFT", "", "SOMETHING_NEW"] {
        assert_eq!(normalise_status(s), "unknown", "{s}");
    }
}
