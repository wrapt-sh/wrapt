//! The development configuration and the `.env` mapping (plan DT3 D19, A17). Every test passes its
//! own inputs through the loader's environment hook; none reads the real `.env` or the process
//! environment.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::PathBuf;

use wrapt_collect::EdgeConfig;
use wrapt_collect::env::environment_from;
use wrapt_config::Loader;

fn config_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../config/collect")
}

fn pairs(items: &[(&str, &str)]) -> Vec<(String, String)> {
    items
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

/// A directory with no `.env` above it that the test controls.
fn empty_dir() -> tempdir::Dir {
    tempdir::Dir::new()
}

mod tempdir {
    use std::path::{Path, PathBuf};

    pub struct Dir(PathBuf);
    impl Dir {
        pub fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("hx-collect-env-{}", uuid::Uuid::now_v7()));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        pub fn path(&self) -> &Path {
            &self.0
        }
    }
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

fn load(env: Vec<(String, String)>, dir: &std::path::Path) -> EdgeConfig {
    let map = environment_from(env, dir).unwrap();
    EdgeConfig::load(&Loader::new().dir(config_dir()).environment(map)).unwrap()
}

#[test]
fn the_development_file_covers_every_key() {
    let dir = empty_dir();
    let config = load(Vec::new(), dir.path());
    let c = &config.collect;
    assert_eq!(c.listen, "127.0.0.1:8090");
    assert_eq!(c.pod_name, "collect");
    assert_eq!(c.trusted_proxy_hops, 0);
    assert!(!c.trust_country_header);
    assert_eq!(
        c.geo.city_db.as_deref().and_then(|p| p.to_str()),
        Some("dev/geo/dbip-city-lite.mmdb")
    );
    assert_eq!(
        c.geo.asn_db.as_deref().and_then(|p| p.to_str()),
        Some("dev/geo/ipinfo-lite-asn.mmdb")
    );
    assert_eq!(
        c.snapshot.url,
        "http://127.0.0.1:8081/api/internal/analytics/collect/snapshot"
    );
    assert_eq!(c.snapshot.refresh_secs, 30);
    assert_eq!(c.batch.max_rows, 5000);
    assert_eq!(c.clickhouse.url, "http://127.0.0.1:8123");
    assert_eq!(c.archive.endpoint, "http://127.0.0.1:3900");
    assert_eq!(c.archive.region, "garage");
    assert!(c.archive.force_path_style);
    assert_eq!(c.archive.events_bucket, "harness-dev-analytics-raw");
    assert_eq!(c.archive.pii_bucket, "harness-dev-analytics-pii");
    assert_eq!(c.policy.key_id, "policy-dev-1");
    assert_eq!(c.scripts.dir.to_str(), Some("sdks/analytics-web/dist"));
    assert_eq!(c.scripts.flags_dir.to_str(), Some("sdks/flags-web/dist"));
    // No secret sits in a file.
    assert!(c.snapshot.token.expose().is_empty());
    assert!(c.clickhouse.password.expose().is_empty());
    assert!(c.archive.access_key_id.expose().is_empty());
    assert!(c.policy.signing_key.expose().is_empty());
}

#[test]
fn the_env_variables_land_in_the_right_fields() {
    let dir = empty_dir();
    let config = load(
        pairs(&[
            ("WORKPLACE_CH_PASSWORD", "ch-secret-example"),
            ("WORKPLACE_CH_PORT", "18123"),
            ("WORKPLACE_CH_USER", "edge_example"),
            ("WORKPLACE_S3_ACCESS_KEY", "GK0example"),
            ("WORKPLACE_S3_SECRET_KEY", "s3-secret-example"),
            ("WORKPLACE_S3_PORT", "13900"),
            ("WORKPLACE_COLLECT_TOKEN", "hrn_sat_example"),
            ("WORKPLACE_COLLECT_POLICY_KEY", "c2VlZC1leGFtcGxl"),
            ("WORKPLACE__ANALYTICS__EMAIL_PEPPER", "pepper-example"),
        ]),
        dir.path(),
    );
    let c = &config.collect;
    assert_eq!(c.clickhouse.url, "http://127.0.0.1:18123");
    assert_eq!(c.clickhouse.user, "edge_example");
    assert_eq!(c.clickhouse.password.expose(), "ch-secret-example");
    assert_eq!(c.archive.endpoint, "http://127.0.0.1:13900");
    assert_eq!(c.archive.access_key_id.expose(), "GK0example");
    assert_eq!(c.archive.secret_access_key.expose(), "s3-secret-example");
    assert_eq!(c.snapshot.token.expose(), "hrn_sat_example");
    assert_eq!(c.policy.signing_key.expose(), "c2VlZC1leGFtcGxl");
    assert_eq!(c.pii_pepper.expose(), "pepper-example");
}

#[test]
fn an_explicit_setting_wins_and_production_derives_nothing() {
    let dir = empty_dir();
    let config = load(
        pairs(&[
            ("WORKPLACE_CH_PASSWORD", "ch-secret-example"),
            (
                "WORKPLACE__COLLECT__CLICKHOUSE__URL",
                "http://ch.example:8123",
            ),
        ]),
        dir.path(),
    );
    assert_eq!(config.collect.clickhouse.url, "http://ch.example:8123");

    let map = environment_from(
        pairs(&[
            ("WORKPLACE_ENV", "production"),
            ("WORKPLACE_COLLECT_TOKEN", "hrn_sat_example"),
        ]),
        dir.path(),
    )
    .unwrap();
    assert!(!map.contains_key("WRAPT__COLLECT__SNAPSHOT__TOKEN"));
}

#[test]
fn the_first_dotenv_is_read_in_development_without_overriding_the_process() {
    let dir = empty_dir();
    std::fs::write(
        dir.path().join(".env"),
        "WORKPLACE_COLLECT_TOKEN=hrn_sat_from_file\nWORKPLACE_S3_ACCESS_KEY=GK0file\nWORKPLACE_S3_SECRET_KEY=file-secret\n",
    )
    .unwrap();
    let config = load(
        pairs(&[("WORKPLACE_S3_ACCESS_KEY", "GK0process")]),
        dir.path(),
    );
    assert_eq!(config.collect.snapshot.token.expose(), "hrn_sat_from_file");
    assert_eq!(config.collect.archive.access_key_id.expose(), "GK0process");
    assert_eq!(
        config.collect.archive.secret_access_key.expose(),
        "file-secret"
    );
}

#[test]
fn old_harness_names_are_derived_like_the_new_ones() {
    let dir = empty_dir();
    let map = environment_from(
        pairs(&[
            ("HARNESS_CH_PASSWORD", "chpw"),
            ("HARNESS_COLLECT_TOKEN", "tok"),
            ("WORKPLACE_CH_PORT", "9000"),
        ]),
        dir.path(),
    )
    .unwrap();
    assert_eq!(map["WRAPT__COLLECT__CLICKHOUSE__PASSWORD"], "chpw");
    assert_eq!(
        map["WRAPT__COLLECT__CLICKHOUSE__URL"],
        "http://127.0.0.1:9000"
    );
    assert_eq!(map["WRAPT__COLLECT__SNAPSHOT__TOKEN"], "tok");
}

#[test]
fn wrapt_names_are_derived_and_beat_older_generations() {
    let dir = empty_dir();
    let config = load(
        pairs(&[
            ("WRAPT_CH_PASSWORD", "ch-wrapt"),
            ("WORKPLACE_CH_PASSWORD", "ch-wrapt"),
            ("HARNESS_CH_PORT", "7000"),
            ("WRAPT_S3_ACCESS_KEY", "GK0example"),
            ("WRAPT_S3_SECRET_KEY", "s3-secret-example"),
            ("WRAPT_COLLECT_TOKEN", "tok-wrapt"),
            ("WORKPLACE_COLLECT_TOKEN", "tok-wrapt"),
            ("WRAPT_COLLECT_POLICY_KEY", "c2VlZC1leGFtcGxl"),
            ("WRAPT__ANALYTICS__EMAIL_PEPPER", "pepper-example"),
        ]),
        dir.path(),
    );
    let c = &config.collect;
    assert_eq!(c.clickhouse.password.expose(), "ch-wrapt");
    assert_eq!(c.clickhouse.url, "http://127.0.0.1:7000");
    assert_eq!(c.archive.access_key_id.expose(), "GK0example");
    assert_eq!(c.snapshot.token.expose(), "tok-wrapt");
    assert_eq!(c.pii_pepper.expose(), "pepper-example");
}

#[test]
fn a_wrapt_dotenv_is_read_in_development() {
    let dir = empty_dir();
    std::fs::write(dir.path().join(".env"), "WRAPT_CH_PASSWORD=from-file\n").unwrap();
    let map = environment_from(Vec::new(), dir.path()).unwrap();
    assert_eq!(map["WRAPT__COLLECT__CLICKHOUSE__PASSWORD"], "from-file");
}

#[test]
fn derived_keys_are_wrapt_keys_whatever_generation_the_inputs_use() {
    for prefix in ["WRAPT", "WORKPLACE", "HARNESS"] {
        let dir = empty_dir();
        let map = environment_from(
            pairs(&[
                (&format!("{prefix}_CH_PASSWORD"), "ch-example"),
                (&format!("{prefix}_S3_ACCESS_KEY"), "GK0example"),
                (&format!("{prefix}_S3_SECRET_KEY"), "s3-example"),
                (&format!("{prefix}_COLLECT_TOKEN"), "tok-example"),
                (&format!("{prefix}_COLLECT_POLICY_KEY"), "key-example"),
                (
                    &format!("{prefix}__ANALYTICS__EMAIL_PEPPER"),
                    "pepper-example",
                ),
            ]),
            dir.path(),
        )
        .unwrap();
        for (key, value) in [
            ("WRAPT__COLLECT__CLICKHOUSE__PASSWORD", "ch-example"),
            ("WRAPT__COLLECT__ARCHIVE__ACCESS_KEY_ID", "GK0example"),
            ("WRAPT__COLLECT__SNAPSHOT__TOKEN", "tok-example"),
            ("WRAPT__COLLECT__POLICY__SIGNING_KEY", "key-example"),
            ("WRAPT__COLLECT__PII_PEPPER", "pepper-example"),
        ] {
            assert_eq!(map[key], value, "{prefix} {key}");
        }
        // A derived name is never an older-generation one with no Wrapt spelling.
        assert!(
            !map.contains_key("WORKPLACE__COLLECT__PII_PEPPER")
                || map.contains_key("WRAPT__COLLECT__PII_PEPPER")
        );
    }
}
