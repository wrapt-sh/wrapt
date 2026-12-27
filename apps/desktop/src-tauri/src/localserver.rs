//! The local server on this computer (OV3):
//! the record that says it exists, the command that runs it, the parser of its `--json` events and
//! the supervisor that keeps it running. No Tauri types: the process is behind [`ProcessSpawner`]
//! and the tests use a fake one with tokio's paused clock.
//!
//! The server is `wrapt server run --no-docker --json --stop-with-parent <the app's pid>` (a child
//! of the app, in a process group of its own). The supervisor runs whenever the record exists, whether or not an
//! instance entry points at the server. Every quit of the app stops it in order first (`quit.rs`).

use std::collections::VecDeque;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::origin::Origin;

/// How long the child gets after SIGTERM before it is killed.
pub const STOP_WAIT: Duration = Duration::from_secs(40);
/// The wait after the kill for the exit to be seen (a bound, so a stop always ends).
const KILL_WAIT: Duration = Duration::from_secs(5);
/// The first back-off delay; it doubles up to [`BACKOFF_MAX`].
pub const BACKOFF_FIRST: Duration = Duration::from_secs(1);
pub const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// A run that stayed ready this long starts the back-off over.
const STABLE: Duration = Duration::from_secs(60);
/// This many failures within [`FAIL_WINDOW`] end the restarts.
pub const MAX_FAILURES: usize = 5;
pub const FAIL_WINDOW: Duration = Duration::from_secs(600);

/// Failure codes a restart cannot fix: the supervisor stops at once.
const NOT_RETRYABLE: [&str; 5] = [
    "postgres_missing",
    "postgres_wrong_version",
    "port_in_use",
    "already_running",
    "backup_failed",
];

fn lock<X>(m: &Mutex<X>) -> MutexGuard<'_, X> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

// ---------------------------------------------------------------------------------------------
// The record and the command line
// ---------------------------------------------------------------------------------------------

/// `<app data>/localserver.json`: the local server exists. Apart from `instances.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub home: PathBuf,
    pub created_at: u64,
    /// The local instance entry was created once (so removing or re-pointing it is not undone
    /// by the next `ready`).
    #[serde(default)]
    pub entry_created: bool,
}

/// The home of the local server: `<app data>/server`.
#[must_use]
pub fn home_of(data_dir: &Path) -> PathBuf {
    data_dir.join("server")
}

impl Record {
    fn path(data_dir: &Path) -> PathBuf {
        data_dir.join("localserver.json")
    }

    /// A new record for `data_dir`.
    #[must_use]
    pub fn new(data_dir: &Path, now: u64) -> Self {
        Self {
            home: home_of(data_dir),
            created_at: now,
            entry_created: false,
        }
    }

    /// The record, when the file is readable and its home is the one this app uses (a record that
    /// names another directory is ignored, so it can never make the app delete or run one).
    #[must_use]
    pub fn load(data_dir: &Path) -> Option<Self> {
        let bytes = std::fs::read(Self::path(data_dir)).ok()?;
        let record: Self = serde_json::from_slice(&bytes).ok()?;
        (record.home == home_of(data_dir)).then_some(record)
    }

    /// # Errors
    /// A write failure.
    pub fn save(&self, data_dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(data_dir)?;
        let path = Self::path(data_dir);
        let tmp = path.with_extension("json.tmp");
        let json = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, &path)
    }

    /// # Errors
    /// A failure other than "not there".
    pub fn remove(data_dir: &Path) -> std::io::Result<()> {
        match std::fs::remove_file(Self::path(data_dir)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Whether the home is on disk (the supervisor starts at app start only then).
    #[must_use]
    pub fn home_exists(&self) -> bool {
        self.home.is_dir()
    }
}

/// The directory of the `wrapt` binary the server runs from: `WRAPT_DESKTOP_SERVER_DIR` when it
/// is set and not empty (development with a source build), else `<resources>/server`.
#[must_use]
pub fn bin_dir(resources: Option<&Path>, from_env: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    match from_env {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir)),
        _ => resources.map(|r| r.join("server")),
    }
}

/// What to run: the program, its arguments and the file its stderr is appended to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpawnSpec {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub stderr_log: PathBuf,
}

/// The command line: `<bin dir>/wrapt server run --no-docker --json --stop-with-parent <the app's
/// pid> --home <home> --bin-dir <bin dir>`, stderr in `<home>/logs/desktop-supervisor.log`. With
/// `--stop-with-parent` the server stops in order by itself when the app is gone without stopping
/// it (a crash or a force quit), also when that happened before the command started.
#[must_use]
pub fn command_line(bin_dir: &Path, home: &Path) -> SpawnSpec {
    SpawnSpec {
        program: bin_dir.join("wrapt"),
        args: [
            "server",
            "run",
            "--no-docker",
            "--json",
            "--stop-with-parent",
            &std::process::id().to_string(),
            "--home",
            &home.display().to_string(),
            "--bin-dir",
            &bin_dir.display().to_string(),
        ]
        .map(str::to_owned)
        .to_vec(),
        stderr_log: home.join("logs").join("desktop-supervisor.log"),
    }
}

/// Whether a local server can run here: not on Windows, and only with a `wrapt` binary to run.
#[must_use]
pub fn available(spec: &SpawnSpec) -> bool {
    cfg!(unix) && spec.program.is_file()
}

// ---------------------------------------------------------------------------------------------
// Events and state
// ---------------------------------------------------------------------------------------------

/// One line of the server's `--json` output.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    Starting,
    PostgresStarting,
    PostgresReady,
    BackingUp,
    Migrating,
    Ready {
        url: String,
        version: String,
    },
    ToolsInstalling,
    ToolsReady,
    ToolsFailed {
        message: String,
    },
    Stopping,
    Stopped,
    Failed {
        code: String,
        message: String,
        port: Option<u16>,
        found: Option<String>,
    },
}

/// Parses one stdout line: `None` for an unknown event and for anything that is not a JSON object
/// with a string `event`.
#[must_use]
pub fn parse_event(line: &str) -> Option<Event> {
    let value: serde_json::Value = serde_json::from_str(line.trim()).ok()?;
    let object = value.as_object()?;
    let text = |name: &str| {
        object
            .get(name)
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_owned()
    };
    Some(match object.get("event")?.as_str()? {
        "starting" => Event::Starting,
        "postgres_starting" => Event::PostgresStarting,
        "postgres_ready" => Event::PostgresReady,
        "backing_up" => Event::BackingUp,
        "migrating" => Event::Migrating,
        "ready" => Event::Ready {
            url: text("url"),
            version: text("version"),
        },
        "tools_installing" => Event::ToolsInstalling,
        "tools_ready" => Event::ToolsReady,
        "tools_failed" => Event::ToolsFailed {
            message: text("message"),
        },
        "stopping" => Event::Stopping,
        "stopped" => Event::Stopped,
        "failed" => Event::Failed {
            code: text("code"),
            message: text("message"),
            port: object
                .get("port")
                .and_then(serde_json::Value::as_u64)
                .and_then(|p| u16::try_from(p).ok()),
            found: object
                .get("found")
                .and_then(|v| v.as_str())
                .map(str::to_owned),
        },
        _ => return None,
    })
}

impl Event {
    /// The name the pages see in `progress`, for the events that are steps.
    fn step(&self) -> Option<&'static str> {
        match self {
            Self::Starting => Some("starting"),
            Self::PostgresStarting => Some("postgres_starting"),
            Self::PostgresReady => Some("postgres_ready"),
            Self::BackingUp => Some("backing_up"),
            Self::Migrating => Some("migrating"),
            _ => None,
        }
    }
}

/// What the local server is doing, as the pages see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum State {
    Stopped,
    /// `progress`: the step events seen so far in this start.
    Starting {
        progress: Vec<String>,
    },
    Ready {
        url: String,
    },
    Failed {
        code: String,
        message: String,
        port: Option<u16>,
        found: Option<String>,
    },
}

impl State {
    fn failed(code: &str, message: &str) -> Self {
        Self::Failed {
            code: code.to_owned(),
            message: message.to_owned(),
            port: None,
            found: None,
        }
    }

    fn starting() -> Self {
        Self::Starting { progress: vec![] }
    }
}

// ---------------------------------------------------------------------------------------------
// The process seam
// ---------------------------------------------------------------------------------------------

/// What a child produced next.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Output {
    /// A line of standard output.
    Line(String),
    /// The process ended (its exit code, when it had one).
    Exited(Option<i32>),
}

/// A running child. `next` must be cancel-safe: a dropped call loses nothing.
pub trait Child: Send + 'static {
    /// The next stdout line, or the exit once stdout is closed and the process has ended.
    fn next(&mut self) -> impl Future<Output = Output> + Send;
    /// SIGTERM on Unix.
    fn terminate(&mut self);
    fn kill(&mut self);
}

pub trait ProcessSpawner: Send + Sync + 'static {
    type Child: Child;
    /// # Errors
    /// The process could not be started.
    fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<Self::Child>;
}

/// The real spawner: tokio's `process`, stderr appended to the spec's log file.
#[derive(Debug, Default, Clone, Copy)]
pub struct TokioSpawner;

pub struct TokioChild {
    child: tokio::process::Child,
    lines: tokio::io::Lines<tokio::io::BufReader<tokio::process::ChildStdout>>,
    eof: bool,
}

impl ProcessSpawner for TokioSpawner {
    type Child = TokioChild;

    fn spawn(&self, spec: &SpawnSpec) -> std::io::Result<TokioChild> {
        use tokio::io::AsyncBufReadExt as _;
        if let Some(dir) = spec.stderr_log.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&spec.stderr_log)?;
        let mut command = tokio::process::Command::new(&spec.program);
        command
            .args(&spec.args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::from(log))
            .kill_on_drop(true);
        // Its own process group: a signal to the app's group (macOS ending the app's job, a
        // terminal's Ctrl-C) never reaches the server and its PostgreSQL together, which would
        // stop them out of order. The app stops it with SIGTERM to the server alone; only the
        // last-resort kill goes to the whole group.
        #[cfg(unix)]
        command.process_group(0);
        let mut child = command.spawn()?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| std::io::Error::other("no stdout"))?;
        Ok(TokioChild {
            child,
            lines: tokio::io::BufReader::new(stdout).lines(),
            eof: false,
        })
    }
}

impl Child for TokioChild {
    async fn next(&mut self) -> Output {
        if !self.eof {
            match self.lines.next_line().await {
                Ok(Some(line)) => return Output::Line(line),
                _ => self.eof = true,
            }
        }
        Output::Exited(self.child.wait().await.ok().and_then(|s| s.code()))
    }

    fn terminate(&mut self) {
        // The crate forbids unsafe code, so SIGTERM goes through `kill(1)` rather than `libc`.
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            let pid = pid.to_string();
            let sent = ["/bin/kill", "/usr/bin/kill"].iter().any(|kill| {
                std::process::Command::new(kill)
                    .args(["-TERM", &pid])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            });
            if sent {
                return;
            }
        }
        let _ = self.child.start_kill();
    }

    /// SIGKILL to the whole process group (the server's own children, PostgreSQL and
    /// `wrapt-server`, too), so a kill after the stop budget leaves nothing that holds the home's
    /// lock, its data or its ports.
    fn kill(&mut self) {
        #[cfg(unix)]
        if let Some(pid) = self.child.id() {
            let group = format!("-{pid}");
            let _ = ["/bin/kill", "/usr/bin/kill"].iter().any(|kill| {
                std::process::Command::new(kill)
                    .args(["-KILL", "--", &group])
                    .stdin(std::process::Stdio::null())
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            });
        }
        let _ = self.child.start_kill();
    }
}

// ---------------------------------------------------------------------------------------------
// The supervisor
// ---------------------------------------------------------------------------------------------

/// Called with the origin of a `ready` server; `Err(code)` refuses it (the state becomes
/// `failed` with that code and the child is stopped). It runs on a blocking thread, never on the
/// supervisor's: it may wait for the app's main thread (a menu, a window), and a quit waits on
/// that thread for the supervisor to stop the server.
pub type ReadyHook = Box<ReadyFn>;

/// The function behind a [`ReadyHook`].
pub type ReadyFn = dyn Fn(&Origin) -> Result<(), &'static str> + Send + Sync;

/// What the shell needs from the supervisor (object safe, so the shell tests use a fake).
pub trait LocalControl: Send + Sync {
    /// Whether a local server can run here.
    fn available(&self) -> bool;
    fn state(&self) -> State;
    /// Starts it when it is not running (idempotent).
    fn start(&self);
    /// "Try again": the same as `start`, with a fresh failure count (a failed supervisor has
    /// already ended).
    fn retry(&self);
    /// SIGTERM, up to 40 s, then kill (of the server's whole process group). The state is
    /// `stopped` afterwards.
    fn stop(&self) -> BoxFuture<'_, ()>;
    /// Waits until the state is `ready`, `failed` or `stopped` (and nothing is starting).
    fn settled(&self) -> BoxFuture<'_, State>;
    fn set_ready_hook(&self, hook: ReadyHook);
}

struct Inner<S> {
    spawner: S,
    spec: SpawnSpec,
    state: watch::Sender<State>,
    active: AtomicBool,
    run: Mutex<Option<Run>>,
    hook: Mutex<Option<Arc<ReadyFn>>>,
}

struct Run {
    stop: watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

/// The supervisor of the local server.
pub struct Server<S: ProcessSpawner>(Arc<Inner<S>>);

impl<S: ProcessSpawner> Clone for Server<S> {
    fn clone(&self) -> Self {
        Self(Arc::clone(&self.0))
    }
}

impl<S: ProcessSpawner> Server<S> {
    #[must_use]
    pub fn new(spawner: S, spec: SpawnSpec) -> Self {
        Self(Arc::new(Inner {
            spawner,
            spec,
            state: watch::channel(State::Stopped).0,
            active: AtomicBool::new(false),
            run: Mutex::new(None),
            hook: Mutex::new(None),
        }))
    }

    /// Starts the supervisor task (needs a tokio runtime).
    fn start_run(&self) {
        if !available(&self.0.spec) {
            return;
        }
        // Under the lock of the run, so `stop` never sees a started run without it (an active
        // supervisor with no run is a stop under way).
        let mut run = lock(&self.0.run);
        if self.0.active.swap(true, Ordering::SeqCst) {
            return;
        }
        let (stop, stop_rx) = watch::channel(false);
        self.0.state.send_replace(State::starting());
        let task = tokio::spawn(supervise(Arc::clone(&self.0), stop_rx));
        *run = Some(Run { stop, task });
    }
}

impl<S: ProcessSpawner> LocalControl for Server<S> {
    fn available(&self) -> bool {
        available(&self.0.spec)
    }

    fn state(&self) -> State {
        self.0.state.borrow().clone()
    }

    fn start(&self) {
        self.start_run();
    }

    fn retry(&self) {
        self.start_run();
    }

    fn stop(&self) -> BoxFuture<'_, ()> {
        Box::pin(async move {
            // Subscribed first, so the end of a stop under way is never missed.
            let mut changes = self.0.state.subscribe();
            let run = lock(&self.0.run).take();
            if let Some(Run { stop, task }) = run {
                let _ = stop.send(true);
                let _ = task.await;
            } else {
                // Another stop took the run and is still under way (a quit while the tray's Quit
                // stops the server): this one ends with it, not before it.
                while self.0.active.load(Ordering::SeqCst) {
                    if changes.changed().await.is_err() {
                        break;
                    }
                }
            }
            self.0.active.store(false, Ordering::SeqCst);
            self.0.state.send_replace(State::Stopped);
        })
    }

    fn settled(&self) -> BoxFuture<'_, State> {
        Box::pin(async move {
            let mut rx = self.0.state.subscribe();
            loop {
                let now = rx.borrow_and_update().clone();
                match now {
                    State::Ready { .. } | State::Failed { .. } => return now,
                    State::Stopped if !self.0.active.load(Ordering::SeqCst) => return now,
                    _ => {}
                }
                if rx.changed().await.is_err() {
                    return State::Stopped;
                }
            }
        })
    }

    fn set_ready_hook(&self, hook: ReadyHook) {
        *lock(&self.0.hook) = Some(Arc::from(hook));
    }
}

/// How one run of the child ended.
enum Ended {
    /// A stop was requested (the child is gone).
    Stop,
    /// A state that ends the supervision (a code a restart cannot fix, a refused origin).
    Fatal(State),
    /// The child exited (or never started): a failure to count.
    Exited {
        message: String,
        ready_for: Option<Duration>,
    },
}

async fn supervise<S: ProcessSpawner>(inner: Arc<Inner<S>>, mut stop: watch::Receiver<bool>) {
    let last = supervise_loop(&inner, &mut stop).await;
    // The flag first: whoever sees the final state may call `retry` at once.
    inner.active.store(false, Ordering::SeqCst);
    if let Some(state) = last {
        inner.state.send_replace(state);
    }
}

async fn supervise_loop<S: ProcessSpawner>(
    inner: &Inner<S>,
    stop: &mut watch::Receiver<bool>,
) -> Option<State> {
    let mut failures: VecDeque<Instant> = VecDeque::new();
    let mut delay = BACKOFF_FIRST;
    loop {
        if *stop.borrow() {
            return None;
        }
        inner.state.send_replace(State::starting());
        let ended = match inner.spawner.spawn(&inner.spec) {
            Err(e) => Ended::Exited {
                message: format!("the server could not be started: {e}"),
                ready_for: None,
            },
            Ok(mut child) => drive(inner, &mut child, stop).await,
        };
        let (message, ready_for) = match ended {
            Ended::Stop => return None,
            Ended::Fatal(state) => return Some(state),
            Ended::Exited { message, ready_for } => (message, ready_for),
        };
        let now = Instant::now();
        failures.push_back(now);
        while failures
            .front()
            .is_some_and(|t| now.duration_since(*t) > FAIL_WINDOW)
        {
            failures.pop_front();
        }
        if failures.len() >= MAX_FAILURES {
            return Some(State::failed("server_failed", &message));
        }
        if ready_for.is_some_and(|d| d >= STABLE) {
            delay = BACKOFF_FIRST;
        }
        tokio::select! {
            () = tokio::time::sleep(delay) => {}
            _ = stop.changed() => return None,
        }
        delay = (delay * 2).min(BACKOFF_MAX);
    }
}

/// Reads the child until it ends, a stop is requested or something ends the supervision.
async fn drive<S: ProcessSpawner>(
    inner: &Inner<S>,
    child: &mut S::Child,
    stop: &mut watch::Receiver<bool>,
) -> Ended {
    let mut progress: Vec<String> = Vec::new();
    let mut ready_at: Option<Instant> = None;
    let mut last_failure = String::new();
    loop {
        let output = tokio::select! {
            out = child.next() => out,
            _ = stop.changed() => {
                end_child(child).await;
                return Ended::Stop;
            }
        };
        let line = match output {
            Output::Exited(code) => {
                let message = if last_failure.is_empty() {
                    format!(
                        "the server exited ({})",
                        code.map_or("no code".to_owned(), |c| c.to_string())
                    )
                } else {
                    last_failure
                };
                return Ended::Exited {
                    message,
                    ready_for: ready_at.map(|t| t.elapsed()),
                };
            }
            Output::Line(line) => line,
        };
        match parse_event(&line) {
            Some(Event::Ready { url, .. }) => {
                let hook = lock(&inner.hook).clone();
                let refused = match (ready_origin(&url), hook) {
                    (Ok(origin), Some(hook)) => {
                        // Off the supervisor, and a stop does not wait for it: the hook may wait
                        // for the app's main thread, which a quit holds while it waits for this
                        // stop (`quit.rs`).
                        let given = origin.clone();
                        let call = tokio::task::spawn_blocking(move || hook(&given));
                        tokio::select! {
                            done = call => match done {
                                Ok(answer) => answer.map(|()| origin),
                                // A hook that panicked refused nothing; the next `ready` runs it again.
                                Err(_) => Ok(origin),
                            },
                            _ = stop.changed() => {
                                end_child(child).await;
                                return Ended::Stop;
                            }
                        }
                    }
                    (Ok(origin), None) => Ok(origin),
                    (Err(code), _) => Err(code),
                };
                match refused {
                    Ok(origin) => {
                        ready_at = Some(Instant::now());
                        inner.state.send_replace(State::Ready {
                            url: origin.as_str().to_owned(),
                        });
                    }
                    Err(code) => {
                        end_child(child).await;
                        return Ended::Fatal(State::failed(
                            code,
                            "the server answered at an address that is not accepted",
                        ));
                    }
                }
            }
            Some(Event::Failed {
                code,
                message,
                port,
                found,
            }) => {
                if NOT_RETRYABLE.contains(&code.as_str()) {
                    end_child(child).await;
                    return Ended::Fatal(State::Failed {
                        code,
                        message,
                        port,
                        found,
                    });
                }
                last_failure = message;
            }
            Some(event) => {
                if let (Some(step), None) = (event.step(), ready_at) {
                    if !progress.iter().any(|p| p == step) {
                        progress.push(step.to_owned());
                    }
                    inner.state.send_replace(State::Starting {
                        progress: progress.clone(),
                    });
                }
            }
            None => {}
        }
    }
}

/// `http` on a loopback host only; anything else is `origin_refused`.
fn ready_origin(url: &str) -> Result<Origin, &'static str> {
    let parsed = url::Url::parse(url).map_err(|_| "origin_refused")?;
    if parsed.scheme() != "http" {
        return Err("origin_refused");
    }
    let origin = Origin::parse(url).map_err(|_| "origin_refused")?;
    origin
        .is_loopback()
        .then_some(origin)
        .ok_or("origin_refused")
}

async fn drain<C: Child>(child: &mut C) {
    while !matches!(child.next().await, Output::Exited(_)) {}
}

/// SIGTERM, up to [`STOP_WAIT`], then kill.
async fn end_child<C: Child>(child: &mut C) {
    child.terminate();
    if tokio::time::timeout(STOP_WAIT, drain(child)).await.is_err() {
        child.kill();
        let _ = tokio::time::timeout(KILL_WAIT, drain(child)).await;
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
#[path = "localserver_tests.rs"]
mod tests;
