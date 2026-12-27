//! The pure parts: exact money, the base URL rule, the pinned version.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use url::Url;
use wrapt_integrations_meta_ads::config::validate_base_url;
use wrapt_integrations_meta_ads::graph::{DEFAULT_BASE_URL, GRAPH_VERSION};
use wrapt_integrations_meta_ads::money::parse_minor;

#[test]
fn money_parses_exactly_without_floats() {
    assert_eq!(parse_minor("12.34", "EUR"), Some(1234));
    assert_eq!(parse_minor("0.07", "EUR"), Some(7));
    assert_eq!(parse_minor("0.1", "USD"), Some(10));
    assert_eq!(parse_minor("1234.5", "USD"), Some(123_450));
    assert_eq!(parse_minor("0", "USD"), Some(0));
    assert_eq!(parse_minor("19.99", "USD"), Some(1999));
    assert_eq!(
        parse_minor("90071992547409.93", "USD"),
        Some(9_007_199_254_740_993),
        "beyond f64's exact range"
    );
    // Zero- and three-decimal currencies.
    assert_eq!(parse_minor("1234", "JPY"), Some(1234));
    assert_eq!(parse_minor("1.234", "KWD"), Some(1234));
    // More digits than the currency has round half up.
    assert_eq!(parse_minor("0.005", "USD"), Some(1));
    assert_eq!(parse_minor("0.004", "USD"), Some(0));
    assert_eq!(parse_minor("-1.50", "USD"), Some(-150));
}

#[test]
fn money_refuses_what_is_not_a_plain_decimal() {
    for bad in [
        "",
        " ",
        "abc",
        "1e3",
        "1,5",
        "--1",
        "1.2.3",
        ".",
        "NaN",
        "1 2",
        "99999999999999999999",
    ] {
        assert_eq!(parse_minor(bad, "USD"), None, "{bad:?}");
    }
}

#[test]
fn the_graph_version_is_pinned_once() {
    assert_eq!(GRAPH_VERSION, "v26.0");
    assert_eq!(DEFAULT_BASE_URL, "https://graph.facebook.com");
}

#[test]
fn the_base_url_must_be_https_or_loopback_http_without_credentials() {
    let ok = |s: &str| validate_base_url(&Url::parse(s).unwrap());
    assert!(ok("https://graph.facebook.com").is_ok());
    assert!(ok("http://127.0.0.1:8080").is_ok());
    assert!(ok("http://localhost:9").is_ok());
    assert!(ok("http://[::1]:9").is_ok());
    assert!(ok("http://graph.facebook.com").is_err());
    assert!(ok("http://10.0.0.1").is_err());
    assert!(ok("ftp://graph.facebook.com").is_err());
    assert!(ok("https://user:pw@graph.facebook.com").is_err());
}

#[test]
fn an_unusable_base_url_makes_no_connector() {
    use std::sync::Arc;
    use wrapt_core::time::SystemClock;
    use wrapt_integrations_api::ads::AdImportHandle;
    let bad = Url::parse("http://graph.facebook.com").unwrap();
    assert!(
        wrapt_integrations_meta_ads::MetaAdsConnector::new(
            bad,
            AdImportHandle::new(),
            Arc::new(SystemClock)
        )
        .is_none()
    );
}
