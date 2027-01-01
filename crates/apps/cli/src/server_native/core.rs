//! The unix implementation of `server run --no-docker`.
//!
//! One run is: take the lock, find PostgreSQL 17, fill `server.env`, fix the ports, initialise the
//! cluster on the first start, start PostgreSQL, create the roles,
//! back up on a version change, start `wrapt-server`, wait for it, then watch both (the agent CLIs install meanwhile) until a stop
//! signal or until one of them exits. Every wait is bounded by an iteration count.

use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, Command};

use crate::server::{
    Fail, ROLES_SQL, create_private_dir, dotenv_entries, fill_role_keys, fill_secrets,
    generate_secret, rewrite, scrub, secret_values, write_private,
};
use crate::server_native::RunArgs;
use crate::{Env, Io};

/// The database the application uses: the name `compose.selfhost.yaml` gives it too.
const DATABASE: &str = "workplace";
/// The Postgres superuser; no application connection uses it.
const SUPERUSER: &str = "postgres";
const PORT_FIRST: u16 = 7300;
const PORT_LAST: u16 = 7399;
const PG_MAJOR: u32 = 17;
/// Beside `postgres`; `psql` runs the role SQL, whose `\getenv` and `\gset` only it understands.
const PG_PROGRAMS: [&str; 6] = [
    "postgres",
    "initdb",
    "pg_ctl",
    "pg_isready",
    "pg_dump",
    "psql",
];
/// Where PostgreSQL 17 is looked for after `--pg-bin-dir` and `$WRAPT_PG_BIN_DIR`.
const FIXED_PG_DIRS: [&str; 5] = [
    "/opt/homebrew/opt/postgresql@17/bin",
    "/usr/local/opt/postgresql@17/bin",
    "/Applications/Postgres.app/Contents/Versions/17/bin",
    "/usr/lib/postgresql/17/bin",
    "/usr/pgsql-17/bin",
];
/// The settings of `server.env` that only this command uses; the server never sees them.
const PG_PASSWORDS: [&str; 3] = [
    "WRAPT_PG_PASSWORD",
    "WRAPT_PG_APP_PASSWORD",
    "WRAPT_PG_MIGRATOR_PASSWORD",
];
/// Variables of this command's own environment that the server and its agents keep.
const INHERITED: [&str; 8] = [
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "SHELL",
    // Switches the daily look for plugin updates off before the first start.
    "WRAPT_PLUGINS_CHECK_UPDATES",
];

/// What the server gets of this command's environment, which `get` reads.
pub(super) fn inherited(get: impl Fn(&str) -> Option<String>) -> Vec<(String, String)> {
    let found = INHERITED.iter().filter_map(|name| {
        let value = get(name).filter(|v| !v.is_empty())?;
        Some(((*name).to_owned(), value))
    });
    found.collect()
}

/// How long each bounded wait lasts: an iteration count and the pause between two tries.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub pg_ready_attempts: u32,
    pub pg_ready_interval: Duration,
    pub server_ready_attempts: u32,
    pub server_ready_interval: Duration,
    pub stop_attempts: u32,
    pub stop_interval: Duration,
    pub poll_interval: Duration,
    /// The wait for the lock of a home whose holder is stopping or does not answer yet.
    pub lock_wait_attempts: u32,
    pub lock_wait_interval: Duration,
}

impl Limits {
    /// 30 s for PostgreSQL, 5 min for the server (it migrates), 30 s for each stop, and 60 s for
    /// the lock: longer than the holder's own stop of the server (30 s) and than the desktop app's
    /// stop budget (40 s, then kill).
    pub(crate) const REAL: Self = Self {
        pg_ready_attempts: 150,
        pg_ready_interval: Duration::from_millis(200),
        server_ready_attempts: 600,
        server_ready_interval: Duration::from_millis(500),
        stop_attempts: 300,
        stop_interval: Duration::from_millis(100),
        poll_interval: Duration::from_millis(500),
        lock_wait_attempts: 240,
        lock_wait_interval: Duration::from_millis(250),
    };
}

/// The lock's holder answers at its address only this often while a start waits (a probe can take
/// up to 2 s, so probing at every attempt could stretch the wait).
const LOCK_PROBE_EVERY: u32 = 8;

/// Everything one run needs.
#[derive(Debug, Clone)]
pub(crate) struct Config {
    pub home: PathBuf,
    pub bin_dir: PathBuf,
    pub pg_bin_dir: Option<PathBuf>,
    pub pg_bin_dir_env: Option<PathBuf>,
    pub fixed_pg_dirs: Vec<PathBuf>,
    pub path_var: String,
    pub inherit: Vec<(String, String)>,
    pub json: bool,
    pub version: String,
    pub limits: Limits,
}

/// A failed step: the code of the `failed` event and its message.
#[derive(Debug)]
pub(crate) struct Failure {
    pub code: &'static str,
    pub message: String,
    /// `port_in_use`: the persisted port that is taken.
    pub port: Option<u16>,
    /// `postgres_wrong_version`: the major version that was found.
    pub found: Option<String>,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            port: None,
            found: None,
        }
    }

    fn init(message: impl Into<String>) -> Self {
        Self::new("init_failed", message)
    }
}

impl From<Fail> for Failure {
    fn from(fail: Fail) -> Self {
        Self::init(fail.message)
    }
}

/// The clock, the port prober, the readiness probe and the stop flag.
pub(crate) trait Host {
    fn port_free(&self, port: u16) -> bool;
    async fn health_ready(&self, port: u16) -> bool;
    async fn sleep(&self, duration: Duration);
    fn stop_requested(&self) -> bool;
    fn now(&self) -> jiff::Timestamp;
}

/// The real clock and sockets; SIGTERM and SIGINT set the stop flag, and with `--stop-with-parent`
/// so does the end of the program that started this one.
#[derive(Default)]
pub(crate) struct RealHost {
    stop: Arc<AtomicBool>,
    /// The parent given with `--stop-with-parent`. Once this process's parent is another (the
    /// given one ended, and launchd or init took this process over, possibly before it started),
    /// the stop runs in order, as for SIGTERM. `None` when not asked for.
    parent: Option<u32>,
}

impl RealHost {
    /// A host that stops when this process's parent is no longer `parent`.
    pub(crate) fn new(parent: Option<u32>) -> Self {
        Self {
            stop: Arc::default(),
            parent,
        }
    }

    fn parent_gone(&self) -> bool {
        self.parent
            .is_some_and(|parent| std::os::unix::process::parent_id() != parent)
    }
}

impl Host for RealHost {
    fn port_free(&self, port: u16) -> bool {
        std::net::TcpListener::bind(("127.0.0.1", port)).is_ok()
    }

    async fn health_ready(&self, port: u16) -> bool {
        let probe = async {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .ok()?;
            stream
                .write_all(b"GET /api/health/ready HTTP/1.0\r\nHost: 127.0.0.1\r\n\r\n")
                .await
                .ok()?;
            let mut head = [0u8; 16];
            let mut got = 0;
            while got < head.len() {
                let n = stream.read(&mut head[got..]).await.ok()?;
                if n == 0 {
                    break;
                }
                got += n;
            }
            let head = String::from_utf8_lossy(&head[..got]).into_owned();
            Some(head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200"))
        };
        tokio::time::timeout(Duration::from_secs(2), probe)
            .await
            .ok()
            .flatten()
            .unwrap_or(false)
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }

    fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst) || self.parent_gone()
    }

    fn now(&self) -> jiff::Timestamp {
        // The process edge: the stamp only names a backup file (as in `server upgrade`).
        #[allow(clippy::disallowed_methods)]
        jiff::Timestamp::now()
    }
}

/// `server run --no-docker` from the command line.
pub(crate) async fn run(args: &RunArgs, env: &Env, io: &mut Io) -> u8 {
    if !args.no_docker {
        let _ = writeln!(
            io.err,
            "wrapt server: `server run` needs --no-docker; to run the Docker stack use `wrapt server up`"
        );
        return 2;
    }
    let cfg = match config_from(args, env) {
        Ok(cfg) => cfg,
        Err(message) => {
            let _ = writeln!(io.err, "wrapt server: {message}");
            return 1;
        }
    };
    let host = RealHost::new(args.stop_with_parent);
    let (term, int) = match (
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()),
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt()),
    ) {
        (Ok(term), Ok(int)) => (term, int),
        (Err(e), _) | (_, Err(e)) => {
            let _ = writeln!(io.err, "wrapt server: cannot listen for signals: {e}");
            return 1;
        }
    };
    let flag = Arc::clone(&host.stop);
    let watcher = tokio::spawn(async move {
        let (mut term, mut int) = (term, int);
        tokio::select! {
            _ = term.recv() => {}
            _ = int.recv() => {}
        }
        flag.store(true, Ordering::SeqCst);
    });
    let code = execute(&host, &cfg, io).await;
    watcher.abort();
    code
}

/// The release version: `[release] version` of `<bin_dir>/config/default.toml` (releases stamp it
/// there), else the version of this program.
pub(super) fn release_version(bin_dir: &Path) -> String {
    stamped_version(&bin_dir.join("config").join("default.toml"))
        .unwrap_or_else(|| crate::VERSION.to_owned())
}

/// `version` under `[release]` in a config file; `None` when absent, empty or unreadable.
fn stamped_version(file: &Path) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    let mut in_release = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_release = line.split('#').next().map(str::trim) == Some("[release]");
        } else if in_release {
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            if key.trim() == "version" {
                let value = value.split('#').next()?.trim().trim_matches('"').trim();
                return (!value.is_empty()).then(|| value.to_owned());
            }
        }
    }
    None
}

pub(super) fn config_from(args: &RunArgs, env: &Env) -> Result<Config, String> {
    let absolute = |path: PathBuf| -> Result<PathBuf, String> {
        if path.is_absolute() {
            Ok(path)
        } else {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .map_err(|e| format!("cannot find the current directory: {e}"))
        }
    };
    let home = match &args.home {
        Some(home) => absolute(home.clone())?,
        None => PathBuf::from(
            env.var("HOME")
                .ok_or("cannot find the home directory: pass --home")?,
        )
        .join(".workplace")
        .join("server-native"),
    };
    let bin_dir = match &args.bin_dir {
        Some(dir) => absolute(dir.clone())?,
        None => std::env::current_exe()
            .ok()
            .and_then(|exe| exe.parent().map(Path::to_path_buf))
            .ok_or("cannot find the directory of this program: pass --bin-dir")?,
    };
    let inherit = inherited(|name| match name {
        "HOME" => env.var("HOME").map(str::to_owned),
        _ => std::env::var(name).ok(),
    });
    let version = release_version(&bin_dir);
    Ok(Config {
        home,
        bin_dir,
        pg_bin_dir: args.pg_bin_dir.clone().map(absolute).transpose()?,
        pg_bin_dir_env: env.var("WRAPT_PG_BIN_DIR").map(PathBuf::from),
        fixed_pg_dirs: FIXED_PG_DIRS.iter().map(PathBuf::from).collect(),
        path_var: std::env::var("PATH").unwrap_or_default(),
        inherit,
        json: args.json,
        version,
        limits: Limits::REAL,
    })
}

// ---------------------------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------------------------

struct Events<'a> {
    io: &'a mut Io,
    json: bool,
    /// Values that never reach the output, whatever a program printed.
    secrets: Vec<String>,
}

impl Events<'_> {
    fn emit(&mut self, event: &str, fields: Value) {
        let mut object = json!({ "event": event });
        if let (Some(target), Value::Object(extra)) = (object.as_object_mut(), fields) {
            target.extend(extra);
        }
        let line = if self.json {
            object.to_string()
        } else {
            text_of(event, &object)
        };
        let line = self.redact(line);
        let to_err = !self.json && event == "failed";
        let sink: &mut dyn std::io::Write = if to_err {
            &mut self.io.err
        } else {
            &mut self.io.out
        };
        let _ = writeln!(sink, "{line}");
        let _ = sink.flush();
    }

    fn failed(&mut self, failure: &Failure) {
        let message = failure
            .message
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let mut fields = json!({ "code": failure.code, "message": message });
        if let Some(port) = failure.port {
            fields["port"] = json!(port);
        }
        if let Some(found) = &failure.found {
            fields["found"] = json!(found);
        }
        self.emit("failed", fields);
    }

    fn redact(&self, mut line: String) -> String {
        for secret in self.secrets.iter().filter(|s| s.len() >= 8) {
            line = line.replace(secret.as_str(), "[redacted]");
        }
        line
    }
}

fn text_of(event: &str, object: &Value) -> String {
    let field = |name: &str| object[name].as_str().unwrap_or_default().to_owned();
    match event {
        "starting" => format!("starting the server in {}", field("home")),
        "waiting" => format!(
            "waiting for the other wrapt in {} to stop (up to {} s)",
            field("home"),
            object["seconds"].as_u64().unwrap_or_default()
        ),
        "tools_installing" => "installing the agent CLIs".to_owned(),
        "tools_ready" => "the agent CLIs are installed".to_owned(),
        "tools_failed" => format!("the agent CLIs were not installed: {}", field("message")),
        "postgres_starting" => "starting PostgreSQL".to_owned(),
        "postgres_ready" => "PostgreSQL is ready".to_owned(),
        "backing_up" => "saving a backup before the update".to_owned(),
        "migrating" => "starting the server (it migrates the database first)".to_owned(),
        "ready" => format!("ready at {} (version {})", field("url"), field("version")),
        "stopping" => "stopping".to_owned(),
        "stopped" => "stopped".to_owned(),
        _ => format!("wrapt server: {}: {}", field("code"), field("message")),
    }
}

// ---------------------------------------------------------------------------------------------
// Programs
// ---------------------------------------------------------------------------------------------

struct Cmd {
    program: PathBuf,
    args: Vec<String>,
    envs: Vec<(String, String)>,
    clear_env: bool,
    cwd: Option<PathBuf>,
    stdin: Option<Vec<u8>>,
}

impl Cmd {
    fn new(program: impl Into<PathBuf>, args: &[&str]) -> Self {
        Self {
            program: program.into(),
            args: args.iter().map(|a| (*a).to_owned()).collect(),
            envs: Vec::new(),
            clear_env: false,
            cwd: None,
            stdin: None,
        }
    }

    fn env(mut self, key: &str, value: impl Into<String>) -> Self {
        self.envs.push((key.to_owned(), value.into()));
        self
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args).kill_on_drop(true);
        if self.clear_env {
            command.env_clear();
        }
        command.envs(self.envs.iter().map(|(k, v)| (k, v)));
        if let Some(cwd) = &self.cwd {
            command.current_dir(cwd);
        }
        command
    }
}

struct CmdOut {
    ok: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

async fn run_cmd(cmd: &Cmd) -> std::io::Result<CmdOut> {
    let mut command = cmd.command();
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    command.stdin(if cmd.stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = command.spawn()?;
    if let (Some(input), Some(mut stdin)) = (&cmd.stdin, child.stdin.take()) {
        // A program that exits before reading closes the pipe: its status tells why.
        let _ = stdin.write_all(input).await;
    }
    let out = child.wait_with_output().await?;
    Ok(CmdOut {
        ok: out.status.success(),
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
        stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

/// Runs `cmd` and returns the failure text (no secret value) when it did not succeed.
async fn run_step(what: &str, cmd: &Cmd, secrets: &[String]) -> Result<CmdOut, String> {
    match run_cmd(cmd).await {
        Ok(out) if out.ok => Ok(out),
        Ok(out) => {
            let code = out
                .code
                .map_or_else(|| "a signal".to_owned(), |c| format!("exit {c}"));
            let detail = scrub(&format!("{}\n{}", out.stderr, out.stdout), secrets);
            Err(if detail.is_empty() {
                format!("{what} failed ({code})")
            } else {
                format!("{what} failed ({code}): {detail}")
            })
        }
        Err(e) => Err(format!("cannot run {what}: {e}")),
    }
}

/// A child process this command watches.
struct Proc {
    child: Child,
}

impl Proc {
    fn spawn(cmd: &Cmd, log: &Path) -> std::io::Result<Self> {
        let log = OpenOptions::new()
            .create(true)
            .append(true)
            .mode_private()
            .open(log)?;
        let mut command = cmd.command();
        command
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log));
        Ok(Self {
            child: command.spawn()?,
        })
    }

    /// The way it ended, when it has ended.
    fn exited(&mut self) -> Option<String> {
        match self.child.try_wait() {
            Ok(None) => None,
            Ok(Some(status)) => Some(
                status
                    .code()
                    .map_or_else(|| "a signal".to_owned(), |c| format!("exit {c}")),
            ),
            Err(e) => Some(format!("an error: {e}")),
        }
    }

    fn signal(&self, name: &str) {
        if let Some(pid) = self.child.id() {
            let _ = std::process::Command::new("kill")
                .arg(format!("-{name}"))
                .arg(pid.to_string())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }

    async fn wait_gone<H: Host>(&mut self, host: &H, limits: &Limits) -> bool {
        for _ in 0..limits.stop_attempts {
            if self.exited().is_some() {
                return true;
            }
            host.sleep(limits.stop_interval).await;
        }
        self.exited().is_some()
    }

    async fn kill<H: Host>(&mut self, host: &H, limits: &Limits) {
        let _ = self.child.start_kill();
        self.wait_gone(host, limits).await;
    }
}

trait OpenOptionsPrivate {
    fn mode_private(&mut self) -> &mut Self;
}

impl OpenOptionsPrivate for OpenOptions {
    fn mode_private(&mut self) -> &mut Self {
        use std::os::unix::fs::OpenOptionsExt as _;
        self.mode(0o600)
    }
}

// ---------------------------------------------------------------------------------------------
// PostgreSQL discovery
// ---------------------------------------------------------------------------------------------

/// The major version in the output of `postgres --version`.
fn major_of(version_output: &str) -> Option<(u32, String)> {
    let token = version_output
        .split_whitespace()
        .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))?;
    let digits: String = token.chars().take_while(char::is_ascii_digit).collect();
    Some((digits.parse().ok()?, token.to_owned()))
}

/// The first directory of the documented order that holds a usable PostgreSQL 17.
pub(crate) async fn discover_pg(cfg: &Config) -> Result<PathBuf, Failure> {
    let mut fixed: Vec<PathBuf> = Vec::new();
    fixed.extend(cfg.pg_bin_dir.clone());
    fixed.extend(cfg.pg_bin_dir_env.clone());
    fixed.extend(cfg.fixed_pg_dirs.iter().cloned());
    let on_path: Vec<PathBuf> = cfg
        .path_var
        .split(':')
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
        .filter(|d| d.join("postgres").is_file())
        .collect();
    let mut wrong: Vec<String> = Vec::new();
    let mut wrong_major: Option<u32> = None;
    for dir in fixed.iter().chain(&on_path) {
        let postgres = dir.join("postgres");
        if !postgres.is_file() {
            continue;
        }
        let Ok(out) = run_cmd(&Cmd::new(&postgres, &["--version"])).await else {
            continue;
        };
        let Some((major, version)) = major_of(&out.stdout) else {
            continue;
        };
        if major != PG_MAJOR {
            wrong_major.get_or_insert(major);
            wrong.push(format!("{version} in {}", dir.display()));
            continue;
        }
        if PG_PROGRAMS.iter().all(|p| dir.join(p).is_file()) {
            return Ok(dir.clone());
        }
    }
    if wrong.is_empty() {
        let places: Vec<String> = fixed
            .iter()
            .chain(&on_path)
            .map(|d| d.display().to_string())
            .collect();
        Err(Failure::new(
            "postgres_missing",
            format!(
                "PostgreSQL {PG_MAJOR} was not found (it needs {} side by side); looked in {} and on PATH",
                PG_PROGRAMS.join(", "),
                places.join(", ")
            ),
        ))
    } else {
        let mut failure = Failure::new(
            "postgres_wrong_version",
            format!(
                "PostgreSQL {PG_MAJOR} is needed, found {}",
                wrong.join(", ")
            ),
        );
        failure.found = wrong_major.map(|m| m.to_string());
        Err(failure)
    }
}

// ---------------------------------------------------------------------------------------------
// The home, the lock, the secrets and the ports
// ---------------------------------------------------------------------------------------------

fn prepare_dirs(home: &Path) -> Result<(), Failure> {
    for dir in ["", "run", "files", "plugins", "runner", "backups", "logs"] {
        create_private_dir(&home.join(dir))?;
    }
    Ok(())
}

/// `run/stopping`: the holder of the lock has begun to stop. The next holder removes it.
fn stopping_marker(home: &Path) -> PathBuf {
    home.join("run").join("stopping")
}

/// Says that this run, which holds the lock, is stopping, before it stops its children (the
/// server's own stop can take up to 30 s), so a start that waits for the lock knows to wait.
fn mark_stopping(home: &Path) {
    let _ = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode_private()
        .open(stopping_marker(home));
}

/// The address of the lock's holder when it answers there (`ports.json` of the same home).
async fn answering_holder<H: Host>(host: &H, home: &Path) -> Option<String> {
    let text = fs::read_to_string(home.join("ports.json")).ok()?;
    let port = serde_json::from_str::<Value>(&text).ok()?["app"].as_u64()?;
    let port = u16::try_from(port).ok()?;
    host.health_ready(port)
        .await
        .then(|| format!("http://127.0.0.1:{port}"))
}

/// The lock of the home: held while this process lives, so a second start is `already_running`.
///
/// A held lock is waited for (up to [`Limits::lock_wait_attempts`]) when its holder is stopping
/// (`run/stopping`) or does not answer at its address: a Wrapt that was just quit can hold it for
/// the length of its own stop. A holder that answers and is not stopping is `already_running` at
/// once, and so is one that still holds it when the wait ends. `None`: a stop was asked for while
/// waiting.
async fn take_lock<H: Host>(
    host: &H,
    cfg: &Config,
    ev: &mut Events<'_>,
) -> Result<Option<File>, Failure> {
    let home = &cfg.home;
    let path = home.join("run").join("run.lock");
    let file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .mode_private()
        .open(&path)
        .map_err(|e| Failure::init(format!("cannot open {}: {e}", path.display())))?;
    let limits = &cfg.limits;
    let budget = limits.lock_wait_interval * limits.lock_wait_attempts;
    // The pauses plus the time the probes of the holder took, so the wait keeps to its budget.
    let mut waited = Duration::ZERO;
    let mut attempt: u32 = 0;
    loop {
        match file.try_lock() {
            Ok(()) => {
                // The mark of the previous holder.
                let _ = fs::remove_file(stopping_marker(home));
                return Ok(Some(file));
            }
            Err(fs::TryLockError::WouldBlock) => {}
            Err(fs::TryLockError::Error(e)) => {
                return Err(Failure::init(format!(
                    "cannot lock {}: {e}",
                    path.display()
                )));
            }
        }
        if attempt.is_multiple_of(LOCK_PROBE_EVERY) && !stopping_marker(home).exists() {
            let began = std::time::Instant::now();
            let answer = answering_holder(host, home).await;
            waited += began.elapsed();
            if let Some(url) = answer {
                return Err(Failure::new(
                    "already_running",
                    format!(
                        "another wrapt is running the server in {} and answers at {url}",
                        home.display()
                    ),
                ));
            }
        }
        if waited >= budget {
            return Err(Failure::new(
                "already_running",
                format!(
                    "another wrapt holds {} and did not stop within {} s",
                    home.display(),
                    budget.as_secs()
                ),
            ));
        }
        if host.stop_requested() {
            return Ok(None);
        }
        if attempt == 0 {
            ev.emit(
                "waiting",
                json!({ "home": home, "seconds": budget.as_secs() }),
            );
        }
        host.sleep(limits.lock_wait_interval).await;
        waited += limits.lock_wait_interval;
        attempt += 1;
    }
}

/// Fills `server.env` (never overwriting a value) and returns its settings.
fn load_secrets(home: &Path) -> Result<(String, BTreeMap<String, String>), Failure> {
    let path = home.join("server.env");
    let existing = fs::read_to_string(&path).unwrap_or_default();
    let filled = fill_secrets(&existing, generate_secret)?;
    let filled = fill_role_keys(&filled, generate_secret)?;
    if filled != existing || !path.exists() {
        if path.exists() {
            rewrite(&path, &filled)?;
        } else {
            write_private(&path, &filled)?;
        }
    }
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600))
        .map_err(|e| Failure::init(format!("cannot protect {}: {e}", path.display())))?;
    let entries = dotenv_entries(&filled).into_iter().collect();
    Ok((filled, entries))
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct Ports {
    app: u16,
    blob: u16,
    sandbox: u16,
    hooks: u16,
    postgres: u16,
    /// The console gateway's browser listener beside the managed local runner (LC1). Absent in
    /// a file from before it; chosen again when taken (nothing outside one run depends on it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    console: Option<u16>,
    /// The console gateway's tunnel listener (LC1), as `console`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    tunnel: Option<u16>,
}

impl Ports {
    fn named(&self) -> [(&'static str, u16); 5] {
        [
            ("app", self.app),
            ("blob", self.blob),
            ("sandbox", self.sandbox),
            ("hooks", self.hooks),
            ("postgres", self.postgres),
        ]
    }
}

/// `ports.json`: the five fixed ports are written once, and a persisted one that is taken later
/// is `port_in_use`. The console pair (LC1) is added to a file without it and moves when taken.
fn load_ports<H: Host>(host: &H, home: &Path) -> Result<Ports, Failure> {
    let path = home.join("ports.json");
    let mut ports = fixed_ports(host, &path)?;
    if console_pair(host, &mut ports) {
        write_ports(&path, &ports)?;
    }
    Ok(ports)
}

fn write_ports(path: &Path, ports: &Ports) -> Result<(), Failure> {
    let text = serde_json::to_string_pretty(ports)
        .map_err(|e| Failure::init(format!("cannot write ports.json: {e}")))?;
    write_private(path, &format!("{text}\n"))?;
    Ok(())
}

/// The console gateway's two ports (LC1): kept while both are free, otherwise chosen from the
/// block, never one of the five. Returns whether they changed. No free pair leaves them unset
/// (there is no console then; the server still starts).
fn console_pair<H: Host>(host: &H, ports: &mut Ports) -> bool {
    let before = (ports.console, ports.tunnel);
    let fixed: Vec<u16> = ports.named().iter().map(|(_, p)| *p).collect();
    let usable = |p: Option<u16>| p.filter(|p| !fixed.contains(p) && host.port_free(*p));
    let (mut console, mut tunnel) = (usable(ports.console), usable(ports.tunnel));
    if console.is_some() && console == tunnel {
        tunnel = None;
    }
    let kept = [console, tunnel];
    let mut free = (PORT_FIRST..=PORT_LAST)
        .filter(|p| !fixed.contains(p) && !kept.contains(&Some(*p)))
        .filter(|p| host.port_free(*p));
    if console.is_none() {
        console = free.next();
    }
    if tunnel.is_none() {
        tunnel = free.next();
    }
    if console.is_none() || tunnel.is_none() {
        (console, tunnel) = (None, None);
    }
    ports.console = console;
    ports.tunnel = tunnel;
    (ports.console, ports.tunnel) != before
}

fn fixed_ports<H: Host>(host: &H, path: &Path) -> Result<Ports, Failure> {
    if let Ok(text) = fs::read_to_string(path) {
        let ports: Ports = serde_json::from_str(&text)
            .map_err(|e| Failure::init(format!("{} is not valid: {e}", path.display())))?;
        for (name, port) in ports.named() {
            if !host.port_free(port) {
                let mut failure = Failure::new(
                    "port_in_use",
                    format!(
                        "port {port} ({name}) is in use by another program; the address of this \
                         server cannot move, so stop that program and start again"
                    ),
                );
                failure.port = Some(port);
                return Err(failure);
            }
        }
        return Ok(ports);
    }
    let mut free = (PORT_FIRST..=PORT_LAST).filter(|p| host.port_free(*p));
    let mut next = || {
        free.next()
            .ok_or_else(|| Failure::init(format!("no free port from {PORT_FIRST} to {PORT_LAST}")))
    };
    let ports = Ports {
        app: next()?,
        blob: next()?,
        sandbox: next()?,
        hooks: next()?,
        postgres: next()?,
        console: None,
        tunnel: None,
    };
    write_ports(path, &ports)?;
    Ok(ports)
}

// ---------------------------------------------------------------------------------------------
// Agent CLIs
// ---------------------------------------------------------------------------------------------

/// The file in `<home>/tools` that holds the lockfile of the last complete install.
const INSTALLED_MARKER: &str = ".installed";

/// Installs the pinned agent CLIs into `<home>/tools` when its lockfile differs from the
/// toolchain's. It never fails the run: a failure is an event and the next start retries.
async fn install_tools(cfg: &Config, secrets: &[String], ev: &Sender<(&'static str, Value)>) {
    let emit = |name: &'static str, fields: Value| {
        let _ = ev.send((name, fields));
    };
    let toolchain = cfg.bin_dir.join("toolchain");
    let agents = toolchain.join("agents");
    if !agents.is_dir() {
        return;
    }
    let tools = cfg.home.join("tools");
    let lock = fs::read(agents.join("package-lock.json"));
    let Ok(wanted) = lock else {
        emit(
            "tools_failed",
            json!({ "message": "the toolchain has no agents/package-lock.json" }),
        );
        return;
    };
    // The marker is written only after `npm ci` succeeded, so an install that was cut short
    // (the lockfile and a partial `node_modules` are already there) is never taken for done.
    let marker = tools.join(INSTALLED_MARKER);
    if fs::read(&marker).ok().as_deref() == Some(wanted.as_slice())
        && tools.join("node_modules").is_dir()
    {
        return;
    }
    emit("tools_installing", json!({}));
    let _ = fs::remove_file(&marker);
    let result = async {
        fs::create_dir_all(&tools)
            .map_err(|e| format!("cannot create {}: {e}", tools.display()))?;
        for name in ["package.json", "package-lock.json"] {
            let from = agents.join(name);
            if from.is_file() {
                fs::copy(&from, tools.join(name))
                    .map_err(|e| format!("cannot copy {name}: {e}"))?;
            }
        }
        let node_bin = toolchain.join("node").join("bin");
        let path = format!("{}:{}", node_bin.display(), cfg.path_var);
        let mut cmd =
            Cmd::new(node_bin.join("npm"), &["ci", "--no-audit", "--no-fund"]).env("PATH", path);
        cmd.cwd = Some(tools.clone());
        run_step("`npm ci`", &cmd, secrets).await?;
        fs::write(&marker, &wanted).map_err(|e| format!("cannot write {}: {e}", marker.display()))
    }
    .await;
    match result {
        Ok(()) => emit("tools_ready", json!({})),
        Err(message) => {
            // Without the marker the next start installs again.
            emit("tools_failed", json!({ "message": message }));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The run
// ---------------------------------------------------------------------------------------------

/// What the later steps share.
struct Ctx {
    pg_bin: PathBuf,
    ports: Ports,
    entries: BTreeMap<String, String>,
}

impl Ctx {
    fn password(&self, key: &str) -> String {
        self.entries.get(key).cloned().unwrap_or_default()
    }

    fn pg_env(&self, cmd: Cmd) -> Cmd {
        cmd.env("PGPASSWORD", self.password("WRAPT_PG_PASSWORD"))
    }

    /// Every client reaches the cluster over loopback TCP: there is no Unix socket, whose path
    /// limit (about 104 bytes on macOS) a long app-data directory would exceed. The password
    /// goes through `PGPASSWORD` in the child's environment, never through argv.
    fn tcp_args(&self) -> Vec<String> {
        vec![
            "-h".to_owned(),
            "127.0.0.1".to_owned(),
            "-p".to_owned(),
            self.ports.postgres.to_string(),
            "-U".to_owned(),
            SUPERUSER.to_owned(),
        ]
    }

    fn pg_cmd(&self, program: &str, extra: &[&str]) -> Cmd {
        let mut cmd = Cmd::new(self.pg_bin.join(program), &[]);
        cmd.args = self.tcp_args();
        cmd.args.extend(extra.iter().map(|a| (*a).to_owned()));
        self.pg_env(cmd)
    }
}

/// Runs the server until it is stopped. Returns the exit code.
pub(crate) async fn execute<H: Host>(host: &H, cfg: &Config, io: &mut Io) -> u8 {
    let mut ev = Events {
        io,
        json: cfg.json,
        secrets: Vec::new(),
    };
    ev.emit("starting", json!({ "home": cfg.home }));
    match supervise(host, cfg, &mut ev).await {
        Ok(()) => {
            ev.emit("stopped", json!({}));
            0
        }
        Err(failure) => {
            ev.failed(&failure);
            1
        }
    }
}

async fn supervise<H: Host>(host: &H, cfg: &Config, ev: &mut Events<'_>) -> Result<(), Failure> {
    prepare_dirs(&cfg.home)?;
    let Some(_lock) = take_lock(host, cfg, ev).await? else {
        ev.emit("stopping", json!({}));
        return Ok(());
    };
    // Asked to stop before anything started (the program that started this one is already
    // gone): nothing to start, nothing to stop.
    if host.stop_requested() {
        ev.emit("stopping", json!({}));
        return Ok(());
    }
    let pg_bin = discover_pg(cfg).await?;
    let server_bin = cfg.bin_dir.join("wrapt-server");
    if !server_bin.is_file() {
        return Err(Failure::new(
            "server_failed",
            format!("wrapt-server is not in {}", cfg.bin_dir.display()),
        ));
    }
    let (text, entries) = load_secrets(&cfg.home)?;
    ev.secrets = secret_values(&text);
    ev.secrets.extend(entries.values().cloned());
    let ports = load_ports(host, &cfg.home)?;
    let ctx = Ctx {
        pg_bin,
        ports,
        entries,
    };

    init_cluster(cfg, &ctx, &ev.secrets).await?;

    ev.emit("postgres_starting", json!({}));
    // An app opened from the Finder, Launchpad or the Dock has no `LANG`. Postgres on macOS
    // then asks the system for its locale, which starts a thread, and the postmaster stops
    // ("postmaster became multithreaded during startup"). The cluster is `--locale=C` anyway.
    let mut pg = Proc::spawn(
        &Cmd::new(
            ctx.pg_bin.join("postgres"),
            &[
                "-D",
                &cfg.home.join("pg").display().to_string(),
                "-c",
                "listen_addresses=127.0.0.1",
                "-p",
                &ports.postgres.to_string(),
                "-c",
                "unix_socket_directories=",
                // As in the Compose file, for the plugins' connections. Here and not in
                // `postgresql.conf`, so that an installation from before has it too.
                "-c",
                "max_connections=300",
            ],
        )
        .env("LC_ALL", "C"),
        &cfg.home.join("logs").join("postgres.log"),
    )
    .map_err(|e| Failure::new("postgres_failed", format!("cannot start postgres: {e}")))?;
    let result = with_postgres(host, cfg, &ctx, ev, &mut pg).await;
    mark_stopping(&cfg.home);
    stop_postgres(host, cfg, &ctx, &mut pg).await;
    result
}

/// The first start: `initdb` into an empty `pg/`, the superuser password through a temporary
/// 0600 file that is removed afterwards.
async fn init_cluster(cfg: &Config, ctx: &Ctx, secrets: &[String]) -> Result<(), Failure> {
    let pg = cfg.home.join("pg");
    if pg.join("PG_VERSION").is_file() {
        return Ok(());
    }
    // A partial cluster of an earlier failed start is replaced.
    if pg.exists() {
        fs::remove_dir_all(&pg)
            .map_err(|e| Failure::init(format!("cannot clear {}: {e}", pg.display())))?;
    }
    create_private_dir(&pg)?;
    let pwfile = cfg
        .home
        .join("run")
        .join(format!("pg-pw-{}", std::process::id()));
    let _ = fs::remove_file(&pwfile);
    {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode_private()
            .open(&pwfile)
            .map_err(|e| Failure::init(format!("cannot write the password file: {e}")))?;
        writeln!(file, "{}", ctx.password("WRAPT_PG_PASSWORD"))
            .map_err(|e| Failure::init(format!("cannot write the password file: {e}")))?;
    }
    let cmd = Cmd::new(
        ctx.pg_bin.join("initdb"),
        &[
            "-D",
            &pg.display().to_string(),
            "--auth=scram-sha-256",
            &format!("--username={SUPERUSER}"),
            &format!("--pwfile={}", pwfile.display()),
            "-E",
            "UTF8",
            "--locale=C",
        ],
    );
    let result = run_step("`initdb`", &cmd, secrets).await;
    let _ = fs::remove_file(&pwfile);
    result.map(|_| ()).map_err(Failure::init)
}

/// Waits for PostgreSQL, sets up the roles and the backup, then runs the server. `Ok` is a clean
/// stop; the caller stops PostgreSQL either way.
async fn with_postgres<H: Host>(
    host: &H,
    cfg: &Config,
    ctx: &Ctx,
    ev: &mut Events<'_>,
    pg: &mut Proc,
) -> Result<(), Failure> {
    let limits = &cfg.limits;
    let mut ready = false;
    for _ in 0..limits.pg_ready_attempts {
        if host.stop_requested() {
            ev.emit("stopping", json!({}));
            return Ok(());
        }
        if let Some(how) = pg.exited() {
            return Err(Failure::new(
                "postgres_failed",
                format!("postgres exited ({how}) before it was ready; see logs/postgres.log"),
            ));
        }
        let probe = ctx.pg_cmd("pg_isready", &[]);
        if matches!(run_cmd(&probe).await, Ok(out) if out.ok) {
            ready = true;
            break;
        }
        host.sleep(limits.pg_ready_interval).await;
    }
    if !ready {
        return Err(Failure::new(
            "not_ready",
            "PostgreSQL did not become ready in time; see logs/postgres.log",
        ));
    }
    ev.emit("postgres_ready", json!({}));
    provision_roles(ctx, &ev.secrets).await?;
    backup_if_upgraded(host, cfg, ctx, ev).await?;

    let mut server = Proc::spawn(
        &server_cmd(cfg, ctx),
        &cfg.home.join("logs").join("server.log"),
    )
    .map_err(|e| Failure::new("server_failed", format!("cannot start wrapt-server: {e}")))?;
    ev.emit("migrating", json!({}));
    let result = serve(host, cfg, ctx, ev, &mut server, pg).await;
    mark_stopping(&cfg.home);
    // The server first, so it finishes its requests before the database goes.
    server.signal("TERM");
    if !server.wait_gone(host, limits).await {
        server.kill(host, limits).await;
    }
    result
}

/// The database and the two application logins, created or repaired on every start.
async fn provision_roles(ctx: &Ctx, secrets: &[String]) -> Result<(), Failure> {
    let base = ["-v", "ON_ERROR_STOP=1", "-X", "-q"];
    let create = format!(
        "SELECT 'CREATE DATABASE {DATABASE}' WHERE NOT EXISTS \
         (SELECT 1 FROM pg_database WHERE datname = '{DATABASE}')\n\\gexec\n"
    );
    let mut cmd = ctx.pg_cmd("psql", &[&base[..], &["-d", "postgres"]].concat());
    cmd.program = ctx.pg_bin.join("psql");
    cmd.stdin = Some(create.into_bytes());
    run_step("creating the database", &cmd, secrets)
        .await
        .map_err(Failure::init)?;

    let db_arg = format!("db={DATABASE}");
    let mut cmd = ctx.pg_cmd(
        "psql",
        &[&base[..], &["-d", DATABASE, "-v", &db_arg]].concat(),
    );
    cmd = cmd
        .env(
            "WRAPT_PG_APP_PASSWORD",
            ctx.password("WRAPT_PG_APP_PASSWORD"),
        )
        .env(
            "WRAPT_PG_MIGRATOR_PASSWORD",
            ctx.password("WRAPT_PG_MIGRATOR_PASSWORD"),
        );
    cmd.stdin = Some(ROLES_SQL.as_bytes().to_vec());
    run_step("creating the database logins", &cmd, secrets)
        .await
        .map_err(Failure::init)?;
    Ok(())
}

/// A version change dumps the database into `backups/` first; a failing dump refuses to start.
async fn backup_if_upgraded<H: Host>(
    host: &H,
    cfg: &Config,
    ctx: &Ctx,
    ev: &mut Events<'_>,
) -> Result<(), Failure> {
    let Ok(old) = fs::read_to_string(cfg.home.join("version")) else {
        return Ok(());
    };
    let old = old.trim();
    if old.is_empty() || old == cfg.version {
        return Ok(());
    }
    let safe: String = old
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let stamp = host.now().strftime("%Y%m%dT%H%M%SZ");
    let file = cfg
        .home
        .join("backups")
        .join(format!("{safe}-{stamp}.dump"));
    let target = file.display().to_string();
    let cmd = ctx.pg_cmd("pg_dump", &["-Fc", "-f", &target, DATABASE]);
    ev.emit("backing_up", json!({}));
    if let Err(message) = run_step("`pg_dump`", &cmd, &ev.secrets).await {
        let _ = fs::remove_file(&file);
        return Err(Failure::new(
            "backup_failed",
            format!("the backup before the upgrade failed, so nothing was changed: {message}"),
        ));
    }
    let _ = fs::set_permissions(&file, fs::Permissions::from_mode(0o600));
    Ok(())
}

/// Where Homebrew puts `tmux` and the like, on Apple Silicon and on Intel.
const HOMEBREW_DIRS: [&str; 2] = ["/opt/homebrew/bin", "/usr/local/bin"];

/// The `PATH` the server inherits. An app started from Finder has launchd's `PATH`
/// (`/usr/bin:/bin:/usr/sbin:/sbin`), which hides Homebrew's tools from the local runner's tool
/// facts; on macOS the Homebrew directories are appended after the inherited ones (the person's
/// own order keeps precedence) when they are not in it already. The server's own `PATH` is what
/// the runner's tool lookup and its child's `PATH` are built from.
pub(super) fn inherited_path(inherited: &str, macos: bool) -> String {
    if !macos {
        return inherited.to_owned();
    }
    let mut dirs: Vec<&str> = inherited.split(':').filter(|d| !d.is_empty()).collect();
    for dir in HOMEBREW_DIRS {
        if !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    dirs.join(":")
}

/// `wrapt-server serve --with-worker` with exactly the settings the self-host stack gives it,
/// every listener on 127.0.0.1.
fn server_cmd(cfg: &Config, ctx: &Ctx) -> Cmd {
    let p = ctx.ports;
    let home = &cfg.home;
    let toolchain = cfg.bin_dir.join("toolchain");
    let extra_path = format!(
        "{}:{}:{}",
        toolchain.join("node").join("bin").display(),
        home.join("tools")
            .join("node_modules")
            .join(".bin")
            .display(),
        cfg.bin_dir.display()
    );
    let origin = format!("http://127.0.0.1:{}", p.app);
    let db = |user: &str, key: &str| {
        format!(
            "postgres://{user}:{}@127.0.0.1:{}/{DATABASE}",
            ctx.password(key),
            p.postgres
        )
    };
    let mut cmd = Cmd::new(
        cfg.bin_dir.join("wrapt-server"),
        &["serve", "--with-worker"],
    );
    cmd.clear_env = true;
    cmd.cwd = Some(home.clone());
    let mut envs: Vec<(String, String)> = cfg.inherit.clone();
    // The settings of `server.env` (secrets and the operator's own lines) come first, so none of
    // them can replace a setting below.
    envs.extend(
        ctx.entries
            .iter()
            .filter(|(k, _)| !PG_PASSWORDS.contains(&k.as_str()))
            .map(|(k, v)| (k.clone(), v.clone())),
    );
    let fixed = [
        (
            "PATH",
            format!(
                "{extra_path}:{}",
                inherited_path(&cfg.path_var, cfg!(target_os = "macos"))
            ),
        ),
        ("WRAPT_ENV", "selfhost".to_owned()),
        (
            "WRAPT__RELOCATION__PG_BIN_DIR",
            ctx.pg_bin.display().to_string(),
        ),
        (
            "WRAPT__RELOCATION__DATABASE_DIR",
            home.join("pg").display().to_string(),
        ),
        (
            "WRAPT_CONFIG_DIR",
            cfg.bin_dir.join("config").display().to_string(),
        ),
        ("WRAPT__DB__URL", db("harness_app", "WRAPT_PG_APP_PASSWORD")),
        (
            "WRAPT__MIGRATOR__URL",
            db("harness_migrator", "WRAPT_PG_MIGRATOR_PASSWORD"),
        ),
        ("WRAPT__IDENTITY__PUBLIC_ORIGIN", origin.clone()),
        ("WRAPT__HTTP__APP_ORIGIN", origin),
        (
            "WRAPT__IDENTITY__LOCAL_ACCESS__PUBLISHED_BIND",
            "127.0.0.1".to_owned(),
        ),
        ("WRAPT__SERVER__LISTEN", format!("127.0.0.1:{}", p.app)),
        (
            "WRAPT__SERVER__SANDBOX_LISTEN",
            format!("127.0.0.1:{}", p.sandbox),
        ),
        (
            "WRAPT__SERVER__HOOKS_LISTEN",
            format!("127.0.0.1:{}", p.hooks),
        ),
        (
            "WRAPT__WEB__DIR",
            cfg.bin_dir.join("dist").display().to_string(),
        ),
        ("WRAPT__FILES__BACKEND", "local".to_owned()),
        // Required, and `selfhost.toml` has none: the value `compose.selfhost.yaml` sets, so a
        // move from this computer to a Compose server finds the same prefix.
        ("WRAPT__FILES__BUCKET_PREFIX", "workplace".to_owned()),
        (
            "WRAPT__FILES__LOCAL__DIR",
            home.join("files").display().to_string(),
        ),
        (
            "WRAPT__FILES__LOCAL__BLOB_LISTEN",
            format!("127.0.0.1:{}", p.blob),
        ),
        (
            "WRAPT__FILES__LOCAL__BLOB_ORIGIN",
            format!("http://127.0.0.1:{}", p.blob),
        ),
        (
            "WRAPT_PLUGINS_STORE_DIR",
            home.join("plugins").display().to_string(),
        ),
        (
            "WRAPT__RUNNERS__MANAGED__ROOT",
            home.join("runner").display().to_string(),
        ),
        (
            "WRAPT__RUNNERS__MANAGED__TOOLCHAIN_DIR",
            toolchain.display().to_string(),
        ),
        ("WRAPT__RUNNERS__MANAGED__EXTRA_PATH", extra_path),
        (
            "WRAPT_WP_BIN",
            cfg.bin_dir.join("wrapt").display().to_string(),
        ),
    ];
    // LC1: the console gateway beside the managed local runner, when the pair was found.
    let console = p.console.zip(p.tunnel).map(|(console, tunnel)| {
        [
            (
                "WRAPT__RUNNERS__MANAGED__CONSOLE_LISTEN",
                format!("127.0.0.1:{console}"),
            ),
            (
                "WRAPT__RUNNERS__MANAGED__TUNNEL_LISTEN",
                format!("127.0.0.1:{tunnel}"),
            ),
        ]
    });
    let fixed: Vec<(&str, String)> = fixed
        .into_iter()
        .chain(console.into_iter().flatten())
        .collect();
    let names: HashSet<&str> = fixed.iter().map(|(k, _)| *k).collect();
    envs.retain(|(k, _)| !names.contains(k.as_str()));
    envs.extend(fixed.into_iter().map(|(k, v)| (k.to_owned(), v)));
    cmd.envs = envs;
    cmd
}

/// Waits for the server, writes `version`, then watches both children and the stop flag.
async fn serve<H: Host>(
    host: &H,
    cfg: &Config,
    ctx: &Ctx,
    ev: &mut Events<'_>,
    server: &mut Proc,
    pg: &mut Proc,
) -> Result<(), Failure> {
    let limits = &cfg.limits;
    let check_children = |server: &mut Proc, pg: &mut Proc| -> Result<(), Failure> {
        if let Some(how) = server.exited() {
            return Err(Failure::new(
                "server_failed",
                format!("wrapt-server exited ({how}); see logs/server.log"),
            ));
        }
        if let Some(how) = pg.exited() {
            return Err(Failure::new(
                "postgres_failed",
                format!("postgres exited ({how}); see logs/postgres.log"),
            ));
        }
        Ok(())
    };
    let mut ready = false;
    for _ in 0..limits.server_ready_attempts {
        if host.stop_requested() {
            ev.emit("stopping", json!({}));
            return Ok(());
        }
        check_children(server, pg)?;
        if host.health_ready(ctx.ports.app).await {
            ready = true;
            break;
        }
        host.sleep(limits.server_ready_interval).await;
    }
    if !ready {
        return Err(Failure::new(
            "not_ready",
            "the server did not become ready in time; see logs/server.log",
        ));
    }
    let version_path = cfg.home.join("version");
    fs::write(&version_path, format!("{}\n", cfg.version))
        .map_err(|e| Failure::init(format!("cannot write {}: {e}", version_path.display())))?;
    ev.emit(
        "ready",
        json!({ "url": format!("http://127.0.0.1:{}", ctx.ports.app), "version": cfg.version }),
    );
    // The agent CLIs install beside the supervision, so a first `npm ci` never delays `ready`.
    // The future is dropped when this function returns, which kills a running npm (the stop
    // signal, or a child that exited) before the normal stop order starts.
    let (tx, rx) = channel();
    let secrets = ev.secrets.clone();
    let mut tools = std::pin::pin!(install_tools(cfg, &secrets, &tx));
    let mut tools_done = false;
    loop {
        while let Ok((name, fields)) = rx.try_recv() {
            ev.emit(name, fields);
        }
        if host.stop_requested() {
            ev.emit("stopping", json!({}));
            return Ok(());
        }
        check_children(server, pg)?;
        tokio::select! {
            biased;
            () = &mut tools, if !tools_done => tools_done = true,
            () = host.sleep(limits.poll_interval) => {}
        }
    }
}

/// `pg_ctl stop -m fast`, then the wait for the process; the process is signalled or killed when
/// `pg_ctl` cannot do it.
async fn stop_postgres<H: Host>(host: &H, cfg: &Config, ctx: &Ctx, pg: &mut Proc) {
    if pg.exited().is_none() {
        let data = cfg.home.join("pg").display().to_string();
        let stop = Cmd::new(
            ctx.pg_bin.join("pg_ctl"),
            &["stop", "-D", &data, "-m", "fast", "-w"],
        );
        if !matches!(run_cmd(&stop).await, Ok(out) if out.ok) {
            pg.signal("INT");
        }
        if !pg.wait_gone(host, &cfg.limits).await {
            pg.kill(host, &cfg.limits).await;
        }
    }
}
