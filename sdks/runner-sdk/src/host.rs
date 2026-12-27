//! The host client: `ProcessRunner` adapts a `runner.v1` process (or any pair of streams) back
//! to `SandboxProvider` and `GuestLink`.
//!
//! The environment of a spawned runner is cleared (ADR-0117 section 2): it sees only the
//! variables `HostConfig::env` lists. Requests are multiplexed by id and time out; when the
//! process dies, pending and later calls answer `PlaneUnavailable` and `closed()` resolves so a
//! registry can restart it. The host kills and reaps the child itself when the last handle drops.

use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    fmt,
    path::PathBuf,
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncRead, AsyncWrite, BufReader},
    process::Command,
    sync::{mpsc, oneshot, watch},
};
use wrapt_runner_api::{
    ConformanceProbes, FileTree, GuestLink, GuestSession, MAX_LINE_BYTES,
    protocol::{
        ClaimParams, CreateWorkspaceParams, DeleteSnapshotParams, DeleteWorkspaceParams,
        FileTreeWire, Frame, GuestLineParams, GuestOpenParams, GuestOpenResult, GuestSessionParams,
        Id, InitializeParams, InitializeResult, MAX_FRAME_BYTES, METHOD_ATTACH,
        METHOD_CAPABILITIES, METHOD_CLAIM, METHOD_CONFORMANCE_NEW_INSTANCE,
        METHOD_CONFORMANCE_PUBLISH_CHANNEL_IMAGE, METHOD_CONFORMANCE_READ_DATA_FILE,
        METHOD_CONFORMANCE_READ_RUNTIME_FILE, METHOD_CONFORMANCE_RESTORE_CHANNEL_IMAGES,
        METHOD_CONFORMANCE_SNAPSHOT_FILES, METHOD_CONFORMANCE_WORKSPACE_FILES,
        METHOD_CONFORMANCE_WRITE_DATA_FILE, METHOD_CREATE_WORKSPACE, METHOD_DELETE_SNAPSHOT,
        METHOD_DELETE_WORKSPACE, METHOD_DETACH, METHOD_GUEST_CLOSE, METHOD_GUEST_EOF,
        METHOD_GUEST_LINE, METHOD_GUEST_OPEN, METHOD_INITIALIZE, METHOD_INVENTORY,
        METHOD_PUT_RUNTIME_FILE, METHOD_REMOVE_RUNTIME_FILES, METHOD_SNAPSHOT, METHOD_TERMINATE,
        MachineWorkspaceParams, NewInstanceResult, NoParams, PROTOCOL_VERSION,
        PublishChannelImageParams, PutRuntimeFileParams, ReadDataFileParams, ReadRuntimeFileParams,
        RemoveRuntimeFilesParams, RpcError, RuntimeFileWire, SnapshotFilesParams, SnapshotParams,
        TerminateParams, UNSUPPORTED_PROTOCOL, WorkspaceFilesParams, WriteDataFileParams,
        file_tree_from_wire, parse_frame, sandbox_error_from,
    },
    provider::*,
};

use crate::{
    contract::PROBES_UNAVAILABLE,
    framing::{Line, read_line, write_lines},
};

/// The stderr tail kept for diagnostics: lines and bytes per line.
const STDERR_LINES: usize = 20;
const STDERR_LINE_BYTES: usize = 512;

/// How to start and talk to a runner process.
#[derive(Clone)]
pub struct HostConfig {
    pub binary: PathBuf,
    pub args: Vec<String>,
    /// The only environment variables the child sees.
    pub env: Vec<(String, String)>,
    /// The profile name sent in `initialize`.
    pub profile: String,
    /// The profile configuration sent in `initialize`.
    pub config: Value,
    /// Secrets by name, sent in `initialize`; never logged and redacted in `Debug`.
    pub secrets: BTreeMap<String, String>,
    /// Ask for the `conformance.*` probes (only conformance entry points do).
    pub conformance: bool,
    /// How long one call (and `initialize`) may take.
    pub request_timeout: Duration,
    /// The protocol versions the host speaks.
    pub protocol_versions: Vec<u32>,
}

impl HostConfig {
    pub fn new(binary: impl Into<PathBuf>) -> Self {
        Self {
            binary: binary.into(),
            args: Vec::new(),
            env: Vec::new(),
            profile: "default".into(),
            config: json!({}),
            secrets: BTreeMap::new(),
            conformance: false,
            request_timeout: Duration::from_secs(120),
            protocol_versions: vec![PROTOCOL_VERSION],
        }
    }

    #[must_use]
    pub fn args<I, S>(mut self, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.args = args.into_iter().map(Into::into).collect();
        self
    }

    #[must_use]
    pub fn env(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.push((name.into(), value.into()));
        self
    }

    #[must_use]
    pub fn profile(mut self, profile: impl Into<String>) -> Self {
        self.profile = profile.into();
        self
    }

    #[must_use]
    pub fn config(mut self, config: Value) -> Self {
        self.config = config;
        self
    }

    #[must_use]
    pub fn secret(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.secrets.insert(name.into(), value.into());
        self
    }

    #[must_use]
    pub const fn conformance(mut self, conformance: bool) -> Self {
        self.conformance = conformance;
        self
    }

    #[must_use]
    pub const fn request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    #[must_use]
    pub fn protocol_versions(mut self, versions: Vec<u32>) -> Self {
        self.protocol_versions = versions;
        self
    }
}

impl fmt::Debug for HostConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HostConfig")
            .field("binary", &self.binary)
            .field("args", &self.args)
            .field(
                "env",
                &self.env.iter().map(|(name, _)| name).collect::<Vec<_>>(),
            )
            .field("profile", &self.profile)
            .field(
                "secrets",
                &format_args!("[REDACTED; {}]", self.secrets.len()),
            )
            .field("conformance", &self.conformance)
            .field("request_timeout", &self.request_timeout)
            .finish_non_exhaustive()
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Pending {
    reply: oneshot::Sender<Result<Value, RpcError>>,
    /// For `guest.open`: the queue the reader registers under the answered session id before
    /// it delivers the answer, so no line can outrun the registration.
    open_queue: Option<mpsc::UnboundedSender<String>>,
}

/// What the runner sent for a session before its `guest.open` answer was handled.
#[derive(Default)]
struct Early {
    lines: Vec<String>,
    closed: bool,
}

/// How many unanswered sessions may hold early notifications, and how many lines each.
const EARLY_SESSIONS: usize = 16;
const EARLY_LINES: usize = 4096;

struct Shared {
    early: Mutex<HashMap<String, Early>>,
    /// `None` once the connection is dead.
    pending: Mutex<Option<HashMap<Id, Pending>>>,
    sessions: Mutex<HashMap<String, mpsc::UnboundedSender<String>>>,
    closed: watch::Sender<bool>,
    stderr: Mutex<VecDeque<String>>,
    /// True when no stderr reader is running or it reached its end.
    stderr_done: watch::Sender<bool>,
}

impl Shared {
    fn new(has_stderr: bool) -> Arc<Self> {
        Arc::new(Self {
            early: Mutex::new(HashMap::new()),
            pending: Mutex::new(Some(HashMap::new())),
            sessions: Mutex::new(HashMap::new()),
            closed: watch::channel(false).0,
            stderr: Mutex::new(VecDeque::new()),
            stderr_done: watch::channel(!has_stderr).0,
        })
    }

    /// The connection ended: fail pending calls, end relay sessions, wake `closed()`.
    fn shutdown(&self) {
        let pending = lock(&self.pending).take();
        drop(pending);
        lock(&self.sessions).clear();
        lock(&self.early).clear();
        self.closed.send_replace(true);
    }
}

/// Kills and reaps the child (if any) when the last handle drops.
struct Guard {
    _kill: Option<oneshot::Sender<()>>,
}

/// A runner process (or stream pair) speaking `runner.v1`, as a `SandboxProvider` and a
/// `GuestLink`. Cloning shares the connection.
#[derive(Clone)]
pub struct ProcessRunner {
    shared: Arc<Shared>,
    out: mpsc::Sender<String>,
    next_id: Arc<AtomicI64>,
    _guard: Arc<Guard>,
    caps: Arc<Mutex<Capabilities>>,
    instance: Option<u32>,
    probes: bool,
    timeout: Duration,
}

impl fmt::Debug for ProcessRunner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProcessRunner")
            .field("instance", &self.instance)
            .field("probes", &self.probes)
            .finish_non_exhaustive()
    }
}

fn unavailable(text: impl Into<String>) -> SandboxError {
    SandboxError::PlaneUnavailable(text.into())
}

fn one_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

impl ProcessRunner {
    /// Starts the runner process with a cleared environment and performs `initialize`.
    pub async fn spawn(config: HostConfig) -> Result<Self, SandboxError> {
        let mut command = Command::new(&config.binary);
        command
            .args(&config.args)
            .env_clear()
            .envs(config.env.iter().map(|(name, value)| (name, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|error| unavailable(format!("cannot start the runner: {}", error.kind())))?;
        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            return Err(unavailable("cannot attach to the runner's streams"));
        };
        let shared = Shared::new(true);
        tokio::spawn(read_stderr(stderr, Arc::clone(&shared)));
        let (kill, killed) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let mut child = child;
            tokio::select! {
                _ = child.wait() => {}
                _ = killed => { let _ = child.kill().await; }
            }
        });
        Self::connect_with(stdout, stdin, config, Some(kill), shared).await
    }

    /// Talks to a runner over any pair of streams (tests, embedding).
    pub async fn connect_io<R, W>(
        reader: R,
        writer: W,
        config: HostConfig,
    ) -> Result<Self, SandboxError>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        Self::connect_with(reader, writer, config, None, Shared::new(false)).await
    }

    async fn connect_with<R, W>(
        reader: R,
        writer: W,
        config: HostConfig,
        kill: Option<oneshot::Sender<()>>,
        shared: Arc<Shared>,
    ) -> Result<Self, SandboxError>
    where
        R: AsyncRead + Send + Unpin + 'static,
        W: AsyncWrite + Send + Unpin + 'static,
    {
        let (out, lines) = mpsc::channel::<String>(256);
        tokio::spawn(write_lines(writer, lines));
        tokio::spawn(read_task(reader, Arc::clone(&shared)));
        let mut runner = Self {
            shared,
            out,
            next_id: Arc::new(AtomicI64::new(0)),
            _guard: Arc::new(Guard { _kill: kill }),
            caps: Arc::new(Mutex::new(Capabilities::default())),
            instance: None,
            probes: false,
            timeout: config.request_timeout,
        };
        let params = serde_json::to_value(InitializeParams {
            protocol_versions: config.protocol_versions.clone(),
            profile: config.profile.clone(),
            config: config.config.clone(),
            secrets: config.secrets.clone(),
            conformance: config.conformance,
        })
        .map_err(|_| SandboxError::InvalidRequest("initialize params not encodable".into()))?;
        let answer = runner.exchange(METHOD_INITIALIZE, params, None).await?;
        let value = match answer {
            Ok(value) => value,
            Err(error) => return Err(unavailable(refusal_text(&error, &config))),
        };
        let result: InitializeResult = serde_json::from_value(value)
            .map_err(|_| unavailable("the runner's initialize answer is malformed"))?;
        if !config.protocol_versions.contains(&result.protocol_version) {
            return Err(unavailable(format!(
                "the runner answered protocol version {}, which the host did not offer",
                result.protocol_version
            )));
        }
        *lock(&runner.caps) = result.capabilities;
        runner.probes = result.conformance && config.conformance;
        Ok(runner)
    }

    /// Resolves when the connection ended (the process exited or closed its output).
    pub async fn closed(&self) {
        let mut closed = self.shared.closed.subscribe();
        let _ = closed.wait_for(|closed| *closed).await;
    }

    pub fn is_closed(&self) -> bool {
        *self.shared.closed.borrow()
    }

    /// The last diagnostic lines the runner wrote to stderr (at most 20 lines of 512 bytes).
    pub fn stderr_tail(&self) -> Vec<String> {
        lock(&self.shared.stderr).iter().cloned().collect()
    }

    /// The instance number this handle talks to; `None` is the initial instance.
    pub const fn instance(&self) -> Option<u32> {
        self.instance
    }

    /// Whether `conformance.*` probes are available.
    pub const fn has_probes(&self) -> bool {
        self.probes
    }

    /// The same connection with another per-call timeout.
    #[must_use]
    pub fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    /// Asks the runner for its capabilities again and refreshes the cached copy.
    pub async fn refresh_capabilities(&self) -> Result<Capabilities, SandboxError> {
        let caps: Capabilities = self.call(METHOD_CAPABILITIES, &NoParams {}).await?;
        *lock(&self.caps) = caps.clone();
        Ok(caps)
    }

    /// A handle for a second instance of the runner (it called its factory again), sharing this
    /// connection: a restart that keeps the backend, for the conformance suite.
    pub async fn fresh_instance(&self) -> Result<Self, SandboxError> {
        self.need_probes()?;
        let made: NewInstanceResult = self
            .call(METHOD_CONFORMANCE_NEW_INSTANCE, &NoParams {})
            .await?;
        let mut handle = self.clone();
        handle.instance = Some(made.instance);
        handle.caps = Arc::new(Mutex::new(lock(&self.caps).clone()));
        Ok(handle)
    }

    const fn need_probes(&self) -> Result<(), SandboxError> {
        if self.probes {
            Ok(())
        } else {
            Err(SandboxError::Unsupported(PROBES_UNAVAILABLE))
        }
    }

    fn params<P: Serialize>(&self, params: &P) -> Result<Value, SandboxError> {
        let mut value = serde_json::to_value(params)
            .map_err(|_| SandboxError::InvalidRequest("params not encodable".into()))?;
        if let (Some(instance), Value::Object(object)) = (self.instance, &mut value) {
            object.insert("instance".into(), json!(instance));
        }
        Ok(value)
    }

    async fn call<P: Serialize, T: DeserializeOwned>(
        &self,
        method: &str,
        params: &P,
    ) -> Result<T, SandboxError> {
        let params = self.params(params)?;
        let value = self
            .exchange(method, params, None)
            .await?
            .map_err(|error| sandbox_error_from(&error))?;
        serde_json::from_value(value).map_err(|_| {
            SandboxError::Backend(format!("the runner's {method} result is malformed"))
        })
    }

    /// One request and its answer. The outer error is a transport failure (dead process,
    /// timeout); the inner one is the runner's JSON-RPC error.
    async fn exchange(
        &self,
        method: &str,
        params: Value,
        open_queue: Option<mpsc::UnboundedSender<String>>,
    ) -> Result<Result<Value, RpcError>, SandboxError> {
        let id = Id::Num(self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        let line = Frame::Request {
            id: id.clone(),
            method: method.to_owned(),
            params,
        }
        .to_line()
        .map_err(|_| SandboxError::InvalidRequest("request exceeds 4 MiB".into()))?;
        let (reply, answer) = oneshot::channel();
        let registered = match lock(&self.shared.pending).as_mut() {
            Some(map) => {
                map.insert(id.clone(), Pending { reply, open_queue });
                true
            }
            None => false,
        };
        if !registered {
            return Err(self.dead().await);
        }
        let waiting = async {
            if self.out.send(line).await.is_err() {
                return Err(self.dead().await);
            }
            match answer.await {
                Ok(outcome) => Ok(outcome),
                Err(_) => Err(self.dead().await),
            }
        };
        match tokio::time::timeout(self.timeout, waiting).await {
            Ok(result) => {
                if result.is_err() {
                    self.forget(&id);
                }
                result
            }
            Err(_) => {
                self.forget(&id);
                Err(SandboxError::Timeout(format!(
                    "the runner did not answer {method} in time"
                )))
            }
        }
    }

    fn forget(&self, id: &Id) {
        if let Some(map) = lock(&self.shared.pending).as_mut() {
            map.remove(id);
        }
    }

    /// The error for a dead connection, with the stderr tail once it was read.
    async fn dead(&self) -> SandboxError {
        let mut done = self.shared.stderr_done.subscribe();
        let _ = tokio::time::timeout(Duration::from_millis(500), done.wait_for(|done| *done)).await;
        let tail = lock(&self.shared.stderr)
            .iter()
            .rev()
            .take(5)
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join(" | ");
        if tail.is_empty() {
            unavailable("the runner process ended")
        } else {
            unavailable(format!("the runner process ended; stderr: {tail}"))
        }
    }

    fn notify(&self, method: &str, params: Value) -> Option<String> {
        let _ = self;
        Frame::Notification {
            method: method.to_owned(),
            params,
        }
        .to_line()
        .ok()
    }
}

fn refusal_text(error: &RpcError, config: &HostConfig) -> String {
    if error.code == UNSUPPORTED_PROTOCOL {
        let supported = error
            .data
            .as_ref()
            .and_then(|data| data.get("supported"))
            .map_or_else(|| "unknown".to_owned(), Value::to_string);
        return format!(
            "the runner refused the protocol: it supports versions {supported}, the host offered {:?}",
            config.protocol_versions
        );
    }
    one_line(&format!(
        "the runner refused initialize ({}): {}",
        error.code, error.message
    ))
}

async fn read_stderr<R: AsyncRead + Unpin>(stderr: R, shared: Arc<Shared>) {
    let mut reader = BufReader::new(stderr);
    while let Ok(line) = read_line(&mut reader, STDERR_LINE_BYTES, true).await {
        let bytes = match line {
            Line::Eof => break,
            Line::Complete(bytes) | Line::Over(bytes) => bytes,
        };
        let text = String::from_utf8_lossy(&bytes).trim_end().to_owned();
        let mut tail = lock(&shared.stderr);
        if tail.len() == STDERR_LINES {
            tail.pop_front();
        }
        tail.push_back(text);
    }
    shared.stderr_done.send_replace(true);
}

async fn read_task<R: AsyncRead + Unpin>(reader: R, shared: Arc<Shared>) {
    let mut reader = BufReader::new(reader);
    loop {
        let Ok(Line::Complete(line)) = read_line(&mut reader, MAX_FRAME_BYTES, false).await else {
            break;
        };
        match parse_frame(&line) {
            Ok(frame) => handle_frame(&shared, frame),
            Err(_) => break,
        }
    }
    shared.shutdown();
}

fn handle_frame(shared: &Shared, frame: Frame) {
    match frame {
        Frame::Response {
            id: Some(id),
            outcome,
        } => {
            let entry = lock(&shared.pending)
                .as_mut()
                .and_then(|map| map.remove(&id));
            let Some(entry) = entry else { return };
            if let (Ok(result), Some(queue)) = (&outcome, entry.open_queue)
                && let Some(session) = result.get("session").and_then(Value::as_str)
            {
                // Whatever the runner said before this answer comes first, in order.
                let early = lock(&shared.early).remove(session).unwrap_or_default();
                for line in early.lines {
                    let _ = queue.send(line);
                }
                if !early.closed {
                    lock(&shared.sessions).insert(session.to_owned(), queue);
                }
            }
            let _ = entry.reply.send(outcome);
        }
        Frame::Notification { method, params } => match method.as_str() {
            METHOD_GUEST_LINE => {
                let Ok(GuestLineParams { session, line }) = serde_json::from_value(params) else {
                    return;
                };
                let mut sessions = lock(&shared.sessions);
                let keep = match sessions.get(&session) {
                    // The queue never fills (a paused consumer must not lose or reorder
                    // lines); only a closed one, whose consumer task ended, drops the session.
                    Some(queue) => queue.send(line).is_ok(),
                    None => {
                        drop(sessions);
                        early_for(shared, session, |early| {
                            if early.lines.len() < EARLY_LINES {
                                early.lines.push(line);
                            }
                        });
                        return;
                    }
                };
                if !keep {
                    sessions.remove(&session);
                }
            }
            METHOD_GUEST_CLOSE => {
                if let Ok(GuestSessionParams { session }) = serde_json::from_value(params) {
                    let known = lock(&shared.sessions).remove(&session).is_some();
                    if !known {
                        early_for(shared, session, |early| early.closed = true);
                    }
                }
            }
            _ => {}
        },
        // Unattributed errors and runner-initiated requests are ignored.
        Frame::Response { id: None, .. } | Frame::Request { .. } => {}
    }
}

/// Notes something the runner sent for a session that is not registered yet (its open answer
/// is still being handled). Bounded, so a stray session id cannot grow memory without limit.
fn early_for(shared: &Shared, session: String, apply: impl FnOnce(&mut Early)) {
    let mut early = lock(&shared.early);
    if early.contains_key(&session) || early.len() < EARLY_SESSIONS {
        apply(early.entry(session).or_default());
    }
}

#[async_trait::async_trait]
impl SandboxProvider for ProcessRunner {
    fn capabilities(&self) -> Capabilities {
        lock(&self.caps).clone()
    }

    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        self.call(METHOD_CLAIM, &ClaimParams { req: req.clone() })
            .await
    }

    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        self.call(
            METHOD_CREATE_WORKSPACE,
            &CreateWorkspaceParams { req: req.clone() },
        )
        .await
    }

    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        self.call(
            METHOD_ATTACH,
            &MachineWorkspaceParams {
                m: m.clone(),
                ws: ws.clone(),
            },
        )
        .await
    }

    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.call(
            METHOD_DETACH,
            &MachineWorkspaceParams {
                m: m.clone(),
                ws: ws.clone(),
            },
        )
        .await
    }

    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        self.call(METHOD_TERMINATE, &TerminateParams { m: m.clone() })
            .await
    }

    async fn snapshot(
        &self,
        ws: &WorkspaceId,
        token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        self.call(
            METHOD_SNAPSHOT,
            &SnapshotParams {
                ws: ws.clone(),
                token: token.clone(),
            },
        )
        .await
    }

    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        self.call(
            METHOD_DELETE_WORKSPACE,
            &DeleteWorkspaceParams { ws: ws.clone() },
        )
        .await
    }

    async fn delete_snapshot(&self, s: &SnapshotId) -> Result<(), SandboxError> {
        self.call(
            METHOD_DELETE_SNAPSHOT,
            &DeleteSnapshotParams { s: s.clone() },
        )
        .await
    }

    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        self.call(METHOD_INVENTORY, &NoParams {}).await
    }

    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.call(
            METHOD_PUT_RUNTIME_FILE,
            &PutRuntimeFileParams {
                m: m.clone(),
                f: RuntimeFileWire::from_file(&f),
            },
        )
        .await
    }

    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        self.call(
            METHOD_REMOVE_RUNTIME_FILES,
            &RemoveRuntimeFilesParams {
                m: m.clone(),
                paths: paths.to_vec(),
            },
        )
        .await
    }
}

#[async_trait::async_trait]
impl GuestLink for ProcessRunner {
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError> {
        let (queue_tx, queue_rx) = mpsc::unbounded_channel::<String>();
        let params = self.params(&GuestOpenParams {
            machine: machine.clone(),
        })?;
        let value = self
            .exchange(METHOD_GUEST_OPEN, params, Some(queue_tx))
            .await?
            .map_err(|error| sandbox_error_from(&error))?;
        let GuestOpenResult { session } = serde_json::from_value(value).map_err(|_| {
            SandboxError::Backend("the runner's guest.open result is malformed".into())
        })?;

        let (tx, outgoing) = mpsc::channel::<String>(16);
        let (incoming, rx) = mpsc::channel::<String>(16);
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        tokio::spawn(forward_to_consumer(
            queue_rx,
            incoming,
            self.clone(),
            session.clone(),
            stop_tx,
        ));
        tokio::spawn(forward_to_runner(outgoing, self.clone(), session, stop_rx));
        Ok(GuestSession { tx, rx })
    }
}

/// Runner to consumer: lines in order, until the runner closes the session or the consumer
/// drops `rx` (then the runner is told to close).
async fn forward_to_consumer(
    mut queue: mpsc::UnboundedReceiver<String>,
    incoming: mpsc::Sender<String>,
    runner: ProcessRunner,
    session: String,
    _stop: oneshot::Sender<()>,
) {
    let mut consumer_gone = false;
    loop {
        tokio::select! {
            line = queue.recv() => match line {
                Some(line) => {
                    if incoming.send(line).await.is_err() {
                        consumer_gone = true;
                        break;
                    }
                }
                None => break,
            },
            () = incoming.closed() => {
                consumer_gone = true;
                break;
            }
        }
    }
    if consumer_gone {
        lock(&runner.shared.sessions).remove(&session);
        if let Some(line) = runner.notify(METHOD_GUEST_CLOSE, json!({"session": session})) {
            let _ = runner.out.send(line).await;
        }
    }
}

/// Ends a session this side cannot carry on: forgets it (which closes the consumer's receiver
/// once its queue drains) and tells the runner to close its end.
async fn abort_session(runner: &ProcessRunner, session: &str) {
    lock(&runner.shared.sessions).remove(session);
    if let Some(line) = runner.notify(METHOD_GUEST_CLOSE, json!({"session": session})) {
        let _ = runner.out.send(line).await;
    }
}

/// Consumer to runner: `tx` lines become `guest.line`; dropping every `tx` sends `guest.eof`.
async fn forward_to_runner(
    mut outgoing: mpsc::Receiver<String>,
    runner: ProcessRunner,
    session: String,
    mut stop: oneshot::Receiver<()>,
) {
    loop {
        tokio::select! {
            biased;
            _ = &mut stop => return,
            line = outgoing.recv() => {
                let frame = match line {
                    Some(line) if line.len() > MAX_LINE_BYTES => {
                        abort_session(&runner, &session).await;
                        return;
                    }
                    Some(line) => runner.notify(
                        METHOD_GUEST_LINE,
                        json!({"session": session, "line": line}),
                    ),
                    None => {
                        if let Some(eof) = runner.notify(METHOD_GUEST_EOF, json!({"session": session})) {
                            let _ = runner.out.send(eof).await;
                        }
                        return;
                    }
                };
                let Some(frame) = frame else {
                    abort_session(&runner, &session).await;
                    return;
                };
                if runner.out.send(frame).await.is_err() {
                    return;
                }
            }
        }
    }
}

#[async_trait::async_trait]
impl ConformanceProbes for ProcessRunner {
    async fn write_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
        bytes: &[u8],
    ) -> Result<(), SandboxError> {
        self.need_probes()?;
        self.call(
            METHOD_CONFORMANCE_WRITE_DATA_FILE,
            &WriteDataFileParams {
                machine: machine.clone(),
                rel_path: rel_path.to_owned(),
                bytes: wrapt_runner_api::protocol::Bytes(bytes.to_vec()),
            },
        )
        .await
    }

    async fn read_data_file(
        &self,
        machine: &Machine,
        rel_path: &str,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.need_probes()?;
        let bytes: Option<wrapt_runner_api::protocol::Bytes> = self
            .call(
                METHOD_CONFORMANCE_READ_DATA_FILE,
                &ReadDataFileParams {
                    machine: machine.clone(),
                    rel_path: rel_path.to_owned(),
                },
            )
            .await?;
        Ok(bytes.map(|bytes| bytes.0))
    }

    async fn read_runtime_file(
        &self,
        machine: &Machine,
        path: &RuntimePath,
    ) -> Result<Option<Vec<u8>>, SandboxError> {
        self.need_probes()?;
        let bytes: Option<wrapt_runner_api::protocol::Bytes> = self
            .call(
                METHOD_CONFORMANCE_READ_RUNTIME_FILE,
                &ReadRuntimeFileParams {
                    machine: machine.clone(),
                    path: path.clone(),
                },
            )
            .await?;
        Ok(bytes.map(|bytes| bytes.0))
    }

    async fn workspace_files(&self, ws: &WorkspaceId) -> Result<FileTree, SandboxError> {
        self.need_probes()?;
        let tree: FileTreeWire = self
            .call(
                METHOD_CONFORMANCE_WORKSPACE_FILES,
                &WorkspaceFilesParams { ws: ws.clone() },
            )
            .await?;
        Ok(file_tree_from_wire(tree))
    }

    async fn snapshot_files(&self, snap: &SnapshotId) -> Result<FileTree, SandboxError> {
        self.need_probes()?;
        let tree: FileTreeWire = self
            .call(
                METHOD_CONFORMANCE_SNAPSHOT_FILES,
                &SnapshotFilesParams { snap: snap.clone() },
            )
            .await?;
        Ok(file_tree_from_wire(tree))
    }

    async fn publish_channel_image(&self, channel: ImageChannel) -> Result<ImageRef, SandboxError> {
        self.need_probes()?;
        self.call(
            METHOD_CONFORMANCE_PUBLISH_CHANNEL_IMAGE,
            &PublishChannelImageParams { channel },
        )
        .await
    }

    async fn restore_channel_images(&self) -> Result<(), SandboxError> {
        self.need_probes()?;
        self.call(METHOD_CONFORMANCE_RESTORE_CHANNEL_IMAGES, &NoParams {})
            .await
    }
}

/// Compares the capabilities a manifest declares (a JSON object of `Capabilities` fields) with
/// what the runner reported. Every declared key must exist and be equal.
pub fn check_declared(live: &Capabilities, declared: &Value) -> Result<(), String> {
    let Value::Object(declared) = declared else {
        return Err("manifest capabilities must be a JSON object".into());
    };
    let live = serde_json::to_value(live).map_err(|_| "capabilities not encodable".to_owned())?;
    let mut mismatches = Vec::new();
    for (key, wanted) in declared {
        match live.get(key) {
            Some(actual) if actual == wanted => {}
            Some(actual) => mismatches.push(format!(
                "manifest declares {key}={wanted}, runner reports {key}={actual}"
            )),
            None => mismatches.push(format!(
                "manifest declares {key}={wanted}, runner reports no {key}"
            )),
        }
    }
    if mismatches.is_empty() {
        Ok(())
    } else {
        Err(mismatches.join("; "))
    }
}
