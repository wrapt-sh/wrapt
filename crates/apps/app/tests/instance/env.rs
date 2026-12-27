//! The environment map (plan A3): process environment, the first `.env`, the derived database
//! URL and SMTP port. Every test passes its own inputs; none writes the process environment.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::fs;
use std::path::Path;

use wrapt_app::env::{DB_URL_KEY, EnvError, environment_from, find_dotenv};

fn process(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn write_env(dir: &Path, text: &str) {
    fs::write(dir.join(".env"), text).unwrap();
}

fn map(pairs: &[(&str, &str)], dir: &Path) -> HashMap<String, String> {
    environment_from(process(pairs), dir).unwrap()
}

#[test]
fn a_dotenv_in_an_ancestor_is_found() {
    let root = tempfile::tempdir().unwrap();
    write_env(root.path(), "FROM_DOTENV=yes\n");
    let nested = root.path().join("a/b");
    fs::create_dir_all(&nested).unwrap();
    assert_eq!(find_dotenv(&nested), Some(root.path().join(".env")));
    assert_eq!(map(&[], &nested)["FROM_DOTENV"], "yes");
}

#[test]
fn the_nearest_dotenv_wins_over_a_farther_one() {
    let root = tempfile::tempdir().unwrap();
    write_env(root.path(), "WHICH=far\n");
    let near = root.path().join("near");
    fs::create_dir_all(&near).unwrap();
    write_env(&near, "WHICH=near\n");
    assert_eq!(map(&[], &near)["WHICH"], "near");
}

#[test]
fn process_values_win_over_the_dotenv() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "A=from-file\nB=from-file\n");
    let env = map(&[("A", "from-process")], dir.path());
    assert_eq!(env["A"], "from-process");
    assert_eq!(env["B"], "from-file");
}

#[test]
fn the_dotenv_is_ignored_outside_development() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "FROM_DOTENV=yes\n");
    let env = map(&[("WORKPLACE_ENV", "production")], dir.path());
    assert!(!env.contains_key("FROM_DOTENV"));
    // `development` spelled out reads it.
    let env = map(&[("WORKPLACE_ENV", "development")], dir.path());
    assert_eq!(env["FROM_DOTENV"], "yes");
    // A WORKPLACE_ENV inside the file does not switch the file off or on.
    write_env(dir.path(), "WORKPLACE_ENV=production\nFROM_DOTENV=yes\n");
    let env = map(&[], dir.path());
    assert_eq!(env["FROM_DOTENV"], "yes");
}

#[test]
fn no_dotenv_is_fine() {
    let dir = tempfile::tempdir().unwrap();
    // The temporary directory's ancestors might hold a `.env`; the assertion is only that the
    // process values come through.
    let env = map(&[("X", "1")], dir.path());
    assert_eq!(env["X"], "1");
}

#[test]
fn the_database_url_is_derived_from_the_compose_variables() {
    let dir = tempfile::tempdir().unwrap();
    let env = map(
        &[
            ("WORKPLACE_ENV", "production"),
            ("WORKPLACE_PG_USER", "harness"),
            ("WORKPLACE_PG_PASSWORD", "p@ss:w/rd #1"),
        ],
        dir.path(),
    );
    assert_eq!(
        env[DB_URL_KEY],
        "postgres://harness:p%40ss%3Aw%2Frd%20%231@127.0.0.1:5432/harness"
    );
}

#[test]
fn the_host_port_and_database_come_from_the_variables_when_given() {
    let dir = tempfile::tempdir().unwrap();
    let env = map(
        &[
            ("WORKPLACE_PG_USER", "h"),
            ("WORKPLACE_PG_PASSWORD", "pw"),
            ("WORKPLACE_PG_HOST", "postgres"),
            ("WORKPLACE_PG_PORT", "5433"),
            ("WORKPLACE_PG_DB", "wrapt_dev"),
        ],
        dir.path(),
    );
    assert_eq!(env[DB_URL_KEY], "postgres://h:pw@postgres:5433/wrapt_dev");
}

#[test]
fn the_derived_url_can_come_from_the_dotenv() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "WORKPLACE_PG_USER=harness\nWORKPLACE_PG_PASSWORD=secret-1\n",
    );
    let env = map(&[], dir.path());
    assert_eq!(
        env[DB_URL_KEY],
        "postgres://harness:secret-1@127.0.0.1:5432/harness"
    );
}

#[test]
fn an_explicit_database_url_is_kept() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "WORKPLACE_PG_USER=a\nWORKPLACE_PG_PASSWORD=b\n");
    let env = map(&[(DB_URL_KEY, "postgres://x:y@db.example/z")], dir.path());
    assert_eq!(env[DB_URL_KEY], "postgres://x:y@db.example/z");
    // One from the file is kept too.
    write_env(
        dir.path(),
        "WORKPLACE__DB__URL=postgres://f:g@db.example/h\n",
    );
    let env = map(
        &[("WORKPLACE_PG_USER", "a"), ("WORKPLACE_PG_PASSWORD", "b")],
        dir.path(),
    );
    assert_eq!(env[DB_URL_KEY], "postgres://f:g@db.example/h");
}

#[test]
fn nothing_is_derived_without_both_the_user_and_the_password() {
    let dir = tempfile::tempdir().unwrap();
    let env = map(
        &[("WORKPLACE_ENV", "production"), ("WORKPLACE_PG_USER", "u")],
        dir.path(),
    );
    assert!(!env.contains_key(DB_URL_KEY));
}

#[test]
fn a_malformed_dotenv_is_an_error_that_shows_no_value() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "GOOD=1\nthis line has a top-secret-9 value and no equals\n",
    );
    let err = environment_from(process(&[]), dir.path()).unwrap_err();
    assert!(matches!(err, EnvError::DotEnv { line: 2, .. }), "{err:?}");
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains("top-secret-9"), "{shown}");
}

const S3_KEYS: [&str; 6] = [
    "WRAPT__FILES__S3__ENDPOINT",
    "WRAPT__FILES__S3__PUBLIC_ENDPOINT",
    "WRAPT__FILES__S3__REGION",
    "WRAPT__FILES__S3__FORCE_PATH_STYLE",
    "WRAPT__FILES__S3__ACCESS_KEY_ID",
    "WRAPT__FILES__S3__SECRET_ACCESS_KEY",
];

#[test]
fn the_store_settings_are_derived_from_the_garage_variables_in_the_dotenv() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "WORKPLACE_S3_ACCESS_KEY=GK0example\nWORKPLACE_S3_SECRET_KEY=secret-s3-1\nWORKPLACE_S3_PORT=1164\n",
    );
    let env = map(&[], dir.path());
    assert_eq!(env["WRAPT__FILES__S3__ENDPOINT"], "http://127.0.0.1:1164");
    assert_eq!(
        env["WRAPT__FILES__S3__PUBLIC_ENDPOINT"],
        "http://127.0.0.1:1164"
    );
    assert_eq!(env["WRAPT__FILES__S3__REGION"], "garage");
    assert_eq!(env["WRAPT__FILES__S3__FORCE_PATH_STYLE"], "true");
    assert_eq!(env["WRAPT__FILES__S3__ACCESS_KEY_ID"], "GK0example");
    assert_eq!(env["WRAPT__FILES__S3__SECRET_ACCESS_KEY"], "secret-s3-1");

    // The port defaults to 3900, and process variables work as well as the file.
    let bare = tempfile::tempdir().unwrap();
    let env = map(
        &[
            ("WORKPLACE_S3_ACCESS_KEY", "GK0example"),
            ("WORKPLACE_S3_SECRET_KEY", "secret-s3-1"),
        ],
        bare.path(),
    );
    assert_eq!(env["WRAPT__FILES__S3__ENDPOINT"], "http://127.0.0.1:3900");
}

#[test]
fn nothing_is_derived_for_the_store_without_both_keys() {
    let dir = tempfile::tempdir().unwrap();
    for pairs in [
        vec![],
        vec![("WORKPLACE_S3_ACCESS_KEY", "GK0example")],
        vec![("WORKPLACE_S3_SECRET_KEY", "secret-s3-1")],
    ] {
        let env = map(&pairs, dir.path());
        for key in S3_KEYS {
            assert!(!env.contains_key(key), "{key} with {pairs:?}");
        }
    }
}

#[test]
fn nothing_is_derived_for_the_store_outside_development() {
    let dir = tempfile::tempdir().unwrap();
    let env = map(
        &[
            ("WORKPLACE_ENV", "production"),
            ("WORKPLACE_S3_ACCESS_KEY", "GK0example"),
            ("WORKPLACE_S3_SECRET_KEY", "secret-s3-1"),
        ],
        dir.path(),
    );
    for key in S3_KEYS {
        assert!(!env.contains_key(key), "{key}");
    }
}

#[test]
fn explicit_store_settings_win_over_the_derived_ones() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "WORKPLACE_S3_ACCESS_KEY=GK0example\nWORKPLACE_S3_SECRET_KEY=secret-s3-1\nWORKPLACE__FILES__S3__REGION=from-file\n",
    );
    let env = map(
        &[("WRAPT__FILES__S3__ENDPOINT", "http://garage.example:3900")],
        dir.path(),
    );
    assert_eq!(
        env["WRAPT__FILES__S3__ENDPOINT"],
        "http://garage.example:3900"
    );
    assert_eq!(env["WRAPT__FILES__S3__REGION"], "from-file");
    // The rest is still derived.
    assert_eq!(env["WRAPT__FILES__S3__ACCESS_KEY_ID"], "GK0example");
}
const SMTP_PORT_KEY: &str = "WRAPT__MAIL__SMTP__PORT";

#[test]
fn the_smtp_port_is_derived_from_dotenv_in_development() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "WORKPLACE_SMTP_PORT=2525\n");
    assert_eq!(map(&[], dir.path())[SMTP_PORT_KEY], "2525");
    assert_eq!(
        map(&[("WORKPLACE_ENV", "development")], dir.path())[SMTP_PORT_KEY],
        "2525"
    );
    // Like reading .env, derivation uses the environment chosen by the process.
    write_env(
        dir.path(),
        "WORKPLACE_ENV=production\nWORKPLACE_SMTP_PORT=2525\n",
    );
    assert_eq!(map(&[], dir.path())[SMTP_PORT_KEY], "2525");
}

#[test]
fn an_explicit_smtp_port_wins_over_derivation_and_dotenv() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "WORKPLACE_SMTP_PORT=2525\nWORKPLACE__MAIL__SMTP__PORT=2526\n",
    );
    assert_eq!(map(&[], dir.path())[SMTP_PORT_KEY], "2526");
    assert_eq!(
        map(&[(SMTP_PORT_KEY, "2527")], dir.path())[SMTP_PORT_KEY],
        "2527"
    );
}

#[test]
fn no_smtp_port_is_derived_outside_development() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "WORKPLACE_SMTP_PORT=2525\n");
    let env = map(
        &[
            ("WORKPLACE_ENV", "production"),
            ("WORKPLACE_SMTP_PORT", "2526"),
        ],
        dir.path(),
    );
    assert!(!env.contains_key(SMTP_PORT_KEY));
}

#[test]
fn an_invalid_or_missing_compose_smtp_port_derives_nothing() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "");
    assert!(!map(&[], dir.path()).contains_key(SMTP_PORT_KEY));
    for value in ["smtp", "0", "65536", "-1", ""] {
        let env = map(&[("WORKPLACE_SMTP_PORT", value)], dir.path());
        assert!(!env.contains_key(SMTP_PORT_KEY), "{value}");
    }
}

const AI_KEY: &str = "WRAPT__AI__ANTHROPIC__API_KEY";
const FAKE_AI_KEY: &str = "sk-ant-test-fake-0000";

#[test]
fn the_ai_key_is_derived_from_process_or_dotenv_in_development() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "ANTHROPIC_API_KEY=sk-ant-test-fake-0000\n");
    assert_eq!(map(&[], dir.path())[AI_KEY], FAKE_AI_KEY);
    assert_eq!(
        map(
            &[
                ("WORKPLACE_ENV", "development"),
                ("ANTHROPIC_API_KEY", "process-fake")
            ],
            dir.path()
        )[AI_KEY],
        "process-fake"
    );
}

#[test]
fn an_explicit_ai_key_even_empty_wins_over_derivation() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "ANTHROPIC_API_KEY=sk-ant-test-fake-0000\nWORKPLACE__AI__ANTHROPIC__API_KEY=file-fake\n",
    );
    assert_eq!(map(&[], dir.path())[AI_KEY], "file-fake");
    for explicit in ["process-fake", ""] {
        assert_eq!(map(&[(AI_KEY, explicit)], dir.path())[AI_KEY], explicit);
    }
}

#[test]
fn no_ai_key_is_derived_outside_development() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "ANTHROPIC_API_KEY=sk-ant-test-fake-0000\n");
    for name in ["production", "staging"] {
        let env = map(
            &[("WORKPLACE_ENV", name), ("ANTHROPIC_API_KEY", FAKE_AI_KEY)],
            dir.path(),
        );
        assert!(!env.contains_key(AI_KEY));
        assert_eq!(
            map(
                &[("WORKPLACE_ENV", name), (AI_KEY, FAKE_AI_KEY)],
                dir.path()
            )[AI_KEY],
            FAKE_AI_KEY
        );
    }
}

const CH_KEYS: [&str; 3] = [
    "WRAPT__CLICKHOUSE__URL",
    "WRAPT__CLICKHOUSE__USER",
    "WRAPT__CLICKHOUSE__PASSWORD",
];

#[test]
fn the_clickhouse_section_is_derived_from_the_analytics_variables_in_the_dotenv() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "WORKPLACE_CH_PASSWORD=ch-secret-1\nWORKPLACE_CH_PORT=1174\nWORKPLACE_CH_USER=analyst\n",
    );
    let env = map(&[], dir.path());
    assert_eq!(env["WRAPT__CLICKHOUSE__URL"], "http://127.0.0.1:1174");
    assert_eq!(env["WRAPT__CLICKHOUSE__USER"], "analyst");
    assert_eq!(env["WRAPT__CLICKHOUSE__PASSWORD"], "ch-secret-1");

    // The port defaults to 8123 and the user to `wrapt`; process variables work as well.
    let bare = tempfile::tempdir().unwrap();
    let env = map(&[("WORKPLACE_CH_PASSWORD", "ch-secret-1")], bare.path());
    assert_eq!(env["WRAPT__CLICKHOUSE__URL"], "http://127.0.0.1:8123");
    assert_eq!(env["WRAPT__CLICKHOUSE__USER"], "harness");
}

#[test]
fn nothing_is_derived_for_clickhouse_without_a_password() {
    let dir = tempfile::tempdir().unwrap();
    for pairs in [
        vec![],
        vec![("WORKPLACE_CH_PASSWORD", "")],
        vec![
            ("WORKPLACE_CH_PORT", "1174"),
            ("WORKPLACE_CH_USER", "analyst"),
        ],
    ] {
        let env = map(&pairs, dir.path());
        for key in CH_KEYS {
            assert!(!env.contains_key(key), "{key} with {pairs:?}");
        }
    }
}

#[test]
fn nothing_is_derived_for_clickhouse_outside_development() {
    let dir = tempfile::tempdir().unwrap();
    let env = map(
        &[
            ("WORKPLACE_ENV", "production"),
            ("WORKPLACE_CH_PASSWORD", "ch-secret-1"),
        ],
        dir.path(),
    );
    for key in CH_KEYS {
        assert!(!env.contains_key(key), "{key}");
    }
}

#[test]
fn an_explicit_clickhouse_url_wins_even_when_empty() {
    let dir = tempfile::tempdir().unwrap();
    let env = map(
        &[
            ("WORKPLACE_CH_PASSWORD", "ch-secret-1"),
            ("WORKPLACE__CLICKHOUSE__URL", "http://ch.example:8123"),
        ],
        dir.path(),
    );
    assert_eq!(env["WRAPT__CLICKHOUSE__URL"], "http://ch.example:8123");
    assert!(!env.contains_key("WRAPT__CLICKHOUSE__PASSWORD"));

    // Compose passes an empty URL when ClickHouse is not set up: that stays "not configured".
    write_env(dir.path(), "WORKPLACE_CH_PASSWORD=ch-secret-1\n");
    let env = map(&[("WORKPLACE__CLICKHOUSE__URL", "")], dir.path());
    assert_eq!(env["WRAPT__CLICKHOUSE__URL"], "");
    assert!(!env.contains_key("WRAPT__CLICKHOUSE__PASSWORD"));
}

#[test]
fn old_process_names_work_and_the_new_name_wins() {
    let dir = tempfile::tempdir().unwrap();
    let env = map(
        &[
            ("HARNESS_PG_USER", "harness"),
            ("HARNESS_PG_PASSWORD", "old-secret"),
            ("HARNESS_PG_DB", "olddb"),
            ("WORKPLACE_PG_DB", "newdb"),
        ],
        dir.path(),
    );
    assert_eq!(
        env[DB_URL_KEY],
        "postgres://harness:old-secret@127.0.0.1:5432/newdb"
    );
    let env = map(
        &[("HARNESS__DB__URL", "postgres://old.example/x")],
        dir.path(),
    );
    assert_eq!(env[DB_URL_KEY], "postgres://old.example/x");
    let env = map(
        &[
            ("HARNESS__DB__URL", "postgres://old.example/x"),
            ("WORKPLACE__DB__URL", "postgres://new.example/x"),
        ],
        dir.path(),
    );
    assert_eq!(env[DB_URL_KEY], "postgres://new.example/x");
}

#[test]
fn old_names_in_the_dotenv_work() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "HARNESS_PG_USER=harness\nHARNESS_PG_PASSWORD=pw\nHARNESS_CH_PASSWORD=chpw\nHARNESS_SMTP_PORT=1025\n",
    );
    let env = map(&[], dir.path());
    assert_eq!(
        env[DB_URL_KEY],
        "postgres://harness:pw@127.0.0.1:5432/harness"
    );
    assert_eq!(env["WRAPT__CLICKHOUSE__PASSWORD"], "chpw");
    assert_eq!(env["WRAPT__MAIL__SMTP__PORT"], "1025");
}

#[test]
fn a_new_name_in_the_process_beats_an_old_one_in_the_dotenv() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "HARNESS_PG_DB=olddb\nHARNESS_PG_USER=u\nHARNESS_PG_PASSWORD=p\n",
    );
    let env = map(&[("WORKPLACE_PG_DB", "newdb")], dir.path());
    assert!(env[DB_URL_KEY].ends_with("/newdb"), "{}", env[DB_URL_KEY]);
}

#[test]
fn an_old_environment_name_selects_production() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "FROM_DOTENV=yes\n");
    let env = map(&[("HARNESS_ENV", "production")], dir.path());
    assert!(!env.contains_key("FROM_DOTENV"));
}

#[test]
fn wrapt_names_derive_the_database_url_and_beat_older_generations() {
    let dir = tempfile::tempdir().unwrap();
    let env = map(
        &[
            ("WRAPT_PG_USER", "wu"),
            ("WRAPT_PG_PASSWORD", "wpw"),
            ("WORKPLACE_PG_USER", "ku"),
            ("WORKPLACE_PG_PASSWORD", "kpw"),
            ("HARNESS_PG_DB", "hdb"),
            ("WORKPLACE_PG_DB", "kdb"),
        ],
        dir.path(),
    );
    assert_eq!(env[DB_URL_KEY], "postgres://wu:wpw@127.0.0.1:5432/kdb");
}

#[test]
fn wrapt_names_in_the_dotenv_and_the_process_reach_the_present_readers() {
    let dir = tempfile::tempdir().unwrap();
    write_env(
        dir.path(),
        "WRAPT_PG_USER=u\nWRAPT_PG_PASSWORD=p\nWRAPT_CH_PASSWORD=chpw\nWRAPT_SMTP_PORT=1025\n",
    );
    let env = map(&[("WRAPT__AI__ANTHROPIC__API_KEY", "k")], dir.path());
    assert_eq!(env[DB_URL_KEY], "postgres://u:p@127.0.0.1:5432/harness");
    assert_eq!(env["WRAPT__CLICKHOUSE__PASSWORD"], "chpw");
    assert_eq!(env["WRAPT__MAIL__SMTP__PORT"], "1025");
    assert_eq!(env["WRAPT__AI__ANTHROPIC__API_KEY"], "k");
}

#[test]
fn a_wrapt_environment_name_selects_production() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), "FROM_DOTENV=yes\n");
    let env = map(
        &[
            ("WRAPT_ENV", "production"),
            ("WORKPLACE_ENV", "development"),
        ],
        dir.path(),
    );
    assert!(!env.contains_key("FROM_DOTENV"));
}

#[test]
fn wrapt_names_are_read_silently_and_harness_names_warn() {
    use wrapt_core::legacy_env::{WARN_WORKPLACE, warn_with};
    let dir = tempfile::tempdir().unwrap();
    let env = map(
        &[
            ("WORKPLACE_PG_USER", "u"),
            ("WORKPLACE_PG_PASSWORD", "p"),
            ("HARNESS_PG_HOST", "127.0.0.9"),
        ],
        dir.path(),
    );
    assert!(env[DB_URL_KEY].contains("@127.0.0.9:"));
    // The probe is true when nothing recorded a warning for the name.
    assert_eq!(warn_with("WORKPLACE_PG_USER", true), !WARN_WORKPLACE);
    assert_eq!(warn_with("WORKPLACE_PG_PASSWORD", true), !WARN_WORKPLACE);
    assert!(!warn_with("HARNESS_PG_HOST", true), "HARNESS did not warn");
}

// ---- WR2 follow-ups (ADR-0124): derived names are the current (Wrapt) spellings ----

/// A `.env` of the owner's shape: only `WRAPT_` and `WRAPT__` names (fictional values).
const WRAPT_ONLY_DOTENV: &str = "\
WRAPT_PG_USER=wrapt
WRAPT_PG_PASSWORD=pg-secret-1
WRAPT_PG_DB=wrapt_dev
WRAPT_S3_ACCESS_KEY=GK0example
WRAPT_S3_SECRET_KEY=secret-s3-1
WRAPT_S3_RPC_SECRET=rpc-secret-1
WRAPT_S3_ADMIN_TOKEN=admin-token-1
WRAPT_S3_BUCKET=wrapt-files
WRAPT__THREADS__SEAT_KEY=seat-key-1
WRAPT__CONSOLE__SSH__CA_KEY=ca-key-1
WRAPT__SERVER__SANDBOX_LISTEN=127.0.0.1:9001
ANTHROPIC_API_KEY=sk-ant-test-fake-0000
";

/// The derived keys (after the prefix) and their values for [`WRAPT_ONLY_DOTENV`].
const DERIVED: [(&str, &str); 4] = [
    (
        "__DB__URL",
        "postgres://wrapt:pg-secret-1@127.0.0.1:5432/wrapt_dev",
    ),
    ("__FILES__S3__ENDPOINT", "http://127.0.0.1:3900"),
    ("__FILES__S3__ACCESS_KEY_ID", "GK0example"),
    ("__AI__ANTHROPIC__API_KEY", "sk-ant-test-fake-0000"),
];

/// The `PREFIX__X` keys the configuration loader would warn about: an older-generation name with
/// no newer spelling in the map (the rule of `Loader::warn_legacy_keys`).
fn deprecated_double_keys(env: &HashMap<String, String>) -> Vec<String> {
    let mut out: Vec<String> = env
        .keys()
        .filter(|key| {
            let spellings = wrapt_core::legacy_env::spellings(key);
            let position = spellings.iter().position(|s| s == *key).unwrap_or(0);
            position > 0
                && spellings[0].contains("__")
                && !spellings[..position].iter().any(|s| env.contains_key(s))
        })
        .cloned()
        .collect();
    out.sort();
    out
}

/// [`WRAPT_ONLY_DOTENV`] with the `WRAPT` prefix replaced by `prefix`.
fn dotenv_of(prefix: &str) -> String {
    WRAPT_ONLY_DOTENV
        .lines()
        .map(|line| match line.strip_prefix("WRAPT") {
            Some(rest) => format!("{prefix}{rest}\n"),
            None => format!("{line}\n"),
        })
        .collect()
}

#[test]
fn a_wrapt_only_dotenv_derives_wrapt_keys_and_nothing_is_deprecated() {
    let dir = tempfile::tempdir().unwrap();
    write_env(dir.path(), WRAPT_ONLY_DOTENV);
    let env = map(&[], dir.path());
    for (suffix, value) in DERIVED {
        assert_eq!(env[&format!("WRAPT{suffix}")], value, "{suffix}");
    }
    assert_eq!(deprecated_double_keys(&env), Vec::<String>::new());
}

#[test]
fn an_older_only_dotenv_derives_the_same_wrapt_keys_and_warns_once_per_name() {
    for prefix in ["WORKPLACE", "HARNESS"] {
        let dir = tempfile::tempdir().unwrap();
        write_env(dir.path(), &dotenv_of(prefix));
        let env = map(&[], dir.path());
        for (suffix, value) in DERIVED {
            assert_eq!(env[&format!("WRAPT{suffix}")], value, "{prefix}{suffix}");
        }
        assert_eq!(deprecated_double_keys(&env), Vec::<String>::new());
        // The older name that the file supplied warned already (once for the life of the
        // process); the probe is false when a warning was recorded.
        let name = format!("{prefix}_S3_RPC_SECRET");
        assert!(
            !wrapt_core::legacy_env::warn_with(&name, true),
            "{name} did not warn"
        );
    }
}

#[test]
fn an_explicit_older_database_url_wins_over_the_derived_one() {
    for prefix in ["WORKPLACE", "HARNESS"] {
        let dir = tempfile::tempdir().unwrap();
        write_env(
            dir.path(),
            &format!("{WRAPT_ONLY_DOTENV}{prefix}__DB__URL=postgres://f:g@db.example/h\n"),
        );
        let env = map(&[], dir.path());
        assert_eq!(
            env["WRAPT__DB__URL"], "postgres://f:g@db.example/h",
            "{prefix}"
        );
    }
}
