//! One run of a plugin's program: from the start values to its end.

use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::Arc;
use std::time::Duration;

use axum::http::Method;
use serde::Deserialize as _;
use serde::de::DeserializeOwned;
use tokio::io::{AsyncBufReadExt as _, AsyncRead, AsyncWriteExt as _, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use wrapt_core::Clock;
use wrapt_plugin_link::wire::{Describe, Facts, Health, PLUGIN, Resume};
use wrapt_plugin_link::{
    Call, Guard, Link, LinkError, Mode, Sealer, Side, SocketDir, Start, StartKey, socket,
};

use super::Hold;
use super::problem::Problem;
use super::store::Folder;

/// How long a program may take until it answers for the first time.
const START: Duration = Duration::from_secs(60);
/// How long a program that was asked to stop may take before it is ended.
const STOP: Duration = Duration::from_secs(12);
/// How long `pause` may take: the program finishes what it is writing.
pub(super) const PAUSE: Duration = Duration::from_secs(15);
/// The size at which the log starts again; the one before is kept.
const LOG_BYTES: u64 = 5 * 1024 * 1024;
/// The longest line that the log keeps.
const LINE_BYTES: usize = 16 * 1024;
/// What stands at the end of a longer one.
const CUT: &str = " (the rest of this line was too long)";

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
    /// What this version said about itself when it was installed. `None`: it says it now.
    pub described: Option<serde_json::Value>,
    /// Makes what the plugin may call. The sealer is this start's own: only callers that this
    /// server sealed for this program come back in.
    pub core: &'a (dyn Fn(&Sealer) -> axum::Router + Send + Sync),
    /// The server stops: a program that has not answered yet must not hold it up.
    pub stop: &'a CancellationToken,
}

/// A running program. Dropping it ends the program at once; [`stop`](Self::stop) lets it finish.
pub(super) struct Program {
    pub link: Link,
    pub sealer: Sealer,
    pub describe: Arc<Describe>,
    /// The program's own words. A newer Wrapt may read more in them than this one does.
    pub described: serde_json::Value,
    pub version: String,
    mode: Mode,
    /// It was asked to pause and has not said that it is still: it begins nothing new, and may
    /// write what it has begun.
    pausing: bool,
    /// What it was told last.
    facts: Facts,
    pub since: Instant,
    /// It may write: a move of the instance waits for it.
    hold: Option<Hold>,
    /// Closing it tells the program to stop.
    input: Option<ChildStdin>,
    ended: watch::Receiver<Option<Ended>>,
    kill: mpsc::Sender<()>,
    core: tokio::task::JoinHandle<()>,
    /// Takes lines of Wrapt for the log, as long as the program can write some.
    pub log: mpsc::WeakSender<String>,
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
    /// Starts the program paused and waits until it answers: with what it offers when that is not
    /// known yet, else with its health.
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
        let log = keep_log(&mut child, launch.folder.clone(), launch.plugin);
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
            described: serde_json::Value::Null,
            version: launch.version.to_owned(),
            mode: Mode::Paused,
            pausing: false,
            facts: Facts::default(),
            since: Instant::now(),
            hold: None,
            input,
            ended,
            kill,
            core,
            log,
            _sockets: sockets,
        };
        program.hand_over(&start).await?;
        let ready = tokio::select! {
            () = launch.stop.cancelled() => Err("the server stops".into()),
            ready = program.wait_until_ready(launch.described) => ready,
        };
        match ready {
            Ok(()) => Ok(program),
            Err(problem) => {
                // It has not begun to work, so there is nothing to finish.
                program.end_within(Duration::ZERO).await;
                let log = launch.folder.last_lines(5);
                Err(if log.is_empty() {
                    problem
                } else {
                    problem.and_theirs(&format!("its log ends with: {log}"))
                })
            }
        }
    }

    /// Writes the start values: one line, and the input stays open.
    async fn hand_over(&mut self, start: &Start) -> Result<(), Problem> {
        let mut line = serde_json::to_vec(start).map_err(|e| e.to_string())?;
        line.push(b'\n');
        let Some(input) = self.input.as_mut() else {
            return Err("the program has no standard input".into());
        };
        // A program that ended already explains itself in its log, not by the broken pipe.
        let _ = input.write_all(&line).await;
        let _ = input.flush().await;
        Ok(())
    }

    async fn wait_until_ready(&mut self, known: Option<serde_json::Value>) -> Result<(), Problem> {
        self.described = match known {
            Some(described) => {
                let _: Health = self.first_answer("health").await?;
                described
            }
            None => self.first_answer("describe").await?,
        };
        let describe = Describe::deserialize(&self.described)
            .map_err(|e| Problem::with("what the program says about itself is not usable", e))?;
        self.describe = Arc::new(describe);
        Ok(())
    }

    /// Asks until the program listens; its first answer counts.
    async fn first_answer<T: DeserializeOwned>(&self, path: &str) -> Result<T, Problem> {
        let deadline = Instant::now() + START;
        let path = format!("{PLUGIN}/{path}");
        loop {
            if let Some(ended) = self.ended.borrow().clone() {
                return Err(ended.to_string().into());
            }
            match self.link.json(Call::new(Method::GET, &path)).await {
                Ok(answer) => return Ok(answer),
                Err(LinkError::Unreachable(_)) if Instant::now() < deadline => {}
                Err(LinkError::Unreachable(_)) => {
                    return Err(format!(
                        "the program did not answer within {} seconds",
                        START.as_secs()
                    )
                    .into());
                }
                Err(e) => {
                    return Err(Problem::asked(
                        "the program's first answer is not usable",
                        &e,
                    ));
                }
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

    pub(super) fn runs(&self) -> bool {
        self.ended.borrow().is_none()
    }

    pub(super) async fn health(&self) -> Result<Health, Problem> {
        self.link
            .json(Call::new(Method::GET, &format!("{PLUGIN}/health")))
            .await
            .map_err(|e| Problem::asked("the health check failed", &e))
    }

    /// Whether it works in `mode`, as far as it has confirmed.
    pub(super) fn is(&self, mode: Mode) -> bool {
        self.mode == mode && !self.pausing
    }

    /// How it behaves for who asks it: one that is about to pause takes nothing new.
    pub(super) fn seen(&self) -> Mode {
        if self.pausing {
            Mode::Paused
        } else {
            self.mode
        }
    }

    /// Lets the program finish what it writes and begin nothing new. After a failure it may be
    /// paused all the same: ask again, or let it work with [`resume`](Self::resume).
    pub(super) async fn pause(&mut self) -> Result<(), Problem> {
        self.pausing = true;
        let health: Health = self
            .link
            .json(Call::post(&format!("{PLUGIN}/pause"), &()).timeout(PAUSE))
            .await
            .map_err(|e| Problem::asked("the program could not be paused", &e))?;
        if health.busy > 0 {
            return Err("the program is still writing".into());
        }
        self.mode = Mode::Paused;
        self.pausing = false;
        self.hold = None;
        Ok(())
    }

    /// Lets it work in `mode`, knowing `facts`. `hold` counts that work.
    pub(super) async fn resume(
        &mut self,
        mode: Mode,
        facts: Facts,
        hold: Hold,
    ) -> Result<(), Problem> {
        // Before the question: when the answer gets lost it works all the same.
        self.hold = Some(hold);
        let input = Resume {
            mode,
            facts: facts.clone(),
        };
        let _: Health = self
            .link
            .json(Call::post(&format!("{PLUGIN}/resume"), &input))
            .await
            .map_err(|e| Problem::asked("the program did not begin its work", &e))?;
        self.mode = mode;
        self.pausing = false;
        self.facts = facts;
        Ok(())
    }

    /// Tells it `facts` when they are not what it was told last.
    pub(super) async fn deliver(&mut self, facts: Facts) -> Result<(), Problem> {
        if facts == self.facts {
            return Ok(());
        }
        let path = format!("{PLUGIN}/settings");
        let answer = self
            .link
            .send(Call::post(&path, &facts))
            .await
            .map_err(|e| Problem::asked("the settings could not be delivered", &e))?;
        if !answer.status.is_success() {
            return Err(format!("the program refused its settings: {}", answer.status).into());
        }
        self.facts = facts;
        Ok(())
    }

    /// Asks the program to stop and waits; ends it when it does not.
    pub(super) async fn stop(self) {
        self.end_within(STOP).await;
    }

    async fn end_within(mut self, patience: Duration) {
        drop(self.input.take());
        let mut ended = self.ended.clone();
        if tokio::time::timeout(patience, ended.wait_for(Option::is_some))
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

/// Writes what the program prints into its log, and what comes in beside that.
fn keep_log(child: &mut Child, folder: Folder, plugin: &str) -> mpsc::WeakSender<String> {
    let (lines, mut waiting) = mpsc::channel::<String>(256);
    let more = lines.downgrade();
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
    more
}

/// Reads lines until the output ends. Of a longer one than [`LINE_BYTES`] only the begin is kept:
/// a program that never ends its line must not fill the server's memory.
async fn read_lines(from: impl AsyncRead + Unpin, to: mpsc::Sender<String>) {
    let mut from = BufReader::new(from);
    let mut line = Vec::new();
    // The line was longer and went out already.
    let mut cut = false;
    loop {
        let bytes = match from.fill_buf().await {
            Ok([]) | Err(_) => break,
            Ok(bytes) => bytes,
        };
        let end = bytes.iter().position(|b| *b == b'\n');
        let part = &bytes[..end.unwrap_or(bytes.len())];
        let used = part.len() + usize::from(end.is_some());
        let mut ready = None;
        if !cut {
            let room = LINE_BYTES - line.len();
            line.extend_from_slice(&part[..part.len().min(room)]);
            cut = part.len() > room;
            if cut || end.is_some() {
                ready = Some(text_of(&line, cut));
                line.clear();
            }
        }
        cut &= end.is_none();
        from.consume(used);
        if let Some(text) = ready
            && to.send(text).await.is_err()
        {
            return;
        }
    }
    if !line.is_empty() {
        let _ = to.send(text_of(&line, false)).await;
    }
}

fn text_of(line: &[u8], cut: bool) -> String {
    let mut text = String::from_utf8_lossy(line).trim_end().to_owned();
    if cut {
        text.push_str(CUT);
    }
    text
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

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// A program that prints and never ends its line must not fill the server's memory.
    #[tokio::test]
    async fn a_line_without_an_end_is_cut_and_the_next_one_is_read() {
        let (mut program, output) = tokio::io::duplex(1024);
        let (to, mut lines) = mpsc::channel(8);
        tokio::spawn(read_lines(output, to));
        let mut next = async || {
            tokio::time::timeout(Duration::from_secs(5), lines.recv())
                .await
                .expect("a line")
        };
        program.write_all(b"before\n").await.unwrap();
        assert_eq!(next().await.unwrap(), "before");
        program
            .write_all(&vec![b'x'; 5 * LINE_BYTES])
            .await
            .unwrap();
        let cut = next().await.unwrap();
        assert_eq!(cut.len(), LINE_BYTES + CUT.len());
        assert!(cut.starts_with("xxx") && cut.ends_with(CUT));
        program.write_all(b"\n\nafter").await.unwrap();
        drop(program);
        assert_eq!(next().await.unwrap(), "");
        assert_eq!(next().await.unwrap(), "after");
        assert_eq!(next().await, None);
    }
}
