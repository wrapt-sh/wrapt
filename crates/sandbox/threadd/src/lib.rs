//! The thread VM daemon (ADR-0053): a persistent tmux session and independently flow-controlled
//! PTY, SSH, TCP and recording streams over one outbound mTLS tunnel.
#![warn(missing_docs)]

pub mod agent;
pub mod agent_window;
pub mod archive;
pub mod binding;
mod cert;
mod claude_scope;
pub mod cli;
pub mod codex_login;
mod control;
pub mod credentials;
pub mod dial_out;
pub mod driver;
pub mod exec_agent;
pub mod git_status;
pub mod harness;
pub mod hooks;
mod host_home;
pub mod library_skills;
pub mod mcp_forward;
pub mod outbox;
pub mod ports;
pub mod protocol;
mod pty;
pub mod recording;
pub mod redact;
pub mod relay;
pub mod seat;
mod secret_file;
mod skill_format;
pub mod skills;
pub mod socket;
pub mod state;
pub mod steps;
mod streams;
pub mod thread_yaml;
pub mod tmux;
pub mod tunnel;
pub mod uploads;

use std::time::Duration;
use tokio::sync::watch;

pub use cli::Settings;
pub use state::{GitPoke, Pane, PaneChange, State};
pub use tunnel::{RecordingStream, TunnelHandle};

/// Startup, tmux, PTY or tunnel failure. Secret key bytes are never included.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A local operation failed.
    #[error("{0}")]
    Message(String),
    /// OpenCode's console did not open and its window was not touched; the text is for the person.
    #[error("{0}")]
    ConsoleNotOpened(String),
    /// Local filesystem, process or loopback socket I/O.
    #[error("{0}")]
    Io(#[from] std::io::Error),
    /// Invalid certificate identity or encoding.
    #[error("{0}")]
    Certificate(#[from] wrapt_tunnel_api::TunnelError),
    /// A tunnel transport could not be constructed or connected.
    #[error("{0}")]
    Transport(#[from] tonic::transport::Error),
    /// A worker could not finish.
    #[error("{0}")]
    Task(#[from] tokio::task::JoinError),
}

/// A running daemon. Shutdown and Drop cancel attach clients, never the tmux server or panes.
pub struct Running {
    /// Shared tmux command interface for G5's pipe-pane integration.
    pub tmux: tmux::Tmux,
    /// Status, driver and per-pane notifications for G5 and AG6c.
    pub state: State,
    /// Recording and port-detection hooks for G5.
    pub tunnel: TunnelHandle,
    /// Output-only recording markers and activity, shared with AG6c.
    pub recorder: recording::RecorderHandle,
    recording: Option<recording::Service>,
    stop: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Running {
    /// Drains pane output, flushes recordings, waits up to ten seconds for storage acks, then
    /// stops clients and the tunnel. No tmux session or pane is killed.
    pub async fn shutdown(mut self) {
        if let Some(mut recording) = self.recording.take() {
            recording.shutdown().await;
        }
        let _ = self.stop.send(true);
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

/// Validates credentials, bootstraps tmux, and starts control mode and the reconnecting tunnel.
///
/// # Errors
/// Returns an error for invalid flags, credentials, thread identity, or tmux bootstrap failure.
pub async fn start(settings: Settings) -> Result<Running, Error> {
    start_with_state(settings, State::default(), None).await
}

async fn start_with_state(
    settings: Settings,
    state: State,
    redactor: Option<redact::Redactor>,
) -> Result<Running, Error> {
    settings.server_name()?;
    let dir = settings.cert_dir.clone();
    let identity =
        tokio::task::spawn_blocking(move || cert::Credentials::load(&dir).map(|c| c.identity))
            .await??;
    bootstrap(
        settings,
        state,
        tunnel::IdentityScope::Certificate(identity),
        redactor,
    )
    .await
}

async fn bootstrap(
    settings: Settings,
    state: State,
    identity: tunnel::IdentityScope,
    redactor: Option<redact::Redactor>,
) -> Result<Running, Error> {
    let thread = identity.thread().to_owned();
    let tmux = tmux::Tmux::new(&settings, &thread)?;
    tmux.bootstrap().await?;
    tmux.remove_stale_viewers().await;
    let (windows, panes) = tmux.snapshot().await?;
    state.update(&windows, panes);
    let (stop, stopping) = watch::channel(false);
    let redactor = redactor.unwrap_or_else(|| {
        redact::Redactor::default()
            .watching(&settings.credentials_file)
            .watching_document(&settings.codex_auth_path)
    });
    let control_task = tokio::spawn(control::run(tmux.clone(), state.clone(), stopping.clone()));
    let config = recording::Config::for_settings(&settings);
    let settings_ports = settings.port_discovery_root();
    let (tunnel, tunnel_task) = tunnel::spawn(
        settings,
        identity,
        tmux.clone(),
        state.clone(),
        stopping.clone(),
    );
    let recording = recording::Service::start(
        config,
        &thread,
        tmux.clone(),
        state.clone(),
        tunnel.clone(),
        stopping.clone(),
        redactor,
    )
    .await?;
    let ports_task = match settings_ports {
        Some(root) => tokio::spawn(ports::run(root, tunnel.clone(), stopping)),
        None => tokio::spawn(async {}),
    };
    Ok(Running {
        tmux,
        state,
        tunnel,
        recorder: recording.handle.clone(),
        recording: Some(recording),
        stop,
        tasks: vec![control_task, tunnel_task, ports_task],
    })
}

/// AG4 handles become available when the console has bootstrapped; clones share live state.
#[derive(Clone)]
pub struct ConsoleHandles {
    /// Persistent tmux session interface.
    pub tmux: tmux::Tmux,
    /// The same State used by the independently running agent service.
    pub state: State,
    /// Recording and port-detection transport.
    pub tunnel: TunnelHandle,
    /// Markers and pane activity for G5.
    pub recorder: recording::RecorderHandle,
}

/// A serving daemon whose agent sockets are independent of tunnel readiness.
pub struct Serving {
    /// Binding, hooks, relay, outbox and supervisor integration.
    pub agent: agent::Handle,
    /// G5 supervisor; G6 calls start_agent after its preceding start steps.
    pub driver: driver::Handle,
    steps: Option<steps::Service>,
    git_status: Option<git_status::Service>,
    supervisor: Option<driver::Service>,
    console: watch::Receiver<Option<ConsoleHandles>>,
    service: Option<agent::Service>,
    stop: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
    dial_out: Option<tokio::task::JoinHandle<()>>,
}

impl Serving {
    /// Wait for tmux/tunnel/recorder handles without delaying the agent service.
    #[must_use]
    pub fn subscribe_console(&self) -> watch::Receiver<Option<ConsoleHandles>> {
        self.console.clone()
    }

    /// Flush the AG4 recorder, then close both services and their connections.
    pub async fn shutdown(mut self) {
        if let Some(git_status) = self.git_status.take() {
            git_status.shutdown().await;
        }
        if let Some(steps) = self.steps.take() {
            steps.shutdown().await;
        }
        if let Some(service) = self.service.take() {
            service.shutdown().await;
        }
        if let Some(supervisor) = self.supervisor.take() {
            supervisor.shutdown().await;
        }
        let _ = self.stop.send(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
        if let Some(task) = self.dial_out.take() {
            let _ = task.await;
        }
    }
}

impl Drop for Serving {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}

/// Start agent sockets first; bootstrap tmux from a binding or certificate. The tunnel retries
/// independently, so its absence never prevents G5 from using tmux or the recorder.
///
/// # Errors
/// Returns only agent-service startup failures. Tunnel failures stay in the background.
pub async fn serve(settings: Settings) -> Result<Serving, Error> {
    let service = agent::Service::start(settings.clone(), State::default()).await?;
    let agent = service.handle.clone();
    let state = agent.state.clone();
    let redactor = agent.redactor.clone();
    let mut bindings = agent.subscribe_binding();
    let (stop, mut stopping) = watch::channel(false);
    let (console, console_rx) = watch::channel(None);
    let supervisor =
        driver::Service::start(settings.clone(), agent.clone(), console_rx.clone()).await?;
    let driver = supervisor.handle.clone();
    let steps = steps::Service::start(
        settings.clone(),
        agent.clone(),
        driver.clone(),
        console_rx.clone(),
    );
    let git_status = git_status::Service::start(settings.clone(), agent.clone(), &driver);
    let dial_out = settings
        .dial_out
        .then(|| dial_out::spawn(settings.clone(), stop.subscribe()));
    let task = tokio::spawn(async move {
        let mut delay = Duration::from_millis(250);
        let mut last_error = String::new();
        loop {
            let binding = bindings.borrow_and_update().clone();
            let startup = async {
                if let Some(binding) = binding {
                    bootstrap(
                        settings.clone(),
                        state.clone(),
                        tunnel::IdentityScope::Binding {
                            sandbox: binding.fields.sandbox,
                            thread: binding.fields.thread,
                        },
                        Some(redactor.clone()),
                    )
                    .await
                } else {
                    start_with_state(
                        settings.resolve_tunnel()?,
                        state.clone(),
                        Some(redactor.clone()),
                    )
                    .await
                }
            };
            let result = tokio::select! {
                    () = cancelled(&mut stopping) => return,
                    result = startup => result,
            };
            match result {
                Ok(running) => {
                    tracing::info!("console service ready");
                    console.send_replace(Some(ConsoleHandles {
                        tmux: running.tmux.clone(),
                        state: running.state.clone(),
                        tunnel: running.tunnel.clone(),
                        recorder: running.recorder.clone(),
                    }));
                    cancelled(&mut stopping).await;
                    running.shutdown().await;
                    console.send_replace(None);
                    return;
                }
                Err(error) => {
                    let error = error.to_string();
                    if error != last_error {
                        tracing::warn!(%error,"console service waiting; agent service remains available");
                        last_error = error;
                    }
                }
            }
            tokio::select! {
                () = cancelled(&mut stopping) => return,
                _ = bindings.changed() => {},
                () = tokio::time::sleep(delay) => {},
            }
            delay = (delay * 2).min(Duration::from_secs(5));
        }
    });
    Ok(Serving {
        agent,
        driver,
        steps: Some(steps),
        git_status: Some(git_status),
        supervisor: Some(supervisor),
        console: console_rx,
        service: Some(service),
        stop,
        task: Some(task),
        dial_out,
    })
}

pub(crate) async fn cancelled(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopped| *stopped).await;
}

pub(crate) fn jitter(ceiling: Duration) -> Duration {
    let mut random = [0_u8; 8];
    if getrandom::fill(&mut random).is_err() {
        return ceiling;
    }
    let max = u64::try_from(ceiling.as_millis()).unwrap_or(u64::MAX - 1);
    Duration::from_millis(u64::from_ne_bytes(random) % (max + 1))
}

/// Wall time comes only from wrapt-core's clock (ADR-0001).
pub(crate) fn now() -> jiff::Timestamp {
    use wrapt_core::time::Clock;
    wrapt_core::time::SystemClock.now().as_jiff()
}
