//! The environment check of instance setup (OV1 A3, ADR-0123): what the machine and the
//! instance can do, as the wizard's runner and plugin screens need it. The shell only defines the
//! answer and the trait; the composition root implements it, because the shell never runs
//! processes or reads the host (ADR-0002).

use async_trait::async_trait;
use serde::Serialize;
use utoipa::ToSchema;
use wrapt_core::Ctx;

/// One host tool: whether it ran, and the first line of its version output.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct ToolState {
    /// Whether the tool ran and exited successfully.
    pub found: bool,
    /// The first line of its version output, at most 64 characters; absent when not found.
    pub version: Option<String>,
}

/// The tools the wizard cares about.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct ToolsView {
    /// `git`.
    pub git: ToolState,
    /// `tmux`.
    pub tmux: ToolState,
    /// `node`.
    pub node: ToolState,
    /// `claude`.
    pub claude: ToolState,
    /// `codex`.
    pub codex: ToolState,
    /// `opencode` (ADR-0118 OS5c-1).
    pub opencode: ToolState,
    /// `limactl`.
    pub limactl: ToolState,
    /// `docker` (the client).
    pub docker: ToolState,
}

/// The Docker daemon, when the client exists.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct DockerDaemonView {
    /// Whether `docker version` reached a daemon.
    pub reachable: bool,
    /// Whether the daemon carries the label `harness.threads-vm=true` (a Threads VM, not Docker
    /// Desktop).
    pub threads_vm: bool,
}

/// Where the sandbox listener (agents' MCP and internal routes) is bound.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SandboxListener {
    /// No sandbox listener is configured.
    #[default]
    #[serde(rename = "none")]
    Off,
    /// Bound to a loopback address.
    Loopback,
    /// Bound to another address.
    Other,
}

/// Whether the console (tunnel and gateway) is configured.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum ConsoleState {
    /// A gateway is configured.
    Available,
    /// No gateway is configured.
    #[default]
    Unavailable,
}

/// A runner profile as the wizard lists it: no location is claimed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct RunnerSummary {
    /// The profile name.
    pub name: String,
    /// `host`, `docker`, `k8s` or `unannounced`.
    pub kind: String,
    /// Whether new threads may start on it.
    pub enabled: bool,
    /// Whether it is the instance default.
    pub default: bool,
    /// Whether the profile carries capabilities from a control plane's announce.
    pub announced: bool,
}

/// The managed local runner of OV2; the field is `null` while no managed runner is available.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, ToSchema)]
pub struct LocalRunnerView {
    /// `ready` (off, can be switched on), `starting`, `running`, `failed` or `stopping`.
    pub state: String,
    /// Why it failed.
    pub reason: Option<String>,
}

/// The answer of `GET /admin/instance/environment`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, ToSchema)]
pub struct EnvironmentView {
    /// The operating system (`linux`, `macos`, ...).
    pub os: String,
    /// The CPU architecture.
    pub arch: String,
    /// Whether the server runs in a container; `null` when it cannot be told (Linux with an
    /// unreadable `/proc/1/cgroup`).
    pub in_container: Option<bool>,
    /// Whether the server process runs as root.
    pub as_root: bool,
    /// Whether this request came through a loopback origin (the `Origin`, else `Host`, header).
    pub origin_loopback: bool,
    /// Whether the configured public origin is a loopback address.
    pub public_origin_loopback: bool,
    /// The host tools.
    pub tools: ToolsView,
    /// The Docker daemon.
    pub docker_daemon: DockerDaemonView,
    /// Whether the seat store key (`WRAPT__THREADS__SEAT_KEY`) is configured.
    pub seat_store: bool,
    /// Whether the integrations master key is configured.
    pub vault: bool,
    /// Where the sandbox listener is bound.
    pub sandbox_listener: SandboxListener,
    /// Whether the server file enables the host-worktree runner.
    pub host_runner_file_enabled: bool,
    /// How many people are members (more than 200 shows as 201).
    pub members: u64,
    /// The runner profiles.
    pub runners: Vec<RunnerSummary>,
    /// The managed local runner (OV2); `null` while none is available.
    pub local_runner: Option<LocalRunnerView>,
    /// Whether the console is configured.
    pub console: ConsoleState,
}

/// The composition root's environment check.
#[async_trait]
pub trait EnvironmentProbe: Send + Sync {
    /// The facts of this machine and instance. `request_origin` is the request's `Origin` header,
    /// else its `Host` header. Called for administrators only.
    ///
    /// # Errors
    /// The identity error when the people cannot be counted.
    async fn environment(
        &self,
        cx: &Ctx,
        request_origin: Option<&str>,
    ) -> Result<EnvironmentView, wrapt_identity::IdentityError>;
}
