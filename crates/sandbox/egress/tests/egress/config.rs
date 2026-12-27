//! Configuration: the 5 s directory ceiling is enforced at load, secrets never print.

use wrapt_config::Loader;
use wrapt_egress::{EgressConfig, Settings};

use crate::common::*;

fn write_default(dir: &std::path::Path) {
    let defaults = include_str!("../../config/default.toml");
    std::fs::write(dir.join("default.toml"), defaults).unwrap();
}

fn vars(extra: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut v = vec![
        (
            "WRAPT__EGRESS__CORE_URL".to_owned(),
            "http://core.example:8081".to_owned(),
        ),
        (
            "WRAPT__EGRESS__SERVICE_TOKEN".to_owned(),
            SERVICE_TOKEN.to_owned(),
        ),
        ("WRAPT__EGRESS__DOMAIN".to_owned(), DOMAIN.to_owned()),
    ];
    v.extend(
        extra
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned())),
    );
    v
}

fn load(extra: &[(&str, &str)]) -> Result<EgressConfig, wrapt_config::ConfigError> {
    let dir = tempdir();
    write_default(&dir);
    EgressConfig::load(&Loader::new().dir(&dir).environment(vars(extra)))
}

fn tempdir() -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!("wrapt-egress-config-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn the_shipped_defaults_load_with_the_three_required_values() {
    let config = load(&[]).unwrap();
    assert_eq!(config.egress.proxy_listen.port(), 3128);
    assert_eq!(config.egress.directory_poll_ms, 2000);
    assert_eq!(config.egress.records_queue_capacity, 10_000);
    assert!(config.egress.routes.is_empty());
}

#[test]
fn a_directory_poll_above_five_seconds_fails_at_load() {
    assert!(load(&[("WRAPT__EGRESS__DIRECTORY_POLL_MS", "5000")]).is_ok());
    let err = load(&[("WRAPT__EGRESS__DIRECTORY_POLL_MS", "5001")]).unwrap_err();
    assert!(err.to_string().contains("directory_poll_ms"), "{err}");
}

#[test]
fn missing_required_values_and_bad_urls_fail_at_load() {
    let dir = tempdir();
    write_default(&dir);
    let loader = Loader::new()
        .dir(&dir)
        .environment([("WRAPT__EGRESS__DOMAIN", DOMAIN)]);
    assert!(EgressConfig::load(&loader).is_err());
    assert!(load(&[("WRAPT__EGRESS__CORE_URL", "ftp://core.example")]).is_err());
    assert!(load(&[("WRAPT__EGRESS__DOMAIN", "Not A Domain")]).is_err());
}

#[test]
fn the_service_token_never_prints() {
    let config = load(&[]).unwrap();
    assert!(!format!("{config:?}").contains(SERVICE_TOKEN));
    let effective = wrapt_config::effective_config(&config).to_string();
    assert!(!effective.contains(SERVICE_TOKEN));
}

#[tokio::test(flavor = "multi_thread")]
async fn programmatic_settings_cannot_exceed_the_ceiling_either() {
    let mut settings = Settings::new("http://core.example:8081", SERVICE_TOKEN, DOMAIN);
    settings.proxy_listen = "127.0.0.1:0".parse().unwrap();
    settings.inject_listen = "127.0.0.1:0".parse().unwrap();
    settings.directory_poll_ms = 6000;
    let err = wrapt_egress::start(settings, wrapt_egress::Deps::production())
        .await
        .err()
        .unwrap();
    assert!(err.contains("directory_poll_ms"), "{err}");
}

#[test]
fn a_session_poll_above_thirty_seconds_fails_at_load_and_at_start() {
    assert!(load(&[("WRAPT__EGRESS__SESSION_POLL_MS", "30000")]).is_ok());
    let err = load(&[("WRAPT__EGRESS__SESSION_POLL_MS", "30001")]).unwrap_err();
    assert!(err.to_string().contains("session_poll_ms"), "{err}");

    let mut settings = Settings::new("http://core.example:8081", SERVICE_TOKEN, DOMAIN);
    settings.session_poll_ms = 30_000;
    assert!(settings.check().is_ok());
    settings.session_poll_ms = 30_001;
    assert!(settings.check().unwrap_err().contains("session_poll_ms"));
}

/// OS7d T6: the route table is `[egress.routes.<name>]`, each served at `<name>.<domain>`.
#[test]
fn the_route_table_is_the_routes_section() {
    let mut settings = Settings::new("http://core.example:8081", SERVICE_TOKEN, DOMAIN);
    assert!(settings.route_table().is_empty());
    for (name, credential) in [("acme", None), ("beta", Some("beta.crm".to_owned()))] {
        settings.routes.insert(
            name.to_owned(),
            wrapt_egress::RouteSettings {
                base_url: format!("https://api.{name}.example"),
                credential,
            },
        );
    }
    let table = settings.route_table();
    assert_eq!(table.len(), 2);
    assert_eq!(table[0].host, format!("acme.{DOMAIN}"));
    assert_eq!(table[0].base_url, "https://api.acme.example");
    assert_eq!(
        table[0].credential, "acme",
        "the credential defaults to the route name"
    );
    assert_eq!(table[1].host, format!("beta.{DOMAIN}"));
    assert_eq!(table[1].credential, "beta.crm");
}

#[test]
fn routes_load_from_the_config_file_and_bad_names_or_urls_fail() {
    let dir = tempdir();
    write_default(&dir);
    let defaults = std::fs::read_to_string(dir.join("default.toml")).unwrap();
    let with = |extra: &str| {
        std::fs::write(dir.join("default.toml"), format!("{defaults}\n{extra}")).unwrap();
    };
    with(
        "[egress.routes.acme]\nbase_url = \"https://api.acme.example\"\ncredential = \"acme.crm\"\n",
    );
    let loader = |dir: &std::path::Path| Loader::new().dir(dir).environment(vars(&[]));
    let config = EgressConfig::load(&loader(&dir)).unwrap();
    assert_eq!(
        config.egress.routes["acme"].credential.as_deref(),
        Some("acme.crm")
    );
    for bad in [
        "[egress.routes.mcp]\nbase_url = \"https://x.example\"\n",
        "[egress.routes.Bad_Name]\nbase_url = \"https://x.example\"\n",
        "[egress.routes.acme]\nbase_url = \"ftp://x.example\"\n",
        "[egress.routes.acme]\nbase_url = \"https://x.example\"\ncredential = \"has space\"\n",
    ] {
        with(bad);
        assert!(EgressConfig::load(&loader(&dir)).is_err(), "accepted {bad}");
    }
}
