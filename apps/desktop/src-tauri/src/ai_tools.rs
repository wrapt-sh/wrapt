//! The AI tools on this computer, for setting up a Wrapt here (D5 and D6 of the local setup plan):
//! the one table of the tools threads can run, finding them, and Connect, which runs the tool's
//! own sign-in for Wrapt. No Tauri types.
//!
//! Every process is started here with `tokio::process`. Where the tools are looked for and what
//! runs them come from [`Config`], so the tests run fake scripts in place of `claude`, `codex`,
//! the login shell and `script`.
//!
//! The credentials:
//! - Claude Code: `claude setup-token` runs under a pseudo-terminal (`script`), as the person, so
//!   their browser opens; its long-lived token is read from the output.
//! - Codex: `codex login` with file storage writes `auth.json` into a private `CODEX_HOME` under
//!   `<app data>/setup-tmp/`; the app reads it, and the directory is deleted after every outcome
//!   and at every app start. The person's own `~/.codex` is never read or written.
//! - OpenCode (OV3b-1): its stored Anthropic and OpenAI API keys are copied. OpenCode 2.x is read
//!   with its own CLI, always with a private server (`auth list --format json --standalone`, then
//!   `auth export <anthropic|openai> --standalone`); OpenCode 1.x from its `auth.json`. Its
//!   database is never opened and nothing of it is changed. A sign-in it holds is never imported:
//!   it may pass through the parse buffer, but only an entry's type and an API key are read.
//!
//! Nothing here logs, prints or writes a credential: the value lives in a [`Secret`] until the
//! local Wrapt's setup page takes it.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio::process::Command;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::localserver::BoxFuture;
use crate::pkce::Secret;

/// The bound of the login-shell lookup and of `--version` (D5).
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// The bound of one sign-in, from the start until the tool gave its login (D6).
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(600);
/// The bound of each command that reads OpenCode's keys (OV3b-1 D3).
pub const IMPORT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long OpenCode has to list its models: it starts a private server for it.
pub const MODELS_TIMEOUT: Duration = Duration::from_secs(10);
/// How long a sign-in whose token already appeared gets to end by itself before it is stopped.
pub const GRACE: Duration = Duration::from_secs(3);
/// The directory under the app data that holds Codex's private `CODEX_HOME` during a sign-in.
pub const TMP_DIR: &str = "setup-tmp";
/// The pseudo-terminal's width: wide enough that the token is never wrapped onto two lines.
const COLUMNS: u32 = 1000;
/// How often a running sign-in is checked for its login when it prints nothing.
const POLL: Duration = Duration::from_millis(250);
/// How long the output is still read after the tool exited (a helper may hold it open).
const DRAIN: Duration = Duration::from_millis(500);
/// The most output kept from one tool.
const MAX_OUTPUT: usize = 1 << 20;
/// The longest `auth.json` read.
const MAX_AUTH_JSON: u64 = 256 * 1024;
const MAX_LINE_CHARS: usize = 200;
const MAX_VERSION_CHARS: usize = 40;
/// The token `claude setup-token` prints; this prefix plus `[A-Za-z0-9_-]+`.
const CLAUDE_TOKEN_PREFIX: &str = "sk-ant-oat01-";
const REDACTED: &str = "[redacted]";

fn lock<X>(m: &Mutex<X>) -> MutexGuard<'_, X> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---------------------------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------------------------

/// How Connect gets Wrapt its login.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnectMethod {
    /// `claude setup-token` under a pseudo-terminal; the token is read from the output.
    SetupToken,
    /// `codex login` with file storage in a private `CODEX_HOME`; `auth.json` is read.
    CodexLogin,
    /// OpenCode's stored Anthropic and OpenAI API keys, read with its own CLI (`auth list`,
    /// `auth export`) or, for OpenCode 1.x, from its `auth.json` (OV3b-1 D3). An API key has no
    /// sign-in that would give Wrapt its own, and it can be shared (D2).
    OpencodeImport,
}

/// An AI account a tool's login becomes in the seat pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Account {
    /// Its id in the hand-off and in the setup step `ai:<id>`.
    pub id: &'static str,
    pub provider: &'static str,
    pub credential_type: &'static str,
    /// Its name on the "Setting up" page ("Connecting <name>") and on the AI page.
    pub name: &'static str,
}

/// One supported tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tool {
    pub id: &'static str,
    /// Its name on the pages.
    pub name: &'static str,
    /// The line beside its name: who makes it, or for OpenCode what it runs on.
    pub byline: &'static str,
    /// The program looked for on this computer.
    pub binary: &'static str,
    pub connect: ConnectMethod,
    /// The accounts its logins become, in the order the setup connects them.
    pub accounts: &'static [Account],
}

/// The tools threads can run, in the order the AI page shows them.
pub const TOOLS: [Tool; 3] = [
    Tool {
        id: "claude",
        name: "Claude Code",
        byline: "by Anthropic",
        binary: "claude",
        connect: ConnectMethod::SetupToken,
        accounts: &[Account {
            id: "claude",
            provider: "anthropic",
            credential_type: "claude_oauth_token",
            name: "Claude Code",
        }],
    },
    Tool {
        id: "codex",
        name: "Codex",
        byline: "by OpenAI",
        binary: "codex",
        connect: ConnectMethod::CodexLogin,
        accounts: &[Account {
            id: "codex",
            provider: "openai",
            credential_type: "codex_auth_json",
            name: "Codex",
        }],
    },
    Tool {
        id: "opencode",
        name: "OpenCode",
        byline: "with API keys",
        binary: "opencode",
        connect: ConnectMethod::OpencodeImport,
        accounts: &[
            Account {
                id: "opencode-anthropic",
                provider: "anthropic_api",
                credential_type: "anthropic_api_key",
                name: "your Anthropic API key",
            },
            Account {
                id: "opencode-openai",
                provider: "openai_api",
                credential_type: "openai_api_key",
                name: "your OpenAI API key",
            },
        ],
    },
];

/// The tool with this id.
#[must_use]
pub fn tool(id: &str) -> Option<&'static Tool> {
    TOOLS.iter().find(|t| t.id == id)
}

/// The account with this id, and its tool.
#[must_use]
pub fn account(id: &str) -> Option<(&'static Tool, &'static Account)> {
    TOOLS
        .iter()
        .find_map(|t| t.accounts.iter().find(|a| a.id == id).map(|a| (t, a)))
}

// ---------------------------------------------------------------------------------------------
// What the shell sees
// ---------------------------------------------------------------------------------------------

/// One tool as the AI page shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Found {
    pub id: &'static str,
    pub name: &'static str,
    pub byline: &'static str,
    /// The tool is on this computer.
    pub found: bool,
    /// What `--version` said, when it answered in time.
    pub version: Option<String>,
    /// OpenCode's models that a model server on this computer runs (OS5d-1), as that server names
    /// them. They need no login. Empty for the other tools, and when OpenCode did not say.
    #[serde(rename = "localModels")]
    pub local_models: Vec<String>,
}

/// A login Connect got for Wrapt. `Debug` never shows the value.
#[derive(Debug)]
pub struct Credential {
    pub tool: &'static Tool,
    pub account: &'static Account,
    pub secret: Secret,
}

/// What one Connect got: the logins (one for Claude Code and Codex; up to two keys for OpenCode)
/// and what it found but did not take, and why.
#[derive(Debug)]
pub struct Connection {
    pub tool: &'static Tool,
    pub credentials: Vec<Credential>,
    pub not_imported: Vec<NotImported>,
}

/// A login a tool holds that Connect did not take (OV3b-1 D4). Never a secret: the tool's name
/// for it and a reason.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NotImported {
    pub name: String,
    pub reason: String,
}

/// Why Connect has no login. No variant carries a credential: a line is redacted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ConnectError {
    #[error("this tool cannot be connected")]
    UnknownTool,
    #[error("the tool is not on this computer")]
    NotFound,
    #[error("another tool is being connected")]
    Busy,
    #[error("the connection was cancelled")]
    Cancelled,
    #[error("the sign-in did not finish within 10 minutes")]
    TimedOut,
    #[error("the tool could not be started")]
    Start,
    /// The tool ended without a login; its last output line, redacted.
    #[error("the tool stopped before it gave a login")]
    NoCredential { last_line: String },
    /// OpenCode holds no API key Wrapt can take; what it holds instead.
    #[error("the tool has no API key Wrapt can use")]
    NoApiKey { not_imported: Vec<NotImported> },
    /// The tool's version could not be read, so nothing else was run.
    #[error("the tool's version could not be read")]
    UnknownVersion,
    /// The tool's reader failed or printed something unreadable; its last error line, redacted.
    #[error("the tool could not list its logins")]
    ReadFailed { last_line: String },
}

impl ConnectError {
    /// The code the AI page reads.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        match self {
            Self::UnknownTool => "unknown_tool",
            Self::NotFound => "not_found",
            Self::Busy => "busy",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Start => "not_started",
            Self::NoCredential { .. } => "no_credential",
            Self::NoApiKey { .. } => "no_api_key",
            Self::UnknownVersion => "unknown_version",
            Self::ReadFailed { .. } => "read_failed",
        }
    }
}

/// What the shell needs from the AI tools (object safe, so the shell tests use a fake).
pub trait AiControl: Send + Sync {
    /// Every tool of [`TOOLS`], found or not.
    fn options(&self) -> BoxFuture<'_, Vec<Found>>;
    /// Runs the tool's sign-in for Wrapt, or reads its keys. One at a time.
    fn connect<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Connection, ConnectError>>;
    /// Stops the running sign-in, if there is one.
    fn cancel(&self);
}

// ---------------------------------------------------------------------------------------------
// The configuration
// ---------------------------------------------------------------------------------------------

/// Where the tools are looked for and what runs them.
#[derive(Debug, Clone)]
pub struct Config {
    /// The person's login shell (`$SHELL`); `None` skips the lookup on its `PATH`.
    pub shell: Option<PathBuf>,
    /// The person's home directory.
    pub home: Option<PathBuf>,
    /// The places of this system looked in after `~/.local/bin`, in order.
    pub system_places: Vec<PathBuf>,
    /// The `PATH` the app was started with; the tools run with their own directory and the known
    /// places before it, since an app opened from the Finder has a short one.
    pub base_path: Option<OsString>,
    /// `script`, which gives `claude setup-token` a pseudo-terminal.
    pub script: PathBuf,
    /// `<app data>/setup-tmp`.
    pub tmp: PathBuf,
    pub probe_timeout: Duration,
    pub connect_timeout: Duration,
    /// The bound of each command that reads OpenCode's keys.
    pub import_timeout: Duration,
    pub models_timeout: Duration,
    pub grace: Duration,
    /// `$XDG_DATA_HOME`, where OpenCode 1.x keeps `opencode/auth.json` (else `~/.local/share`).
    pub data_home: Option<PathBuf>,
}

impl Config {
    /// The configuration of this computer, with the temporary directory under `data_dir`.
    #[must_use]
    pub fn system(data_dir: &Path) -> Self {
        let fallback_shell = if cfg!(target_os = "macos") {
            "/bin/zsh"
        } else {
            "/bin/sh"
        };
        Self {
            shell: Some(
                std::env::var_os("SHELL")
                    .filter(|s| !s.is_empty())
                    .map_or_else(|| PathBuf::from(fallback_shell), PathBuf::from),
            ),
            home: std::env::var_os("HOME")
                .filter(|h| !h.is_empty())
                .map(PathBuf::from),
            system_places: vec![
                PathBuf::from("/opt/homebrew/bin"),
                PathBuf::from("/usr/local/bin"),
            ],
            base_path: std::env::var_os("PATH"),
            script: PathBuf::from("/usr/bin/script"),
            tmp: data_dir.join(TMP_DIR),
            probe_timeout: PROBE_TIMEOUT,
            connect_timeout: CONNECT_TIMEOUT,
            import_timeout: IMPORT_TIMEOUT,
            models_timeout: MODELS_TIMEOUT,
            grace: GRACE,
            data_home: std::env::var_os("XDG_DATA_HOME")
                .filter(|h| !h.is_empty())
                .map(PathBuf::from),
        }
    }

    /// The known places of a tool, in order: `~/.local/bin`, the system's places,
    /// `~/.npm-global/bin` and `~/.<tool>/bin`.
    #[must_use]
    pub fn places(&self, tool: &Tool) -> Vec<PathBuf> {
        let mut out = Vec::new();
        if let Some(home) = &self.home {
            out.push(home.join(".local").join("bin"));
        }
        out.extend(self.system_places.iter().cloned());
        if let Some(home) = &self.home {
            out.push(home.join(".npm-global").join("bin"));
            out.push(home.join(format!(".{}", tool.binary)).join("bin"));
        }
        out
    }

    /// The `PATH` a tool found at `program` runs with: its own directory, the known places, then
    /// the app's own `PATH` (a tool installed with npm needs `node` beside it).
    fn path_for(&self, tool: &Tool, program: &Path) -> OsString {
        let mut dirs: Vec<PathBuf> = program
            .parent()
            .map(Path::to_path_buf)
            .into_iter()
            .collect();
        dirs.extend(self.places(tool));
        if let Some(base) = &self.base_path {
            dirs.extend(std::env::split_paths(base));
        }
        std::env::join_paths(dirs).unwrap_or_default()
    }
}

/// Deletes everything left in `<app data>/setup-tmp` (a sign-in that was cut short by a crash).
/// Called at every app start.
///
/// # Errors
/// A failure other than "not there".
pub fn clean_tmp(data_dir: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(data_dir.join(TMP_DIR)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

// ---------------------------------------------------------------------------------------------
// The tools
// ---------------------------------------------------------------------------------------------

/// The AI tools of this computer.
pub struct AiTools {
    config: Config,
    /// The cancel switch of the sign-in that runs; `Some` while one runs.
    running: Mutex<Option<watch::Sender<bool>>>,
}

/// Frees the one-at-a-time slot when a sign-in ends, however it ends.
struct Slot<'a>(&'a AiTools);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        *lock(&self.0.running) = None;
    }
}

impl AiTools {
    #[must_use]
    pub fn new(config: Config) -> Self {
        Self {
            config,
            running: Mutex::new(None),
        }
    }

    /// The tool on the login shell's `PATH`, then in the known places.
    pub async fn locate(&self, tool: &Tool) -> Option<PathBuf> {
        if let Some(path) = self.on_login_path(tool).await {
            return Some(path);
        }
        self.config
            .places(tool)
            .into_iter()
            .map(|dir| dir.join(tool.binary))
            .find(|path| is_executable(path))
    }

    /// `$SHELL -lc 'command -v <tool>'`, within the probe timeout: an app opened from the Finder
    /// does not have the `PATH` the person's terminal has.
    async fn on_login_path(&self, tool: &Tool) -> Option<PathBuf> {
        let shell = self.config.shell.as_ref()?;
        let mut command = Command::new(shell);
        // The binary name comes from the table, never from a page.
        command
            .arg("-lc")
            .arg(format!("command -v {}", tool.binary));
        let out = run_to_end(command, self.config.probe_timeout).await?;
        let text = String::from_utf8_lossy(&out);
        // A profile may print something first: the answer is the last line.
        let line = text.lines().map(str::trim).rfind(|l| !l.is_empty())?;
        let path = PathBuf::from(line);
        (path.is_absolute() && is_executable(&path)).then_some(path)
    }

    /// What `<tool> --version` says, within the probe timeout.
    pub async fn version(&self, tool: &Tool, program: &Path) -> Option<String> {
        let mut command = Command::new(program);
        command.arg("--version");
        self.tool_env(tool, program, &mut command);
        let out = run_to_end(command, self.config.probe_timeout).await?;
        parse_version(&String::from_utf8_lossy(&out))
    }

    /// The environment a tool runs with: the app's own, the `PATH` of [`Config::path_for`], and
    /// for OpenCode no self-update and no model list from the network.
    fn tool_env(&self, tool: &Tool, program: &Path, command: &mut Command) {
        command.env("PATH", self.config.path_for(tool, program));
        if tool.connect == ConnectMethod::OpencodeImport {
            command
                .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
                .env("OPENCODE_DISABLE_MODELS_FETCH", "1");
        }
    }

    async fn find(&self, tool: &'static Tool) -> Found {
        let path = self.locate(tool).await;
        let version = match &path {
            Some(path) => self.version(tool, path).await,
            None => None,
        };
        let major = version.as_deref().and_then(major_version);
        let local_models = match &path {
            Some(path) if tool.connect == ConnectMethod::OpencodeImport && major >= Some(2) => {
                self.local_models(tool, path).await
            }
            _ => Vec::new(),
        };
        Found {
            id: tool.id,
            name: tool.name,
            byline: tool.byline,
            found: path.is_some(),
            version,
            local_models,
        }
    }

    /// The models OpenCode 2.x finds on this computer's own model server, through a private server
    /// that ends with the command. Wrapt's OpenCode finds the same ones by itself; nothing is
    /// copied. No answer is no model: the card then offers what it offers without them.
    async fn local_models(&self, tool: &Tool, program: &Path) -> Vec<String> {
        let (_keep, mut never) = watch::channel(false);
        let mut command = Command::new(program);
        command.args(["models", "--standalone"]);
        self.tool_env(tool, program, &mut command);
        match capture(command, &mut never, self.config.models_timeout).await {
            Ok(out) if out.success => local_models(&String::from_utf8_lossy(&out.stdout)),
            _ => Vec::new(),
        }
    }

    /// Every tool, found or not, in the table's order.
    pub async fn find_all(&self) -> Vec<Found> {
        let mut out = Vec::with_capacity(TOOLS.len());
        for tool in &TOOLS {
            out.push(self.find(tool).await);
        }
        out
    }

    /// Takes the one-at-a-time slot.
    fn claim(&self) -> Result<(Slot<'_>, watch::Receiver<bool>), ConnectError> {
        let mut running = lock(&self.running);
        if running.is_some() {
            return Err(ConnectError::Busy);
        }
        let (switch, cancelled) = watch::channel(false);
        *running = Some(switch);
        Ok((Slot(self), cancelled))
    }

    /// Runs the tool's sign-in for Wrapt (D6).
    ///
    /// # Errors
    /// [`ConnectError`]; the private directory of a Codex sign-in is gone afterwards in every case.
    pub async fn connect(&self, id: &str) -> Result<Connection, ConnectError> {
        let tool = tool(id).ok_or(ConnectError::UnknownTool)?;
        let (_slot, mut cancelled) = self.claim()?;
        let program = self.locate(tool).await.ok_or(ConnectError::NotFound)?;
        if *cancelled.borrow() {
            return Err(ConnectError::Cancelled);
        }
        let one = |credential: Credential| Connection {
            tool,
            credentials: vec![credential],
            not_imported: Vec::new(),
        };
        match tool.connect {
            ConnectMethod::SetupToken => self
                .setup_token(tool, &program, &mut cancelled)
                .await
                .map(one),
            ConnectMethod::CodexLogin => self
                .codex_login(tool, &program, &mut cancelled)
                .await
                .map(one),
            ConnectMethod::OpencodeImport => {
                self.opencode_import(tool, &program, &mut cancelled).await
            }
        }
    }

    /// OpenCode's stored API keys (OV3b-1 D3, D4). The version decides the reader; a version that
    /// cannot be read stops here, so a legacy OpenCode never gets a command it does not know.
    async fn opencode_import(
        &self,
        tool: &'static Tool,
        program: &Path,
        cancelled: &mut watch::Receiver<bool>,
    ) -> Result<Connection, ConnectError> {
        let version = self.import_version(tool, program, cancelled).await?;
        let major = major_version(&version).ok_or(ConnectError::UnknownVersion)?;
        let read = if major < 2 {
            self.opencode_legacy()?
        } else {
            self.opencode_cli(tool, program, cancelled).await?
        };
        read.into_connection(tool)
    }

    /// `<tool> --version` for an import: it must end well and name a version.
    async fn import_version(
        &self,
        tool: &Tool,
        program: &Path,
        cancelled: &mut watch::Receiver<bool>,
    ) -> Result<String, ConnectError> {
        let mut command = Command::new(program);
        command.arg("--version");
        self.tool_env(tool, program, &mut command);
        match capture(command, cancelled, self.config.probe_timeout).await {
            Ok(out) if out.success => parse_version(&String::from_utf8_lossy(&out.stdout))
                .ok_or(ConnectError::UnknownVersion),
            Ok(_) | Err(ConnectError::TimedOut) => Err(ConnectError::UnknownVersion),
            Err(error) => Err(error),
        }
    }

    /// One OpenCode command; its standard output when it ended well.
    async fn opencode_run(
        &self,
        tool: &Tool,
        program: &Path,
        args: &[&str],
        cancelled: &mut watch::Receiver<bool>,
    ) -> Result<Vec<u8>, ConnectError> {
        let mut command = Command::new(program);
        command.args(args);
        self.tool_env(tool, program, &mut command);
        let out = capture(command, cancelled, self.config.import_timeout).await?;
        if out.success {
            Ok(out.stdout)
        } else {
            // Its standard output may hold secrets: only the error output is shown, redacted.
            Err(ConnectError::ReadFailed {
                last_line: last_line(&redact_long(&clean(&out.stderr))),
            })
        }
    }

    /// OpenCode 2.x: the list (no secrets), then an export of `anthropic` and `openai` only, and
    /// only when the list shows a stored key for it.
    async fn opencode_cli(
        &self,
        tool: &Tool,
        program: &Path,
        cancelled: &mut watch::Receiver<bool>,
    ) -> Result<Read, ConnectError> {
        let list = self
            .opencode_run(
                tool,
                program,
                &["auth", "list", "--format", "json", "--standalone"],
                cancelled,
            )
            .await?;
        let listed: Vec<Listed> = serde_json::from_slice(&list).map_err(|_| unreadable())?;
        let mut read = Read::default();
        for item in &listed {
            let name = clean_name(item.name.as_deref().unwrap_or(&item.id));
            let methods: Vec<&str> = item
                .connections
                .iter()
                .filter(|c| c.kind == "credential")
                .map(|c| c.method.as_deref().unwrap_or_default())
                .collect();
            let Some((integration, account)) = opencode_account(&item.id) else {
                if !item.connections.is_empty() {
                    read.not(name, NOT_USABLE);
                }
                continue;
            };
            if methods.contains(&"key") {
                let out = self
                    .opencode_run(
                        tool,
                        program,
                        &["auth", "export", integration, "--standalone"],
                        cancelled,
                    )
                    .await?;
                let exported: Vec<Exported> =
                    serde_json::from_slice(&out).map_err(|_| unreadable())?;
                drop(out);
                let active = exported
                    .into_iter()
                    .filter(|e| e.integration_id == integration)
                    .find(|e| e.active);
                match active {
                    None => read.not(name, NONE_IN_USE),
                    Some(entry) if entry.value.kind == "key" => {
                        read.key(account, name, entry.value)
                    }
                    Some(_) => read.not(name, SIGN_IN),
                }
            } else if !methods.is_empty() {
                read.not(name, SIGN_IN);
            } else if let Some(var) = item
                .connections
                .iter()
                .find(|c| c.kind == "env")
                .and_then(|c| c.name.as_deref())
            {
                read.not(
                    name,
                    &format!(
                        "only in the environment ({}), which Wrapt does not read",
                        clean_name(var)
                    ),
                );
            }
        }
        Ok(read)
    }

    /// OpenCode 0.x and 1.x: `$XDG_DATA_HOME/opencode/auth.json`, by default under
    /// `~/.local/share`. No file is no key.
    fn opencode_legacy(&self) -> Result<Read, ConnectError> {
        use std::io::Read as _;
        let base = self.config.data_home.clone().or_else(|| {
            self.config
                .home
                .as_ref()
                .map(|h| h.join(".local").join("share"))
        });
        let Some(base) = base else {
            return Ok(Read::default());
        };
        let mut bytes = Vec::new();
        match std::fs::File::open(base.join("opencode").join("auth.json")) {
            Ok(file) => {
                file.take(MAX_LEGACY_AUTH)
                    .read_to_end(&mut bytes)
                    .map_err(|_| unreadable())?;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Read::default()),
            Err(_) => return Err(unreadable()),
        }
        let entries: BTreeMap<String, StoredValue> =
            serde_json::from_slice(&bytes).map_err(|_| unreadable())?;
        drop(bytes);
        let mut read = Read::default();
        for (id, value) in entries {
            let name = legacy_name(&id);
            match opencode_account(&id) {
                None => read.not(name, NOT_USABLE),
                Some((_, account)) if value.kind == "api" => read.key(account, name, value),
                Some(_) => read.not(name, SIGN_IN),
            }
        }
        Ok(read)
    }

    /// Stops the running sign-in.
    pub fn cancel(&self) {
        if let Some(switch) = lock(&self.running).as_ref() {
            switch.send_replace(true);
        }
    }

    /// `claude setup-token` under a pseudo-terminal, as the person (their `HOME`, so their
    /// browser opens). The token is the one `sk-ant-oat01-…` in the output.
    async fn setup_token(
        &self,
        tool: &'static Tool,
        program: &Path,
        cancelled: &mut watch::Receiver<bool>,
    ) -> Result<Credential, ConnectError> {
        let mut command = Command::new(&self.config.script);
        command
            .args(script_args(program))
            .env("PATH", self.config.path_for(tool, program));
        let output = watch(
            command,
            true,
            cancelled,
            self.config.connect_timeout,
            self.config.grace,
            &|out| !claude_tokens(&clean(out)).is_empty(),
        )
        .await?;
        let text = clean(&output);
        match claude_tokens(&text).as_slice() {
            [token] => Ok(Credential {
                tool,
                account: &tool.accounts[0],
                secret: Secret::new(token.clone()),
            }),
            _ => Err(ConnectError::NoCredential {
                last_line: last_line(&text),
            }),
        }
    }

    /// `codex login -c cli_auth_credentials_store="file"` with `CODEX_HOME` a new private
    /// directory; its `auth.json` is the login. The directory goes when this returns.
    async fn codex_login(
        &self,
        tool: &'static Tool,
        program: &Path,
        cancelled: &mut watch::Receiver<bool>,
    ) -> Result<Credential, ConnectError> {
        let home = PrivateDir::create(&self.config.tmp).map_err(|_| ConnectError::Start)?;
        let mut command = Command::new(program);
        command
            .args(["login", "-c", "cli_auth_credentials_store=\"file\""])
            .env("CODEX_HOME", home.path())
            .env("PATH", self.config.path_for(tool, program));
        let dir = home.path().to_path_buf();
        let output = watch(
            command,
            false,
            cancelled,
            self.config.connect_timeout,
            self.config.grace,
            &|_| codex_auth(&dir).is_some(),
        )
        .await?;
        let found = codex_auth(home.path());
        drop(home);
        found
            .map(|json| Credential {
                tool,
                account: &tool.accounts[0],
                secret: Secret::new(json),
            })
            .ok_or_else(|| ConnectError::NoCredential {
                last_line: last_line(&clean(&output)),
            })
    }
}

impl AiControl for AiTools {
    fn options(&self) -> BoxFuture<'_, Vec<Found>> {
        Box::pin(self.find_all())
    }

    fn connect<'a>(&'a self, id: &'a str) -> BoxFuture<'a, Result<Connection, ConnectError>> {
        Box::pin(AiTools::connect(self, id))
    }

    fn cancel(&self) {
        AiTools::cancel(self);
    }
}

/// The arguments of `script` that run `<program> setup-token` in a pseudo-terminal as wide as
/// [`COLUMNS`] (`stty` first: a terminal of unknown width would wrap the token). The program's
/// path is passed as an argument on macOS and quoted for the shell on Linux.
#[must_use]
pub fn script_args(program: &Path) -> Vec<OsString> {
    let stty = format!("stty cols {COLUMNS} rows 50 2>/dev/null");
    if cfg!(target_os = "macos") {
        // script -q /dev/null /bin/sh -c '<stty>; exec "$0" setup-token' <program>
        vec![
            "-q".into(),
            "/dev/null".into(),
            "/bin/sh".into(),
            "-c".into(),
            format!("{stty}; exec \"$0\" setup-token").into(),
            program.as_os_str().to_owned(),
        ]
    } else {
        // script -qec '<stty>; exec <program> setup-token' /dev/null
        vec![
            "-qec".into(),
            format!(
                "{stty}; exec {} setup-token",
                shell_quote(&program.to_string_lossy())
            )
            .into(),
            "/dev/null".into(),
        ]
    }
}

/// `text` in single quotes for `sh`.
fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

// ---------------------------------------------------------------------------------------------
// Processes
// ---------------------------------------------------------------------------------------------

#[cfg(unix)]
fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable(path: &Path) -> bool {
    path.is_file()
}

/// The process group of a child this module started (its own group, so a tool's helpers end
/// with it). Killed when it is dropped, unless the child ended by itself.
struct Group(Option<u32>);

impl Group {
    /// SIGKILL to the whole group.
    fn kill(&mut self) {
        let Some(pid) = self.0.take() else {
            return;
        };
        // The crate forbids unsafe code, so the signal goes through `kill(1)`.
        #[cfg(unix)]
        {
            let group = format!("-{pid}");
            for kill in ["/bin/kill", "/usr/bin/kill"] {
                let sent = std::process::Command::new(kill)
                    .args(["-KILL", "--", &group])
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success());
                if sent {
                    break;
                }
            }
        }
        #[cfg(not(unix))]
        let _ = pid;
    }

    /// The child ended by itself: nothing to kill (its group id may be used again).
    fn ended(&mut self) {
        self.0 = None;
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        self.kill();
    }
}

fn spawn(command: &mut Command) -> std::io::Result<(tokio::process::Child, Group)> {
    command.kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let child = command.spawn()?;
    let group = Group(child.id());
    Ok((child, group))
}

/// Runs a short command to its end and returns its standard output; `None` when it could not be
/// started or did not end within `limit` (it is killed then).
async fn run_to_end(mut command: Command, limit: Duration) -> Option<Vec<u8>> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let (mut child, mut group) = spawn(&mut command).ok()?;
    let mut stdout = child.stdout.take()?;
    let run = async {
        let mut out = Vec::new();
        let read = (&mut stdout)
            .take(MAX_OUTPUT as u64)
            .read_to_end(&mut out)
            .await;
        let status = child.wait().await;
        (read.is_ok() && status.is_ok()).then_some(out)
    };
    match tokio::time::timeout(limit, run).await {
        Ok(out) => {
            group.ended();
            out
        }
        Err(_) => {
            group.kill();
            None
        }
    }
}

/// Reads some bytes from an optional pipe; a closed pipe never answers again.
async fn read_some<R: AsyncRead + Unpin>(pipe: &mut Option<R>, buf: &mut [u8]) -> usize {
    match pipe {
        Some(reader) => reader.read(buf).await.unwrap_or(0),
        None => std::future::pending().await,
    }
}

fn keep(output: &mut Vec<u8>, bytes: &[u8]) {
    output.extend_from_slice(bytes);
    if output.len() > MAX_OUTPUT {
        let cut = output.len() - MAX_OUTPUT;
        output.drain(..cut);
    }
}

/// Runs a sign-in until it ends, is cancelled or times out, and returns everything it printed
/// (standard output and error together). `done` says whether the output or the disk already
/// holds the login: from then on the tool gets `grace` to end by itself, then it is stopped.
/// `hold_stdin` keeps an empty, open standard input (a terminal program must not see it close).
async fn watch(
    mut command: Command,
    hold_stdin: bool,
    cancelled: &mut watch::Receiver<bool>,
    limit: Duration,
    grace: Duration,
    done: &(dyn Fn(&[u8]) -> bool + Sync),
) -> Result<Vec<u8>, ConnectError> {
    command
        .stdin(if hold_stdin {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, mut group) = spawn(&mut command).map_err(|_| ConnectError::Start)?;
    let _stdin = child.stdin.take();
    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let mut output = Vec::new();
    let deadline = Instant::now() + limit;
    let mut found_at: Option<Instant> = None;
    let mut exited_at: Option<Instant> = None;
    let mut switch_open = true;
    let (mut out_buf, mut err_buf) = ([0u8; 4096], [0u8; 4096]);
    loop {
        if *cancelled.borrow() {
            group.kill();
            let _ = child.wait().await;
            return Err(ConnectError::Cancelled);
        }
        if found_at.is_none() && done(&output) {
            found_at = Some(Instant::now());
        }
        if exited_at.is_some() && stdout.is_none() && stderr.is_none() {
            break;
        }
        let mut stop_at = deadline;
        if let Some(found) = found_at {
            stop_at = stop_at.min(found + grace);
        }
        if let Some(exited) = exited_at {
            stop_at = stop_at.min(exited + DRAIN);
        }
        tokio::select! {
            changed = cancelled.changed(), if switch_open => {
                switch_open = changed.is_ok();
            }
            () = tokio::time::sleep_until(stop_at) => {
                if exited_at.is_some() {
                    break;
                }
                group.kill();
                let _ = child.wait().await;
                if found_at.is_some() {
                    break;
                }
                return Err(ConnectError::TimedOut);
            }
            n = read_some(&mut stdout, &mut out_buf) => {
                if n == 0 {
                    stdout = None;
                } else {
                    keep(&mut output, &out_buf[..n]);
                }
            }
            n = read_some(&mut stderr, &mut err_buf) => {
                if n == 0 {
                    stderr = None;
                } else {
                    keep(&mut output, &err_buf[..n]);
                }
            }
            _ = child.wait(), if exited_at.is_none() => {
                group.ended();
                exited_at = Some(Instant::now());
            }
            () = tokio::time::sleep(POLL) => {}
        }
    }
    Ok(output)
}

/// What a command printed, each stream apart, and whether it ended well.
struct Captured {
    success: bool,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

/// Resolves once the switch says cancel; never when its sender is gone.
async fn until_cancelled(cancelled: &mut watch::Receiver<bool>) {
    loop {
        if *cancelled.borrow_and_update() {
            return;
        }
        if cancelled.changed().await.is_err() {
            std::future::pending::<()>().await;
        }
    }
}

/// Runs a command with standard input closed, reads its standard output and error apart (each at
/// most [`MAX_OUTPUT`]), and stops it with its process group at `limit` or on cancel.
async fn capture(
    mut command: Command,
    cancelled: &mut watch::Receiver<bool>,
    limit: Duration,
) -> Result<Captured, ConnectError> {
    if *cancelled.borrow() {
        return Err(ConnectError::Cancelled);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let (mut child, mut group) = spawn(&mut command).map_err(|_| ConnectError::Start)?;
    let (Some(mut stdout), Some(mut stderr)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(ConnectError::Start);
    };
    let outcome = {
        let run = async {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            let mut out_pipe = (&mut stdout).take(MAX_OUTPUT as u64);
            let mut err_pipe = (&mut stderr).take(MAX_OUTPUT as u64);
            let (read_out, read_err) = tokio::join!(
                out_pipe.read_to_end(&mut out),
                err_pipe.read_to_end(&mut err),
            );
            let status = child.wait().await;
            Captured {
                success: read_out.is_ok() && read_err.is_ok() && status.is_ok_and(|s| s.success()),
                stdout: out,
                stderr: err,
            }
        };
        tokio::select! {
            done = tokio::time::timeout(limit, run) => done.map_err(|_| ConnectError::TimedOut),
            () = until_cancelled(cancelled) => Err(ConnectError::Cancelled),
        }
    };
    match outcome {
        Ok(captured) => {
            group.ended();
            Ok(captured)
        }
        Err(error) => {
            group.kill();
            let _ = child.wait().await;
            Err(error)
        }
    }
}

/// A new directory only its owner can use (0700), under `parent` (made 0700 too when missing).
/// Removed with everything in it when dropped.
struct PrivateDir(PathBuf);

impl PrivateDir {
    fn create(parent: &Path) -> std::io::Result<Self> {
        private_dir_builder().recursive(true).create(parent)?;
        let path = parent.join(format!("codex-{}", uuid::Uuid::new_v4()));
        private_dir_builder().create(&path)?;
        Ok(Self(path))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn private_dir_builder() -> std::fs::DirBuilder {
    #[allow(unused_mut)]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    builder
}

/// `auth.json` in `dir` when it is JSON with a `tokens.account_id`: the whole file.
fn codex_auth(dir: &Path) -> Option<String> {
    use std::io::Read as _;
    let file = std::fs::File::open(dir.join("auth.json")).ok()?;
    let mut text = String::new();
    file.take(MAX_AUTH_JSON).read_to_string(&mut text).ok()?;
    let value: serde_json::Value = serde_json::from_str(&text).ok()?;
    let account = value.get("tokens")?.get("account_id")?.as_str()?;
    (!account.trim().is_empty()).then_some(text)
}

// ---------------------------------------------------------------------------------------------
// OpenCode's logins (OV3b-1 D3, D4)
// ---------------------------------------------------------------------------------------------

/// The longest `auth.json` of OpenCode 1.x read.
const MAX_LEGACY_AUTH: u64 = 256 * 1024;
/// The longest integration name shown.
const MAX_NAME_CHARS: usize = 60;
/// The server's form of an API key (OS5c-1 D2): printable ASCII, no whitespace.
const KEY_CHARS: std::ops::RangeInclusive<usize> = 20..=400;
const SIGN_IN: &str = "signed in with an account, not an API key";
const NONE_IN_USE: &str = "no login in use";
const NOT_USABLE: &str = "Wrapt can't use its logins yet";
const MALFORMED: &str = "its key is not in the expected form";
/// OpenCode's integrations whose API keys become accounts.
const OPENCODE_KEYS: [(&str, &str); 2] = [
    ("anthropic", "opencode-anthropic"),
    ("openai", "opencode-openai"),
];

/// The provider of OpenCode whose models run on this computer; the server's agent driver and the
/// model menu have the same one.
const LOCAL_PROVIDER: &str = "ollama/";
/// The most local models shown.
const MAX_LOCAL_MODELS: usize = 200;

/// The local models among the lines of `opencode models` (`ollama/qwen3.8:27b`). Ollama's cloud
/// models (`:cloud`, `-cloud`) run on its servers, so they are not this computer's.
fn local_models(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix(LOCAL_PROVIDER))
        .filter(|name| !name.is_empty() && !name.ends_with(":cloud") && !name.ends_with("-cloud"))
        .take(MAX_LOCAL_MODELS)
        .map(clean_name)
        .collect()
}

/// An integration of `opencode auth list --format json` (no secrets).
#[derive(Deserialize)]
struct Listed {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    connections: Vec<ListedConnection>,
}

/// `{type: "credential", method}` or `{type: "env", name}`.
#[derive(Deserialize)]
struct ListedConnection {
    #[serde(rename = "type", default)]
    kind: String,
    #[serde(default)]
    method: Option<String>,
    #[serde(default)]
    name: Option<String>,
}

/// An entry of `opencode auth export`. Only these fields are read: a sign-in's tokens are never
/// deserialised.
#[derive(Deserialize)]
struct Exported {
    #[serde(rename = "integrationID")]
    integration_id: String,
    #[serde(default)]
    active: bool,
    value: StoredValue,
}

/// A stored login: its type, and its key when it has one (`key` in 2.x, `api` in 1.x).
#[derive(Deserialize)]
struct StoredValue {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    key: Option<String>,
}

/// The keys found and what was not taken.
#[derive(Default)]
struct Read {
    keys: Vec<(&'static Account, String)>,
    not_imported: Vec<NotImported>,
}

impl Read {
    fn not(&mut self, name: String, reason: &str) {
        self.not_imported.push(NotImported {
            name,
            reason: reason.to_owned(),
        });
    }

    /// A stored API key: taken when it has the server's form.
    fn key(&mut self, account: &'static Account, name: String, value: StoredValue) {
        match value.key {
            Some(key) if key_shaped(&key) => self.keys.push((account, key)),
            _ => self.not(name, MALFORMED),
        }
    }

    fn into_connection(self, tool: &'static Tool) -> Result<Connection, ConnectError> {
        if self.keys.is_empty() {
            return Err(ConnectError::NoApiKey {
                not_imported: self.not_imported,
            });
        }
        let mut credentials: Vec<Credential> = self
            .keys
            .into_iter()
            .map(|(account, key)| Credential {
                tool,
                account,
                secret: Secret::new(key),
            })
            .collect();
        credentials.sort_by_key(|c| tool.accounts.iter().position(|a| a.id == c.account.id));
        Ok(Connection {
            tool,
            credentials,
            not_imported: self.not_imported,
        })
    }
}

fn unreadable() -> ConnectError {
    ConnectError::ReadFailed {
        last_line: String::new(),
    }
}

/// The integration (as a constant of this table) and the account its API key becomes.
fn opencode_account(id: &str) -> Option<(&'static str, &'static Account)> {
    let (integration, account) = OPENCODE_KEYS.iter().find(|(i, _)| *i == id)?;
    Some((integration, account_by_id(account)?))
}

fn account_by_id(id: &str) -> Option<&'static Account> {
    account(id).map(|(_, a)| a)
}

/// The major number of a version (`2.2.7` → 2).
fn major_version(version: &str) -> Option<u64> {
    version.split('.').next()?.parse().ok()
}

fn key_shaped(key: &str) -> bool {
    KEY_CHARS.contains(&key.len()) && key.bytes().all(|b| b.is_ascii_graphic())
}

/// A name OpenCode gave: no control character, at most [`MAX_NAME_CHARS`] characters.
fn clean_name(text: &str) -> String {
    let plain: String = text.chars().filter(|c| !c.is_control()).collect();
    let plain = plain.trim();
    if plain.is_empty() {
        return "An OpenCode login".to_owned();
    }
    if plain.chars().count() > MAX_NAME_CHARS {
        let mut cut: String = plain.chars().take(MAX_NAME_CHARS).collect();
        cut.push('…');
        cut
    } else {
        plain.to_owned()
    }
}

/// The name of a provider id of OpenCode 1.x, whose file has no names.
fn legacy_name(id: &str) -> String {
    match id {
        "anthropic" => "Anthropic".to_owned(),
        "openai" => "OpenAI".to_owned(),
        "github-copilot" => "GitHub Copilot".to_owned(),
        "openrouter" => "OpenRouter".to_owned(),
        "google" => "Google".to_owned(),
        "opencode" => "OpenCode Zen".to_owned(),
        "xai" => "xAI".to_owned(),
        other => clean_name(other),
    }
}

// ---------------------------------------------------------------------------------------------
// Terminal output
// ---------------------------------------------------------------------------------------------

/// The text of terminal output: escape sequences (CSI, OSC, DCS and the short ones) removed,
/// carriage returns made line breaks, other control characters dropped.
#[must_use]
pub fn clean(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\u{1b}' => match chars.next() {
                // CSI: parameters and intermediates, then one final byte.
                Some('[') => {
                    for c in chars.by_ref() {
                        if ('\u{40}'..='\u{7e}').contains(&c) {
                            break;
                        }
                    }
                }
                // OSC, DCS, SOS, PM, APC: up to BEL or ST (ESC \).
                Some(']' | 'P' | 'X' | '^' | '_') => skip_string(&mut chars),
                // Two-character and charset sequences: intermediates, then one final byte.
                Some(c) if ('\u{20}'..='\u{2f}').contains(&c) => {
                    for c in chars.by_ref() {
                        if !('\u{20}'..='\u{2f}').contains(&c) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            '\u{9b}' => {
                for c in chars.by_ref() {
                    if ('\u{40}'..='\u{7e}').contains(&c) {
                        break;
                    }
                }
            }
            '\u{9d}' => skip_string(&mut chars),
            '\r' => {
                // CR LF is one line break.
                if chars.peek() != Some(&'\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        match c {
            '\u{7}' | '\u{9c}' => return,
            '\u{1b}' if chars.peek() == Some(&'\\') => {
                chars.next();
                return;
            }
            _ => {}
        }
    }
}

fn token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || c == '-'
}

/// The distinct `sk-ant-oat01-[A-Za-z0-9_-]+` in `text`, in order of appearance.
#[must_use]
pub fn claude_tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(CLAUDE_TOKEN_PREFIX) {
        let after = &rest[at + CLAUDE_TOKEN_PREFIX.len()..];
        let len = after.find(|c: char| !token_char(c)).unwrap_or(after.len());
        if len > 0 {
            let token = &rest[at..at + CLAUDE_TOKEN_PREFIX.len() + len];
            if !out.iter().any(|t| t == token) {
                out.push(token.to_owned());
            }
        }
        rest = &after[len..];
    }
    out
}

/// `text` with every token of the same pattern replaced by `[redacted]`.
#[must_use]
pub fn redact(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(CLAUDE_TOKEN_PREFIX) {
        out.push_str(&rest[..at]);
        let after = &rest[at + CLAUDE_TOKEN_PREFIX.len()..];
        let len = after.find(|c: char| !token_char(c)).unwrap_or(after.len());
        if len > 0 {
            out.push_str(REDACTED);
        } else {
            out.push_str(CLAUDE_TOKEN_PREFIX);
        }
        rest = &after[len..];
    }
    out.push_str(rest);
    out
}

/// `text` with every word of 20 or more characters of `[A-Za-z0-9_.+=-]` replaced by
/// `[redacted]`: what a key, a token or a JWT looks like in an error line.
#[must_use]
pub fn redact_long(text: &str) -> String {
    const MIN: usize = 20;
    let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '+' | '=');
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    let flush = |run: &mut String, out: &mut String| {
        if run.chars().count() >= MIN {
            out.push_str(REDACTED);
        } else {
            out.push_str(run);
        }
        run.clear();
    };
    for c in text.chars() {
        if word(c) {
            run.push(c);
        } else {
            flush(&mut run, &mut out);
            out.push(c);
        }
    }
    flush(&mut run, &mut out);
    out
}

/// The last line with text, redacted and cut to a short sentence.
#[must_use]
pub fn last_line(text: &str) -> String {
    let line = text.lines().map(str::trim).rfind(|l| !l.is_empty());
    let line = redact(line.unwrap_or_default());
    if line.chars().count() > MAX_LINE_CHARS {
        let mut cut: String = line.chars().take(MAX_LINE_CHARS).collect();
        cut.push('…');
        cut
    } else {
        line
    }
}

/// The version in what `--version` printed: the first word of its first line that starts with a
/// digit, or with `v` and a digit (`2.1.4 (Claude Code)`, `codex-cli 0.71.0`, `opencode v2.2.7`).
#[must_use]
pub fn parse_version(text: &str) -> Option<String> {
    let digit = |w: &str| w.starts_with(|c: char| c.is_ascii_digit());
    let line = text.lines().map(str::trim).find(|l| !l.is_empty())?;
    let word = line.split_whitespace().find_map(|w| {
        let w = w
            .strip_prefix(['v', 'V'])
            .filter(|rest| digit(rest))
            .unwrap_or(w);
        digit(w).then_some(w)
    })?;
    let version: String = word
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+'))
        .collect();
    let version = version.trim_end_matches(['.', '-', '+']);
    (!version.is_empty() && version.len() <= MAX_VERSION_CHARS).then(|| version.to_owned())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "ai_tools_tests.rs"]
mod tests;
