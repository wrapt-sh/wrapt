use crate::{ConfigError, Loader, Secret, effective_config};
use garde::Validate;
use serde::{Deserialize, Serialize};
use std::fs;
use tempfile::TempDir;

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct Db {
    #[garde(range(min = 1, max = 100))]
    max_connections: u32,
    #[garde(skip)]
    url: String,
    #[garde(skip)]
    password: Secret,
}

#[derive(Debug, Deserialize, Serialize, Validate)]
#[serde(deny_unknown_fields)]
struct App {
    #[garde(dive)]
    db: Db,
    #[garde(skip)]
    debug: Option<bool>,
}

const DEFAULT: &str = r#"
[db]
max_connections = 5
url = "postgres://localhost/harness"
password = "hunter2"
"#;

fn dir_with(files: &[(&str, &str)]) -> TempDir {
    let dir = tempfile::tempdir().unwrap_or_else(|e| panic!("tempdir: {e}"));
    for (name, body) in files {
        fs::write(dir.path().join(name), body).unwrap_or_else(|e| panic!("write: {e}"));
    }
    dir
}

fn loader(dir: &TempDir, vars: &[(&str, &str)]) -> Loader {
    Loader::new()
        .dir(dir.path())
        .environment(vars.iter().copied())
}

#[test]
fn default_file_alone_loads() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let cfg: App = loader(&dir, &[]).load().unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.max_connections, 5);
    assert_eq!(cfg.db.password.expose(), "hunter2");
}

#[test]
fn env_file_overrides_default() {
    let dir = dir_with(&[
        ("default.toml", DEFAULT),
        ("development.toml", "[db]\nmax_connections = 9\n"),
    ]);
    let cfg: App = loader(&dir, &[]).load().unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.max_connections, 9);
    assert_eq!(cfg.db.url, "postgres://localhost/harness");
}

#[test]
fn double_underscore_variable_overrides_both_and_parses_number() {
    let dir = dir_with(&[
        ("default.toml", DEFAULT),
        ("development.toml", "[db]\nmax_connections = 9\n"),
    ]);
    let cfg: App = loader(&dir, &[("WORKPLACE__DB__MAX_CONNECTIONS", "7")])
        .load()
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.max_connections, 7);
}

#[test]
fn variables_parse_bools() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let cfg: App = loader(&dir, &[("WORKPLACE__DEBUG", "true")])
        .load()
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.debug, Some(true));
}

#[test]
fn wrapt_env_selects_file_and_does_not_leak() {
    let dir = dir_with(&[
        ("default.toml", DEFAULT),
        ("production.toml", "[db]\nmax_connections = 40\n"),
        ("development.toml", "[db]\nmax_connections = 9\n"),
    ]);
    // deny_unknown_fields: a leaked `env` key would be a parse error.
    let cfg: App = loader(
        &dir,
        &[
            ("WORKPLACE_ENV", "production"),
            ("WORKPLACE_CONFIG_DIR", "/nonexistent"),
        ],
    )
    .load()
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.max_connections, 40);
}

#[test]
fn defaults_for_dir_and_env_name() {
    let l = Loader::new().environment(Vec::<(String, String)>::new());
    assert_eq!(l.resolved_dir(), std::path::PathBuf::from("./config"));
    assert_eq!(l.resolved_env_name(), "development");
}

#[test]
fn config_dir_variable_overrides_default_and_explicit_dir_wins() {
    let l = Loader::new().environment([("WORKPLACE_CONFIG_DIR", "/etc/wrapt")]);
    assert_eq!(l.resolved_dir(), std::path::PathBuf::from("/etc/wrapt"));
    let l = l.dir("/explicit");
    assert_eq!(l.resolved_dir(), std::path::PathBuf::from("/explicit"));
}

#[test]
fn config_dir_variable_is_used_for_loading() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let path = dir.path().to_string_lossy().into_owned();
    let cfg: App = Loader::new()
        .environment([("WORKPLACE_CONFIG_DIR", path.as_str())])
        .load()
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.max_connections, 5);
}

#[test]
fn missing_default_is_typed_error_naming_path() {
    let dir = dir_with(&[]);
    let err = loader(&dir, &[]).load::<App>().unwrap_err();
    let expected = dir.path().join("default.toml");
    match &err {
        ConfigError::MissingDefault { path } => assert_eq!(path, &expected),
        other => panic!("unexpected error: {other:?}"),
    }
    assert!(err.to_string().contains("default.toml"));
}

#[test]
fn missing_env_file_is_fine() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let r = loader(&dir, &[("WORKPLACE_ENV", "staging")]).load::<App>();
    assert!(r.is_ok());
}

#[test]
fn validation_error_lists_field() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let err = loader(&dir, &[("WORKPLACE__DB__MAX_CONNECTIONS", "0")])
        .load::<App>()
        .unwrap_err();
    match &err {
        ConfigError::Validation { fields } => {
            assert_eq!(fields.len(), 1);
            assert!(fields[0].contains("db.max_connections"), "{fields:?}");
        }
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn unknown_field_typo_fails() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let err = loader(&dir, &[("WORKPLACE__DB__MAX_CONNECTONS", "3")])
        .load::<App>()
        .unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)), "{err:?}");
    assert!(err.to_string().contains("max_connectons"), "{err}");
}

#[test]
fn type_error_names_key_path() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let err = loader(&dir, &[("WORKPLACE__DB__MAX_CONNECTIONS", "lots")])
        .load::<App>()
        .unwrap_err();
    assert!(err.to_string().contains("max_connections"), "{err}");
}

#[test]
fn secret_is_redacted_but_exposable() {
    let s = Secret::new("s3cret");
    assert_eq!(format!("{s:?}"), "\"[redacted]\"");
    assert_eq!(
        serde_json::to_string(&s).unwrap_or_default(),
        "\"[redacted]\""
    );
    assert_eq!(s.expose(), "s3cret");
}

#[test]
fn effective_config_contains_no_secret_values() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let cfg: App = loader(&dir, &[]).load().unwrap_or_else(|e| panic!("{e}"));
    let v = effective_config(&cfg);
    assert_eq!(v["db"]["password"], "[redacted]");
    assert_eq!(v["db"]["max_connections"], 5);
    assert!(!v.to_string().contains("hunter2"));
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct Srv {
    #[garde(skip)]
    port: u16,
    #[garde(skip)]
    version: String,
}

fn assert_no_leak(err: &ConfigError, secret: &str) {
    assert!(!err.to_string().contains(secret), "Display leaks: {err}");
    assert!(!format!("{err:?}").contains(secret), "Debug leaks: {err:?}");
}

#[test]
fn string_values_that_look_like_numbers_are_kept() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    for raw in ["00123", "1e5", "TRUE", "12345678901234567890"] {
        let cfg: App = loader(
            &dir,
            &[
                ("WORKPLACE__DB__PASSWORD", raw),
                ("WORKPLACE__DB__URL", raw),
            ],
        )
        .load()
        .unwrap_or_else(|e| panic!("{raw}: {e}"));
        assert_eq!(cfg.db.password.expose(), raw);
        assert_eq!(cfg.db.url, raw);
    }
    let dir = dir_with(&[("default.toml", "port = 1\nversion = \"1.0\"\n")]);
    let cfg: Srv = loader(&dir, &[("WORKPLACE__VERSION", "1.10")])
        .load()
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.version, "1.10");
    assert_eq!(cfg.port, 1);
}

#[test]
fn malformed_toml_error_has_file_and_position_but_no_source() {
    let dir = dir_with(&[(
        "default.toml",
        "port = 1\nversion = \"x\"\npassword = \"hunter2\n",
    )]);
    let err = loader(&dir, &[]).load::<Srv>().unwrap_err();
    assert!(matches!(err, ConfigError::Parse(_)), "{err:?}");
    assert_no_leak(&err, "hunter2");
    let text = err.to_string();
    assert!(text.contains("default.toml"), "{text}");
    assert!(text.contains("line 3"), "{text}");
}

#[test]
fn type_mismatch_in_file_names_key_and_file_not_value() {
    let dir = dir_with(&[("default.toml", "port = \"s3cr3t-value\"\nversion = \"1\"\n")]);
    let err = loader(&dir, &[]).load::<Srv>().unwrap_err();
    assert_no_leak(&err, "s3cr3t-value");
    let text = err.to_string();
    assert!(
        text.contains("port") && text.contains("default.toml"),
        "{text}"
    );
}

#[test]
fn type_mismatch_from_env_names_key_not_value() {
    let dir = dir_with(&[("default.toml", "port = 1\nversion = \"1\"\n")]);
    let err = loader(&dir, &[("WORKPLACE__PORT", "s3cr3t-value")])
        .load::<Srv>()
        .unwrap_err();
    assert_no_leak(&err, "s3cr3t-value");
    assert!(err.to_string().contains("port"), "{err}");
}

#[test]
fn out_of_range_number_does_not_leak() {
    let dir = dir_with(&[("default.toml", "port = 70000\nversion = \"1\"\n")]);
    let err = loader(&dir, &[]).load::<Srv>().unwrap_err();
    assert_no_leak(&err, "70000");
    assert!(err.to_string().contains("port"), "{err}");
}

#[test]
fn unknown_field_keeps_field_name_but_not_value() {
    let dir = dir_with(&[(
        "default.toml",
        "port = 1\nversion = \"1\"\npasword = \"s3cr3t-value\"\n",
    )]);
    let err = loader(&dir, &[]).load::<Srv>().unwrap_err();
    assert_no_leak(&err, "s3cr3t-value");
    assert!(err.to_string().contains("`pasword`"), "{err}");
}

#[derive(Debug, Deserialize, Serialize, PartialEq)]
enum Mode {
    Fast,
    Slow,
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct WithMode {
    #[garde(skip)]
    #[allow(dead_code)]
    mode: Mode,
}

#[derive(Debug)]
struct Picky;

impl<'de> Deserialize<'de> for Picky {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = String::deserialize(d)?;
        Err(serde::de::Error::custom(format!("bad {value}")))
    }
}

#[derive(Debug, Deserialize, Validate)]
#[serde(deny_unknown_fields)]
struct WithPicky {
    #[garde(skip)]
    #[allow(dead_code)]
    picky: Picky,
}

#[test]
fn enum_variant_value_in_file_does_not_leak() {
    let dir = dir_with(&[("default.toml", "mode = \"REDACTION_SENTINEL\"\n")]);
    let err = loader(&dir, &[]).load::<WithMode>().unwrap_err();
    assert_no_leak(&err, "REDACTION_SENTINEL");
    let text = err.to_string();
    assert!(text.contains("`mode`"), "{text}");
}

#[test]
fn enum_variant_value_in_env_does_not_leak() {
    let dir = dir_with(&[("default.toml", "mode = \"Fast\"\n")]);
    let err = loader(&dir, &[("WORKPLACE__MODE", "REDACTION_SENTINEL")])
        .load::<WithMode>()
        .unwrap_err();
    assert_no_leak(&err, "REDACTION_SENTINEL");
    assert!(err.to_string().contains("mode"), "{err}");
}

#[test]
fn custom_deserializer_error_does_not_leak() {
    let dir = dir_with(&[("default.toml", "picky = \"REDACTION_SENTINEL\"\n")]);
    let err = loader(&dir, &[]).load::<WithPicky>().unwrap_err();
    assert_no_leak(&err, "REDACTION_SENTINEL");
    let text = err.to_string();
    assert!(text.contains("`picky`"), "{text}");
}

#[test]
fn malformed_file_with_single_quoted_secret_does_not_leak() {
    let dir = dir_with(&[(
        "default.toml",
        "port = 1\nversion = \"x\"\npassword = 'hunter2\n",
    )]);
    let err = loader(&dir, &[]).load::<Srv>().unwrap_err();
    assert_no_leak(&err, "hunter2");
    assert!(err.to_string().contains("default.toml"), "{err}");
}

#[test]
fn malformed_file_with_bare_token_does_not_leak() {
    let dir = dir_with(&[(
        "default.toml",
        "port = 1\nversion = \"x\"\npassword = BAREBAREBAREBARE\n", // gitleaks:allow
    )]);
    let err = loader(&dir, &[]).load::<Srv>().unwrap_err();
    assert_no_leak(&err, "BAREBAREBAREBARE");
    assert_no_leak(&err, "REBAREB");
    assert!(err.to_string().contains("default.toml"), "{err}");
}

#[test]
fn env_name_with_path_characters_is_rejected() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    for bad in ["../../etc/foo", "a/b", ""] {
        let err = loader(&dir, &[]).env_name(bad).load::<App>().unwrap_err();
        assert!(
            matches!(&err, ConfigError::InvalidEnvName { name } if name == bad),
            "{bad:?}: {err}"
        );
        let err = loader(&dir, &[("WORKPLACE_ENV", bad)])
            .load::<App>()
            .unwrap_err();
        assert!(matches!(err, ConfigError::InvalidEnvName { .. }), "{bad:?}");
    }
    let ok = loader(&dir, &[("WORKPLACE_ENV", "staging-2_a")]).load::<App>();
    assert!(ok.is_ok());
}

#[test]
fn the_old_prefix_is_read_when_the_new_one_is_unset() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let cfg: App = loader(&dir, &[("HARNESS__DB__URL", "postgres://old.example/x")])
        .load()
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.url, "postgres://old.example/x");
}

#[test]
fn the_new_prefix_wins_over_the_old_one() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let cfg: App = loader(
        &dir,
        &[
            ("HARNESS__DB__URL", "postgres://old.example/x"),
            ("WORKPLACE__DB__URL", "postgres://new.example/x"),
            ("HARNESS__DB__MAX_CONNECTIONS", "7"),
        ],
    )
    .load()
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.url, "postgres://new.example/x");
    assert_eq!(cfg.db.max_connections, 7);
}

#[test]
fn the_old_directory_and_environment_variables_are_read() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let l = Loader::new().environment([
        ("HARNESS_CONFIG_DIR", dir.path().to_str().unwrap()),
        ("HARNESS_ENV", "staging"),
    ]);
    assert_eq!(l.resolved_dir(), dir.path());
    assert_eq!(l.resolved_env_name(), "staging");
}

#[test]
fn each_generation_alone_is_read() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    for (name, url) in [
        ("WRAPT__DB__URL", "postgres://wrapt.example/x"),
        ("WORKPLACE__DB__URL", "postgres://wrapt.example/x"),
        ("HARNESS__DB__URL", "postgres://harness.example/x"),
    ] {
        let cfg: App = loader(&dir, &[(name, url)])
            .load()
            .unwrap_or_else(|e| panic!("{name}: {e}"));
        assert_eq!(cfg.db.url, url, "{name}");
    }
}

#[test]
fn the_newest_generation_wins_key_by_key() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let cfg: App = loader(
        &dir,
        &[
            ("HARNESS__DB__URL", "postgres://harness.example/x"),
            ("WORKPLACE__DB__URL", "postgres://wrapt.example/x"),
            ("WRAPT__DB__URL", "postgres://wrapt.example/x"),
            ("HARNESS__DB__MAX_CONNECTIONS", "7"),
            ("WORKPLACE__DB__MAX_CONNECTIONS", "8"),
            ("HARNESS__DB__PASSWORD", "from-harness"),
        ],
    )
    .load()
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.url, "postgres://wrapt.example/x");
    assert_eq!(cfg.db.max_connections, 8);
    assert_eq!(cfg.db.password.expose(), "from-harness");
}

#[test]
fn the_wrapt_directory_and_environment_variables_win() {
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let l = Loader::new().environment([
        ("HARNESS_CONFIG_DIR", "/nowhere/harness"),
        ("WORKPLACE_CONFIG_DIR", "/nowhere/wrapt"),
        ("WRAPT_CONFIG_DIR", dir.path().to_str().unwrap()),
        ("WORKPLACE_ENV", "staging"),
        ("HARNESS_ENV", "other"),
    ]);
    assert_eq!(l.resolved_dir(), dir.path());
    assert_eq!(l.resolved_env_name(), "staging");
}

#[test]
fn wrapt_names_load_silently_and_harness_names_warn() {
    use wrapt_core::legacy_env::{WARN_WORKPLACE, warn_with};
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let cfg: App = loader(
        &dir,
        &[
            ("WORKPLACE__DB__URL", "postgres://wrapt.example/x"),
            ("HARNESS__DEBUG", "true"),
        ],
    )
    .load()
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.url, "postgres://wrapt.example/x");
    assert_eq!(cfg.debug, Some(true));
    // The probe is true when nothing recorded a warning for the name.
    assert_eq!(
        warn_with("WORKPLACE__DB__URL", true),
        !WARN_WORKPLACE,
        "WORKPLACE warns only with the switch on"
    );
    assert!(!warn_with("HARNESS__DEBUG", true), "HARNESS did not warn");
}

#[test]
fn a_wrapt_name_that_wins_leaves_the_older_ones_silent() {
    use wrapt_core::legacy_env::warn_with;
    let dir = dir_with(&[("default.toml", DEFAULT)]);
    let cfg: App = loader(
        &dir,
        &[
            ("WRAPT__DB__MAX_CONNECTIONS", "9"),
            ("WORKPLACE__DB__MAX_CONNECTIONS", "8"),
            ("HARNESS__DB__MAX_CONNECTIONS", "7"),
        ],
    )
    .load()
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(cfg.db.max_connections, 9);
    assert!(warn_with("WORKPLACE__DB__MAX_CONNECTIONS", true));
    assert!(warn_with("HARNESS__DB__MAX_CONNECTIONS", true));
}

mod retention {
    use crate::RetentionConfig;

    const DEFAULT_TOML: &str = include_str!("../../../../config/default.toml");

    fn section() -> toml::Table {
        let all: toml::Table = DEFAULT_TOML.parse().unwrap_or_else(|e| panic!("toml: {e}"));
        all.get("retention")
            .and_then(toml::Value::as_table)
            .cloned()
            .unwrap_or_else(|| panic!("config/default.toml has no [retention] section"))
    }

    #[test]
    fn default_toml_lists_every_key_with_the_approved_value() {
        let table = section();
        let approved = RetentionConfig::approved();
        for (key, days) in approved.entries() {
            let written = table
                .get(key)
                .and_then(toml::Value::as_integer)
                .unwrap_or_else(|| panic!("config/default.toml [retention] lacks `{key}`"));
            assert_eq!(written, i64::from(days), "{key}");
        }
        assert_eq!(table.len(), approved.entries().len(), "unknown key in file");
    }

    #[test]
    fn default_toml_section_deserialises_to_the_approved_horizons() {
        let parsed: RetentionConfig = toml::Value::Table(section())
            .try_into()
            .unwrap_or_else(|e| panic!("parse: {e}"));
        assert_eq!(parsed, RetentionConfig::approved());
    }

    #[test]
    fn an_absent_key_or_section_keeps_the_rows() {
        // Absent means keep (plan rule 6): a file that lacks the section, or one key of it,
        // never switches a deletion on. Only the shipped default.toml carries the horizons.
        let empty: RetentionConfig = toml::from_str("").unwrap_or_else(|e| panic!("{e}"));
        assert!(empty.entries().iter().all(|(_, days)| *days == 0));
        assert_eq!(empty, RetentionConfig::default());
        let partial: RetentionConfig =
            toml::from_str("loops_run_days = 10").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(partial.loops_run_days, 10);
        assert_eq!(partial.notes_version_days, 0);
        assert_eq!(partial.ai_call_days, 0);
    }

    #[test]
    fn the_approved_horizons_are_the_shipped_values() {
        let c = RetentionConfig::approved();
        assert_eq!(
            (
                c.jobs_workflow_run_days,
                c.events_dead_letter_days,
                c.campaigns_import_run_days,
                c.privacy_sweep_days
            ),
            (30, 90, 180, 365)
        );
        assert_eq!(
            (
                c.identity_session_days,
                c.identity_cli_login_days,
                c.identity_pat_days,
                c.identity_agent_grant_days
            ),
            (30, 30, 180, 90)
        );
        assert_eq!(
            (c.threads_thread_trash_days, c.crm_person_trash_days),
            (30, 30)
        );
        assert_eq!(
            (c.loops_run_days, c.notes_version_days, c.ai_call_days),
            (365, 90, 30)
        );
        assert_eq!(c.audit_processed_event_days, 90);
        assert_eq!(c.experiments_result_snapshot_days, 365);
    }

    #[test]
    fn an_unknown_key_is_refused() {
        assert!(toml::from_str::<RetentionConfig>("sessions_days = 3").is_err());
    }

    #[test]
    fn zero_is_allowed_and_a_century_is_the_ceiling() {
        let kept = RetentionConfig {
            ai_call_days: 0,
            ..RetentionConfig::approved()
        };
        assert!(kept.out_of_range().is_empty());
        let huge = RetentionConfig {
            ai_call_days: RetentionConfig::MAX_DAYS + 1,
            ..RetentionConfig::approved()
        };
        assert_eq!(huge.out_of_range(), vec!["ai_call_days"]);
    }
}
