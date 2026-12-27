//! Where the settings come from: flags, the environment, the token store.

use std::collections::BTreeMap;
use std::io::IsTerminal;
use std::sync::Arc;
use std::time::Duration;

use clap::ValueEnum;
use url::Url;

use crate::exit::CliError;
use crate::store::{Secret, TokenStore};

/// The server when nothing else names one (the default listener of `wrapt-server`).
pub const DEFAULT_SERVER: &str = "http://127.0.0.1:8080";

/// How long `auth login` waits for the browser (5 minutes).
pub const LOGIN_TIMEOUT: Duration = Duration::from_secs(300);

/// The output format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Format {
    /// Aligned columns for whoami, get, links and tools list; JSON for everything else.
    Table,
    /// The JSON document, pretty-printed.
    Json,
    /// One compact JSON line per item of a list-shaped result, one line otherwise.
    Ndjson,
    /// Markdown where a command has some (`threads brief`, `admin privacy ropa`), a table
    /// elsewhere. Also spelled `markdown`.
    #[value(alias = "markdown")]
    Md,
}

impl Format {
    fn parse(text: &str) -> Option<Self> {
        Self::from_str(text, true).ok()
    }
}

/// Opens a page in the user's browser.
pub trait Browser: Send + Sync {
    /// Opens `url`.
    ///
    /// # Errors
    /// A message when the browser cannot be started.
    fn open(&self, url: &str) -> Result<(), String>;
}

/// The system browser, through the `open` crate.
#[derive(Debug, Clone, Copy)]
pub struct SystemBrowser;

impl Browser for SystemBrowser {
    fn open(&self, url: &str) -> Result<(), String> {
        open::that_detached(url).map_err(|e| e.to_string())
    }
}

/// What the process was started with: variables, terminal, browser and the login timeout.
#[derive(Clone)]
pub struct Env {
    vars: BTreeMap<String, String>,
    /// Whether stdout is a terminal (decides the default format).
    pub stdout_tty: bool,
    /// How `auth login` opens the authorization page.
    pub browser: Arc<dyn Browser>,
    /// How long `auth login` waits for the callback.
    pub login_timeout: Duration,
}

impl std::fmt::Debug for Env {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The variables may hold WRAPT_TOKEN: only their names are shown.
        f.debug_struct("Env")
            .field("vars", &self.vars.keys().collect::<Vec<_>>())
            .field("stdout_tty", &self.stdout_tty)
            .field("login_timeout", &self.login_timeout)
            .finish_non_exhaustive()
    }
}

impl Env {
    /// The process environment, a real terminal check and the system browser.
    #[must_use]
    pub fn from_process() -> Self {
        Self::from_vars(std::env::vars()).with_terminal()
    }

    /// An environment of the variables `vars` that the CLI reads: those of any product-name
    /// generation (`WRAPT_`, `WORKPLACE_`, `HARNESS_`) and a few system ones.
    #[must_use]
    pub fn from_vars<K: Into<String>, V: Into<String>>(
        vars: impl IntoIterator<Item = (K, V)>,
    ) -> Self {
        Self {
            vars: vars
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .filter(|(k, _)| {
                    wrapt_core::legacy_env::PREFIXES
                        .iter()
                        .any(|p| k.starts_with(&format!("{p}_")))
                        || matches!(k.as_str(), "HOME" | "XDG_CONFIG_HOME" | "LIMACTL")
                })
                .collect(),
            stdout_tty: false,
            browser: Arc::new(SystemBrowser),
            login_timeout: LOGIN_TIMEOUT,
        }
    }

    fn with_terminal(mut self) -> Self {
        self.stdout_tty = std::io::stdout().is_terminal();
        self
    }

    /// No variables, not a terminal, the system browser. Tests build on this.
    #[must_use]
    pub fn empty() -> Self {
        Self {
            vars: BTreeMap::new(),
            stdout_tty: false,
            browser: Arc::new(SystemBrowser),
            login_timeout: LOGIN_TIMEOUT,
        }
    }

    /// Sets a variable.
    #[must_use]
    pub fn with_var(mut self, name: &str, value: &str) -> Self {
        self.vars.insert(name.to_owned(), value.to_owned());
        self
    }

    /// Sets the terminal flag.
    #[must_use]
    pub fn with_tty(mut self, tty: bool) -> Self {
        self.stdout_tty = tty;
        self
    }

    /// Sets the browser.
    #[must_use]
    pub fn with_browser(mut self, browser: Arc<dyn Browser>) -> Self {
        self.browser = browser;
        self
    }

    /// Sets the login timeout.
    #[must_use]
    pub fn with_login_timeout(mut self, timeout: Duration) -> Self {
        self.login_timeout = timeout;
        self
    }

    /// A non-empty variable.
    #[must_use]
    pub fn var(&self, name: &str) -> Option<&str> {
        // The pre-rename `HARNESS_` spelling is the fallback (ADR-0113, removed in RN2).
        wrapt_core::legacy_env::lookup(name, |n| {
            self.vars
                .get(n)
                .map(String::as_str)
                .filter(|v| !v.is_empty())
        })
    }
}

/// The server the commands talk to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// The origin, without a trailing slash: `http://127.0.0.1:8080`.
    pub origin: String,
    url: Url,
}

impl Server {
    /// Parses a server address; only the origin counts.
    ///
    /// # Errors
    /// [`CliError`] (exit 2) when the text is not an `http` or `https` URL with a host.
    pub fn parse(text: &str) -> Result<Self, CliError> {
        let bad = |why: &str| CliError::usage(format!("the server address `{text}` {why}"));
        let url = Url::parse(text).map_err(|_| bad("is not a URL"))?;
        if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
            return Err(bad("must be an http or https URL with a host"));
        }
        let origin = url.origin().ascii_serialization();
        let url = Url::parse(&origin).map_err(|_| bad("is not a URL"))?;
        Ok(Self { origin, url })
    }

    /// `<origin><path>`.
    ///
    /// The joined address must keep the server's origin: a path that `Url::join` reads as another
    /// host (`//host`, `/\host`) is refused, so no credential can follow it elsewhere.
    ///
    /// # Errors
    /// [`CliError`] (exit 2) when `path` cannot be joined or leaves the server's origin.
    pub fn join(&self, path: &str) -> Result<Url, CliError> {
        let bad = || CliError::usage(format!("`{path}` is not a valid path on the server"));
        let joined = self.url.join(path).map_err(|_| bad())?;
        if joined.origin() != self.url.origin() {
            return Err(bad());
        }
        Ok(joined)
    }
}

/// `--server`, else `WRAPT_URL`, else the default.
///
/// # Errors
/// [`CliError`] when the chosen address is invalid.
pub fn resolve_server(flag: Option<&str>, env: &Env) -> Result<Server, CliError> {
    Server::parse(
        flag.or_else(|| env.var("WRAPT_URL"))
            .unwrap_or(DEFAULT_SERVER),
    )
}

/// `--format`, else `WRAPT_FORMAT`, else table on a terminal and JSON otherwise.
///
/// # Errors
/// [`CliError`] when `WRAPT_FORMAT` is not a format.
pub fn resolve_format(flag: Option<Format>, env: &Env) -> Result<Format, CliError> {
    if let Some(flag) = flag {
        return Ok(flag);
    }
    if let Some(text) = env.var("WRAPT_FORMAT") {
        return Format::parse(text).ok_or_else(|| {
            CliError::usage(format!(
                "WRAPT_FORMAT `{text}` is not one of table, json, ndjson, md"
            ))
        });
    }
    Ok(if env.stdout_tty {
        Format::Table
    } else {
        Format::Json
    })
}

/// `WRAPT_TOKEN`, else the store's entry for the server's origin, else none.
///
/// # Errors
/// [`CliError`] when the store fails.
pub fn resolve_token(
    env: &Env,
    store: &dyn TokenStore,
    server: &Server,
) -> Result<Option<Secret>, CliError> {
    if let Some(token) = env.var("WRAPT_TOKEN") {
        return Ok(Some(Secret::new(token)));
    }
    store.get(&server.origin)
}

/// `--project`, else `WRAPT_PROJECT`, else nothing: the scope is sent only when one is named.
#[must_use]
pub fn resolve_project(flag: Option<&str>, env: &Env) -> Option<String> {
    flag.filter(|v| !v.is_empty())
        .or_else(|| env.var("WRAPT_PROJECT"))
        .map(str::to_owned)
}
