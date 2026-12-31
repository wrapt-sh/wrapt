//! Finding the Postgres server tests run against (plan D8).

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use sqlx::postgres::PgConnectOptions;

use crate::TestKitError;

/// The setting that names a superuser URL to a maintenance database such as `/postgres`.
pub const URL_VAR: &str = "WRAPT_TEST_DATABASE_URL";
/// The setting that keeps a test's database even when the test passes.
pub const KEEP_VAR: &str = "WRAPT_TEST_KEEP_DB";
/// The setting that gives tests the database of a server without our plugins (`1`): the schemas
/// of the plugins that are not core are not in it. The tests of that build set it.
pub const CORE_ONLY_VAR: &str = "WRAPT_TEST_CORE_ONLY";
const USER_VAR: &str = "WRAPT_PG_USER";
const PASSWORD_VAR: &str = "WRAPT_PG_PASSWORD";
const PORT_VAR: &str = "WRAPT_PG_PORT";

/// The settings the kit reads: environment variables and the text of the workspace `.env`.
/// Tests build one from a map instead of touching the process environment.
///
/// `Debug` prints only the names of the keys present, never a value or the `.env` text.
#[derive(Clone, Default)]
pub struct TestEnv {
    vars: BTreeMap<String, String>,
    dotenv: Option<String>,
}

impl fmt::Debug for TestEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TestEnv")
            .field("keys", &self.vars.keys().collect::<Vec<_>>())
            .field("dotenv", &self.dotenv.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl TestEnv {
    /// An environment from a map and optional `.env` text.
    #[must_use]
    pub fn new(vars: BTreeMap<String, String>, dotenv: Option<String>) -> Self {
        Self { vars, dotenv }
    }

    /// The process environment (only the keys the kit reads) and `<workspace>/.env` when present.
    #[must_use]
    pub fn from_process() -> Self {
        let vars = [
            URL_VAR,
            KEEP_VAR,
            CORE_ONLY_VAR,
            USER_VAR,
            PASSWORD_VAR,
            PORT_VAR,
        ]
        .into_iter()
        .filter_map(|k| wrapt_core::legacy_env::var(k).map(|v| (k.to_owned(), v)))
        .collect();
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).ancestors().nth(3);
        let dotenv = root.and_then(|r| std::fs::read_to_string(r.join(".env")).ok());
        Self { vars, dotenv }
    }

    /// The same environment with one more variable.
    #[must_use]
    pub fn with_var(mut self, key: &str, value: &str) -> Self {
        self.vars.insert(key.to_owned(), value.to_owned());
        self
    }

    /// A variable from the environment map only.
    pub(crate) fn var(&self, key: &str) -> Option<&str> {
        // The pre-rename `HARNESS_` spelling is the fallback (ADR-0113, removed in RN2).
        wrapt_core::legacy_env::lookup(key, |k| {
            self.vars
                .get(k)
                .map(String::as_str)
                .filter(|v| !v.is_empty())
        })
    }

    /// A variable from the environment map, else from the `.env` text.
    fn var_or_dotenv(&self, key: &str) -> Option<String> {
        let from_map = |k: &str| {
            self.vars
                .get(k)
                .cloned()
                .or_else(|| self.dotenv.as_deref().and_then(|t| dotenv_value(t, k)))
                .filter(|v| !v.is_empty())
        };
        // The pre-rename `HARNESS_` spelling is the fallback (ADR-0113, removed in RN2).
        wrapt_core::legacy_env::lookup(key, from_map)
    }

    /// Whether a test's database is the core's alone (`WRAPT_TEST_CORE_ONLY=1`).
    pub(crate) fn core_only(&self) -> bool {
        self.var(CORE_ONLY_VAR) == Some("1")
    }

    /// Whether keep-mode is on (`WRAPT_TEST_KEEP_DB=1`).
    pub(crate) fn keep_db(&self) -> bool {
        self.var(KEEP_VAR) == Some("1")
    }
}

/// The value of `key` in `.env` text: `KEY=value` lines, an optional `export `, surrounding
/// whitespace and one pair of quotes trimmed; comments and other keys ignored.
fn dotenv_value(text: &str, key: &str) -> Option<String> {
    text.lines().find_map(|line| {
        let line = line.trim();
        if line.starts_with('#') {
            return None;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let (k, v) = line.split_once('=')?;
        if k.trim() != key {
            return None;
        }
        let v = v.trim();
        let unquoted = ['"', '\'']
            .iter()
            .find_map(|q| v.strip_prefix(*q).and_then(|r| r.strip_suffix(*q)))
            .unwrap_or(v);
        Some(unquoted.to_owned())
    })
}

/// Percent-encodes everything but unreserved characters, for a user name or password in a URL.
fn percent_encode(text: &str) -> String {
    use std::fmt::Write as _;
    text.bytes().fold(String::new(), |mut out, b| {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(b));
        } else {
            let _ = write!(out, "%{b:02X}");
        }
        out
    })
}

/// The Postgres server tests connect to, with credentials. `Debug` and `Display` never show the
/// password.
#[derive(Clone)]
pub struct ServerUrl {
    options: PgConnectOptions,
    /// The URL text with credentials (the setting, or built from the pieces); never printed.
    raw: String,
}

impl ServerUrl {
    /// Resolves the server per plan D8: `WRAPT_TEST_DATABASE_URL`, else `WRAPT_PG_USER`,
    /// `WRAPT_PG_PASSWORD` and `WRAPT_PG_PORT` (default 5432) on `127.0.0.1`, database
    /// `postgres`, each from the environment or the workspace `.env`.
    ///
    /// # Errors
    /// [`TestKitError::NoServer`] when neither is configured, [`TestKitError::InvalidSetting`]
    /// for an unusable URL or port (the value is not echoed).
    pub fn resolve(env: &TestEnv) -> Result<Self, TestKitError> {
        if let Some(url) = env.var(URL_VAR) {
            let options = PgConnectOptions::from_str(url)
                .map_err(|_| TestKitError::InvalidSetting { name: URL_VAR })?;
            return Ok(Self {
                options,
                raw: url.to_owned(),
            });
        }
        let user = env.var_or_dotenv(USER_VAR).ok_or(TestKitError::NoServer)?;
        let port = match env.var_or_dotenv(PORT_VAR) {
            Some(p) => p
                .parse::<u16>()
                .map_err(|_| TestKitError::InvalidSetting { name: PORT_VAR })?,
            None => 5432,
        };
        let mut options = PgConnectOptions::new()
            .host("127.0.0.1")
            .port(port)
            .username(&user)
            .database("postgres");
        let mut raw = format!("postgres://{}", percent_encode(&user));
        if let Some(password) = env.var_or_dotenv(PASSWORD_VAR) {
            options = options.password(&password);
            raw.push(':');
            raw.push_str(&percent_encode(&password));
        }
        raw.push_str(&format!("@127.0.0.1:{port}/postgres"));
        Ok(Self { options, raw })
    }

    /// Connection options for the maintenance database the URL names.
    #[must_use]
    pub fn options(&self) -> PgConnectOptions {
        self.options.clone()
    }

    /// Connection options for another database on the same server.
    #[must_use]
    pub fn options_for(&self, database: &str) -> PgConnectOptions {
        self.options.clone().database(database)
    }

    /// A URL for `database` **with** the password, for a child process's environment. Never print
    /// it.
    #[must_use]
    pub fn secret_url(&self, database: &str) -> String {
        let (without_query, query) = match self.raw.split_once('?') {
            Some((u, q)) => (u, Some(q)),
            None => (self.raw.as_str(), None),
        };
        let authority_start = without_query.find("://").map_or(0, |i| i + 3);
        let base = match without_query[authority_start..].find('/') {
            Some(i) => &without_query[..authority_start + i],
            None => without_query,
        };
        let mut url = format!("{base}/{database}");
        if let Some(q) = query {
            url.push('?');
            url.push_str(q);
        }
        url
    }

    /// A URL for `database` without the password, safe to print.
    #[must_use]
    pub fn display_url(&self, database: &str) -> String {
        format!(
            "postgres://{}@{}:{}/{}",
            self.options.get_username(),
            self.options.get_host(),
            self.options.get_port(),
            database
        )
    }
}

impl fmt::Debug for ServerUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ServerUrl")
            .field(
                "url",
                &self.display_url(self.options.get_database().unwrap_or("")),
            )
            .field("password", &"<redacted>")
            .finish()
    }
}

impl fmt::Display for ServerUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.display_url(self.options.get_database().unwrap_or("")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)], dotenv: Option<&str>) -> TestEnv {
        TestEnv::new(
            pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            dotenv.map(str::to_owned),
        )
    }

    #[test]
    fn url_variable_wins() {
        let s = ServerUrl::resolve(&env(
            &[
                (
                    URL_VAR,
                    "postgres://root:s3cret-pw@db.example:6543/postgres",
                ),
                (USER_VAR, "ignored"),
            ],
            None,
        ))
        .unwrap();
        assert_eq!(s.options().get_host(), "db.example");
        assert_eq!(s.options().get_port(), 6543);
        assert_eq!(s.options().get_username(), "root");
    }

    #[test]
    fn builds_from_pg_variables_with_defaults() {
        let s = ServerUrl::resolve(&env(&[(USER_VAR, "harness"), (PASSWORD_VAR, "pw-1")], None))
            .unwrap();
        let o = s.options();
        assert_eq!(
            (
                o.get_host(),
                o.get_port(),
                o.get_username(),
                o.get_database()
            ),
            ("127.0.0.1", 5432, "harness", Some("postgres"))
        );
        let s = ServerUrl::resolve(&env(
            &[
                (USER_VAR, "harness"),
                (PASSWORD_VAR, "pw-1"),
                (PORT_VAR, "55432"),
            ],
            None,
        ))
        .unwrap();
        assert_eq!(s.options().get_port(), 55432);
    }

    #[test]
    fn reads_the_dotenv_text() {
        let text = "# comment\nOTHER=1\nexport WRAPT_PG_USER=\"harness\"\nWRAPT_PG_PASSWORD='pw 2'\nWRAPT_PG_PORT = 6000\n";
        let s = ServerUrl::resolve(&env(&[], Some(text))).unwrap();
        assert_eq!(s.options().get_username(), "harness");
        assert_eq!(s.options().get_port(), 6000);
    }

    #[test]
    fn environment_beats_dotenv_per_key() {
        let text = "WRAPT_PG_USER=fromfile\nWRAPT_PG_PASSWORD=pw\n";
        let s = ServerUrl::resolve(&env(&[(USER_VAR, "fromenv")], Some(text))).unwrap();
        assert_eq!(s.options().get_username(), "fromenv");
    }

    #[test]
    fn old_harness_names_work_in_the_environment_and_the_dotenv() {
        let text = "HARNESS_PG_USER=fromfile\nHARNESS_PG_PASSWORD=pw\nHARNESS_PG_PORT=7000\n";
        let s = ServerUrl::resolve(&env(&[], Some(text))).unwrap();
        assert_eq!(s.options().get_username(), "fromfile");
        assert_eq!(s.options().get_port(), 7000);
        let s = ServerUrl::resolve(&env(&[("HARNESS_PG_USER", "oldenv")], Some(text))).unwrap();
        assert_eq!(s.options().get_username(), "oldenv");
        let s = ServerUrl::resolve(&env(
            &[("HARNESS_PG_USER", "oldenv"), (USER_VAR, "newenv")],
            Some(text),
        ))
        .unwrap();
        assert_eq!(s.options().get_username(), "newenv");
    }

    #[test]
    fn dotenv_ignores_other_keys() {
        assert_eq!(dotenv_value("WRAPT_PG_USERX=a\n", "WRAPT_PG_USER"), None);
        assert_eq!(dotenv_value("  # WRAPT_PG_USER=a\n", "WRAPT_PG_USER"), None);
    }

    #[test]
    fn neither_configured_names_the_dev_setup_doc() {
        let e = ServerUrl::resolve(&env(&[], Some("OTHER=1"))).unwrap_err();
        assert!(matches!(e, TestKitError::NoServer));
        assert!(e.to_string().contains("docs/dev-setup.md"));
    }

    #[test]
    fn bad_port_and_bad_url_are_invalid_settings_without_the_value() {
        let e =
            ServerUrl::resolve(&env(&[(USER_VAR, "h"), (PORT_VAR, "70000zz")], None)).unwrap_err();
        assert!(matches!(e, TestKitError::InvalidSetting { name: PORT_VAR }));
        assert!(!e.to_string().contains("70000zz"));
        let e = ServerUrl::resolve(&env(&[(URL_VAR, "not a url pw-secret")], None)).unwrap_err();
        assert!(!format!("{e} {e:?}").contains("pw-secret"));
    }

    #[test]
    fn the_password_never_shows() {
        let s = ServerUrl::resolve(&env(
            &[(
                URL_VAR,
                "postgres://root:s3cret-pw@db.example:6543/postgres",
            )],
            None,
        ))
        .unwrap();
        for text in [format!("{s:?}"), s.to_string(), s.display_url("t_x")] {
            assert!(!text.contains("s3cret-pw"), "{text}");
        }
        assert_eq!(s.display_url("t_x"), "postgres://root@db.example:6543/t_x");
        let s =
            ServerUrl::resolve(&env(&[(USER_VAR, "h"), (PASSWORD_VAR, "pw-777")], None)).unwrap();
        assert!(!format!("{s:?}{s}").contains("pw-777"));
    }

    #[test]
    fn debug_output_shows_key_names_only() {
        let e = env(
            &[
                (PASSWORD_VAR, "pw-in-the-map"),
                (
                    URL_VAR,
                    "postgres://root:url-secret@db.example:6543/postgres",
                ),
            ],
            Some("OTHER_TOKEN=dotenv-secret\nWRAPT_PG_PASSWORD=dotenv-pw\n"),
        );
        let text = format!("{e:?} {e:#?}");
        for secret in [
            "pw-in-the-map",
            "url-secret",
            "dotenv-secret",
            "dotenv-pw",
            "OTHER_TOKEN",
        ] {
            assert!(!text.contains(secret), "{secret} in {text}");
        }
        assert!(
            text.contains(PASSWORD_VAR) && text.contains(URL_VAR),
            "{text}"
        );
    }

    #[test]
    fn keep_mode_reads_the_injected_map() {
        assert!(env(&[(KEEP_VAR, "1")], None).keep_db());
        assert!(!env(&[(KEEP_VAR, "0")], None).keep_db());
        assert!(!env(&[], None).keep_db());
    }

    #[test]
    fn the_secret_url_swaps_the_database_and_keeps_credentials() {
        let url = ServerUrl::resolve(&env(
            &[(
                URL_VAR,
                "postgres://harness:p%40ss@127.0.0.1:55432/postgres?sslmode=disable",
            )],
            None,
        ))
        .unwrap();
        assert_eq!(
            url.secret_url("t_abc"),
            "postgres://harness:p%40ss@127.0.0.1:55432/t_abc?sslmode=disable"
        );
        let url = ServerUrl::resolve(&env(
            &[
                ("WRAPT_PG_USER", "harness"),
                ("WRAPT_PG_PASSWORD", "a b/c"),
                ("WRAPT_PG_PORT", "5433"),
            ],
            None,
        ))
        .unwrap();
        assert_eq!(
            url.secret_url("t_abc"),
            "postgres://harness:a%20b%2Fc@127.0.0.1:5433/t_abc"
        );
        // Authority without a path.
        let url =
            ServerUrl::resolve(&env(&[(URL_VAR, "postgres://harness@127.0.0.1:1")], None)).unwrap();
        assert_eq!(url.secret_url("x"), "postgres://harness@127.0.0.1:1/x");
        // The display form never has the password.
        assert!(!url.display_url("x").contains(':') || !url.display_url("x").contains("a b"));
    }
}
