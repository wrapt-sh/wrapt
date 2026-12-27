//! Agent service: sockets and relay run before, and independently of, the console tunnel.

use std::collections::BTreeMap;
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{
    Arc, Mutex, RwLock,
    atomic::{AtomicU64, Ordering},
};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::net::{
    UnixStream,
    unix::{OwnedReadHalf, OwnedWriteHalf},
};
use tokio::sync::{broadcast, mpsc, oneshot, watch};
use tokio::task::JoinSet;

use crate::{
    Error, Settings, State, archive,
    binding::Binding,
    credentials,
    hooks::HookEvent,
    outbox::Outbox,
    protocol::{CommandResult, DeferredMessage, DriverCommand, DriverCommandBody},
    seat,
    socket::{self, LineReader},
};

/// The outcome of a command already handed over ([`CommandHandler::dispatch`]).
pub type Outcome = Pin<Box<dyn Future<Output = CommandResult> + Send>>;

/// Pluggable, serialized command dispatcher. Results are journaled before acknowledgement.
pub trait CommandHandler: Send + Sync {
    /// Handle a command once, retaining its supplied generation in any resulting work.
    fn handle(
        &self,
        command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = CommandResult> + Send + '_>>;
    /// Hand a command over and return its outcome to await apart. The returned future
    /// completes once the command is handed over in order; the outcome may come much later (a
    /// switch waits for a turn to end), and commands after it must reach the handler meanwhile,
    /// in their order. The default handles the command to its end first.
    // Two stages on purpose: the handover is awaited in order, the outcome apart.
    #[allow(clippy::async_yields_async)]
    fn dispatch(
        &self,
        command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = Outcome> + Send + '_>> {
        Box::pin(async move {
            let result = self.handle(command).await;
            Box::pin(std::future::ready(result)) as Outcome
        })
    }
    /// Called after an ok outcome is journaled and its acknowledgement is queued on the
    /// relay. Restarts may acquire replacement credentials only after this point.
    fn acknowledged(
        &self,
        _command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(async {})
    }
}

struct DefaultHandler(seat::Handle, credentials::Handle);
impl CommandHandler for DefaultHandler {
    fn handle(
        &self,
        command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = CommandResult> + Send + '_>> {
        Box::pin(async move {
            match command.body {
                DriverCommandBody::ScrubCredentials | DriverCommandBody::Stop => {
                    let result = self.0.scrub(Duration::from_secs(30)).await;
                    result
                        .error
                        .map_or_else(CommandResult::ok, CommandResult::failed)
                }
                DriverCommandBody::RefreshCredentials => {
                    self.1.refresh().await;
                    CommandResult::ok()
                }
                _ => CommandResult::failed("driver not available"),
            }
        })
    }
}

/// A command awaiting G5's first outcome.
pub struct CommandRequest {
    /// Original command, including seq and generation.
    pub command: DriverCommand,
    /// Complete only after the command's side effects or scrub barrier are satisfied.
    pub reply: oneshot::Sender<CommandResult>,
}

/// Command handler that forwards to a supervisor-owned channel.
pub struct ChannelCommandHandler(mpsc::Sender<CommandRequest>);

impl CommandHandler for ChannelCommandHandler {
    fn handle(
        &self,
        command: DriverCommand,
    ) -> Pin<Box<dyn Future<Output = CommandResult> + Send + '_>> {
        Box::pin(async move {
            let (reply, rx) = oneshot::channel();
            if self
                .0
                .send(CommandRequest { command, reply })
                .await
                .is_err()
            {
                return CommandResult::failed("driver not available");
            }
            rx.await
                .unwrap_or_else(|_| CommandResult::failed("driver not available"))
        })
    }
}

/// Create a G5 channel; install the handler with [`Handle::set_command_handler`].
#[must_use]
pub fn command_channel(capacity: usize) -> (ChannelCommandHandler, mpsc::Receiver<CommandRequest>) {
    let (tx, rx) = mpsc::channel(capacity);
    (ChannelCommandHandler(tx), rx)
}

/// Authenticated driver connection handed to G5 after a one-use nonce matches.
pub struct DriverConnection {
    /// Driver's hello envelope (contains its version and agent).
    pub hello: Value,
    /// Decoder retains any input pipelined after hello.
    pub reader: LineReader<BufReader<OwnedReadHalf>>,
    /// Supervisor writes its start/send/stop protocol here.
    pub writer: OwnedWriteHalf,
}

struct ExpectedDriver {
    nonce: String,
    tx: oneshot::Sender<DriverConnection>,
}
pub(crate) struct RelayTarget {
    pub id: u64,
    pub tx: mpsc::Sender<Value>,
    pub stop: watch::Sender<bool>,
}
struct BindingRequest {
    raw: Value,
    urls: Value,
    done: oneshot::Sender<()>,
}

struct Shared {
    binding: watch::Sender<Option<Binding>>,
    hooks: broadcast::Sender<HookEvent>,
    deferred: broadcast::Sender<DeferredMessage>,
    handler: RwLock<Arc<dyn CommandHandler>>,
    expected: Mutex<Option<ExpectedDriver>>,
    exec: crate::exec_agent::Tickets,
    relay: Mutex<Option<RelayTarget>>,
    relay_id: AtomicU64,
    commands: mpsc::Sender<Vec<DriverCommand>>,
    bindings: mpsc::Sender<BindingRequest>,
    shutdowns: mpsc::Sender<tokio::time::Instant>,
    shutting_down: watch::Sender<bool>,
    seats: seat::Handle,
    credentials: credentials::Handle,
    archive: archive::Handle,
    mcp_address: watch::Sender<Option<std::net::SocketAddr>>,
    boot_id: String,
}

/// Integration points for G4b/G5/G6. Clones refer to one independently running service.
#[derive(Clone)]
pub struct Handle {
    /// AG4's shared driver/window status.
    pub state: State,
    /// Events retained across relay reconnects.
    pub outbox: Outbox,
    /// Every credential value this daemon holds, replaced before anything leaves the guest.
    pub redactor: crate::redact::Redactor,
    inner: Arc<Shared>,
}

impl Handle {
    /// G5's session identity record and verified recovery before resuming a driver.
    #[must_use]
    pub fn archive(&self) -> archive::Handle {
        self.inner.archive.clone()
    }
    /// G5's seat acquisition, environment, immutable activation and release barrier.
    #[must_use]
    pub fn seats(&self) -> seat::Handle {
        self.inner.seats.clone()
    }
    /// G5's current process environment and readiness API.
    #[must_use]
    pub fn credentials(&self) -> credentials::Handle {
        self.inner.credentials.clone()
    }
    /// The actual loopback listener address, including port-zero test allocations. None while
    /// binding is being retried; the tunnel is never involved.
    #[must_use]
    pub fn subscribe_mcp_address(&self) -> watch::Receiver<Option<std::net::SocketAddr>> {
        self.inner.mcp_address.subscribe()
    }
    /// Latest successfully applied binding, including the full original JSON and repo URLs.
    #[must_use]
    pub fn binding(&self) -> Option<Binding> {
        self.inner.binding.borrow().clone()
    }
    /// Current generation; hello_ack never adopts a fence.
    #[must_use]
    pub fn generation(&self) -> Option<u64> {
        self.inner
            .binding
            .borrow()
            .as_ref()
            .map(|b| b.fields.generation)
    }
    /// Watch binding changes for seat/driver fences and start steps.
    #[must_use]
    pub fn subscribe_binding(&self) -> watch::Receiver<Option<Binding>> {
        self.inner.binding.subscribe()
    }
    pub(crate) fn subscribe_shutdown(&self) -> watch::Receiver<bool> {
        self.inner.shutting_down.subscribe()
    }
    /// Subscribe before starting the supervisor; hook payloads are never logged.
    #[must_use]
    pub fn subscribe_hooks(&self) -> broadcast::Receiver<HookEvent> {
        self.inner.hooks.subscribe()
    }
    /// G4c archive_ack/restore_session/restore_unavailable only. No subscription credentials.
    #[must_use]
    pub fn subscribe_deferred(&self) -> broadcast::Receiver<DeferredMessage> {
        self.inner.deferred.subscribe()
    }
    /// Replace the default command handler. G5 handles driver commands and must call the seat
    /// service's scrub barrier for scrub_credentials/stop/restart_driver. In-flight commands
    /// retain their handler.
    pub fn set_command_handler(&self, handler: Arc<dyn CommandHandler>) {
        *self
            .inner
            .handler
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = handler;
    }
    /// Issue an expiring native-agent capability; secrets stay in memory until redemption.
    ///
    /// # Errors
    /// Returns a capability issuance failure without copying launch data.
    pub fn issue_exec(&self, spec: crate::exec_agent::ExecSpec) -> Result<String, Error> {
        self.inner.exec.issue(spec)
    }
    /// Cancel an unredeemed native-agent launch.
    pub fn revoke_exec(&self, ticket: &str) {
        self.inner.exec.revoke(ticket);
    }
    /// Register one expected process nonce; a successful hello consumes it exactly once.
    pub fn expect_driver(&self, nonce: String) -> oneshot::Receiver<DriverConnection> {
        let (tx, rx) = oneshot::channel();
        *self
            .inner
            .expected
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some(ExpectedDriver { nonce, tx });
        rx
    }
    /// Send steps, repo_config or G4b's messages through the attached relay.
    /// Non-event producers retain their own acknowledgements and retry state.
    ///
    /// # Errors
    /// Returns an error while disconnected or if a slow relay has exhausted its bounded queue.
    pub fn send_relay(&self, message: Value) -> Result<(), Error> {
        let relay = self
            .inner
            .relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let target = relay
            .as_ref()
            .ok_or_else(|| Error::Message("relay disconnected".into()))?;
        if target.tx.try_send(message).is_err() {
            let _ = target.stop.send(true);
            return Err(Error::Message("relay output queue unavailable".into()));
        }
        Ok(())
    }
    pub(crate) fn boot_id(&self) -> &str {
        &self.inner.boot_id
    }
    pub(crate) fn replace_relay(
        &self,
    ) -> (
        u64,
        mpsc::Receiver<Value>,
        watch::Receiver<bool>,
        mpsc::Receiver<Value>,
    ) {
        let id = self.inner.relay_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel(256);
        let (stop, stopping) = watch::channel(false);
        let (delta_tx, delta_rx) = mpsc::channel(256);
        let old = self
            .inner
            .relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .replace(RelayTarget { id, tx, stop });
        if let Some(old) = old {
            let _ = old.stop.send(true);
        }
        self.outbox.attach(id, delta_tx);
        (id, rx, stopping, delta_rx)
    }
    pub(crate) fn detach_relay(&self, id: u64) {
        let mut relay = self
            .inner
            .relay
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if relay.as_ref().is_some_and(|r| r.id == id) {
            relay.take();
        }
        self.outbox.detach(id);
    }
    pub(crate) async fn bind(&self, raw: Value, urls: Value) {
        let (done, rx) = oneshot::channel();
        if self
            .inner
            .bindings
            .send(BindingRequest { raw, urls, done })
            .await
            .is_ok()
        {
            let _ = rx.await;
        }
    }
    pub(crate) async fn commands(&self, commands: Vec<DriverCommand>) {
        let _ = self.inner.commands.send(commands).await;
    }
    pub(crate) fn deferred(&self, message: DeferredMessage) {
        let _ = self.inner.deferred.send(message);
    }
    pub(crate) async fn reconnected(&self) {
        self.seats().input(seat::Input::Reconnect).await;
        self.credentials()
            .input(credentials::Input::Reconnect)
            .await;
        self.archive().reconnected().await;
    }
    pub(crate) async fn shutdown_request(&self, deadline_ms: u64) {
        self.inner.shutting_down.send_replace(true);
        let until = tokio::time::Instant::now() + Duration::from_millis(deadline_ms);
        let _ = self.inner.shutdowns.send(until).await;
    }
}

/// Service timing knobs. Production defaults follow the relay/credential contract; integration
/// tests can shorten intervals without changing wire shapes or exposing secrets.
#[derive(Clone, Debug)]
pub struct Config {
    /// Session archive cadence (60 seconds in production).
    pub archive_interval: Duration,
    /// Largest gzip archive sent/restored (32 MiB in production).
    pub archive_max_bytes: usize,
    /// Codex hash/write-back cadence.
    pub write_back_interval: Duration,
    /// Treat an unanswered credential request as unavailable after this interval.
    pub credentials_request_timeout: Duration,
    /// First credential retry delay, doubled after each transient failure.
    pub credentials_retry_initial: Duration,
    /// Maximum credential retry delay.
    pub credentials_retry_max: Duration,
    /// Listener bind failure retry interval.
    pub mcp_bind_retry: Duration,
    /// Maximum wait for a different bearer after an upstream 401.
    pub mcp_refresh_timeout: Duration,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            archive_interval: Duration::from_secs(60),
            archive_max_bytes: archive::MAX_COMPRESSED_BYTES,
            write_back_interval: Duration::from_secs(5),
            credentials_request_timeout: Duration::from_secs(10),
            credentials_retry_initial: Duration::from_secs(5),
            credentials_retry_max: Duration::from_secs(60),
            mcp_bind_retry: Duration::from_secs(5),
            mcp_refresh_timeout: Duration::from_secs(10),
        }
    }
}

/// Owns the agent listeners and workers, with no tmux or tunnel dependency.
pub struct Service {
    /// Channels and current state for subsequent task groups.
    pub handle: Handle,
    stop: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
    paths: [PathBuf; 2],
}

impl Service {
    /// Bind private sockets, reload command results, and start independent workers.
    ///
    /// # Errors
    /// Returns socket/permission errors or an unreadable/corrupt command journal.
    pub async fn start(settings: Settings, state: State) -> Result<Self, Error> {
        Self::start_with_config(settings, state, Config::default()).await
    }

    /// Start with configurable timer intervals, primarily for integration tests.
    ///
    /// # Errors
    /// Returns an error for a non-loopback MCP address or the same failures as `start`.
    pub async fn start_with_config(
        settings: Settings,
        state: State,
        config: Config,
    ) -> Result<Self, Error> {
        crate::mcp_forward::validate_listen(settings.mcp_listen)?;
        let paths = [
            settings.run_dir.join("control.sock"),
            settings.run_dir.join("threadd.sock"),
        ];
        let control = socket::bind(&paths[0], 0o600, None)?;
        let driver = socket::bind(&paths[1], 0o660, Some(&settings.socket_group))?;
        let journal = Journal::load(settings.run_dir.join("state.json"))?;
        let (binding, _) = watch::channel(None);
        let (hooks, _) = broadcast::channel(512);
        // One maximum-sized restore plus room for other deferred envelopes. Broadcast drops
        // each value once all receivers have read it; this reserves slots, not archive bytes.
        let restore_parts = config
            .archive_max_bytes
            .div_ceil(3)
            .saturating_mul(4)
            .div_ceil(archive::PART_BYTES);
        let (deferred, _) = broadcast::channel(restore_parts.saturating_add(128));
        let (commands, command_rx) = mpsc::channel(128);
        let (bindings, binding_rx) = mpsc::channel(32);
        let (shutdowns, shutdown_rx) = mpsc::channel(8);
        let (shutting_down, _) = watch::channel(false);
        let (seats, seat_rx) = seat::channel();
        let (credentials, credential_rx) = credentials::channel();
        let (archive, archive_rx) = archive::channel(&settings.data_root)?;
        let (mcp_address, _) = watch::channel(None);
        let redactor = crate::redact::Redactor::default()
            .watching(&settings.credentials_file)
            .watching_document(&settings.codex_auth_path);
        let handle = Handle {
            state,
            outbox: Outbox::with_redactor(redactor.clone()),
            redactor,
            inner: Arc::new(Shared {
                binding,
                hooks,
                deferred,
                handler: RwLock::new(Arc::new(DefaultHandler(seats.clone(), credentials.clone()))),
                expected: Mutex::new(None),
                exec: crate::exec_agent::Tickets::default(),
                relay: Mutex::new(None),
                relay_id: AtomicU64::new(1),
                commands,
                bindings,
                shutdowns,
                shutting_down,
                seats,
                credentials,
                archive,
                mcp_address,
                boot_id: uuid::Uuid::new_v4().to_string(),
            }),
        };
        let (stop, mut stopping) = watch::channel(false);
        let deferred = handle.subscribe_deferred();
        let h = handle.clone();
        let task = tokio::spawn(async move {
            let mut tasks = JoinSet::new();
            tasks.spawn(archive::run(
                h.clone(),
                settings.data_root.clone(),
                config.clone(),
                archive_rx,
                deferred,
            ));
            tasks.spawn(credentials::run(
                h.clone(),
                settings.credentials_file.clone(),
                config.clone(),
                credential_rx,
            ));
            tasks.spawn(seat::run(
                h.clone(),
                settings.codex_auth_path.clone(),
                settings.codex_auth_shared_dir.clone(),
                config.write_back_interval,
                seat_rx,
            ));
            tasks.spawn(crate::mcp_forward::run(
                settings.mcp_listen,
                settings.agent_env_file.clone(),
                h.credentials(),
                h.clone(),
                h.inner.mcp_address.clone(),
                config,
            ));
            tasks.spawn(shutdown_worker(h.clone(), settings.clone(), shutdown_rx));
            tasks.spawn(command_worker(h.clone(), journal, command_rx));
            tasks.spawn(binding_worker(h.clone(), settings, binding_rx));
            loop {
                tokio::select! {
                    biased;
                    ()=crate::cancelled(&mut stopping)=>break,
                    result=control.accept()=>match result {
                        Ok((socket,_))=>{
                            let h=h.clone();let (id,outgoing,mut replaced,deltas)=h.replace_relay();
                            tasks.spawn(async move {
                                tokio::select! {
                                    biased;
                                    ()=crate::cancelled(&mut replaced)=>{},
                                    result=crate::relay::session(socket,h.clone(),outgoing,deltas)=>{
                                        if result.is_err(){tracing::debug!("relay connection closed after I/O error");}
                                    }
                                }
                                h.detach_relay(id);
                            });
                        },
                        Err(_)=>tracing::warn!("control socket accept failed"),
                    },
                    result=driver.accept()=>match result {
                        Ok((socket,_))=>{tasks.spawn(agent_connection(socket,h.clone()));},
                        Err(_)=>tracing::warn!("agent socket accept failed"),
                    },
                    Some(result)=tasks.join_next()=>if result.is_err(){tracing::warn!("agent service worker failed");},
                }
            }
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
        });
        Ok(Self {
            handle,
            stop,
            task: Some(task),
            paths,
        })
    }
    /// Stop agents, archive their final session and scrub credentials with a 30-second budget,
    /// then close listeners/connections and stop service workers.
    pub async fn shutdown(mut self) {
        self.handle.inner.shutting_down.send_replace(true);
        let _ = shutdown_barrier(
            &self.handle,
            tokio::time::Instant::now() + Duration::from_secs(30),
        )
        .await;
        self.handle.inner.exec.clear();
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        for path in &self.paths {
            let _ = std::fs::remove_file(path);
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

async fn agent_connection(socket: UnixStream, handle: Handle) {
    let (read, mut write) = socket.into_split();
    let mut reader = LineReader::new(BufReader::new(read));
    loop {
        let line = match reader.next_line().await {
            Ok(Some(line)) => line,
            Ok(None) => return,
            Err(_) => {
                tracing::warn!("agent socket line refused");
                return;
            }
        };
        let Ok(v) = serde_json::from_slice::<Value>(&line) else {
            tracing::warn!("malformed agent socket message ignored");
            continue;
        };
        match v["t"].as_str() {
            Some("exec_agent") => {
                let spec = v["ticket"].as_str().and_then(|t| handle.inner.exec.take(t));
                let response = spec.map_or_else(
                    || json!({"t":"exec_agent","error":"ticket refused"}),
                    |s| s.wire(),
                );
                let _ = tokio::time::timeout(
                    Duration::from_secs(5),
                    socket::write_json(&mut write, &response),
                )
                .await;
                return;
            }
            Some("agent_window") => {
                let status = handle.state.status();
                let binding = handle.binding().map(|b| b.fields);
                let loop_run = binding
                    .as_ref()
                    .is_some_and(crate::protocol::ThreadBinding::is_loop_run);
                let agent = binding.map(|b| b.agent);
                let _ = socket::write_json(
                    &mut write,
                    &json!({"t":"agent_window","driver":status.driver,"agent":agent,"loop_run":loop_run,
                        "waiting":handle.state.console_waiting()}),
                )
                .await;
                return;
            }
            Some("switch_driver") => {
                let result = if v["to"] == "console"
                    && handle.binding().is_some_and(|b| b.fields.is_loop_run())
                {
                    CommandResult::failed("a loop run has no console; its run drives the agent")
                } else if v["to"] == "console" {
                    let handler = handle
                        .inner
                        .handler
                        .read()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .clone();
                    handler
                        .handle(DriverCommand {
                            seq: 0,
                            generation: handle.generation().unwrap_or(0),
                            body: DriverCommandBody::SwitchDriver {
                                to: "console".into(),
                                interrupt: v["interrupt"].as_bool().unwrap_or(false),
                            },
                        })
                        .await
                } else {
                    CommandResult::failed("invalid local switch")
                };
                let mut response =
                    serde_json::to_value(result).unwrap_or_else(|_| json!({"outcome":"failed"}));
                response["t"] = "switch_driver".into();
                let _ = socket::write_json(&mut write, &response).await;
                return;
            }
            Some("hook") => match serde_json::from_value::<HookEvent>(v) {
                Ok(hook) => {
                    handle.state.count_hook();
                    let _ = handle.inner.hooks.send(hook);
                }
                Err(_) => tracing::warn!("malformed hook ignored"),
            },
            Some("hello") => {
                let Ok(hello) = serde_json::from_value::<crate::protocol::DriverHello>(v.clone())
                else {
                    tracing::warn!("malformed driver hello refused");
                    return;
                };
                let expected = {
                    let mut slot = handle
                        .inner
                        .expected
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                    if slot.as_ref().is_some_and(|e| {
                        !e.nonce.is_empty() && !hello.version.is_empty() && hello.nonce == e.nonce
                    }) {
                        slot.take()
                    } else {
                        None
                    }
                };
                if let Some(expected) = expected {
                    let _ = expected.tx.send(DriverConnection {
                        hello: v,
                        reader,
                        writer: write,
                    });
                } else {
                    tracing::warn!("driver hello refused: missing or invalid nonce");
                }
                return;
            }
            Some(t) => {
                tracing::debug!(message_type=%t.chars().take(100).collect::<String>(),"unknown agent socket type ignored");
            }
            None => tracing::warn!("malformed agent socket message ignored"),
        }
    }
}

async fn binding_worker(
    handle: Handle,
    settings: Settings,
    mut rx: mpsc::Receiver<BindingRequest>,
) {
    while let Some(request) = rx.recv().await {
        let BindingRequest { raw, urls, done } = request;
        let Ok(fields) = serde_json::from_value::<crate::protocol::ThreadBinding>(raw.clone())
        else {
            tracing::warn!("invalid binding ignored");
            let _ = done.send(());
            continue;
        };
        if handle.generation().is_some_and(|g| fields.generation < g) {
            tracing::warn!(
                generation = fields.generation,
                "lower binding generation ignored"
            );
            let _ = done.send(());
            continue;
        }
        let binding = Binding {
            fields,
            raw,
            repo_urls: urls,
        };
        let cfg = settings.clone();
        let next = binding.clone();
        match tokio::task::spawn_blocking(move || crate::binding::apply(&cfg, &next)).await {
            Ok(Ok(())) => {
                let generation = binding.fields.generation;
                if handle.generation().is_none_or(|g| generation > g) {
                    handle.inner.shutting_down.send_replace(false);
                }
                handle
                    .archive()
                    .binding(
                        binding.fields.agent.clone(),
                        binding.fields.session_id.clone(),
                    )
                    .await;
                let same_activation = handle.binding().is_some_and(|old| {
                    old.fields.generation == binding.fields.generation
                        && old.fields.agent == binding.fields.agent
                        && old.fields.session_id == binding.fields.session_id
                        && old
                            .fields
                            .seat
                            .as_ref()
                            .map(|s| (&s.lease_id, s.fence, &s.credential_type))
                            == binding
                                .fields
                                .seat
                                .as_ref()
                                .map(|s| (&s.lease_id, s.fence, &s.credential_type))
                });
                if !same_activation {
                    handle.inner.exec.clear();
                }
                handle.inner.binding.send_replace(Some(binding));
                handle
                    .credentials()
                    .input(credentials::Input::Binding(generation))
                    .await;
            }
            _ => tracing::warn!("binding files could not be applied"),
        }
        let _ = done.send(());
    }
}

// Runs outside the relay session: a disconnect cannot cancel an in-flight release barrier.
// The relay reader remains free to route write_back_ack while this worker waits.
async fn shutdown_worker(
    handle: Handle,
    settings: Settings,
    mut rx: mpsc::Receiver<tokio::time::Instant>,
) {
    while let Some(until) = rx.recv().await {
        let result = shutdown_barrier(&handle, until).await;
        if result.error.is_some() {
            tracing::warn!("shutdown credential removal failed");
        }
        let dirty = if let Some(binding) = handle.binding() {
            crate::steps::workspace_dirty(&settings, &binding).await
        } else {
            false
        };
        let _ = handle.send_relay(
            json!({"t":"stopped","dirty":dirty,"write_back_confirmed":result.write_back_confirmed}),
        );
    }
}

async fn shutdown_barrier(handle: &Handle, until: tokio::time::Instant) -> seat::ScrubResult {
    let stopped = handle.seats().stop_agents(until).await;
    let now = tokio::time::Instant::now();
    let archive_until = now + until.saturating_duration_since(now) / 2;
    if !handle.archive().flush_until(archive_until).await {
        tracing::warn!("shutdown session archive unconfirmed");
    }
    stopped.scrub_until(until).await
}

/// Whose commands a journal holds: the thread and the generation of the binding they were
/// handled under. Command seqs are per thread, so outcomes are meaningful only for that thread;
/// a new generation is a new machine, which never replays an older one's commands.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct JournalOwner {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    thread_id: Option<String>,
    thread: String,
    sandbox: String,
    generation: u64,
}
impl JournalOwner {
    fn of(binding: &crate::protocol::ThreadBinding) -> Self {
        Self {
            thread_id: binding.thread_id.clone(),
            thread: binding.thread.clone(),
            sandbox: binding.sandbox.clone(),
            generation: binding.generation,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
struct JournalData {
    /// Absent in a journal an older threadd wrote: such a journal is no thread's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    owner: Option<JournalOwner>,
    last_seq: u64,
    outcomes: BTreeMap<u64, CommandResult>,
}
struct Journal {
    path: PathBuf,
    data: JournalData,
}
impl Journal {
    /// Make the journal `owner`'s: one written for another thread or generation (or by an older
    /// threadd, with no owner) is dropped, never answered from (2026-12-19: a run directory
    /// left by another Wrapt's thread of the same key answered this thread's first `send`).
    fn adopt(&mut self, owner: JournalOwner) {
        if self.data.owner.as_ref() != Some(&owner) {
            if !self.data.outcomes.is_empty() {
                tracing::warn!(
                    "the command journal is not this thread's (another thread or generation); \
                     starting a new one"
                );
            }
            self.data = JournalData {
                owner: Some(owner),
                ..JournalData::default()
            };
        }
    }
    fn load(path: PathBuf) -> Result<Self, Error> {
        let data = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .map_err(|_| Error::Message("invalid command state.json".into()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => JournalData::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Self { path, data })
    }
    async fn persist(&self) -> Result<(), Error> {
        let bytes = serde_json::to_vec(&self.data)
            .map_err(|_| Error::Message("cannot encode command state".into()))?;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || socket::atomic_write(&path, &bytes, 0o600)).await??;
        Ok(())
    }
}

/// Handles the relay's commands in order, each once. The exception: a driver switch can wait a
/// long time (for the chat's or the console's turn to end, OS5c-3 D1), and a later switch must
/// reach the supervisor meanwhile to replace or cancel it, so switches run alongside each other.
/// While a switch is in flight, a Stop (`interrupt`) and an approval decision run alongside too,
/// ahead of commands held behind it: they help the turn the switch waits for to end (without
/// them a turn that asks for approval would never end). Every other command waits until nothing
/// is in flight, as it waited for the switch before.
async fn command_worker(
    handle: Handle,
    mut journal: Journal,
    mut rx: mpsc::Receiver<Vec<DriverCommand>>,
) {
    let mut backlog = std::collections::VecDeque::<DriverCommand>::new();
    let mut switches = JoinSet::new();
    let mut in_flight = std::collections::HashSet::new();
    let mut open = true;
    loop {
        loop {
            let next = if switches.is_empty() {
                backlog.pop_front()
            } else {
                backlog
                    .iter()
                    .position(|c| runs_alongside_a_switch(&c.body))
                    .and_then(|i| backlog.remove(i))
            };
            let Some(command) = next else {
                break;
            };
            if in_flight.contains(&command.seq) {
                // A redelivery of a command still running: its acknowledgement comes when it ends.
                continue;
            }
            let alongside = !switches.is_empty()
                || matches!(command.body, DriverCommandBody::SwitchDriver { .. });
            let handler = handle
                .inner
                .handler
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            match decide(&handle, &mut journal, &command) {
                Decision::Known(result, owner) => {
                    finish(&handle, &mut journal, &handler, command, result, owner).await;
                }
                Decision::Run(owner) if alongside => {
                    // Handed over here, in order; only the outcome is awaited beside the loop.
                    in_flight.insert(command.seq);
                    let outcome = handler.dispatch(command.clone()).await;
                    switches.spawn(async move { (command, outcome.await, owner, handler) });
                }
                Decision::Run(owner) => {
                    let result = handler.handle(command.clone()).await;
                    finish(
                        &handle,
                        &mut journal,
                        &handler,
                        command,
                        result,
                        Some(owner),
                    )
                    .await;
                }
            }
        }
        if !open && backlog.is_empty() && switches.is_empty() {
            return;
        }
        tokio::select! {
            batch = rx.recv(), if open => match batch {
                Some(commands) => backlog.extend(commands),
                None => open = false,
            },
            Some(done) = switches.join_next(), if !switches.is_empty() => {
                if let Ok((command, result, owner, handler)) = done {
                    in_flight.remove(&command.seq);
                    finish(&handle, &mut journal, &handler, command, result, Some(owner)).await;
                }
            },
        }
    }
}

/// A command that runs while a switch is in flight: another switch (it replaces or cancels the
/// waiting one), a Stop and an approval decision (they help the turn the switch waits for end).
fn runs_alongside_a_switch(body: &DriverCommandBody) -> bool {
    matches!(
        body,
        DriverCommandBody::SwitchDriver { .. }
            | DriverCommandBody::Interrupt
            | DriverCommandBody::Approve { .. }
    )
}

/// What a command needs before it runs.
enum Decision {
    /// Its outcome is known: journaled before, or refused (no binding, stale generation). The
    /// owner is the journal's, or `None` when there is no binding (nothing is journaled).
    Known(CommandResult, Option<JournalOwner>),
    /// Run it for this journal owner.
    Run(JournalOwner),
}

fn decide(handle: &Handle, journal: &mut Journal, command: &DriverCommand) -> Decision {
    let owner = handle
        .inner
        .binding
        .borrow()
        .as_ref()
        .map(|b| JournalOwner::of(&b.fields));
    let Some(owner) = owner else {
        // No binding yet: nothing is handled, and the journal (whose thread is not known yet) is
        // neither read nor written.
        return Decision::Known(CommandResult::failed("stale generation"), None);
    };
    journal.adopt(owner.clone());
    if let Some(result) = journal.data.outcomes.get(&command.seq) {
        return Decision::Known(result.clone(), Some(owner));
    }
    if handle.generation() != Some(command.generation) {
        return Decision::Known(CommandResult::failed("stale generation"), Some(owner));
    }
    Decision::Run(owner)
}

/// Journals a command's outcome (for its owner, while the journal is still theirs), then
/// acknowledges it.
async fn finish(
    handle: &Handle,
    journal: &mut Journal,
    handler: &Arc<dyn CommandHandler>,
    command: DriverCommand,
    result: CommandResult,
    owner: Option<JournalOwner>,
) {
    let seq = command.seq;
    if let Some(owner) = owner {
        if journal.data.owner.as_ref() == Some(&owner) {
            journal.data.last_seq = journal.data.last_seq.max(seq);
            journal
                .data
                .outcomes
                .entry(seq)
                .or_insert_with(|| result.clone());
        }
        if journal.persist().await.is_err() {
            tracing::warn!(
                seq,
                "command outcome persistence failed; acknowledgement withheld"
            );
            return;
        }
    }
    let mut ack = json!({"t":"ack","seq":seq,"outcome":result.outcome});
    if let Some(detail) = &result.detail {
        ack["detail"] = detail.clone().into();
    }
    if handle.send_relay(ack).is_ok() && result.outcome == crate::protocol::CommandOutcome::Ok {
        handler.acknowledged(command).await;
    }
}
