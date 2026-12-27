//! The edge skeleton: the health routes and the configuration files.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;
use wrapt_collect::{EdgeConfig, Readiness, router};
use wrapt_config::Loader;

fn config_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../config/collect")
}

async fn status(app: axum::Router, path: &str) -> StatusCode {
    app.oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap()
        .status()
}

#[tokio::test]
async fn healthz_answers_200() {
    let app = router(Readiness::new());
    assert_eq!(status(app, "/healthz").await, StatusCode::OK);
}

#[tokio::test]
async fn readyz_is_503_until_a_snapshot_is_loaded() {
    let readiness = Readiness::new();
    let app = router(readiness.clone());
    assert_eq!(
        status(app.clone(), "/readyz").await,
        StatusCode::SERVICE_UNAVAILABLE
    );
    readiness.set_ready();
    assert_eq!(status(app, "/readyz").await, StatusCode::OK);
}

#[test]
fn the_config_files_load() {
    let loader = Loader::new()
        .dir(config_dir())
        .env_name("development")
        .environment(Vec::<(String, String)>::new());
    let config = EdgeConfig::load(&loader).unwrap();
    assert_eq!(config.collect.listen, "127.0.0.1:8090");
    assert_eq!(config.collect.listen_addr().unwrap().port(), 8090);
    assert_eq!(config.telemetry.service_name, "wrapt-collect");
}

#[test]
fn default_toml_alone_loads_for_other_environments() {
    let loader = Loader::new()
        .dir(config_dir())
        .env_name("production")
        .environment(Vec::<(String, String)>::new());
    assert!(EdgeConfig::load(&loader).is_ok());
}

#[test]
fn unknown_top_level_sections_are_tolerated() {
    // Compose hands the edge the app's variables too.
    let loader = Loader::new().dir(config_dir()).environment([
        ("WRAPT__DB__URL", "postgres://u:p@db.example/app"),
        ("WRAPT__COLLECT__LISTEN", "127.0.0.1:9999"),
    ]);
    let config = EdgeConfig::load(&loader).unwrap();
    assert_eq!(config.collect.listen_addr().unwrap().port(), 9999);
}

#[test]
fn unknown_fields_in_the_collect_section_are_refused() {
    let loader = Loader::new()
        .dir(config_dir())
        .environment([("WRAPT__COLLECT__LISTEEN", "127.0.0.1:9999")]);
    assert!(EdgeConfig::load(&loader).is_err());
}

#[test]
fn a_bad_listen_address_fails_validation() {
    let loader = Loader::new()
        .dir(config_dir())
        .environment([("WRAPT__COLLECT__LISTEN", "not-an-address")]);
    assert!(EdgeConfig::load(&loader).is_err());
}

#[test]
fn the_enrichment_settings_have_safe_defaults_and_load_from_the_environment() {
    let defaults = EdgeConfig::load(
        &Loader::new()
            .dir(config_dir())
            .env_name("production")
            .environment(Vec::<(String, String)>::new()),
    )
    .unwrap();
    assert_eq!(defaults.collect.trusted_proxy_hops, 0);
    assert!(!defaults.collect.trust_country_header);
    assert_eq!(defaults.collect.country_header, "CloudFront-Viewer-Country");
    assert_eq!(
        defaults.collect.region_header,
        "CloudFront-Viewer-Country-Region"
    );
    assert!(defaults.collect.geo.city_db.is_none() && defaults.collect.geo.asn_db.is_none());
    assert!(defaults.collect.bots.crawler_ranges.is_none());

    let loader = Loader::new().dir(config_dir()).environment([
        ("WRAPT__COLLECT__TRUSTED_PROXY_HOPS", "2"),
        ("WRAPT__COLLECT__TRUST_COUNTRY_HEADER", "true"),
        ("WRAPT__COLLECT__GEO__CITY_DB", "/data/city.mmdb"),
        ("WRAPT__COLLECT__GEO__ASN_DB", "/data/asn.mmdb"),
        ("WRAPT__COLLECT__BOTS__CRAWLER_RANGES", "/data/ranges.txt"),
    ]);
    let config = EdgeConfig::load(&loader).unwrap();
    assert_eq!(config.collect.trusted_proxy_hops, 2);
    assert!(config.collect.trust_country_header);
    assert_eq!(
        config.collect.geo.city_db.unwrap().to_str(),
        Some("/data/city.mmdb")
    );
    assert_eq!(
        config.collect.geo.asn_db.unwrap().to_str(),
        Some("/data/asn.mmdb")
    );
    assert_eq!(
        config.collect.bots.crawler_ranges.unwrap().to_str(),
        Some("/data/ranges.txt")
    );
}
