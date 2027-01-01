//! `AppConfig` loading (plan A2): layering, overrides, unknown keys, the environment rules and
//! the repository's own `config/` directory.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use wrapt_app::config::{AppConfig, DataMode};
use wrapt_config::{ConfigError, Loader};

/// 32 fictional bytes as base64 (`0..32`).
const PRIVACY_PEPPER: &str = "AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=";

const DEFAULT: &str = r#"
[server]
listen = "127.0.0.1:8080"

[db]
url = "postgres://wrapt_app:pw-1@db.example:5432/harness"

[http]
app_origin = "https://wrapt.example"

[identity]
public_origin = "https://wrapt.example"
"#;

fn repo_config() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../config")
}

fn dir_with(default: &str, development: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("default.toml"), default).unwrap();
    if let Some(text) = development {
        fs::write(dir.path().join("development.toml"), text).unwrap();
    }
    dir
}

fn env(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn load(dir: &Path, pairs: &[(&str, &str)]) -> Result<AppConfig, ConfigError> {
    AppConfig::load(&Loader::new().dir(dir).environment(env(pairs)))
}

#[test]
fn the_development_file_is_layered_over_the_default_file() {
    let dir = dir_with(
        DEFAULT,
        Some("[server]\nlisten = \"127.0.0.1:9090\"\n[environment]\ndata_mode = \"sample\"\n"),
    );
    let config = load(dir.path(), &[]).unwrap();
    assert_eq!(config.server.listen.port(), 9090);
    assert_eq!(config.environment.data_mode, DataMode::Sample);
    assert_eq!(config.env_name(), "development");
    // The default file's values stay where the development file is silent.
    assert_eq!(
        config.identity.public_origin.as_str(),
        "https://wrapt.example/"
    );
}

#[test]
fn an_environment_variable_overrides_the_files() {
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[("WRAPT__SERVER__LISTEN", "127.0.0.1:9191")]).unwrap();
    assert_eq!(config.server.listen.to_string(), "127.0.0.1:9191");
}

#[test]
fn defaults_apply_to_the_sections_a_file_leaves_out() {
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert_eq!(config.release.version, "dev");
    assert_eq!(config.release.min_client_version, "0");
    assert_eq!(config.release.generation, None);
    assert_eq!(config.environment.data_mode, DataMode::Real);
    assert!(config.worker.queues.is_empty());
    assert!(config.migrator.url.is_none());
    assert!(!config.mail.is_enabled());
    assert!(config.identity.tickets.signing_key.is_none());
    assert!(config.identity.tickets.previous_keys.is_empty());
    assert!(config.console.gateway_accounts.is_empty());
    assert!(config.sandbox.egress_accounts.is_empty());
}

#[test]
fn unknown_keys_fail_at_the_top_and_in_every_section() {
    for extra in [
        "surprise = 1\n",
        "[server]\nlistn = \"127.0.0.1:1\"\n",
        "[worker]\nqueue = [\"default\"]\n",
        "[release]\nversoin = \"1\"\n",
        "[environment]\nmode = \"real\"\n",
        "[migrator]\nuri = \"x\"\n",
        "[telemetry]\nlevel = \"info\"\n",
        "[http]\nbody_limit = 1\n",
        "[sandbox]\ntoken = \"x\"\n",
        "[console]\ngateway_account = []\n",
        "[runners]\nhsot = {}\n",
        "[runners.host]\nenable = true\n",
        "[runners.managed]\nrot = \"x\"\n",
        "[runners.managd]\nroot = \"x\"\n",
        "[identity.tickets]\nsigning_ky = \"x\"\n",
    ] {
        // A table header after top-level keys would change the meaning, so put the extra first
        // when it is a bare key.
        let text = if extra.starts_with('[') {
            format!("{DEFAULT}\n{extra}")
        } else {
            format!("{extra}{DEFAULT}")
        };
        let dir = dir_with(&text, None);
        let err = load(dir.path(), &[]).unwrap_err();
        assert!(matches!(err, ConfigError::Parse(_)), "{extra}: {err}");
    }
}

/// Lists cannot be written as environment variables, so a development `.env` lists the gateway's
/// service accounts as comma-separated ids (AG4 G11).
#[test]
fn gateway_accounts_load_from_a_comma_separated_environment_variable() {
    let (first, second) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let dir = dir_with(DEFAULT, None);
    let ids = format!("{first}, {second}");
    let config = load(
        dir.path(),
        &[("WRAPT__CONSOLE__GATEWAY_ACCOUNTS", ids.as_str())],
    )
    .unwrap();
    assert_eq!(config.console.gateway_accounts, [first, second]);
    let err = load(
        dir.path(),
        &[("WRAPT__CONSOLE__GATEWAY_ACCOUNTS", "not-a-uuid")],
    )
    .unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)), "{err}");
}

/// The egress tier's accounts are ids, a TOML list or comma-separated in the environment; an
/// invalid id fails the load (plan runner-egress-scope D2).
#[test]
fn sandbox_egress_accounts_load_from_toml_and_from_a_comma_separated_environment_variable() {
    let (first, second) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let text = format!("{DEFAULT}\n[sandbox]\negress_accounts = [\"{first}\"]\n");
    let dir = dir_with(&text, None);
    let config = load(dir.path(), &[]).unwrap();
    assert_eq!(config.sandbox.egress_accounts, [first]);

    let dir = dir_with(DEFAULT, None);
    let ids = format!("{first}, {second}");
    let config = load(
        dir.path(),
        &[("WRAPT__SANDBOX__EGRESS_ACCOUNTS", ids.as_str())],
    )
    .unwrap();
    assert_eq!(config.sandbox.egress_accounts, [first, second]);
    let err = load(
        dir.path(),
        &[("WRAPT__SANDBOX__EGRESS_ACCOUNTS", "not-a-uuid")],
    )
    .unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)), "{err}");
    let bad = format!("{DEFAULT}\n[sandbox]\negress_accounts = [\"nope\"]\n");
    let dir = dir_with(&bad, None);
    assert!(matches!(
        load(dir.path(), &[]).unwrap_err(),
        ConfigError::Parse(_)
    ));
}

#[test]
fn tickets_load_the_signing_key_from_the_environment_and_gateway_account_ids_from_toml() {
    let account = uuid::Uuid::now_v7();
    let text = format!(
        "{DEFAULT}\n[console]\ngateway_accounts = [\"{account}\"]\n[identity.tickets]\nprevious_keys = [\"fictional-public-key\"]\n"
    );
    let dir = dir_with(&text, None);
    let config = load(
        dir.path(),
        &[(
            "WRAPT__IDENTITY__TICKETS__SIGNING_KEY",
            "fictional-private-key",
        )],
    )
    .unwrap();
    assert_eq!(config.console.gateway_accounts, [account]);
    assert_eq!(
        config
            .identity
            .tickets
            .signing_key
            .as_ref()
            .unwrap()
            .expose(),
        "fictional-private-key"
    );
    assert_eq!(
        config.identity.tickets.previous_keys,
        ["fictional-public-key"]
    );
    let debug = format!("{config:?}");
    assert!(!debug.contains("fictional-private-key"));
    assert!(!debug.contains("fictional-public-key"));
    assert!(
        !serde_json::to_string(&config)
            .unwrap()
            .contains("fictional-private-key")
    );
}

#[test]
fn a_missing_migrator_url_is_refused_outside_development() {
    let dir = dir_with(DEFAULT, None);
    let err = load(dir.path(), &[("WRAPT_ENV", "staging")]).unwrap_err();
    match err {
        ConfigError::Validation { fields } => {
            assert!(fields.iter().any(|f| f.contains("migrator")), "{fields:?}");
        }
        other => panic!("expected a validation error, got {other}"),
    }
    // With the credentials given it loads.
    let config = load(
        dir.path(),
        &[
            ("WRAPT_ENV", "staging"),
            ("WRAPT__PRIVACY__PEPPER", PRIVACY_PEPPER),
            (
                "WRAPT__MIGRATOR__URL",
                "postgres://m:pw-2@db.example/harness",
            ),
        ],
    )
    .unwrap();
    assert!(config.migrator.url.is_some());
    assert_eq!(config.env_name(), "staging");
}

#[test]
fn the_migrator_credentials_fall_back_to_db_in_development_only() {
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert!(config.migrator.url.is_none());
    assert_eq!(
        config.migrator_url().expose(),
        config.db.url.expose(),
        "development uses the [db] credentials"
    );
}

#[test]
fn a_secret_never_shows_in_debug_or_the_effective_configuration() {
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert!(!format!("{config:?}").contains("pw-1"));
    assert!(
        !wrapt_config::effective_config(&config)
            .to_string()
            .contains("pw-1")
    );
}

#[test]
fn the_repositorys_config_loads_for_development() {
    let config = load(
        &repo_config(),
        &[("WRAPT__DB__URL", "postgres://u:pw-3@127.0.0.1:5432/harness")],
    )
    .unwrap();
    assert_eq!(config.env_name(), "development");
    assert_eq!(config.server.listen.to_string(), "127.0.0.1:8080");
    assert_eq!(
        config.identity.public_origin.as_str(),
        "http://localhost:5173/"
    );
    assert!(config.identity.password.enabled);
    assert_eq!(config.identity.workspace_domains, ["wrapt.example"]);
    assert_eq!(config.identity.bootstrap_admins, ["maya@wrapt.example"]);
    assert_eq!(config.environment.data_mode, DataMode::Sample);
    assert_eq!(config.http.app_origin, "http://localhost:5173");
    assert!(config.mail.is_enabled());
    let smtp = config.mail.smtp.as_ref().unwrap();
    assert_eq!(smtp.tls, wrapt_mail::TlsMode::None);
    assert_eq!(smtp.host, "127.0.0.1");
    assert_eq!(smtp.port, 1025);
    let from = config.mail.from_mailbox().unwrap().unwrap();
    assert_eq!(from.address(), "wrapt@wrapt.example");
    assert_eq!(from.name(), Some("Wrapt"));
}

#[test]
fn the_repositorys_config_refuses_production_without_its_required_values() {
    let err = load(&repo_config(), &[("WRAPT_ENV", "production")]).unwrap_err();
    assert!(
        matches!(err, ConfigError::Parse(_) | ConfigError::Validation { .. }),
        "{err}"
    );
    // Only the database is given: the public origin is still missing.
    let err = load(
        &repo_config(),
        &[
            ("WRAPT_ENV", "production"),
            ("WRAPT__PRIVACY__PEPPER", PRIVACY_PEPPER),
            ("WRAPT__DB__URL", "postgres://u:pw-3@db.example/harness"),
        ],
    )
    .unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)), "{err}");
}

#[test]
fn the_repositorys_default_file_is_production_safe() {
    let config = load(
        &repo_config(),
        &[
            ("WRAPT_ENV", "production"),
            ("WRAPT__PRIVACY__PEPPER", PRIVACY_PEPPER),
            ("WRAPT__DB__URL", "postgres://u:pw-3@db.example/harness"),
            (
                "WRAPT__MIGRATOR__URL",
                "postgres://m:pw-4@db.example/harness",
            ),
            ("WRAPT__IDENTITY__PUBLIC_ORIGIN", "https://wrapt.example"),
            ("WRAPT__HTTP__APP_ORIGIN", "https://wrapt.example"),
        ],
    )
    .unwrap();
    assert!(!config.identity.password.enabled);
    assert!(!config.mail.is_enabled());
    assert_eq!(config.environment.data_mode, DataMode::Real);
    assert_eq!(
        config.telemetry.log_format,
        wrapt_telemetry::LogFormat::Json
    );
}

#[test]
fn the_http_section_is_required_and_defaults_apply_inside_it() {
    let without_http = DEFAULT.replace("[http]\napp_origin = \"https://wrapt.example\"\n", "");
    assert!(!without_http.contains("[http]"));
    let dir = dir_with(&without_http, None);
    let err = load(dir.path(), &[]).unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)), "{err}");

    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert_eq!(config.http.app_origin, "https://wrapt.example");
    assert_eq!(config.http.body_limit_bytes, 1024 * 1024);
    assert_eq!(config.http.handler_timeout_ms, 10_000);
}

#[test]
fn the_app_origin_must_be_a_valid_origin() {
    let dir = dir_with(DEFAULT, None);
    let err = load(
        dir.path(),
        &[("WRAPT__HTTP__APP_ORIGIN", "https://wrapt.example/app")],
    )
    .unwrap_err();
    assert!(matches!(err, ConfigError::Validation { .. }), "{err}");
}

#[test]
fn the_app_origin_must_equal_the_public_origin() {
    let dir = dir_with(DEFAULT, None);
    for other in [
        "https://app.wrapt.example",
        "http://wrapt.example",
        "https://wrapt.example:8443",
    ] {
        let err = load(dir.path(), &[("WRAPT__HTTP__APP_ORIGIN", other)]).unwrap_err();
        match err {
            ConfigError::Validation { fields } => assert!(
                fields.iter().any(|f| f.contains("http.app_origin")),
                "{other}: {fields:?}"
            ),
            other => panic!("expected a validation error, got {other}"),
        }
    }
    // A trailing slash and the case of the host do not matter: they are the same origin.
    let config = load(
        dir.path(),
        &[("WRAPT__HTTP__APP_ORIGIN", "https://WRAPT.example")],
    )
    .unwrap();
    assert_eq!(config.http.app_origin, "https://WRAPT.example");
    let config = load(
        dir.path(),
        &[("WRAPT__IDENTITY__PUBLIC_ORIGIN", "https://wrapt.example/")],
    )
    .unwrap();
    assert_eq!(
        config.identity.public_origin.as_str(),
        "https://wrapt.example/"
    );
}

fn validation_fields(err: ConfigError) -> Vec<String> {
    match err {
        ConfigError::Validation { fields } => fields,
        other => panic!("expected a validation error, got {other}"),
    }
}

#[test]
fn unencrypted_mail_is_refused_in_production() {
    let dir = dir_with(DEFAULT, None);
    let fields = validation_fields(
        load(
            dir.path(),
            &[
                ("WRAPT_ENV", "production"),
                ("WRAPT__PRIVACY__PEPPER", PRIVACY_PEPPER),
                ("WRAPT__MIGRATOR__URL", "postgres://m:pw@db.example/harness"),
                ("WRAPT__MAIL__TRANSPORT", "smtp"),
                ("WRAPT__MAIL__FROM", "Wrapt <wrapt@wrapt.example>"),
                ("WRAPT__MAIL__SMTP__HOST", "smtp.wrapt.example"),
                ("WRAPT__MAIL__SMTP__TLS", "none"),
            ],
        )
        .unwrap_err(),
    );
    assert_eq!(
        fields,
        ["mail.smtp.tls: \"none\" is allowed only in the development environment"]
    );
}

#[test]
fn the_mail_password_never_shows_in_debug_or_the_effective_configuration() {
    let dir = dir_with(DEFAULT, None);
    let password = "fictional-smtp-password-7";
    let config = load(
        dir.path(),
        &[
            ("WRAPT__MAIL__TRANSPORT", "smtp"),
            ("WRAPT__MAIL__FROM", "Wrapt <wrapt@wrapt.example>"),
            ("WRAPT__MAIL__SMTP__HOST", "smtp.wrapt.example"),
            ("WRAPT__MAIL__SMTP__USERNAME", "wrapt@wrapt.example"),
            ("WRAPT__MAIL__SMTP__PASSWORD", password),
        ],
    )
    .unwrap();
    assert_eq!(
        config
            .mail
            .smtp
            .as_ref()
            .unwrap()
            .password
            .as_ref()
            .unwrap()
            .expose(),
        password
    );
    for shown in [
        format!("{config:?}"),
        wrapt_config::effective_config(&config).to_string(),
        serde_json::to_string(&config).unwrap(),
    ] {
        assert!(!shown.contains(password));
        assert!(shown.contains("[redacted]"));
    }
}

#[test]
fn mail_validation_dives_into_the_section_and_smtp_settings() {
    let dir = dir_with(DEFAULT, None);
    for (key, value, field) in [
        ("WRAPT__MAIL__RETENTION_DAYS", "0", "mail.retention_days"),
        ("WRAPT__MAIL__SMTP__PORT", "0", "mail.smtp.port"),
        (
            "WRAPT__MAIL__SMTP__TIMEOUT_SECS",
            "31",
            "mail.smtp.timeout_secs",
        ),
    ] {
        let fields = validation_fields(
            load(
                dir.path(),
                &[
                    ("WRAPT__MAIL__SMTP__HOST", "smtp.wrapt.example"),
                    (key, value),
                ],
            )
            .unwrap_err(),
        );
        assert!(fields.iter().any(|f| f.contains(field)), "{fields:?}");
    }
}

/// Every log line carries the running version, unless `[telemetry] version` names another one.
#[test]
fn the_log_carries_the_version_of_the_release() {
    let text = format!("{DEFAULT}\n[release]\nversion = \"1.2.3-rc.4\"\n");
    let dir = dir_with(&text, None);
    let log_version = |pairs: &[(&str, &str)]| load(dir.path(), pairs).unwrap().telemetry.version;
    assert_eq!(log_version(&[]), "1.2.3-rc.4");
    assert_eq!(
        log_version(&[("WRAPT__TELEMETRY__VERSION", "mine")]),
        "mine"
    );
    let plain = dir_with(DEFAULT, None);
    assert_eq!(load(plain.path(), &[]).unwrap().telemetry.version, "dev");
}

#[test]
fn the_document_configuration_keeps_mail_disabled() {
    assert!(!AppConfig::for_document().unwrap().mail.is_enabled());
}

#[test]
fn the_sandbox_listener_is_off_unless_configured() {
    let config = load(
        &repo_config(),
        &[("WRAPT__DB__URL", "postgres://u:pw-3@127.0.0.1:5432/harness")],
    )
    .unwrap();
    assert_eq!(config.server.sandbox_listen, None);
    let dir = dir_with(DEFAULT, None);
    assert_eq!(load(dir.path(), &[]).unwrap().server.sandbox_listen, None);
}

/// The part that connects to runners starts only with this listener, so a self-hosted server has it
/// from the start. In a container it is that container's own loopback: nothing outside reaches it.
#[test]
fn a_self_hosted_server_has_the_sandbox_listener_on_its_loopback() {
    let selfhost = [
        ("WRAPT_ENV", "selfhost"),
        ("WRAPT__DB__URL", "postgres://u:pw-3@127.0.0.1:5432/harness"),
        (
            "WRAPT__MIGRATOR__URL",
            "postgres://m:pw-2@127.0.0.1:5432/harness",
        ),
        ("WRAPT__PRIVACY__PEPPER", PRIVACY_PEPPER),
        ("WRAPT__IDENTITY__PUBLIC_ORIGIN", "http://localhost:8080"),
        ("WRAPT__HTTP__APP_ORIGIN", "http://localhost:8080"),
    ];
    let listener = |more: &[(&str, &str)]| {
        let mut pairs = selfhost.to_vec();
        pairs.extend(more);
        load(&repo_config(), &pairs)
            .unwrap()
            .server
            .sandbox_listen
            .map(|a| a.to_string())
    };
    assert_eq!(listener(&[]).as_deref(), Some("127.0.0.1:8081"));
    // `pairing.env` (`wrapt server up --runner-links`) and `wrapt server run` set their own.
    for own in ["0.0.0.0:8081", "127.0.0.1:19081"] {
        assert_eq!(
            listener(&[("WRAPT__SERVER__SANDBOX_LISTEN", own)]).as_deref(),
            Some(own)
        );
    }
}

#[test]
fn a_sandbox_listener_is_read_from_the_file_or_the_environment() {
    let dir = dir_with(DEFAULT, None);
    let config = load(
        dir.path(),
        &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:9192")],
    )
    .unwrap();
    assert_eq!(
        config
            .server
            .sandbox_listen
            .map(|a| a.to_string())
            .as_deref(),
        Some("127.0.0.1:9192")
    );
}

#[test]
fn the_sandbox_listener_must_differ_from_the_public_one() {
    let dir = dir_with(DEFAULT, None);
    let fields = validation_fields(
        load(
            dir.path(),
            &[("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:8080")],
        )
        .unwrap_err(),
    );
    assert!(
        fields.iter().any(|f| f.contains("server.sandbox_listen")),
        "{fields:?}"
    );
}

#[test]
fn a_non_loopback_sandbox_listener_is_accepted() {
    let dir = dir_with(DEFAULT, None);
    for addr in ["0.0.0.0:8081", "127.0.0.1:8081"] {
        assert!(load(dir.path(), &[("WRAPT__SERVER__SANDBOX_LISTEN", addr)]).is_ok());
    }
}

#[test]
fn an_old_dev_sign_in_section_still_loads_and_is_ignored() {
    let dir = dir_with(
        DEFAULT,
        Some("[identity.dev_sign_in]\nenabled = true\nnetwork = \"loopback\"\n"),
    );
    let config = load(dir.path(), &[]).unwrap();
    assert!(!config.identity.password.enabled);
    assert!(config.identity.deprecated_dev_sign_in.is_some());
}

const S3_SETTINGS: [(&str, &str); 6] = [
    ("WRAPT__FILES__S3__ENDPOINT", "http://127.0.0.1:3900"),
    ("WRAPT__FILES__S3__PUBLIC_ENDPOINT", "http://127.0.0.1:3900"),
    ("WRAPT__FILES__S3__REGION", "garage"),
    ("WRAPT__FILES__S3__FORCE_PATH_STYLE", "true"),
    ("WRAPT__FILES__S3__ACCESS_KEY_ID", "GK0exampleid"),
    ("WRAPT__FILES__S3__SECRET_ACCESS_KEY", "hunter2-s3-secret"),
];

fn db_url() -> (&'static str, &'static str) {
    ("WRAPT__DB__URL", "postgres://u:pw-3@127.0.0.1:5432/harness")
}

#[test]
fn the_files_section_parses_and_validates() {
    let dir = dir_with(
        &format!(
            "{DEFAULT}\n[files]\nbucket_prefix = \"files-test\"\nupload_ttl_s = 7200\n\
             [files.limits]\nsingle_max = 1000\n"
        ),
        None,
    );
    let config = load(dir.path(), &[]).unwrap();
    let files = config.files.as_ref().unwrap();
    assert_eq!(files.bucket_prefix, "files-test");
    assert_eq!(files.upload_ttl_s, 7200);
    assert_eq!(files.limits.single_max, 1000);
    assert!(files.s3.is_none());
    assert!(!files.create_buckets);

    for bad in [
        "bucket_prefix = \"Not Valid\"\n",
        "bucket_prefix = \"x\"\nupload_ttl_s = 1\n",
        "bucket_prefix = \"x\"\nsurprise = 1\n",
    ] {
        let dir = dir_with(&format!("{DEFAULT}\n[files]\n{bad}"), None);
        let err = load(dir.path(), &[]).unwrap_err();
        assert!(
            matches!(err, ConfigError::Parse(_) | ConfigError::Validation { .. }),
            "{bad}: {err}"
        );
    }
    // The section is optional.
    let dir = dir_with(DEFAULT, None);
    assert!(load(dir.path(), &[]).unwrap().files.is_none());
}

#[test]
fn creating_buckets_is_refused_outside_the_development_environment() {
    let dir = dir_with(
        &format!("{DEFAULT}\n[files]\nbucket_prefix = \"wrapt-prod\"\ncreate_buckets = true\n"),
        None,
    );
    let fields = validation_fields(
        load(
            dir.path(),
            &[
                ("WRAPT_ENV", "production"),
                ("WRAPT__PRIVACY__PEPPER", PRIVACY_PEPPER),
                (
                    "WRAPT__MIGRATOR__URL",
                    "postgres://m:pw-2@db.example/harness",
                ),
            ],
        )
        .unwrap_err(),
    );
    assert!(
        fields.iter().any(|f| f.contains("files.create_buckets")),
        "{fields:?}"
    );
    // Development accepts it, and so does production with the flag off.
    assert!(load(dir.path(), &[]).unwrap().files.unwrap().create_buckets);
    let off = dir_with(
        &format!("{DEFAULT}\n[files]\nbucket_prefix = \"wrapt-prod\"\n"),
        None,
    );
    assert!(
        load(
            off.path(),
            &[
                ("WRAPT_ENV", "production"),
                ("WRAPT__PRIVACY__PEPPER", PRIVACY_PEPPER),
                (
                    "WRAPT__MIGRATOR__URL",
                    "postgres://m:pw-2@db.example/harness"
                ),
            ],
        )
        .is_ok()
    );
}

#[test]
fn creating_buckets_is_accepted_in_selfhost_and_refused_in_production_by_name() {
    let dir = dir_with(
        &format!("{DEFAULT}\n[files]\nbucket_prefix = \"wrapt-sh\"\ncreate_buckets = true\n"),
        None,
    );
    let secure = [
        ("WRAPT__PRIVACY__PEPPER", PRIVACY_PEPPER),
        (
            "WRAPT__MIGRATOR__URL",
            "postgres://m:pw-2@db.example/harness",
        ),
    ];
    let mut production = vec![("WRAPT_ENV", "production")];
    production.extend(secure);
    let message = format!(
        "{:?}",
        validation_fields(load(dir.path(), &production).unwrap_err())
    );
    assert!(message.contains("files.create_buckets"), "{message}");
    assert!(message.contains("selfhost"), "{message}");
    let mut selfhost = vec![("WRAPT_ENV", "selfhost")];
    selfhost.extend(secure);
    let loaded = load(dir.path(), &selfhost);
    match loaded {
        Ok(config) => assert!(config.files.unwrap().create_buckets),
        Err(e) => assert!(
            !format!("{e}").contains("files.create_buckets"),
            "selfhost refused create_buckets: {e}"
        ),
    }
}

#[test]
fn buckets_are_provisioned_in_development_and_selfhost_only() {
    use wrapt_app::config::provisions_buckets_in;
    assert!(provisions_buckets_in("development"));
    assert!(provisions_buckets_in("selfhost"));
    assert!(!provisions_buckets_in("production"));
    assert!(!provisions_buckets_in("staging"));
}

#[test]
fn the_development_configuration_without_store_variables_has_files_disabled() {
    let config = load(&repo_config(), &[db_url()]).unwrap();
    let files = config.files.as_ref().expect("development.toml has [files]");
    assert_eq!(files.bucket_prefix, "harness-dev");
    assert!(files.create_buckets);
    assert!(files.s3.is_none(), "no store section, so files are off");
    assert_eq!(files.bucket(), "harness-dev-files");
}

#[test]
fn the_derived_store_variables_complete_the_development_configuration() {
    let mut pairs = vec![db_url()];
    pairs.extend(S3_SETTINGS);
    let config = load(&repo_config(), &pairs).unwrap();
    let files = config.files.as_ref().unwrap();
    assert_eq!(files.bucket_prefix, "harness-dev");
    let s3 = files.s3.as_ref().expect("[files.s3] resolves");
    assert_eq!(s3.endpoint, "http://127.0.0.1:3900");
    assert_eq!(s3.region, "garage");
    assert!(s3.force_path_style);
    assert_eq!(s3.access_key_id.as_ref().unwrap().expose(), "GK0exampleid");

    // A partial section does not resolve: it is an error, never a half-enabled store.
    let err = load(
        &repo_config(),
        &[
            db_url(),
            ("WRAPT__FILES__S3__ENDPOINT", "http://127.0.0.1:3900"),
        ],
    )
    .unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)), "{err}");
}

const LOCAL: [(&str, &str); 4] = [
    ("WRAPT__FILES__BACKEND", "local"),
    ("WRAPT__FILES__LOCAL__DIR", "/var/lib/wrapt-test/files"),
    ("WRAPT__FILES__LOCAL__BLOB_LISTEN", "127.0.0.1:18090"),
    (
        "WRAPT__FILES__LOCAL__BLOB_ORIGIN",
        "https://blobs.wrapt.example",
    ),
];

#[test]
fn the_local_files_backend_parses_from_environment_variables() {
    let dir = dir_with(DEFAULT, None);
    let mut pairs = LOCAL.to_vec();
    pairs.push(("WRAPT__FILES__BUCKET_PREFIX", "local-test"));
    let config = load(dir.path(), &pairs).unwrap();
    let files = config.files.as_ref().unwrap();
    assert_eq!(files.backend(), Some(wrapt_files::FilesBackend::Local));
    let local = files.local.as_ref().unwrap();
    assert_eq!(local.dir, "/var/lib/wrapt-test/files");
    assert_eq!(local.blob_listen, "127.0.0.1:18090".parse().unwrap());
    assert_eq!(files.blob_origin(), Some("https://blobs.wrapt.example"));
    assert!(files.s3.is_none());
}

#[test]
fn the_local_blob_origin_and_listener_must_be_separate_from_the_app() {
    let dir = dir_with(DEFAULT, None);
    let with = |key: &str, value: &str| {
        let mut pairs = LOCAL.to_vec();
        pairs.push(("WRAPT__FILES__BUCKET_PREFIX", "local-test"));
        pairs.retain(|(k, _)| *k != key);
        pairs.push((key, value));
        validation_fields(load(dir.path(), &pairs).unwrap_err())
    };
    let fields = with("WRAPT__FILES__LOCAL__BLOB_ORIGIN", "https://wrapt.example/");
    assert!(
        fields.iter().any(|f| f.contains("files.local.blob_origin")),
        "{fields:?}"
    );
    let fields = with("WRAPT__FILES__LOCAL__BLOB_LISTEN", "127.0.0.1:8080");
    assert!(
        fields.iter().any(|f| f.contains("files.local.blob_listen")),
        "{fields:?}"
    );
    // Another port on the same host is a different origin.
    let mut pairs = LOCAL.to_vec();
    pairs.push(("WRAPT__FILES__BUCKET_PREFIX", "local-test"));
    pairs.retain(|(k, _)| *k != "WRAPT__FILES__LOCAL__BLOB_ORIGIN");
    pairs.push((
        "WRAPT__FILES__LOCAL__BLOB_ORIGIN",
        "https://wrapt.example:8443",
    ));
    assert!(load(dir.path(), &pairs).is_ok());
}

#[test]
fn an_absent_backend_with_an_s3_section_is_still_s3() {
    let mut pairs = vec![db_url()];
    pairs.extend(S3_SETTINGS);
    let config = load(&repo_config(), &pairs).unwrap();
    let files = config.files.as_ref().unwrap();
    assert_eq!(files.backend(), Some(wrapt_files::FilesBackend::S3));
    assert!(files.blob_origin().is_none());
}

#[test]
fn the_store_secrets_never_show_in_debug_or_the_effective_configuration() {
    let mut pairs = vec![db_url()];
    pairs.extend(S3_SETTINGS);
    let config = load(&repo_config(), &pairs).unwrap();
    let debug = format!("{config:?}");
    let effective = wrapt_config::effective_config(&config).to_string();
    for shown in [debug, effective] {
        assert!(
            !shown.contains("hunter2-s3-secret") && !shown.contains("GK0exampleid"),
            "{shown}"
        );
    }
    // The non-secret settings are in the effective configuration.
    assert!(
        wrapt_config::effective_config(&config)
            .to_string()
            .contains("harness-dev")
    );
}

#[test]
fn sandbox_loop_runs_are_on_by_default_and_the_loops_section_turns_them_off() {
    let dir = dir_with(DEFAULT, None);
    assert!(load(dir.path(), &[]).unwrap().loops.sandbox_runs_enabled);
    let off = load(
        dir.path(),
        &[("WRAPT__LOOPS__SANDBOX_RUNS_ENABLED", "false")],
    )
    .unwrap();
    assert!(!off.loops.sandbox_runs_enabled);
}

#[test]
fn the_threads_section_comes_from_the_environment_and_hides_the_seat_key() {
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert!(config.threads.seat_key.is_none());
    assert!(config.threads.control_plane_accounts.is_empty());
    assert_eq!(
        config.threads.seat_probe.anthropic,
        "https://api.anthropic.com"
    );
    assert_eq!(
        config.threads.seat_probe.chatgpt,
        "https://chatgpt.com/backend-api"
    );

    // 32 bytes of 0x09 (fictional).
    let key = "CQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQkJCQk=";
    let config = load(
        dir.path(),
        &[
            ("WRAPT__THREADS__SEAT_KEY", key),
            ("WRAPT__THREADS__CONTROL_PLANE_ACCOUNTS", "threads-control"),
            ("WRAPT__THREADS__REPOS", "acme/widgets,acme/gadgets"),
        ],
    )
    .unwrap();
    assert_eq!(config.threads.seat_key_bytes().unwrap(), Some([9u8; 32]));
    assert!(config.threads.is_control_plane("threads-control"));
    assert_eq!(config.threads.repos, ["acme/widgets", "acme/gadgets"]);
    for shown in [
        format!("{config:?}"),
        wrapt_config::effective_config(&config).to_string(),
    ] {
        assert!(!shown.contains(key) && shown.contains("[redacted]"));
    }
    let err = load(dir.path(), &[("WRAPT__THREADS__SEAT_KEY", "short")]).unwrap_err();
    assert!(matches!(err, ConfigError::Validation { .. }), "{err}");
}

const AI_KEY: &str = "WRAPT__AI__ANTHROPIC__API_KEY";
const FAKE_AI_KEY: &str = "sk-ant-test-fake-0000";

#[test]
fn ai_defaults_to_disabled_and_its_section_parses() {
    let dir = dir_with(DEFAULT, None);
    assert!(!load(dir.path(), &[]).unwrap().ai.anthropic_configured());
    let dir = dir_with(
        &format!(
            "{DEFAULT}\n[ai.lanes]\ninteractive = 3\n[ai.anthropic]\napi_key = \"file-fake\"\nbase_url = \"https://api.example\"\n"
        ),
        None,
    );
    let cfg = load(dir.path(), &[(AI_KEY, FAKE_AI_KEY)]).unwrap();
    assert!(cfg.ai.anthropic_configured());
    assert_eq!(cfg.ai.lanes.interactive, 3);
    let anthropic = cfg.ai.anthropic.as_ref().unwrap();
    assert_eq!(anthropic.api_key.expose(), FAKE_AI_KEY);
    assert_eq!(anthropic.base_url, "https://api.example");
    assert_eq!(anthropic.inference_geo, "global");
}

#[test]
fn the_ai_key_is_redacted_in_debug_serialization_effective_config_and_errors() {
    let dir = dir_with(DEFAULT, None);
    let cfg = load(dir.path(), &[(AI_KEY, FAKE_AI_KEY)]).unwrap();
    for shown in [
        format!("{cfg:?}"),
        serde_json::to_string(&cfg).unwrap(),
        wrapt_config::effective_config(&cfg).to_string(),
    ] {
        assert!(!shown.contains(FAKE_AI_KEY));
        assert!(shown.contains("[redacted]"));
    }
    let err = load(
        dir.path(),
        &[
            (AI_KEY, FAKE_AI_KEY),
            ("WRAPT__AI__ANTHROPIC__BASE_URL", "http://api.example"),
        ],
    )
    .unwrap_err();
    assert!(!format!("{err} {err:?}").contains(FAKE_AI_KEY));
}

#[test]
fn ai_base_url_requires_https_except_on_loopback() {
    let dir = dir_with(DEFAULT, None);
    for url in [
        "http://api.example",
        "http://127.0.0.1.example",
        "ftp://localhost",
    ] {
        let err = load(
            dir.path(),
            &[
                (AI_KEY, FAKE_AI_KEY),
                ("WRAPT__AI__ANTHROPIC__BASE_URL", url),
            ],
        )
        .unwrap_err();
        assert!(
            validation_fields(err)
                .iter()
                .any(|f| f.contains("ai.anthropic.base_url"))
        );
    }
    for url in [
        "https://api.example",
        "http://localhost:1234",
        "http://127.0.0.1:1234",
        "http://[::1]:1234",
    ] {
        assert!(
            load(
                dir.path(),
                &[
                    (AI_KEY, FAKE_AI_KEY),
                    ("WRAPT__AI__ANTHROPIC__BASE_URL", url)
                ]
            )
            .is_ok()
        );
    }
}

#[test]
fn the_hooks_listener_is_off_unless_configured_and_is_read_from_the_environment() {
    let dir = dir_with(DEFAULT, None);
    assert_eq!(load(dir.path(), &[]).unwrap().server.hooks_listen, None);
    let config = load(
        dir.path(),
        &[("WRAPT__SERVER__HOOKS_LISTEN", "127.0.0.1:9193")],
    )
    .unwrap();
    assert_eq!(
        config.server.hooks_listen.map(|a| a.to_string()).as_deref(),
        Some("127.0.0.1:9193")
    );
}

#[test]
fn hooks_listen_must_differ() {
    let dir = dir_with(DEFAULT, None);
    // From the public listener.
    let fields = validation_fields(
        load(
            dir.path(),
            &[("WRAPT__SERVER__HOOKS_LISTEN", "127.0.0.1:8080")],
        )
        .unwrap_err(),
    );
    assert!(
        fields.iter().any(|f| f.contains("server.hooks_listen")),
        "{fields:?}"
    );
    // From the sandbox listener.
    let fields = validation_fields(
        load(
            dir.path(),
            &[
                ("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:9192"),
                ("WRAPT__SERVER__HOOKS_LISTEN", "127.0.0.1:9192"),
            ],
        )
        .unwrap_err(),
    );
    assert!(
        fields.iter().any(|f| f.contains("server.hooks_listen")),
        "{fields:?}"
    );
    // Three distinct sockets are fine.
    assert!(
        load(
            dir.path(),
            &[
                ("WRAPT__SERVER__SANDBOX_LISTEN", "127.0.0.1:9192"),
                ("WRAPT__SERVER__HOOKS_LISTEN", "127.0.0.1:9193"),
            ],
        )
        .is_ok()
    );
}

#[test]
fn kms_key_provider_refused() {
    let dir = dir_with(DEFAULT, None);
    let fields = validation_fields(
        load(dir.path(), &[("WRAPT__INTEGRATIONS__KEY_PROVIDER", "kms")]).unwrap_err(),
    );
    assert!(
        fields
            .iter()
            .any(|f| f.contains("integrations.key_provider")),
        "{fields:?}"
    );
}

#[test]
fn a_malformed_master_key_is_refused_without_showing_it() {
    let dir = dir_with(DEFAULT, None);
    let fields = validation_fields(
        load(
            dir.path(),
            &[(
                "WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY",
                "bm90LTMyLWJ5dGVz", // gitleaks:allow
            )],
        )
        .unwrap_err(),
    );
    assert!(
        fields
            .iter()
            .any(|f| f.contains("integrations.local_master_key")),
        "{fields:?}"
    );
    assert!(fields.iter().all(|f| !f.contains("bm90LTMyLWJ5dGVz")));
}

#[test]
fn unconfigured_integrations_start_fine() {
    // No `[integrations]` section: the configuration loads, with no key and no providers.
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert!(config.integrations.local_master_key.is_none());
    assert!(config.integrations.github.is_none());
    assert_eq!(config.integrations.master_key(), None);
}

#[test]
fn the_integrations_settings_are_read_from_the_environment_and_never_shown() {
    use base64::Engine as _;
    let dir = dir_with(DEFAULT, None);
    // 32 fictional bytes, encoded at run time so no secret-scanning rule matches a literal.
    let key = base64::engine::general_purpose::STANDARD.encode(b"0123456789abcdef0123456789abcdef");
    let key = key.as_str();
    let config = load(
        dir.path(),
        &[
            ("WRAPT__INTEGRATIONS__LOCAL_MASTER_KEY", key),
            ("WRAPT__INTEGRATIONS__GITHUB__APP_ID", "424242"),
            (
                "WRAPT__INTEGRATIONS__GITHUB__PRIVATE_KEY_PATH",
                "/run/app.pem",
            ),
            ("WRAPT__INTEGRATIONS__GITHUB__INSTALLATION_ID", "9001"),
            (
                "WRAPT__INTEGRATIONS__GITHUB__WEBHOOK_SECRET",
                "whsec-example",
            ),
            (
                "WRAPT__INTEGRATIONS__GRANOLA__FOLDER_ID",
                "fol_example0000001",
            ),
            ("WRAPT__INTEGRATIONS__GRANOLA__API_KEY", "grn-example-key"),
        ],
    )
    .unwrap();
    assert!(config.integrations.master_key().is_some());
    let github = config.integrations.github.as_ref().unwrap();
    assert_eq!(github.app_id, "424242");
    assert_eq!(github.api_base_url, "https://api.github.com");
    assert_eq!(
        config
            .integrations
            .granola
            .as_ref()
            .unwrap()
            .folder_id
            .as_deref(),
        Some("fol_example0000001")
    );
    let shown = wrapt_config::effective_config(&config);
    let shown = shown.to_string();
    for secret in [key, "whsec-example", "grn-example-key"] {
        assert!(
            !shown.contains(secret),
            "the effective configuration shows a secret"
        );
    }
}

#[test]
fn a_missing_privacy_pepper_is_refused_outside_development_and_test() {
    let dir = dir_with(DEFAULT, None);
    let migrator = (
        "WRAPT__MIGRATOR__URL",
        "postgres://m:pw-2@db.example/harness",
    );
    let err = load(dir.path(), &[("WRAPT_ENV", "production"), migrator]).unwrap_err();
    let ConfigError::Validation { fields } = err else {
        panic!("expected a validation error, got {err}");
    };
    assert!(
        fields.iter().any(|f| f.starts_with("privacy.pepper")),
        "{fields:?}"
    );
    // With the pepper it loads, and the effective configuration does not show it.
    let config = load(
        dir.path(),
        &[
            ("WRAPT_ENV", "production"),
            migrator,
            ("WRAPT__PRIVACY__PEPPER", PRIVACY_PEPPER),
        ],
    )
    .unwrap();
    assert_eq!(config.privacy.pepper_bytes("production").unwrap().len(), 32);
    let shown = wrapt_config::effective_config(&config).to_string();
    assert!(!shown.contains(PRIVACY_PEPPER));
}

#[test]
fn development_and_test_start_without_a_privacy_pepper() {
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert!(config.privacy.pepper.is_none());
    assert_eq!(
        config.privacy.pepper_bytes("development").unwrap(),
        wrapt_privacy::config::DEV_PEPPER
    );
    let config = load(
        dir.path(),
        &[
            ("WRAPT_ENV", "test"),
            (
                "WRAPT__MIGRATOR__URL",
                "postgres://m:pw-2@db.example/harness",
            ),
        ],
    )
    .unwrap();
    assert!(config.privacy.pepper.is_none());
}

#[test]
fn a_short_privacy_pepper_is_refused_in_development_too() {
    let dir = dir_with(DEFAULT, None);
    let err = load(dir.path(), &[("WRAPT__PRIVACY__PEPPER", "c2hvcnQ=")]).unwrap_err();
    let ConfigError::Validation { fields } = err else {
        panic!("expected a validation error, got {err}");
    };
    assert!(
        fields.iter().any(|f| f.contains("at least 32 bytes")),
        "{fields:?}"
    );
    assert!(fields.iter().all(|f| !f.contains("c2hvcnQ=")));
}

#[test]
fn the_clickhouse_section_is_optional_and_an_empty_url_is_not_configured() {
    let dir = dir_with(DEFAULT, None);
    assert!(load(dir.path(), &[]).unwrap().clickhouse.is_none());

    let dir = dir_with(&format!("{DEFAULT}\n[clickhouse]\nurl = \"\"\n"), None);
    let config = load(dir.path(), &[]).unwrap();
    assert!(config.clickhouse.is_some());
    assert!(
        config
            .clickhouse
            .and_then(wrapt_clickhouse::ClickHouseConfig::into_configured)
            .is_none()
    );

    let dir = dir_with(DEFAULT, None);
    let config = load(
        dir.path(),
        &[
            ("WRAPT__CLICKHOUSE__URL", "http://ch.example:8123"),
            ("WRAPT__CLICKHOUSE__PASSWORD", "ch-secret-9"),
        ],
    )
    .unwrap();
    let ch = config.clickhouse.unwrap().into_configured().unwrap();
    assert_eq!(ch.user, "harness");
    assert_eq!(ch.url, "http://ch.example:8123");
}

/// `compose.yaml`'s `x-app-env` when `WRAPT_CH_PASSWORD` is not set in `.env`: every
/// `WRAPT__CLICKHOUSE__*` variable is present, the URL and the password are empty.
#[test]
fn the_compose_environment_without_a_clickhouse_password_is_not_configured() {
    let dir = dir_with(DEFAULT, None);
    let config = load(
        dir.path(),
        &[
            ("WRAPT__CLICKHOUSE__URL", ""),
            ("WRAPT__CLICKHOUSE__USER", "harness"),
            ("WRAPT__CLICKHOUSE__PASSWORD", ""),
        ],
    )
    .unwrap();
    assert!(
        config
            .clickhouse
            .and_then(wrapt_clickhouse::ClickHouseConfig::into_configured)
            .is_none()
    );
}

#[test]
fn a_bad_clickhouse_url_or_key_is_refused() {
    for bad in ["url = \"ftp://ch.example\"\n", "url = \"\"\nsurprise = 1\n"] {
        let dir = dir_with(&format!("{DEFAULT}\n[clickhouse]\n{bad}"), None);
        let err = load(dir.path(), &[]).unwrap_err();
        assert!(
            matches!(err, ConfigError::Parse(_) | ConfigError::Validation { .. }),
            "{bad}: {err}"
        );
    }
}

#[test]
fn the_clickhouse_password_never_shows_in_debug_or_the_effective_configuration() {
    let dir = dir_with(DEFAULT, None);
    let config = load(
        dir.path(),
        &[
            ("WRAPT__CLICKHOUSE__URL", "http://ch.example:8123"),
            ("WRAPT__CLICKHOUSE__PASSWORD", "ch-secret-9"),
        ],
    )
    .unwrap();
    assert!(!format!("{config:?}").contains("ch-secret-9"));
    let effective = wrapt_config::effective_config(&config);
    assert!(!effective.to_string().contains("ch-secret-9"));
    assert_eq!(effective["clickhouse"]["url"], "http://ch.example:8123");
}

/// OS4d: the host runner is off by default and is written only in the server's configuration
/// file or its `WRAPT__RUNNERS__HOST__*` environment layer.
#[test]
fn the_host_runner_is_off_by_default_and_takes_the_server_files_keys() {
    let dir = dir_with(DEFAULT, None);
    let off = load(dir.path(), &[]).unwrap();
    let host = &off.runners.host;
    assert!(!host.enabled && !host.allow_loops && !host.allow_host_daemon);
    assert!(!host.acknowledge_server_user);
    assert!(host.allowed_users.is_empty() && host.agent_user.is_none());
    assert!(host.root.is_none() && host.toolchain_dir.is_none());

    let on = load(dir.path(), &[("WRAPT__RUNNERS__HOST__ENABLED", "true")]).unwrap();
    assert!(on.runners.host.enabled);
    let text = format!(
        "{DEFAULT}\n[runners.host]\nenabled = true\nallowed_users = [\"maya\"]\nallow_loops = true\n\
         agent_user = \"wp-agent\"\nallow_host_daemon = true\nacknowledge_server_user = true\n\
         root = \"/srv/wp-host\"\ntoolchain_dir = \"/opt/wp-tc\"\n"
    );
    let dir = dir_with(&text, None);
    let file = load(dir.path(), &[]).unwrap();
    let host = &file.runners.host;
    assert!(host.enabled && host.allow_loops && host.allow_host_daemon);
    assert!(host.acknowledge_server_user);
    assert_eq!(host.allowed_users, ["maya"]);
    assert_eq!(host.agent_user.as_deref(), Some("wp-agent"));
    assert_eq!(host.root.as_deref(), Some("/srv/wp-host"));
    assert_eq!(host.toolchain_dir.as_deref(), Some("/opt/wp-tc"));
}

/// OV2: `[runners.managed]` names the managed local runner's run root and toolchain directory;
/// the root defaults to `var/runner`, the directory to none, and unknown keys stay refused.
#[test]
fn the_managed_runner_section_defaults_and_parses() {
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert_eq!(config.runners.managed.root, "var/runner");
    assert!(config.runners.managed.toolchain_dir.is_none());
    // The host section is untouched by it.
    assert!(!config.runners.host.enabled);

    let text = format!(
        "{DEFAULT}\n[runners.managed]\nroot = \"/srv/wp-managed\"\ntoolchain_dir = \"/opt/wp-tc\"\n"
    );
    let dir = dir_with(&text, None);
    let config = load(dir.path(), &[]).unwrap();
    assert_eq!(config.runners.managed.root, "/srv/wp-managed");
    assert_eq!(
        config.runners.managed.toolchain_dir.as_deref(),
        Some("/opt/wp-tc")
    );
    let dir = dir_with(DEFAULT, None);
    let env = load(
        dir.path(),
        &[("WRAPT__RUNNERS__MANAGED__ROOT", "/var/wp-r")],
    )
    .unwrap();
    assert_eq!(env.runners.managed.root, "/var/wp-r");
}

/// OV3 G1: `[runners.managed] extra_path` is a `:`-separated list, empty by default, from the file
/// or `WRAPT__RUNNERS__MANAGED__EXTRA_PATH`.
#[test]
fn the_managed_extra_path_defaults_to_empty_and_reads_the_file_and_the_environment() {
    let dir = dir_with(DEFAULT, None);
    assert_eq!(
        load(dir.path(), &[]).unwrap().runners.managed.extra_path,
        ""
    );

    let text =
        format!("{DEFAULT}\n[runners.managed]\nextra_path = \"/opt/tc/node/bin:/opt/tools/bin\"\n");
    let dir = dir_with(&text, None);
    assert_eq!(
        load(dir.path(), &[]).unwrap().runners.managed.extra_path,
        "/opt/tc/node/bin:/opt/tools/bin"
    );

    let dir = dir_with(DEFAULT, None);
    let env = load(
        dir.path(),
        &[("WRAPT__RUNNERS__MANAGED__EXTRA_PATH", "/a/bin:/b/bin")],
    )
    .unwrap();
    assert_eq!(env.runners.managed.extra_path, "/a/bin:/b/bin");
}

/// LC1: `[runners.managed] console_listen` and `tunnel_listen` place the gateway the server runs
/// beside the managed local runner: both or neither, both loopback, never the same address.
#[test]
fn the_managed_console_listeners_are_a_loopback_pair() {
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert!(config.runners.managed.console_listen.is_none());
    assert!(config.runners.managed.tunnel_listen.is_none());
    let both = load(
        dir.path(),
        &[
            ("WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN", "127.0.0.1:7305"),
            ("WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN", "127.0.0.1:7306"),
        ],
    )
    .unwrap();
    assert_eq!(
        both.runners.managed.console_listen.unwrap().to_string(),
        "127.0.0.1:7305"
    );
    assert_eq!(
        both.runners.managed.tunnel_listen.unwrap().to_string(),
        "127.0.0.1:7306"
    );
    for (pairs, key) in [
        (
            vec![("WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN", "127.0.0.1:7305")],
            "tunnel_listen",
        ),
        (
            vec![("WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN", "127.0.0.1:7306")],
            "console_listen",
        ),
        (
            vec![
                ("WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN", "0.0.0.0:7305"),
                ("WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN", "127.0.0.1:7306"),
            ],
            "console_listen",
        ),
        (
            vec![
                ("WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN", "127.0.0.1:7305"),
                ("WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN", "192.0.2.4:7306"),
            ],
            "tunnel_listen",
        ),
        (
            vec![
                ("WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN", "127.0.0.1:7305"),
                ("WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN", "127.0.0.1:7305"),
            ],
            "tunnel_listen",
        ),
    ] {
        let err = load(dir.path(), &pairs).unwrap_err().to_string();
        assert!(err.contains(key), "{pairs:?}: {err}");
    }
}

#[test]
fn the_loaded_configuration_remembers_the_directory_and_variables_of_the_map_it_was_read_with() {
    // WRAPT_CONFIG_DIR and WRAPT_DATA_DIR only in the map (a `.env`), never in the
    // process environment (OV2 fix, B3).
    let dir = dir_with(DEFAULT, None);
    let data = dir.path().join("data");
    let config = AppConfig::load(&Loader::new().environment(env(&[
        ("WRAPT_CONFIG_DIR", dir.path().to_str().unwrap()),
        ("WRAPT_DATA_DIR", data.to_str().unwrap()),
        ("UNRELATED", "x"),
    ])))
    .unwrap();
    let loaded = config.loaded_from();
    assert_eq!(loaded.config_dir.as_deref(), Some(dir.path()));
    assert_eq!(
        loaded.vars.get("WRAPT_DATA_DIR").map(String::as_str),
        data.to_str()
    );
    assert!(!loaded.vars.contains_key("UNRELATED"));
    // An explicit directory wins, as it does for the loader.
    let explicit = load(dir.path(), &[]).unwrap();
    assert_eq!(
        explicit.loaded_from().config_dir.as_deref(),
        Some(dir.path())
    );
}

#[test]
fn the_retention_horizons_default_to_the_approved_values_and_zero_means_keep() {
    let db = ("WRAPT__DB__URL", "postgres://u:pw-3@127.0.0.1:5432/harness");
    let config = load(&repo_config(), &[db]).unwrap();
    assert_eq!(config.retention, wrapt_config::RetentionConfig::approved());
    assert_eq!(config.retention.ai_call_days, 30);
    assert_eq!(config.retention.audit_processed_event_days, 90);
    let kept = load(
        &repo_config(),
        &[db, ("WRAPT__RETENTION__AI_CALL_DAYS", "0")],
    )
    .unwrap();
    assert_eq!(kept.retention.ai_call_days, 0);
    assert_eq!(kept.retention.notes_version_days, 90);
}

#[test]
fn a_config_without_a_retention_section_keeps_every_row() {
    let dir = dir_with(DEFAULT, None);
    let config = load(dir.path(), &[]).unwrap();
    assert_eq!(config.retention, wrapt_config::RetentionConfig::default());
    assert!(
        config
            .retention
            .entries()
            .iter()
            .all(|(_, days)| *days == 0)
    );
}

#[test]
fn a_retention_horizon_beyond_a_century_is_refused() {
    let err = load(
        &repo_config(),
        &[
            ("WRAPT__DB__URL", "postgres://u:pw-3@127.0.0.1:5432/harness"),
            ("WRAPT__RETENTION__LOOPS_RUN_DAYS", "36501"),
        ],
    )
    .unwrap_err();
    assert!(
        validation_fields(err)
            .iter()
            .any(|f| f.starts_with("retention.loops_run_days"))
    );
}
