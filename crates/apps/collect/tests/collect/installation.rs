//! The way in to an installation (ADR-0133 sections 3 and 4): sites forward `/_hx/` to the server,
//! and name themselves and the visitor. Fictional data only: `.example` hosts and documentation
//! addresses (192.0.2.0/24 is DE, 198.51.100.0/24 US, 203.0.113.0/24 JP, 2001:db8::/32 FR).

#![allow(clippy::unwrap_used, clippy::expect_used)]

use axum::body::Body;
use axum::http::{Request, StatusCode};
use wrapt_analytics_api::ConsentMode;
use wrapt_analytics_ingest::rows::enums;
use wrapt_collect::closed_router;
use wrapt_collect::sinks::Table;

use crate::support::fixtures::{consent, page, snapshot};
use crate::support::whole::{S_JS, Wanted, Whole};

const SITE: (&str, &str) = ("x-wrapt-site-host", "www.shop.example");
const VISITOR: &str = "x-wrapt-visitor-address";
const GERMANY: &str = "192.0.2.10";
const AMERICA: &str = "198.51.100.7";
const JAPAN: &str = "203.0.113.9";
const FRANCE: &str = "2001:db8::7";

async fn mode(whole: &Whole, headers: &[(&str, &str)]) -> ConsentMode {
    let answer = whole.get("/_hx/s.js", headers).await;
    assert_eq!(answer.status, StatusCode::OK, "{headers:?}");
    assert!(answer.body.ends_with(S_JS));
    answer.mode()
}

fn stored(whole: &Whole) -> usize {
    whole.sink.inserted_into(Table::Events).len()
}

#[tokio::test(start_paused = true)]
async fn the_rule_names_the_site_and_the_visitor() {
    let whole = Whole::start(Wanted::default()).await;
    for (address, expected) in [
        (GERMANY, ConsentMode::ConsentRequired),
        (FRANCE, ConsentMode::ExemptMeasurement),
        (AMERICA, ConsentMode::Full),
        (JAPAN, ConsentMode::Full),
    ] {
        assert_eq!(mode(&whole, &[SITE, (VISITOR, address)]).await, expected);
    }
    // Vercel sends the usual headers by itself; our own Caddy appended the last address.
    let vercel = [
        ("x-forwarded-host", "www.shop.example"),
        ("x-real-ip", JAPAN),
        ("x-forwarded-for", "203.0.113.9, 192.0.2.77"),
    ];
    assert_eq!(mode(&whole, &vercel).await, ConsentMode::Full);
}

#[tokio::test(start_paused = true)]
async fn a_site_that_is_not_allowed_gets_nothing() {
    let whole = Whole::start(Wanted::default()).await;
    for headers in [
        vec![("x-wrapt-site-host", "other.example"), (VISITOR, JAPAN)],
        // The server's own host is no site, and neither is the proxy in front of it.
        vec![("host", "www.shop.example"), (VISITOR, JAPAN)],
        vec![],
    ] {
        for path in ["/_hx/s.js", "/_hx/sx.js", "/_hx/policy"] {
            let answer = whole.get(path, &headers).await;
            assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path} {headers:?}");
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_visitor_nobody_names_counts_as_unknown_and_waits_for_consent() {
    let whole = Whole::start(Wanted::default()).await;
    // The connection comes from the site's host in America, and says so in the usual headers.
    let forgotten = [
        SITE,
        ("x-real-ip", AMERICA),
        ("x-forwarded-for", AMERICA),
        ("cf-ipcountry", "US"),
        ("cloudfront-viewer-country", "US"),
    ];
    assert_eq!(mode(&whole, &forgotten).await, ConsentMode::ConsentRequired);
    let answer = whole
        .visit(&forgotten, &[page(1, consent("unknown"))])
        .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
    assert!(answer.header("set-cookie").is_none());
    assert_eq!(stored(&whole), 0);
    // Once the visitor agreed on the page, the visit counts, without a country.
    whole
        .visit(&forgotten, &[page(2, consent("granted"))])
        .await;
    assert_eq!(stored(&whole), 1);
}

#[tokio::test(start_paused = true)]
async fn without_a_country_table_every_visitor_gets_the_strictest_mode() {
    let whole = Whole::start(Wanted {
        country_table: false,
        ..Wanted::default()
    })
    .await;
    assert_eq!(whole.collector.countries(), None);
    assert_eq!(
        mode(&whole, &[SITE, (VISITOR, AMERICA)]).await,
        ConsentMode::ConsentRequired
    );
    // A policy with one mode does not change.
    let mut simple = snapshot();
    simple.properties[0].consent_policy.modes.clear();
    let whole = Whole::start(Wanted {
        country_table: false,
        snapshot: simple,
        ..Wanted::default()
    })
    .await;
    assert_eq!(mode(&whole, &[SITE]).await, ConsentMode::Full);
}

#[tokio::test(start_paused = true)]
async fn a_rule_that_names_the_wrong_address_does_not_measure_a_german_early() {
    let whole = Whole::start(Wanted::default()).await;
    // An nginx behind Cloudflare that names Cloudflare's address instead of the visitor's.
    for contradiction in [
        ("cf-connecting-ip", GERMANY),
        ("x-forwarded-for", "192.0.2.10, 198.51.100.7"),
    ] {
        let headers = [SITE, (VISITOR, AMERICA), contradiction];
        assert_eq!(mode(&whole, &headers).await, ConsentMode::ConsentRequired);
        whole.visit(&headers, &[page(1, consent("unknown"))]).await;
    }
    assert_eq!(stored(&whole), 0);
    // The other way round the rule already gives the stricter mode.
    let headers = [SITE, (VISITOR, GERMANY), ("cf-connecting-ip", AMERICA)];
    assert_eq!(mode(&whole, &headers).await, ConsentMode::ConsentRequired);
}

#[tokio::test(start_paused = true)]
async fn a_french_visitor_counts_without_a_cookie_before_consent() {
    let whole = Whole::start(Wanted::default()).await;
    let answer = whole
        .visit(&[SITE, (VISITOR, FRANCE)], &[page(1, consent("unknown"))])
        .await;
    assert_eq!(answer.status, StatusCode::ACCEPTED);
    assert!(answer.header("set-cookie").is_none());
    assert_eq!(stored(&whole), 1);
    assert_ne!(enums::ID_MODE_COOKIELESS, 0, "the mode is one of its own");
}

#[tokio::test(start_paused = true)]
async fn what_depends_on_the_site_or_the_visitor_stays_out_of_shared_caches() {
    let whole = Whole::start(Wanted::default()).await;
    let headers = [SITE, (VISITOR, JAPAN)];
    for path in ["/_hx/s.js", "/_hx/sx.js", "/_hx/policy"] {
        let answer = whole.get(path, &headers).await;
        assert_eq!(answer.status, StatusCode::OK, "{path}");
        assert_eq!(answer.header("cache-control"), Some("private, max-age=300"));
        assert_eq!(answer.header("cdn-cache-control"), Some("no-store"));
        assert_eq!(answer.header("surrogate-control"), Some("no-store"));
    }
    let same_for_everybody = whole.get("/_hx/a.js", &headers).await;
    assert_eq!(
        same_for_everybody.header("cache-control"),
        Some("public, max-age=300")
    );
    assert!(same_for_everybody.header("cdn-cache-control").is_none());
}

#[tokio::test(start_paused = true)]
async fn only_the_collectors_paths_exist_and_none_while_it_is_off() {
    let mut whole = Whole::start(Wanted::default()).await;
    for path in ["/_hx/", "/_hx/other", "/_hx/s.js/more", "/_hx/f.js"] {
        let answer = whole.get(path, &[SITE, (VISITOR, JAPAN)]).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
    }
    whole.router = closed_router();
    for path in ["/_hx/s.js", "/_hx/e", "/_hx/", "/v1/batch"] {
        let answer = whole.get(path, &[SITE, (VISITOR, JAPAN)]).await;
        assert_eq!(answer.status, StatusCode::NOT_FOUND, "{path}");
    }
    let post = Request::post("/_hx/e").body(Body::from("{}")).unwrap();
    assert_eq!(whole.send(post).await.status, StatusCode::NOT_FOUND);
}
