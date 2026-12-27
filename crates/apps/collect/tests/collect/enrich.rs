//! A7: enrichment (plan DT3 D8): geo and ASN over in-memory MMDB files, user agents, bots,
//! referrers, client address and the trusted country header.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use wrapt_analytics_api::HostEntry;
use wrapt_collect::config::GeoConfig;
use wrapt_collect::enrich::bot::{BotReason, Bots};
use wrapt_collect::enrich::geo::Geo;
use wrapt_collect::enrich::{EnrichConfig, Enricher};
use wrapt_collect::testing::{self, Value, Writer, fixture_asn_db, fixture_city_db, ip, map, s};

fn fixture_geo() -> Geo {
    Geo::from_bytes(Some(fixture_city_db()), Some(fixture_asn_db())).unwrap()
}

fn enricher(trusted_hops: u8, trust_country: bool) -> Enricher {
    Enricher::new(EnrichConfig {
        trusted_proxy_hops: trusted_hops,
        trust_country_header: trust_country,
        ..EnrichConfig::default()
    })
    .unwrap()
    .with_geo(fixture_geo())
}

// ---- the MMDB writer and the readers ----

#[test]
fn the_generated_databases_are_valid_for_the_maxminddb_reader() {
    let city = maxminddb::Reader::from_source(fixture_city_db()).unwrap();
    assert_eq!(city.metadata().database_type, "GeoIP2-City");
    assert_eq!(city.metadata().ip_version, 6);
    city.verify().unwrap();
    let asn = maxminddb::Reader::from_source(fixture_asn_db()).unwrap();
    asn.verify().unwrap();
}

#[test]
fn lookups_return_the_fixture_data() {
    let geo = fixture_geo();

    let de = geo.lookup(ip("192.0.2.10"));
    assert_eq!(de.country.as_deref(), Some("DE"));
    assert_eq!(de.subdivision_code.as_deref(), Some("BE"));
    assert_eq!(de.city, "Berlin");
    assert_eq!(de.asn, 64496);
    assert_eq!(de.as_name, "Example Hosting");

    let us = geo.lookup(ip("198.51.100.7"));
    assert_eq!(us.country.as_deref(), Some("US"));
    assert_eq!(us.subdivision_code.as_deref(), Some("CA"));
    assert_eq!(us.city, "San Francisco");
    assert_eq!(us.asn, 64497);
    assert_eq!(us.as_name, "Example Net");

    let fr = geo.lookup(ip("2001:db8::1"));
    assert_eq!(fr.country.as_deref(), Some("FR"));
    assert_eq!(fr.city, "Paris");
    assert_eq!(fr.asn, 64498);

    let unknown = geo.lookup(ip("192.0.3.1"));
    assert_eq!(unknown.country, None);
    assert_eq!(unknown.asn, 0);
    assert_eq!(unknown.city, "");
}

#[test]
fn ipinfo_and_geolite_asn_records_both_parse() {
    let db = Writer::new("ASN")
        .insert(
            "192.0.2.0/24",
            map(vec![("asn", s("AS64500")), ("as_name", s("Ipinfo Style"))]),
        )
        .insert(
            "198.51.100.0/24",
            map(vec![
                ("autonomous_system_number", Value::U32(64501)),
                ("autonomous_system_organization", s("Geolite Style")),
            ]),
        )
        .build();
    let geo = Geo::from_bytes(None, Some(db)).unwrap();
    let a = geo.lookup(ip("192.0.2.1"));
    assert_eq!((a.asn, a.as_name.as_str()), (64500, "Ipinfo Style"));
    let b = geo.lookup(ip("198.51.100.1"));
    assert_eq!((b.asn, b.as_name.as_str()), (64501, "Geolite Style"));
    assert_eq!(a.country, None);
}

#[test]
fn a_missing_file_leaves_the_fields_empty() {
    let geo = Geo::open(&GeoConfig {
        city_db: Some("/nonexistent/city.mmdb".into()),
        asn_db: None,
    });
    let info = geo.lookup(ip("192.0.2.1"));
    assert_eq!(info.country, None);
    assert_eq!(info.asn, 0);
}

#[test]
fn files_named_in_the_config_are_read() {
    let dir = tempfile_dir();
    let city = dir.join("city.mmdb");
    let asn = dir.join("asn.mmdb");
    std::fs::write(&city, fixture_city_db()).unwrap();
    std::fs::write(&asn, fixture_asn_db()).unwrap();
    let geo = Geo::open(&GeoConfig {
        city_db: Some(city),
        asn_db: Some(asn),
    });
    let info = geo.lookup(ip("203.0.113.9"));
    assert_eq!(info.country.as_deref(), Some("GB"));
    assert_eq!(info.asn, 64499);
    std::fs::remove_dir_all(dir).unwrap();
}

fn tempfile_dir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("hx-collect-test-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// ---- location, headers, client address ----

#[test]
fn the_country_comes_from_geo_unless_the_header_is_trusted() {
    let e = enricher(0, false);
    let loc = e.locate(Some(ip("192.0.2.10")), Some("US"), Some("CA"));
    assert_eq!(
        loc.country.as_deref(),
        Some("DE"),
        "an untrusted header is ignored"
    );
    assert_eq!(loc.region, "DE-BE");
    assert_eq!(loc.subdivision_key().as_deref(), Some("DE-BE"));
    assert_eq!(loc.city, "Berlin");
    assert_eq!(loc.asn, 64496);

    let e = enricher(0, true);
    let loc = e.locate(Some(ip("192.0.2.10")), Some("US"), Some("CA"));
    assert_eq!(loc.country.as_deref(), Some("US"));
    assert_eq!(loc.subdivision.as_deref(), Some("CA"));
    assert_eq!(loc.region, "US-CA");
    assert_eq!(loc.city, "Berlin", "the city still comes from the database");
}

#[test]
fn a_trusted_country_header_keeps_the_geo_subdivision_only_for_the_same_country() {
    let e = enricher(0, true);
    let same = e.locate(Some(ip("198.51.100.7")), Some("US"), None);
    assert_eq!(same.subdivision.as_deref(), Some("CA"));
    let other = e.locate(Some(ip("198.51.100.7")), Some("DE"), None);
    assert_eq!(other.country.as_deref(), Some("DE"));
    assert_eq!(other.subdivision, None);
}

#[test]
fn an_invalid_or_missing_trusted_header_falls_back_to_geo() {
    let e = enricher(0, true);
    for header in [None, Some(""), Some("XX"), Some("USA"), Some("1A")] {
        let loc = e.locate(Some(ip("2001:db8::1")), header, None);
        assert_eq!(loc.country.as_deref(), Some("FR"), "{header:?}");
    }
    let none = e.locate(None, None, None);
    assert_eq!(none.country, None);
    assert_eq!(none.region, "");
}

#[test]
fn the_client_address_follows_the_trusted_proxy_hops() {
    let socket = Some(ip("10.0.0.5"));
    // no trusted proxies: the socket, whatever the header says
    let e = enricher(0, false);
    assert_eq!(e.client_ip(socket, Some("198.51.100.7")), socket);
    // one proxy appended the client
    let e = enricher(1, false);
    assert_eq!(
        e.client_ip(socket, Some("203.0.113.50, 198.51.100.7")),
        Some(ip("198.51.100.7")),
        "a spoofed left entry is not trusted"
    );
    // two proxies (CDN and balancer)
    let e = enricher(2, false);
    assert_eq!(
        e.client_ip(socket, Some("192.0.2.77, 198.51.100.7")),
        Some(ip("192.0.2.77"))
    );
    // fewer entries than hops, junk, or no header: the socket
    assert_eq!(e.client_ip(socket, Some("198.51.100.7")), socket);
    assert_eq!(
        enricher(1, false).client_ip(socket, Some("not-an-ip")),
        socket
    );
    assert_eq!(enricher(1, false).client_ip(socket, None), socket);
    // IPv6
    assert_eq!(
        enricher(1, false).client_ip(socket, Some("2001:db8::1")),
        Some(ip("2001:db8::1"))
    );
}

// ---- user agents ----

const CHROME_WIN: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/120.0.6099.109 Safari/537.36";
const SAFARI_IPHONE: &str = "Mozilla/5.0 (iPhone; CPU iPhone OS 17_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.1 Mobile/15E148 Safari/604.1";
const FIREFOX_LINUX: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:121.0) Gecko/20100101 Firefox/121.0";
const SAFARI_IPAD: &str = "Mozilla/5.0 (iPad; CPU OS 17_1 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/17.1 Mobile/15E148 Safari/604.1";

#[test]
fn user_agents_parse() {
    let e = enricher(0, false);
    let chrome = e.user_agent(CHROME_WIN);
    assert_eq!(chrome.browser, "Chrome");
    assert_eq!(chrome.browser_version, "120.0.6099");
    assert_eq!(chrome.os, "Windows");
    assert_eq!(chrome.device_type, "desktop");

    let phone = e.user_agent(SAFARI_IPHONE);
    assert_eq!(phone.browser, "Mobile Safari");
    assert_eq!(phone.os, "iOS");
    assert_eq!(phone.device_type, "mobile");

    let ff = e.user_agent(FIREFOX_LINUX);
    assert_eq!((ff.browser.as_str(), ff.os.as_str()), ("Firefox", "Linux"));
    assert_eq!(e.user_agent(SAFARI_IPAD).device_type, "tablet");

    let empty = e.user_agent("");
    assert_eq!(empty.browser, "");
    assert_eq!(empty.device_type, "");
}

#[test]
fn parsed_user_agents_are_cached() {
    let e = enricher(0, false);
    let a = e.user_agent(CHROME_WIN);
    let b = e.user_agent(CHROME_WIN);
    assert!(std::sync::Arc::ptr_eq(&a, &b));
}

// ---- bots ----

fn bots() -> Bots {
    Bots::new(None).unwrap().with_datacenter_asns([64499])
}

#[test]
fn people_are_not_bots() {
    let b = bots();
    for ua in [CHROME_WIN, SAFARI_IPHONE, FIREFOX_LINUX, SAFARI_IPAD] {
        assert_eq!(
            b.verdict(false, ua, Some(ip("192.0.2.10")), 64496),
            None,
            "{ua}"
        );
    }
}

#[test]
fn each_bot_rule_fires_in_order() {
    let b = bots();
    let range = vec!["198.51.100.0/24".parse().unwrap()];
    let b2 = Bots::new(None)
        .unwrap()
        .with_datacenter_asns([64499])
        .with_crawler_ranges(range);

    // 1. the tracker's webdriver hint beats everything
    assert_eq!(
        b.verdict(true, "Googlebot/2.1", None, 64499),
        Some(BotReason::Webdriver)
    );
    // 2. isbot patterns
    assert_eq!(
        b.verdict(
            false,
            "Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)",
            None,
            0
        ),
        Some(BotReason::Isbot)
    );
    assert_eq!(
        b.verdict(false, "curl/8.4.0", None, 0),
        Some(BotReason::Isbot)
    );
    // isbot's lookaround patterns still work (compiled with fancy-regex)
    assert_eq!(
        b.verdict(false, "python-requests/2.31 (+http://example.org)", None, 0),
        Some(BotReason::Isbot)
    );
    // 3. AI crawlers that no isbot pattern catches (checked below in `the_ai_list_is_not_dead`)
    // 4. published crawler ranges
    assert_eq!(
        b2.verdict(false, CHROME_WIN, Some(ip("198.51.100.200")), 0),
        Some(BotReason::CrawlerRange)
    );
    assert_eq!(
        b2.verdict(false, CHROME_WIN, Some(ip("192.0.2.10")), 0),
        None
    );
    // 5. datacenter ASN
    assert_eq!(
        b.verdict(false, CHROME_WIN, Some(ip("203.0.113.9")), 64499),
        Some(BotReason::Datacenter)
    );
}

#[test]
fn the_ai_list_is_not_dead() {
    // Every listed token is a bot by the AI rule or an earlier rule, never a person.
    let b = bots();
    let tokens = include_str!("../../data/ai_crawlers/user_agents.txt");
    let mut by_ai_rule = 0;
    for token in tokens
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
    {
        let ua = format!("Mozilla/5.0 (X11; Linux x86_64) {token}/1.0");
        let verdict = b.verdict(false, &ua, None, 0);
        assert!(verdict.is_some(), "{token} is not recognised as a bot");
        if verdict == Some(BotReason::AiCrawler) {
            by_ai_rule += 1;
        }
    }
    assert!(by_ai_rule > 0, "the AI-crawler rule never fires first");
}

#[test]
fn crawler_ranges_load_from_a_file() {
    let dir = tempfile_dir();
    let file = dir.join("ranges.txt");
    std::fs::write(
        &file,
        "# published ranges\n198.51.100.0/24\n2001:db8::/32 extra words\n\n",
    )
    .unwrap();
    let b = Bots::new(Some(&file)).unwrap();
    assert_eq!(
        b.verdict(false, CHROME_WIN, Some(ip("2001:db8::9")), 0),
        Some(BotReason::CrawlerRange)
    );
    std::fs::write(&file, "not-a-range\n").unwrap();
    assert!(Bots::new(Some(&file)).is_err());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_default_datacenter_list_flags_known_clouds() {
    let b = Bots::new(None).unwrap();
    assert_eq!(
        b.verdict(false, CHROME_WIN, None, 16509),
        Some(BotReason::Datacenter)
    );
    assert_eq!(b.verdict(false, CHROME_WIN, None, 64496), None);
}

// ---- referrers ----

fn hosts() -> Vec<HostEntry> {
    vec![
        HostEntry {
            host: "www.shop.example".into(),
            environment: "production".into(),
        },
        HostEntry {
            host: "*.docs.shop.example".into(),
            environment: "production".into(),
        },
    ]
}

#[test]
fn referrer_classes() {
    let e = enricher(0, false);
    let r = e.referrers();
    let h = hosts();
    let class = |url: &str| {
        let c = r.classify(url, &h);
        (c.domain, c.class)
    };
    assert_eq!(class(""), (String::new(), ""));
    assert_eq!(
        class("https://www.google.com/search?q=x"),
        ("google.com".into(), "search")
    );
    assert_eq!(
        class("https://duckduckgo.com/"),
        ("duckduckgo.com".into(), "search")
    );
    assert_eq!(
        class("https://l.facebook.com/l.php"),
        ("l.facebook.com".into(), "social")
    );
    assert_eq!(class("https://t.co/abc"), ("t.co".into(), "social"));
    assert_eq!(
        class("https://chatgpt.com/"),
        ("chatgpt.com".into(), "ai_assistant")
    );
    assert_eq!(
        class("https://gemini.google.com/app"),
        ("gemini.google.com".into(), "ai_assistant")
    );
    assert_eq!(
        class("https://mail.google.com/mail/u/0/"),
        ("mail.google.com".into(), "email")
    );
    assert_eq!(
        class("https://www.shop.example/pricing"),
        ("shop.example".into(), "internal")
    );
    assert_eq!(
        class("https://a.docs.shop.example/x"),
        ("a.docs.shop.example".into(), "internal")
    );
    assert_eq!(
        class("https://blog.partner.example/post"),
        ("blog.partner.example".into(), "other")
    );
    assert_eq!(
        class("android-app://com.example.app"),
        ("com.example.app".into(), "other")
    );
    assert_eq!(class("not a url"), (String::new(), ""));
    // a look-alike suffix is not a match
    assert_eq!(
        class("https://notgoogle.com/"),
        ("notgoogle.com".into(), "other")
    );
}

#[test]
fn host_patterns() {
    use wrapt_collect::enrich::url::{find_host, host_matches};
    assert!(host_matches("www.shop.example", "WWW.shop.example"));
    assert!(!host_matches("www.shop.example", "shop.example"));
    assert!(host_matches("*.shop.example", "a.shop.example"));
    assert!(host_matches("*.shop.example", "a.b.shop.example"));
    assert!(!host_matches("*.shop.example", "shop.example"));
    assert!(!host_matches("*.shop.example", "evilshop.example"));
    let h = vec![
        HostEntry {
            host: "*.shop.example".into(),
            environment: "production".into(),
        },
        HostEntry {
            host: "staging.shop.example".into(),
            environment: "staging".into(),
        },
    ];
    assert_eq!(
        find_host(&h, "staging.shop.example").unwrap().environment,
        "staging"
    );
    assert_eq!(
        find_host(&h, "x.shop.example").unwrap().environment,
        "production"
    );
    assert!(find_host(&h, "other.example").is_none());
    let _ = testing::ip("192.0.2.1");
}
