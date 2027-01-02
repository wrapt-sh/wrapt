//! The `selfhost` runtime profile (OS3b, ADR-0116): configuration rules, DB-free.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use wrapt_app::config::AppConfig;
use wrapt_config::{ConfigError, Loader};

/// 32 fictional bytes as base64 (`0..32`).
const PEPPER: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";
const MIGRATOR: &str = "postgres://m:pw-4@db.example/wrapt";

fn repo_config() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config")
}

fn env(name: &str, extra: &[(&str, &str)]) -> HashMap<String, String> {
    let mut pairs = vec![
        ("WRAPT_ENV", name),
        ("WRAPT__DB__URL", "postgres://u:pw-3@db.example/wrapt"),
        ("WRAPT__MIGRATOR__URL", MIGRATOR),
        ("WRAPT__PRIVACY__PEPPER", PEPPER),
        ("WRAPT__IDENTITY__PUBLIC_ORIGIN", "http://localhost:8080"),
        ("WRAPT__HTTP__APP_ORIGIN", "http://localhost:8080"),
    ];
    pairs.extend_from_slice(extra);
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

fn load(map: HashMap<String, String>) -> Result<AppConfig, ConfigError> {
    AppConfig::load(&Loader::new().dir(repo_config()).environment(map))
}

fn fields(err: ConfigError) -> Vec<String> {
    match err {
        ConfigError::Validation { fields } => fields,
        other => panic!("expected a validation error, got {other}"),
    }
}

#[test]
fn the_selfhost_file_loads_and_turns_auto_migrate_on() {
    let config = load(env("selfhost", &[])).unwrap();
    assert!(config.is_selfhost());
    assert!(!config.is_development());
    assert_eq!(config.env_name(), "selfhost");
    assert!(config.server.auto_migrate);
    assert_eq!(config.telemetry.environment, "selfhost");
    // Production-safe otherwise.
    assert!(!config.identity.password.enabled);
    assert!(config.web.dir.is_none());
}

/// An installation has the terminal of threads without a setting; elsewhere a gateway is set up.
#[test]
fn only_selfhost_runs_the_console_gateway_itself() {
    let managed = |extra: &[(&str, &str)]| load(env("selfhost", extra)).unwrap().console.managed;
    assert!(managed(&[]));
    assert!(!managed(&[("WRAPT__CONSOLE__MANAGED", "false")]));
    let origins = [
        ("WRAPT__IDENTITY__PUBLIC_ORIGIN", "https://wrapt.example"),
        ("WRAPT__HTTP__APP_ORIGIN", "https://wrapt.example"),
    ];
    for name in ["production", "staging"] {
        assert!(
            !load(env(name, &origins)).unwrap().console.managed,
            "{name}"
        );
    }
}

#[test]
fn selfhost_requires_a_migrator_url_and_the_privacy_pepper() {
    let mut map = env("selfhost", &[]);
    map.remove("WRAPT__MIGRATOR__URL");
    let f = fields(load(map).unwrap_err());
    assert!(f.iter().any(|f| f.starts_with("migrator.url")), "{f:?}");

    let mut map = env("selfhost", &[]);
    map.remove("WRAPT__PRIVACY__PEPPER");
    let f = fields(load(map).unwrap_err());
    assert!(f.iter().any(|f| f.starts_with("privacy.pepper")), "{f:?}");
}

#[test]
fn auto_migrate_is_refused_outside_selfhost() {
    for name in ["production", "staging", "development"] {
        let map = env(name, &[("WRAPT__SERVER__AUTO_MIGRATE", "true")]);
        let f = fields(load(map).unwrap_err());
        assert!(
            f.iter().any(|f| f.starts_with("server.auto_migrate")),
            "{name}: {f:?}"
        );
    }
    // Off is the default everywhere else.
    let config = load(env(
        "production",
        &[
            ("WRAPT__IDENTITY__PUBLIC_ORIGIN", "https://wrapt.example"),
            ("WRAPT__HTTP__APP_ORIGIN", "https://wrapt.example"),
        ],
    ))
    .unwrap();
    assert!(!config.server.auto_migrate);
    assert!(!config.is_selfhost());
}

#[test]
fn auto_migrate_can_be_switched_off_in_selfhost() {
    let config = load(env("selfhost", &[("WRAPT__SERVER__AUTO_MIGRATE", "false")])).unwrap();
    assert!(!config.server.auto_migrate);
}

#[test]
fn web_dir_empty_means_unset_and_a_value_is_kept() {
    let config = load(env("selfhost", &[("WRAPT__WEB__DIR", "")])).unwrap();
    assert!(config.web.dir.is_none());
    let config = load(env("selfhost", &[("WRAPT__WEB__DIR", "/srv/web")])).unwrap();
    assert_eq!(config.web.dir.as_deref(), Some(Path::new("/srv/web")));
}

#[test]
fn release_min_desktop_version_defaults_to_zero() {
    let config = load(env("selfhost", &[])).unwrap();
    assert_eq!(config.release.min_desktop_version, "0");
    let config = load(env(
        "selfhost",
        &[("WRAPT__RELEASE__MIN_DESKTOP_VERSION", "1.2.0")],
    ))
    .unwrap();
    assert_eq!(config.release.min_desktop_version, "1.2.0");
}

#[test]
fn csp_extra_is_a_table_of_directives() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(
        repo_config().join("default.toml"),
        dir.path().join("default.toml"),
    )
    .unwrap();
    std::fs::write(
        dir.path().join("selfhost.toml"),
        "[web.csp_extra]\nconnect-src = [\"https://files.example\"]\n",
    )
    .unwrap();
    let config = AppConfig::load(
        &Loader::new()
            .dir(dir.path())
            .environment(env("selfhost", &[])),
    )
    .unwrap();
    assert_eq!(
        config.web.csp_extra.get("connect-src").unwrap(),
        &vec!["https://files.example".to_owned()]
    );
}
