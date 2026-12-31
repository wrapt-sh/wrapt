//! One run of a plugin's program: from the start values to its end.

use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::http::Method;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use wrapt_core::Clock;
use wrapt_plugin_link::wire::{Describe, Health, PLUGIN};
use wrapt_plugin_link::{
    Call, Guard, Link, LinkError, Mode, Sealer, Side, SocketDir, Start, StartKey, socket,
};

use super::area::Problem;
use super::store::Folder;

/// How long a program may take until it answers `describe`.
const START: Duration = Duration::from_secs(60);
/// How long a program that was asked to stop may take before it is ended.
const STOP: Duration = Duration::from_secs(12);
/// How long `pause` may take: the program finishes what it is writing.
const PAUSE: Duration = Duration::from_secs(15);
/// The size at which the log starts again; the one before is kept.
const LOG_BYTES: u64 = 5 * 1024 * 1024;

/// What the server passes on when it starts a program; everything else [`Program::start`] makes
/// itself.
pub(super) struct Launch<'a> {
    pub plugin: &'a str,
    pub version: &'a str,
    pub folder: &'a Folder,
    pub program: &'a Path,
    pub database_url: String,
    pub origin: String,
    pub wrapt: String,
    pub clock: Arc<dyn Clock>,
    /// Makes what the plugin may call. The sealer is this start's own: only callers that this
    /// server sealed for this program come back in.
    pub core: &'a (dyn Fn(&Sealer) -> axum::Router + Send + Sync),
}

/// A running program. Dropping it ends the program at once; [`stop`](Self::stop) lets it finish.
pub(super) struct Program {
    pub link: Link,
    pub sealer: Sealer,
    pub describe: Arc<Describe>,
    pub version: String,
    pub mode: Mode,
    pub since: Instant,
    /// Closing it tells the program to stop.
    input: Option<ChildStdin>,
    ended: watch::Receiver<Option<Ended>>,
    kill: mpsc::Sender<()>,
    core: tokio::task::JoinHandle<()>,
    _sockets: SocketDir,
}

/// How a program ended.
#[derive(Debug, Clone)]
pub(super) struct Ended(Result<ExitStatus, String>);

impl std::fmt::Display for Ended {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.0 {
            Ok(status) => write!(f, "the program stopped ({status})"),
            Err(e) => write!(f, "the program cannot be watched: {e}"),
        }
    }
}

impl Drop for Program {
    fn drop(&mut self) {
        self.core.abort();
        let _ = self.kill.try_send(());
    }
}

impl Program {
    /// Starts the program paused and waits until it says what it offers.
    pub(super) async fn start(launch: Launch<'_>) -> Result<Self, Problem> {
        let doing = |what: &'static str| move |e: std::io::Error| format!("{what}: {e}");
        let sockets = SocketDir::create(&std::env::temp_dir().join("wrapt-plugins"))
            .map_err(doing("the folder of the plugin's sockets"))?;
        let key = StartKey::generate();
        let listener =
            socket::listen(&sockets.core()).map_err(doing("the socket for the plugin"))?;
        let sealer = Sealer::new(launch.plugin);
        let guard = Guard::of_wrapt(key.clone(), sealer.clone(), launch.clock.clone());
        let router =
            (launch.core)(&sealer).layer(axum::middleware::from_fn_with_state(guard, Guard::check));
        let core = tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router).await {
                tracing::error!(%error, "the socket for a plugin closed");
            }
        });

        let mut command = Command::new(launch.program);
        command
            .env_clear()
            .current_dir(launch.folder.package(launch.version))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // A Ctrl-C in the server's terminal is the server's: it stops its plugins itself.
            .process_group(0)
            .kill_on_drop(true);
        // Nothing of the server's own settings, which hold its secrets.
        for name in ["PATH", "HOME", "TMPDIR", "TZ", "LANG", "LC_ALL"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let mut child = command
            .spawn()
            .map_err(|e| format!("the program {} cannot start: {e}", launch.program.display()))?;
        let input = child.stdin.take();
        keep_log(&mut child, launch.folder.clone(), launch.plugin);
        let (kill, killed) = mpsc::channel(1);
        let (ended_tx, ended) = watch::channel(None);
        tokio::spawn(watch_child(child, killed, ended_tx));

        let start = Start {
            protocol: wrapt_plugin_link::wire::PROTOCOL,
            plugin: launch.plugin.to_owned(),
            package: launch.folder.package(launch.version),
            plugin_socket: sockets.plugin(),
            core_socket: sockets.core(),
            key: key.clone(),
            database_url: launch.database_url,
            origin: launch.origin,
            wrapt: launch.wrapt,
            mode: Mode::Paused,
        };
        let link = Link::new(sockets.plugin(), key, Side::Wrapt, launch.clock);
        let mut program = Self {
            link,
            sealer,
            describe: Arc::default(),
            version: launch.version.to_owned(),
            mode: Mode::Paused,
            since: Instant::now(),
            input,
            ended,
            kill,
            core,
            _sockets: sockets,
        };
        program.hand_over(&start).await?;
        match program.wait_for_describe().await {
            Ok(describe) => {
                program.describe = Arc::new(describe);
                Ok(program)
            }
            Err(problem) => {
                program.stop().await;
                let log = launch.folder.last_lines(5);
                Err(if log.is_empty() {
                    problem
                } else {
                    format!("{problem}. The end of its log: {log}")
                })
            }
        }
    }

    /// Writes the start values: one line, and the input stays open.
    async fn hand_over(&mut self, start: &Start) -> Result<(), Problem> {
        let mut line = serde_json::to_vec(start).map_err(|e| e.to_string())?;
        line.push(b'\n');
        let Some(input) = self.input.as_mut() else {
            return Err("the program has no standard input".to_owned());
        };
        // A program that ended already explains itself in its log, not by the broken pipe.
        let _ = input.write_all(&line).await;
        let _ = input.flush().await;
        Ok(())
    }

    async fn wait_for_describe(&self) -> Result<Describe, Problem> {
        let deadline = Instant::now() + START;
        let path = format!("{PLUGIN}/describe");
        loop {
            if let Some(ended) = self.ended.borrow().clone() {
                return Err(ended.to_string());
            }
            match self.link.json(Call::new(Method::GET, &path)).await {
                Ok(describe) => return Ok(describe),
                Err(LinkError::Unreachable(_)) if Instant::now() < deadline => {}
                Err(LinkError::Unreachable(_)) => {
                    return Err(format!(
                        "the program did not answer within {} seconds",
                        START.as_secs()
                    ));
                }
                Err(e) => return Err(format!("the program's first answer is not usable: {e}")),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    /// A future that ends with the program.
    pub(super) fn end(&self) -> impl Future<Output = ()> + Send + 'static {
        let mut ended = self.ended.clone();
        async move {
            let _ = ended.wait_for(Option::is_some).await;
        }
    }

    pub(super) fn ended(&self) -> Option<Ended> {
        self.ended.borrow().clone()
    }

    pub(super) async fn health(&self) -> Result<Health, Problem> {
        self.link
            .json(Call::new(Method::GET, &format!("{PLUGIN}/health")))
            .await
            .map_err(|e| format!("the health check failed: {e}"))
    }

    /// Lets the program finish what it writes and begin nothing new.
    pub(super) async fn pause(&mut self) -> Result<(), Problem> {
        let health: Health = self
            .link
            .json(Call::post(&format!("{PLUGIN}/pause"), &()).timeout(PAUSE))
            .await
            .map_err(|e| format!("the program could not be paused: {e}"))?;
        if health.busy > 0 {
            return Err("the program is still writing".to_owned());
        }
        self.mode = Mode::Paused;
        Ok(())
    }

    /// Lets it work in `mode`.
    pub(super) async fn resume(&mut self, mode: Mode) -> Result<(), Problem> {
        let _: Health = self
            .link
            .json(Call::post(
                &format!("{PLUGIN}/resume"),
                &serde_json::json!({ "mode": mode }),
            ))
            .await
            .map_err(|e| format!("the program did not begin its work: {e}"))?;
        self.mode = mode;
        Ok(())
    }

    /// Asks the program to stop and waits; ends it when it does not.
    pub(super) async fn stop(mut self) {
        drop(self.input.take());
        let mut ended = self.ended.clone();
        if tokio::time::timeout(STOP, ended.wait_for(Option::is_some))
            .await
            .is_err()
        {
            let _ = self.kill.try_send(());
            let _ = ended.wait_for(Option::is_some).await;
        }
    }
}

async fn watch_child(
    mut child: Child,
    mut killed: mpsc::Receiver<()>,
    ended: watch::Sender<Option<Ended>>,
) {
    let status = tokio::select! {
        status = child.wait() => status,
        _ = killed.recv() => {
            let _ = child.start_kill();
            child.wait().await
        }
    };
    ended.send_replace(Some(Ended(status.map_err(|e| e.to_string()))));
}

/// Writes what the program prints into its log.
fn keep_log(child: &mut Child, folder: Folder, plugin: &str) {
    let (lines, mut waiting) = mpsc::channel::<String>(256);
    let plugin = plugin.to_owned();
    if let Some(out) = child.stdout.take() {
        tokio::spawn(read_lines(out, lines.clone()));
    }
    if let Some(err) = child.stderr.take() {
        tokio::spawn(read_lines(err, lines));
    }
    tokio::spawn(async move {
        let mut log = Log::open(&folder).await;
        while let Some(line) = waiting.recv().await {
            if let Err(error) = log.write(&folder, &line).await {
                tracing::warn!(plugin, %error, "the plugin's log cannot be written");
                log = Log::open(&folder).await;
            }
        }
    });
}

async fn read_lines(from: impl AsyncRead + Unpin, to: mpsc::Sender<String>) {
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    loop {
        line.clear();
        match from.read_until(b'\n', &mut line).await {
            Ok(0) | Err(_) => return,
            Ok(_) => {}
        }
        let text = String::from_utf8_lossy(&line).trim_end().to_owned();
        if to.send(text).await.is_err() {
            return;
        }
    }
}

struct Log {
    file: Option<tokio::fs::File>,
    size: u64,
}

impl Log {
    async fn open(folder: &Folder) -> Self {
        let file = tokio::fs::File::options()
            .create(true)
            .append(true)
            .open(folder.log())
            .await
            .ok();
        let size = match &file {
            Some(file) => file.metadata().await.map_or(0, |m| m.len()),
            None => 0,
        };
        Self { file, size }
    }

    async fn write(&mut self, folder: &Folder, line: &str) -> std::io::Result<()> {
        if self.size > LOG_BYTES {
            let log = folder.log();
            tokio::fs::rename(&log, log.with_extension("log.1")).await?;
            *self = Self::open(folder).await;
        }
        let Some(file) = self.file.as_mut() else {
            return Ok(());
        };
        let line = format!("{line}\n");
        file.write_all(line.as_bytes()).await?;
        file.flush().await?;
        self.size += line.len() as u64;
        Ok(())
    }
}
