//! The `host` runner (OS4d, ADR-0117 section 4): one thread is one directory and one process
//! group on the server host, with no container.
//!
//! * [`config`], [`policy`]: the `[runners.host]` switches and the seven prohibitions as pure
//!   functions.
//! * [`asuser`]: every operation that touches agent-owned state goes through one executor.
//! * [`worktree`]: bare cache and per-thread git worktrees.
//! * [`volume`], [`process`], [`toolchain`], [`store`]: the memory-backed runtime directory, the
//!   process runner, the toolchain bundle and the lifecycle records.
//! * [`HostProvider`]: `SandboxProvider + GuestLink` over all of it.

pub mod config;
pub mod doctor;
pub mod identity;
pub mod policy;
pub mod process;
pub mod store;
pub mod volume;
pub mod worktree;

// Moved to `wrapt-host-toolchain` (small, std-only); re-exported at the old paths.
pub use wrapt_host_toolchain::{asuser, toolchain};

use std::collections::{BTreeMap, HashMap};
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use wrapt_threads_api::{
    ThreadKind,
    internal::{RepoSpec, SandboxCommand},
};

use crate::fence::{EPOCH_LABEL, EpochCell};
use crate::provider::*;
use crate::runner::CommandContext;
use crate::{GuestLink, GuestSession};

use asuser::{AsUser, AsUserExt, DirectUser, Invocation, SudoUser};
use config::HostConfig;
use identity::{IdentityLookup, SystemIdentity};
use policy::{BindingKind, PolicyContext, ProtectedPaths, Refusal, SocketProbe};
use process::{ProcScan, ProcessRunner, PsScan, Scope, ThreaddPaths, ThreaddPlan};
use store::{ClaimRec, MachineRec, Store, WorkspaceRec, WorktreeRec};
use volume::{RuntimeVolume, VolumeError};
use worktree::{WorktreeError, WorktreeManager};

/// The zone every host sandbox reports.
pub const ZONE: &str = "host";

/// The prefix of the message of a policy refusal, followed by the stable code.
pub const REFUSED_PREFIX: &str = "host_refused:";

/// The refusal code of a start branch no repository has (TC3); the control plane reports it as
/// `repo_access`, as threadd's repository step does.
pub const START_BRANCH_MISSING: &str = "start_branch_missing";

/// What this host can give a thread. Detected once; `Size` is advisory beyond it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Resources {
    pub cpus: u32,
    pub memory_mib: u64,
}

impl Resources {
    /// The CPUs and memory of this machine (`available_parallelism`, `sysctl hw.memsize` or
    /// `/proc/meminfo`); 2 CPUs and 4 GiB when it cannot be read.
    #[must_use]
    pub fn detect() -> Self {
        let cpus = std::thread::available_parallelism()
            .ok()
            .and_then(|n| u32::try_from(n.get()).ok())
            .unwrap_or(2);
        let memory_mib = if cfg!(target_os = "macos") {
            std::process::Command::new("sysctl")
                .args(["-n", "hw.memsize"])
                .output()
                .ok()
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .and_then(|t| t.trim().parse::<u64>().ok())
                .map(|b| b / (1024 * 1024))
        } else {
            std::fs::read_to_string("/proc/meminfo").ok().and_then(|t| {
                t.lines()
                    .find_map(|l| l.strip_prefix("MemTotal:"))
                    .and_then(|r| r.split_whitespace().next()?.parse::<u64>().ok())
                    .map(|kib| kib / 1024)
            })
        }
        .unwrap_or(4096);
        Self { cpus, memory_mib }
    }
}

/// The effective uid of this process (`id -u`). Unknown counts as 0, so prohibition 1 refuses:
/// the runner never runs where it cannot tell it is not root.
#[must_use]
pub fn current_uid() -> u32 {
    std::process::Command::new("id")
        .arg("-u")
        .output()
        .ok()
        .and_then(|o| String::from_utf8(o.stdout).ok())
        .and_then(|t| t.trim().parse().ok())
        .unwrap_or(0)
}

/// Everything the provider is configured with.
#[derive(Debug, Clone)]
pub struct HostSettings {
    pub config: HostConfig,
    /// Run root: `<root>/run/<sandbox>`, `<root>/cache`, `<root>/state`.
    pub root: PathBuf,
    /// The toolchain bundle directory (see [`toolchain`]).
    pub toolchain_dir: Option<PathBuf>,
    /// The `wrapt-threadd` binary started for each sandbox.
    pub threadd_binary: PathBuf,
    /// Replaces the toolchain's driver command (tests start a fake driver).
    pub driver_command: Option<String>,
    pub core_url: String,
    pub tunnel_addr: Option<String>,
    pub tunnel_server_name: Option<String>,
    /// The control plane gives this runner's machines a console tunnel: a tunnel source (a CA
    /// directory or core-issued identities) and an address (ADR-0117, LC1). Without it the
    /// runner announces `console: none`.
    pub console_tunnel: bool,
    /// `{repo}` is replaced by `owner/name`.
    pub repo_url_template: String,
    /// The token for fetching private HTTPS repositories (the profile's `repo_token`
    /// reference, resolved by the controller). `Debug` is redacted; it is only ever written to
    /// a 0600 file on the run's memory volume for the duration of the fetch.
    pub repo_token: Option<secrecy::SecretString>,
    pub max_running: u32,
    pub resources: Resources,
    /// `PATH` of every child.
    pub path_env: String,
    /// `HOME` of the agent identity.
    pub agent_home: PathBuf,
    pub protected: ProtectedPaths,
    pub effective_uid: u32,
    /// Known container daemon sockets (prohibition 4).
    pub sockets: Vec<PathBuf>,
    /// Login accounts in `/etc/passwd` (Linux), `None` when unknown.
    pub login_accounts: Option<u32>,
    pub systemd: bool,
    /// Wait for threadd's sockets at attach (a fake threadd has none).
    pub wait_for_socket: bool,
    pub ready_timeout: Duration,
    pub stop_grace: Duration,
}

impl HostSettings {
    /// Settings for this machine from the `[runners.host]` section and the environment.
    #[must_use]
    pub fn from_environment(config: HostConfig, protected: ProtectedPaths) -> Self {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let xdg = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let path_env = std::env::var("PATH")
            .unwrap_or_else(|_| "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin".into());
        let root = config.root.clone().unwrap_or_else(|| {
            home.clone()
                .unwrap_or_else(|| PathBuf::from("."))
                .join(".workplace/runner-host")
        });
        let agent_home = match config.agent_user() {
            Some(user) if cfg!(target_os = "macos") => PathBuf::from(format!("/Users/{user}")),
            Some(user) => PathBuf::from(format!("/home/{user}")),
            None => home.clone().unwrap_or_else(|| PathBuf::from("/")),
        };
        let login_accounts = if cfg!(target_os = "linux") {
            std::fs::read_to_string("/etc/passwd")
                .ok()
                .map(|t| policy::count_login_accounts(&t))
        } else {
            None
        };
        let threadd_binary = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("wrapt-threadd")))
            .unwrap_or_else(|| PathBuf::from("wrapt-threadd"));
        Self {
            toolchain_dir: config.toolchain_dir.clone(),
            systemd: process::systemd_available(&path_env, xdg.as_deref()),
            // With an agent user the controller's own home and runtime directory say nothing about
            // the agent; its sockets are derived from the resolved account at each check.
            sockets: if config.agent_user().is_some() {
                policy::default_socket_paths(None, None)
            } else {
                policy::default_socket_paths(home.as_deref(), xdg.as_deref())
            },
            config,
            root,
            threadd_binary,
            driver_command: None,
            core_url: "http://127.0.0.1:8081".into(),
            tunnel_addr: None,
            tunnel_server_name: None,
            console_tunnel: false,
            repo_url_template: "https://github.com/{repo}.git".into(),
            repo_token: None,
            max_running: 4,
            resources: Resources::detect(),
            path_env,
            agent_home,
            protected,
            effective_uid: current_uid(),
            login_accounts,
            wait_for_socket: true,
            ready_timeout: Duration::from_secs(20),
            stop_grace: Duration::from_secs(3),
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }
}

/// The injectable pieces: the executor of the agent identity, the process table, the runtime
/// volume and the socket probe.
pub struct HostDeps {
    pub exec: Arc<dyn AsUser>,
    pub scan: Arc<dyn ProcScan>,
    pub volume: Arc<dyn RuntimeVolume>,
    pub sockets: Arc<dyn SocketProbe + Send + Sync>,
}

/// Probes a socket as the agent identity: `test -S`, `-r` and `-w` through the executor.
pub struct ExecSocketProbe {
    exec: Arc<dyn AsUser>,
}

impl ExecSocketProbe {
    #[must_use]
    pub fn new(exec: Arc<dyn AsUser>) -> Self {
        Self { exec }
    }
}

impl SocketProbe for ExecSocketProbe {
    fn accessible(&self, socket: &Path) -> bool {
        self.exec
            .run(
                &Invocation::new(
                    "sh",
                    &[
                        "-c",
                        "test -S \"$1\" && test -r \"$1\" && test -w \"$1\"",
                        "sh",
                        &socket.to_string_lossy(),
                    ],
                )
                .with_env(vec![("PATH".to_owned(), "/bin:/usr/bin".to_owned())]),
            )
            .is_ok_and(|o| o.success())
    }
}

impl HostDeps {
    /// The real executor, process table, volume and probe for `settings`.
    #[must_use]
    pub fn standard(settings: &HostSettings) -> Self {
        Self::standard_with(settings, &SystemIdentity::default())
    }

    /// Like [`HostDeps::standard`], resolving the agent account with `identity`.
    #[must_use]
    pub fn standard_with(settings: &HostSettings, identity: &dyn IdentityLookup) -> Self {
        let exec: Arc<dyn AsUser> = match settings.config.agent_user() {
            Some(user) => Arc::new(SudoUser::new(user, &settings.path_env)),
            None => Arc::new(DirectUser),
        };
        let xdg = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
        let agent = settings
            .config
            .agent_user()
            .and_then(|user| identity.lookup(user));
        // Linux: the directory lives in the agent's own runtime directory and is made and probed
        // by the agent (the controller could not see inside it). macOS: the RAM volume is
        // attached by the server's own user, and the agent works inside its mount point.
        let volume: Arc<dyn volume::RuntimeVolume> = if cfg!(target_os = "macos") {
            Arc::new(
                volume::RamVolume::new(Arc::new(DirectUser), &settings.state_dir(), 64)
                    .for_agent_user(settings.config.agent_user().is_some()),
            )
        } else {
            Arc::new(volume::DirVolume::new(
                exec.clone(),
                volume::DirVolume::candidates_for(agent.as_ref(), xdg.as_deref()),
                Arc::new(policy::ProcMountsProbe),
                &settings.state_dir(),
            ))
        };
        Self {
            scan: Arc::new(PsScan::new(exec.clone())),
            sockets: Arc::new(ExecSocketProbe::new(exec.clone())),
            exec,
            volume,
        }
    }
}

/// What the core said about one sandbox, recorded by [`CommandContext::prepare`].
#[derive(Debug, Clone)]
pub struct HostContext {
    pub generation: u64,
    pub thread: String,
    /// Handle of the binding's owner; empty when the command carried no binding.
    pub owner_handle: String,
    pub kind: BindingKind,
    /// Members of the instance; see [`instance_members_of`].
    pub instance_members: Option<u32>,
    pub repos: Vec<RepoSpec>,
}

/// The member count the core put on `command`. The single place that reads it: a core that does
/// not send the count yields `None`, and the policy refuses (fail closed).
#[must_use]
pub fn instance_members_of(command: &SandboxCommand) -> Option<u32> {
    command.instance_members
}

impl HostContext {
    #[must_use]
    pub fn from_command(command: &SandboxCommand) -> Self {
        let (owner_handle, kind) = command.binding.as_ref().map_or_else(
            || (String::new(), BindingKind::Interactive),
            |b| {
                (
                    b.owner.handle.clone(),
                    if b.kind == ThreadKind::LoopRun {
                        BindingKind::Loop
                    } else {
                        BindingKind::Interactive
                    },
                )
            },
        );
        Self {
            generation: command.generation,
            thread: command.thread.clone(),
            owner_handle,
            kind,
            instance_members: instance_members_of(command),
            repos: command.repos.clone(),
        }
    }
}

#[derive(Default)]
struct ContextEntry {
    current: Option<HostContext>,
    /// The highest generation seen; an older command invalidates the context.
    floor: u64,
}

/// The name of the runner's shared volume of Codex logins. It contains a `.`, which sandbox
/// names cannot (`worktree::valid_id`), so it never collides with a sandbox's volume.
pub const CODEX_LOGINS: &str = "codex.logins";

struct Inner {
    settings: HostSettings,
    exec: Arc<dyn AsUser>,
    volume: Arc<dyn RuntimeVolume>,
    sockets: Arc<dyn SocketProbe + Send + Sync>,
    runner: ProcessRunner,
    store: Store,
    worktrees: WorktreeManager,
    epoch: EpochCell,
    identity: Arc<dyn IdentityLookup>,
    contexts: Mutex<HashMap<String, ContextEntry>>,
    /// The shared Codex login volume once mounted ([`CODEX_LOGINS`]). The mutex also serializes
    /// its first mount: a RAM volume's `mount` is not safe to run twice at once.
    codex_logins: Mutex<Option<PathBuf>>,
}

/// The host runner as a provider and a guest link. See the module docs.
#[derive(Clone)]
pub struct HostProvider {
    inner: Arc<Inner>,
}

fn refused(r: &Refusal) -> SandboxError {
    SandboxError::InvalidRequest(format!("{REFUSED_PREFIX}{}: {}", r.code(), r.message()))
}

fn not_found(kind: &'static str, id: &str) -> SandboxError {
    SandboxError::NotFound {
        kind,
        id: id.to_owned(),
    }
}

fn backend(e: impl std::fmt::Display) -> SandboxError {
    SandboxError::Backend(e.to_string())
}

fn epoch_labels(epoch: Option<u64>) -> BTreeMap<String, String> {
    epoch
        .map(|e| (EPOCH_LABEL.to_owned(), e.to_string()))
        .into_iter()
        .collect()
}

fn volume_err(e: VolumeError) -> SandboxError {
    match e {
        VolumeError::Refused(r) => refused(&r),
        VolumeError::Failed(m) => SandboxError::Backend(m),
    }
}

fn worktree_err(e: WorktreeError) -> SandboxError {
    match e {
        WorktreeError::InvalidName(m) => SandboxError::InvalidRequest(m),
        WorktreeError::RepositoryMissing => {
            SandboxError::InvalidRequest("repository missing".into())
        }
        WorktreeError::CredentialsRequired => SandboxError::InvalidRequest(
            "repository needs credentials, which the host runner cannot deliver before start yet"
                .into(),
        ),
        WorktreeError::BranchMissing(b) => {
            SandboxError::InvalidRequest(format!("branch missing: {b}"))
        }
        other => SandboxError::Backend(other.to_string()),
    }
}

fn host_zone() -> Zone {
    ZONE.parse().unwrap_or_else(|_| Zone::local())
}

impl HostProvider {
    /// A provider with the real executor, process table, volume and probe.
    #[must_use]
    pub fn new(mut settings: HostSettings) -> Self {
        let identity = SystemIdentity::default();
        let deps = HostDeps::standard_with(&settings, &identity);
        // The agent's user manager is invisible to the controller: ask as the agent.
        if let Some(i) = settings
            .config
            .agent_user()
            .and_then(|u| identity.lookup(u))
        {
            settings.systemd = cfg!(target_os = "linux")
                && process::systemd_available_as(
                    deps.exec.as_ref(),
                    &settings.path_env,
                    &i.runtime_dir(),
                );
        }
        Self::with_deps(settings, deps)
    }

    #[must_use]
    pub fn with_deps(settings: HostSettings, deps: HostDeps) -> Self {
        let state = settings.state_dir();
        let runner = ProcessRunner::new(deps.exec.clone(), deps.scan, &settings.root)
            .with_grace(settings.stop_grace)
            .with_path(&settings.path_env);
        let worktrees = WorktreeManager::new(&settings.root, deps.exec.clone(), &settings.path_env);
        Self {
            inner: Arc::new(Inner {
                store: Store::new(&state),
                runner,
                worktrees,
                exec: deps.exec,
                volume: deps.volume,
                sockets: deps.sockets,
                epoch: EpochCell::new(),
                identity: Arc::new(SystemIdentity::default()),
                contexts: Mutex::new(HashMap::new()),
                codex_logins: Mutex::new(None),
                settings,
            }),
        }
    }

    /// Fences this instance by the lease epoch `epoch` holds (like the other providers). Call
    /// it right after construction, before the provider is cloned.
    #[must_use]
    pub fn with_epoch(mut self, epoch: EpochCell) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.epoch = epoch;
        }
        self
    }

    /// Resolve the agent account with `identity` instead of the system's. Call it right after
    /// construction, before the provider is cloned.
    #[must_use]
    pub fn with_identity(mut self, identity: Arc<dyn IdentityLookup>) -> Self {
        if let Some(inner) = Arc::get_mut(&mut self.inner) {
            inner.identity = identity;
        }
        self
    }

    /// `server-user` or the agent user's name (the source of prohibition 2's badge text).
    #[must_use]
    pub fn runs_as(&self) -> String {
        policy::runs_as(&self.inner.settings.config)
    }

    /// The OS user the agent runs as, for the audit event of prohibition 7.
    #[must_use]
    pub fn os_user(&self) -> String {
        self.inner.os_user()
    }

    /// Everything the process table shows for sandboxes with a pidfile. Observational.
    ///
    /// # Errors
    /// The process table could not be read.
    pub fn observed(&self) -> Result<Vec<process::Observed>, SandboxError> {
        self.inner.runner.observe().map_err(backend)
    }

    /// The run directory of a sandbox.
    ///
    /// # Errors
    /// An invalid sandbox name.
    pub fn run_dir(&self, sandbox: &str) -> Result<PathBuf, SandboxError> {
        self.inner.worktrees.run_dir(sandbox).map_err(worktree_err)
    }

    /// The memory-backed directory of a sandbox, when it exists.
    #[must_use]
    pub fn runtime_dir(&self, sandbox: &str) -> Option<PathBuf> {
        self.inner.volume.existing(sandbox)
    }

    /// The runner's memory-backed directory of shared Codex logins (ADR-0054, 2026-12-09),
    /// mounted once: concurrent starts wait for the first mount and reuse its path.
    ///
    /// # Errors
    /// The volume could not be provided.
    pub fn codex_logins_dir(&self) -> Result<PathBuf, SandboxError> {
        self.inner.codex_logins_dir()
    }

    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Inner) -> Result<T, SandboxError> + Send + 'static,
    ) -> Result<T, SandboxError> {
        let inner = Arc::clone(&self.inner);
        tokio::task::spawn_blocking(move || f(&inner))
            .await
            .map_err(|e| SandboxError::Backend(format!("host task failed: {e}")))?
    }
}

impl HostProvider {
    /// Record `ctx` as the current command context of `sandbox`. A generation older than one
    /// already seen invalidates the context: every later operation refuses until a command at
    /// or above the highest generation arrives (fail closed).
    pub fn set_context(&self, sandbox: &str, ctx: HostContext) {
        let Ok(mut map) = self.inner.contexts.lock() else {
            return;
        };
        let entry = map.entry(sandbox.to_owned()).or_default();
        if ctx.generation < entry.floor {
            entry.current = None;
        } else {
            entry.floor = ctx.generation;
            entry.current = Some(ctx);
        }
    }
}

impl CommandContext for HostProvider {
    fn prepare(&self, command: &SandboxCommand) {
        self.set_context(&command.sandbox, HostContext::from_command(command));
    }

    fn runner_user(&self, _sandbox: &str) -> Option<String> {
        Some(self.inner.os_user())
    }

    fn release_unused(&self) {
        match self.inner.release_codex_logins() {
            Ok(true) => {}
            Ok(false) => tracing::info!("the volume of the Codex logins is still needed; it stays"),
            Err(error) => tracing::warn!(%error, "could not eject the volume of the Codex logins"),
        }
    }
}

impl Inner {
    fn os_user(&self) -> String {
        self.settings.config.agent_user().map_or_else(
            || {
                std::env::var("USER")
                    .or_else(|_| std::env::var("LOGNAME"))
                    .unwrap_or_else(|_| "unknown".into())
            },
            str::to_owned,
        )
    }

    /// The agent's `HOME`: from its account when an agent user is set, else the configured one.
    fn agent_home(&self) -> PathBuf {
        self.settings
            .config
            .agent_user()
            .and_then(|u| self.identity.lookup(u))
            .map_or_else(|| self.settings.agent_home.clone(), |i| i.home)
    }

    fn require_context(&self, sandbox: &str) -> Result<HostContext, SandboxError> {
        self.contexts
            .lock()
            .map_err(|_| backend("context lock poisoned"))?
            .get(sandbox)
            .and_then(|e| e.current.clone())
            .ok_or_else(|| {
                SandboxError::Conflict(format!(
                    "{REFUSED_PREFIX}no_command_context: no current command for sandbox {sandbox}"
                ))
            })
    }

    fn caps_limits(&self) -> Limits {
        Limits {
            cpus: self.settings.resources.cpus.max(1),
            memory_mib: self.settings.resources.memory_mib.max(1024),
        }
    }

    fn limits(&self, size: Size) -> Limits {
        let caps = self.caps_limits();
        Limits {
            cpus: size.vcpu().min(caps.cpus),
            memory_mib: (u64::from(size.memory_gib()) * 1024).min(caps.memory_mib),
        }
    }

    fn image(&self) -> ImageRef {
        let version = self
            .settings
            .toolchain_dir
            .as_deref()
            .and_then(|d| toolchain::resolve(d).ok())
            .map_or_else(|| "unavailable".to_owned(), |t| t.version);
        ImageRef {
            reference: "host-toolchain".into(),
            id: version,
        }
    }

    /// Evaluate the policy for a command context; the first refusal wins.
    fn check_policy(&self, ctx: &HostContext) -> Result<(), SandboxError> {
        let s = &self.settings;
        // The account is resolved before anything runs as it (B1).
        let ident = s
            .config
            .agent_user()
            .and_then(|user| self.identity.lookup(user));
        let pctx = PolicyContext {
            owner_handle: ctx.owner_handle.clone(),
            binding_owner_handle: None,
            kind: ctx.kind,
            instance_members: ctx.instance_members,
            effective_uid: s.effective_uid,
            agent_uid: ident.as_ref().map(|i| i.uid),
        };
        policy::check_enable_gate(&s.config, &pctx).map_err(|r| refused(&r))?;
        policy::check_agent_identity(&s.config, &pctx, s.login_accounts)
            .map_err(|r| refused(&r))?;
        let run_paths = vec![s.root.clone(), s.root.join("run"), s.root.join("cache")];
        policy::check_paths(&run_paths, &s.protected).map_err(|r| refused(&r))?;
        self.volume.check().map_err(|r| refused(&r))?;
        let docker = policy::docker_in_thread(&s.config, &pctx).map_err(|r| refused(&r))?;
        // The agent's own sockets come from its account, not from the controller's environment.
        let mut sockets = s.sockets.clone();
        if let Some(i) = &ident {
            for p in policy::default_socket_paths(Some(&i.home), Some(&i.runtime_dir())) {
                if !sockets.contains(&p) {
                    sockets.push(p);
                }
            }
        }
        policy::check_container_sockets(&sockets, self.sockets.as_ref(), docker)
            .map_err(|r| refused(&r))?;
        policy::check_loop(&s.config, &pctx).map_err(|r| refused(&r))?;
        policy::check_owner(&s.config, &pctx).map_err(|r| refused(&r))?;
        Ok(())
    }

    fn fence(&self, epoch: Option<u64>) -> Result<(), SandboxError> {
        self.epoch.check(&epoch_labels(epoch))
    }

    fn machine_rec(&self, id: &MachineId) -> Result<MachineRec, SandboxError> {
        self.store
            .get("machines", id.as_str())?
            .ok_or_else(|| not_found("machine", id.as_str()))
    }

    fn workspace_rec(&self, id: &WorkspaceId) -> Result<WorkspaceRec, SandboxError> {
        self.store
            .get("workspaces", id.as_str())?
            .ok_or_else(|| not_found("workspace", id.as_str()))
    }

    /// The user manager's runtime directory: the agent account's `/run/user/<uid>`, else the
    /// controller's own.
    fn runtime_dir(&self) -> PathBuf {
        if let Some(i) = self
            .settings
            .config
            .agent_user()
            .and_then(|u| self.identity.lookup(u))
        {
            return i.runtime_dir();
        }
        std::env::var_os("XDG_RUNTIME_DIR").map_or_else(
            || PathBuf::from(format!("/run/user/{}", self.settings.effective_uid)),
            PathBuf::from,
        )
    }

    fn bus_env(&self) -> Vec<(String, String)> {
        process::bus_env(&self.runtime_dir(), &self.settings.path_env)
    }

    fn scope(&self, sandbox: &str) -> Option<Scope> {
        self.settings.systemd.then(|| Scope {
            unit: process::scope_unit(&self.runner.tag(sandbox)),
            env: self.bus_env(),
        })
    }

    // ---- lifecycle ----

    fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        let ctx = self.require_context(req.sandbox.as_str())?;
        self.check_policy(&ctx)?;
        let zone = host_zone();
        if req.zone.as_ref().is_some_and(|z| *z != zone) {
            return Err(SandboxError::InvalidRequest("unsupported host zone".into()));
        }
        let _lock = self.store.lock()?;
        if let Some(rec) = self.store.get::<ClaimRec>("claims", req.token.as_str())? {
            if rec.request != *req {
                return Err(SandboxError::Conflict(
                    "claim token has different arguments".into(),
                ));
            }
            return Ok(rec.machine);
        }
        let machines: Vec<MachineRec> = self.store.all("machines")?;
        let running = u32::try_from(machines.len()).unwrap_or(u32::MAX);
        if running >= self.settings.max_running {
            return Err(SandboxError::CapacityExhausted {
                running,
                max: self.settings.max_running,
            });
        }
        let machine = Machine {
            id: format!("harness-m-{}", req.token).parse()?,
            sandbox: req.sandbox.clone(),
            zone,
            launch: req.launch.clone(),
            limits: self.limits(req.launch.size),
            image: self.image(),
            address: None,
        };
        self.worktrees
            .prepare_run_dir(req.sandbox.as_str())
            .map_err(worktree_err)?;
        let epoch = self.epoch.get();
        self.store.put(
            "claims",
            req.token.as_str(),
            &ClaimRec {
                request: req.clone(),
                machine: machine.clone(),
                epoch,
            },
        )?;
        self.store.put(
            "machines",
            machine.id.as_str(),
            &MachineRec {
                machine: machine.clone(),
                attached: None,
                token: req.token.to_string(),
                epoch,
                port: None,
            },
        )?;
        Ok(machine)
    }

    fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        let ctx = self.require_context(req.sandbox.as_str())?;
        self.check_policy(&ctx)?;
        let id: WorkspaceId = format!("harness-ws-{}", req.token).parse()?;
        let _lock = self.store.lock()?;
        if let Some(rec) = self.store.get::<WorkspaceRec>("workspaces", id.as_str())? {
            if rec.request != *req {
                return Err(SandboxError::Conflict(
                    "workspace token has different arguments".into(),
                ));
            }
            return Ok(rec.workspace);
        }
        if req.zone != host_zone() || req.size_gb == 0 {
            return Err(SandboxError::InvalidRequest(
                "workspace requires the host zone and a positive size".into(),
            ));
        }
        if req.from.is_some() {
            return Err(SandboxError::Unsupported("snapshots"));
        }
        let run = self
            .worktrees
            .prepare_run_dir(req.sandbox.as_str())
            .map_err(worktree_err)?;
        self.exec
            .mkdir_p(&run.join("workspace"), "700")
            .map_err(backend)?;
        let workspace = Workspace {
            id: id.clone(),
            sandbox: req.sandbox.clone(),
            zone: req.zone.clone(),
            size_gb: req.size_gb,
            launch: req.launch.clone(),
            from: None,
        };
        self.store.put(
            "workspaces",
            id.as_str(),
            &WorkspaceRec {
                request: req.clone(),
                workspace: workspace.clone(),
                attached_to: None,
                epoch: self.epoch.get(),
            },
        )?;
        Ok(workspace)
    }

    fn address() -> IpAddr {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    }

    fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        let ctx = self.require_context(m.sandbox.as_str())?;
        let (mrec, wrec) = {
            let _lock = self.store.lock()?;
            let mut mrec = self.machine_rec(&m.id)?;
            let mut wrec = self.workspace_rec(ws)?;
            self.fence(mrec.epoch)?;
            self.fence(wrec.epoch)?;
            if mrec.attached.as_ref().is_some_and(|a| a != ws) {
                return Err(SandboxError::Conflict(
                    "machine is attached to another workspace".into(),
                ));
            }
            if wrec.attached_to.as_ref().is_some_and(|a| *a != m.id) {
                return Err(SandboxError::Conflict(
                    "workspace is attached to another machine".into(),
                ));
            }
            let sandbox = wrec.workspace.sandbox.to_string();
            if mrec.attached.is_some() && self.runner.observe_one(&sandbox).map_err(backend)?.alive
            {
                // The same pair, still running: idempotent.
                let mut machine = mrec.machine.clone();
                machine.address = Some(Self::address());
                return Ok(machine);
            }
            // The attachment is recorded first, so a racing attach sees it.
            mrec.attached = Some(ws.clone());
            wrec.attached_to = Some(m.id.clone());
            self.store.put("machines", m.id.as_str(), &mrec)?;
            self.store.put("workspaces", ws.as_str(), &wrec)?;
            (mrec, wrec)
        };
        let sandbox = wrec.workspace.sandbox.to_string();
        match self.start(&sandbox, &ctx, mrec.machine.limits) {
            Ok(port) => {
                let _lock = self.store.lock()?;
                let mut mrec = mrec;
                mrec.port = Some(port);
                self.store.put("machines", m.id.as_str(), &mrec)?;
                let mut machine = mrec.machine;
                machine.address = Some(Self::address());
                Ok(machine)
            }
            Err(e) => {
                let _ = self.stop(&sandbox);
                if let Ok(_lock) = self.store.lock() {
                    let mut mrec = mrec;
                    mrec.attached = None;
                    let mut wrec = wrec;
                    wrec.attached_to = None;
                    let _ = self.store.put("machines", m.id.as_str(), &mrec);
                    let _ = self.store.put("workspaces", ws.as_str(), &wrec);
                }
                Err(e)
            }
        }
    }

    /// See [`HostProvider::codex_logins_dir`]. It stays mounted while the runner runs: other
    /// threads may hold a login in it, and the last holder removes each login file.
    /// [`Self::release_codex_logins`] ejects it.
    fn codex_logins_dir(&self) -> Result<PathBuf, SandboxError> {
        let mut cached = self
            .codex_logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        // A volume from before 2026-12-20 takes no login of a new thread: it is replaced, or
        // while a thread still runs on it, the start is refused.
        let seen = self.volume.look(CODEX_LOGINS).map_err(volume_err)?;
        if seen.as_ref().is_some_and(|seen| seen.exposed) && !self.release_logins(&mut cached)? {
            return Err(SandboxError::Conflict(format!(
                "{REFUSED_PREFIX}codex_logins_not_private: The memory disk for Codex logins was \
                 made by an older version of Wrapt, and other accounts on this computer can read \
                 it. Stop the running threads, then retry this one."
            )));
        }
        // The cached path only while the volume still vouches for it as its own.
        if let Some(path) = cached.as_ref()
            && seen.is_some_and(|seen| seen.path == *path)
        {
            return Ok(path.clone());
        }
        let path = self.volume.mount(CODEX_LOGINS).map_err(volume_err)?;
        *cached = Some(path.clone());
        Ok(path)
    }

    /// Ejects the shared volume of Codex logins when nobody uses it; returns whether it is gone.
    /// The runner does this when it starts to serve and when it ends (2026-12-20): nothing else
    /// would, and the volume outlived its server until the computer restarted.
    fn release_codex_logins(&self) -> Result<bool, SandboxError> {
        let mut cached = self
            .codex_logins
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        self.release_logins(&mut cached)
    }

    /// The volume goes only when no process of a thread is left (an idle one may have nothing
    /// open there), no login file is left on it and the system says that no program uses it. A
    /// login file that a crash left can be newer than the one the core holds, so it waits for
    /// the next Codex thread (ADR-0054). On a volume that other accounts can read it does not.
    fn release_logins(&self, cached: &mut Option<PathBuf>) -> Result<bool, SandboxError> {
        let threads = self.runner.observe().map_err(backend)?;
        if threads.iter().any(|t| t.alive || !t.pids.is_empty()) {
            return Ok(false);
        }
        if let Some(seen) = self.volume.look(CODEX_LOGINS).map_err(volume_err)?
            && !seen.exposed
            && self.holds_login(&seen.path)
        {
            return Ok(false);
        }
        let gone = self.volume.release(CODEX_LOGINS).map_err(volume_err)?;
        if gone {
            *cached = None;
        }
        Ok(gone)
    }

    /// Whether a login directory in `dir` has its `auth.json`; also when that cannot be told.
    /// The hidden folders that macOS makes on a volume are skipped: some cannot be listed.
    fn holds_login(&self, dir: &Path) -> bool {
        let dir = dir.to_string_lossy();
        let found = self.exec.run(&Invocation::new(
            "find",
            &[
                &dir,
                "-name",
                ".*",
                "-prune",
                "-o",
                "-name",
                "auth.json",
                "-print",
            ],
        ));
        !found.is_ok_and(|o| o.success() && o.stdout.trim().is_empty())
    }

    /// Prepare everything and start threadd; returns the MCP port.
    fn start(&self, sandbox: &str, ctx: &HostContext, limits: Limits) -> Result<u16, SandboxError> {
        // The re-check at attach: the binding's owner and kind come with the command.
        self.check_policy(ctx)?;
        let s = &self.settings;
        let run = self
            .worktrees
            .prepare_run_dir(sandbox)
            .map_err(worktree_err)?;
        let mem = self.volume.mount(sandbox).map_err(volume_err)?;
        let codex_logins = self.codex_logins_dir()?;
        let paths = ThreaddPaths::new(&run, &mem);
        paths
            .check_socket_lengths()
            .map_err(SandboxError::InvalidRequest)?;
        let (driver_command, tc) = match &s.driver_command {
            Some(c) => (c.clone(), None),
            None => {
                let dir = s.toolchain_dir.as_deref().ok_or_else(|| {
                    SandboxError::InvalidRequest("the host runner has no toolchain_dir".into())
                })?;
                let tc = toolchain::resolve(dir).map_err(|p| {
                    SandboxError::InvalidRequest(format!(
                        "toolchain: {}",
                        p.iter()
                            .map(toolchain::ToolchainProblem::message)
                            .collect::<Vec<_>>()
                            .join("; ")
                    ))
                })?;
                (tc.driver_command(), Some(tc))
            }
        };
        let path_env = tc.as_ref().map_or_else(
            || s.path_env.clone(),
            |t| format!("{}:{}", t.bin_dir().display(), s.path_env),
        );
        let tag = self.runner.tag(sandbox);
        let env = policy::build_env(
            [
                ("PATH".to_owned(), path_env.clone()),
                ("LANG".to_owned(), "C.UTF-8".to_owned()),
            ],
            &self.agent_home(),
            tag.value(),
        );
        // The agent CLIs are the person's own installations, found on the agent's PATH.
        let asked = std::time::Instant::now();
        let claude = toolchain::claude_for_threads(self.exec.as_ref(), &path_env, &env, &|| {
            asked.elapsed() < toolchain::CLAUDE_ANSWER_LIMIT
        });
        let codex_binary = toolchain::find_in_path("codex", &path_env);
        let opencode_binary = toolchain::find_in_path("opencode", &path_env);
        self.write_runtime_config(
            &paths,
            &path_env,
            [
                ("WRAPT_CLAUDE_BINARY", claude.binary.as_deref()),
                ("WRAPT_CODEX_BINARY", codex_binary.as_deref()),
                ("WRAPT_OPENCODE_BINARY", opencode_binary.as_deref()),
            ],
        )?;
        self.link_codex_auth(&paths)?;
        self.make_worktrees(sandbox, ctx, &mem)?;
        let mcp_port = process::free_port().map_err(backend)?;
        let plan = ThreaddPlan {
            tag,
            threadd_binary: s.threadd_binary.clone(),
            paths: paths.clone(),
            mcp_port,
            driver_command,
            claude_binary: claude.binary,
            claude_unusable: claude.unusable,
            codex_binary,
            claude_skills_dir: tc.as_ref().map(toolchain::Toolchain::claude_skills_dir),
            claude_plugins_dir: tc.as_ref().map(toolchain::Toolchain::plugins_dir),
            codex_skills_dir: tc.as_ref().map(toolchain::Toolchain::codex_skills_dir),
            env,
            // The claimed machine's effective limits (its size clipped to this host).
            limits: s.systemd.then_some((limits.cpus, limits.memory_mib)),
            codex_auth_shared_dir: Some(codex_logins),
            systemd: s.systemd,
            bus_env: self.bus_env(),
        };
        let log = s.state_dir().join("logs").join(format!("{sandbox}.log"));
        if let Some(parent) = log.parent() {
            std::fs::create_dir_all(parent).map_err(backend)?;
        }
        let inv = process::launch_invocation(&plan);
        self.runner
            .start(sandbox, &inv, Some(&log))
            .map_err(backend)?;
        self.wait_ready(sandbox, &paths)?;
        Ok(mcp_port)
    }

    fn write_runtime_config(
        &self,
        paths: &ThreaddPaths,
        agent_path: &str,
        agent_clis: [(&str, Option<&Path>); 3],
    ) -> Result<(), SandboxError> {
        let s = &self.settings;
        let core = s.core_url.trim_end_matches('/');
        let mut tunnel = serde_json::Map::new();
        if let Some(a) = &s.tunnel_addr {
            tunnel.insert("tunnel_addr".into(), a.clone().into());
        }
        if let Some(n) = &s.tunnel_server_name {
            tunnel.insert("tunnel_server_name".into(), n.clone().into());
        }
        // The headless adapters run the CLI these variables name (the image's paths otherwise).
        let mut agent_env = format!(
            "WRAPT_URL={core}\nWRAPT_MCP_URL={core}/mcp\nWRAPT_AGENT_CREDENTIALS_FILE={}\n",
            paths.credentials_file.display()
        );
        for (name, path) in agent_clis {
            if let Some(p) = path {
                agent_env.push_str(&format!("{name}={}\n", p.display()));
            }
        }
        let files: [(&Path, String); 3] = [
            (
                &paths.tunnel_config,
                serde_json::Value::Object(tunnel).to_string(),
            ),
            (&paths.agent_env_file, agent_env),
            (
                &paths.environment_base_file,
                format!("PATH=\"{agent_path}\"\n"),
            ),
        ];
        for (path, text) in files {
            if let Some(parent) = path.parent() {
                self.exec.mkdir_p(parent, "700").map_err(backend)?;
            }
            self.exec
                .put_file(path, text.as_bytes(), "600")
                .map_err(backend)?;
        }
        Ok(())
    }

    /// Codex reads `$CODEX_HOME/auth.json` and the driver sets `CODEX_HOME` to `<run>/home/.codex`:
    /// the file is only a link into the memory volume (what `wrapt-data-init` does in the
    /// container image), so the subscription credential is never written to disk. `ln -sfn`
    /// also replaces a regular file left there.
    fn link_codex_auth(&self, paths: &ThreaddPaths) -> Result<(), SandboxError> {
        let dir = paths.data_root.join("home/.codex");
        self.exec.mkdir_p(&dir, "700").map_err(backend)?;
        self.exec
            .symlink(&paths.codex_auth_path, &dir.join("auth.json"))
            .map_err(backend)
    }

    /// The token file of a repo token lives only on the run's memory volume, written 0600 for the
    /// fetches and removed after them whatever they did. A plain `http://` remote never gets it
    /// (git would send it in the clear).
    fn make_worktrees(
        &self,
        sandbox: &str,
        ctx: &HostContext,
        mem: &Path,
    ) -> Result<(), SandboxError> {
        use secrecy::ExposeSecret;
        let Some(token) = self.settings.repo_token.as_ref() else {
            return self.make_worktrees_with(sandbox, ctx, None);
        };
        let file = mem.join("repo-token");
        self.exec
            .put_file(&file, token.expose_secret().as_bytes(), "600")
            .map_err(backend)?;
        let creds = worktree::Credentials {
            token_file: file.clone(),
        };
        let result = self.make_worktrees_with(sandbox, ctx, Some(&creds));
        // Best effort: the memory volume is released at detach anyway.
        let _ = self.exec.remove_all(&file);
        result
    }

    fn make_worktrees_with(
        &self,
        sandbox: &str,
        ctx: &HostContext,
        creds: Option<&worktree::Credentials>,
    ) -> Result<(), SandboxError> {
        let mut made: Vec<WorktreeRec> = self.store.get("worktrees", sandbox)?.unwrap_or_default();
        // First pass: the caches and what each repository has upstream, so a start branch that
        // no repository has fails before any worktree is made.
        struct Plan<'a> {
            spec: &'a RepoSpec,
            project: &'a str,
            name: &'a str,
            rec: WorktreeRec,
            base: Option<String>,
            from_base: bool,
        }
        let mut plans: Vec<Plan<'_>> = Vec::new();
        // The start branch a new work branch asked for, and whether a repository has it
        // upstream. It fails the attach only when no repository of the binding has it: the
        // others (an earlier attach's worktree, a work branch that exists upstream) are looked
        // at only then, on their caches.
        let mut wanted: Option<&str> = None;
        let mut start_found = false;
        let mut others: Vec<(&str, &str, &str)> = Vec::new();
        for spec in &ctx.repos {
            let (project, name) = spec.repo.split_once('/').ok_or_else(|| {
                SandboxError::InvalidRequest(format!(
                    "repository {:?} is not owner/name",
                    spec.repo
                ))
            })?;
            let rec = WorktreeRec {
                project: project.to_owned(),
                repo: name.to_owned(),
            };
            let dir = self
                .worktrees
                .workspace_dir(sandbox, name)
                .map_err(worktree_err)?;
            if self.exec.exists(&dir.join(".git")) {
                if let Some(start) = spec.start_from.as_deref() {
                    others.push((project, name, start));
                }
                continue;
            }
            let url = self
                .settings
                .repo_url_template
                .replace("{repo}", &spec.repo);
            let creds = creds.filter(|_| !url.starts_with("http://"));
            self.worktrees
                .ensure_cache(sandbox, project, name, &url, creds)
                .map_err(worktree_err)?;
            // threadd's rule (steps.rs): the branch where it exists upstream, so pushed work is
            // kept; otherwise the start branch where the repository has it (TC3, E6), else the
            // base, with later pushes going to the branch's name. A branch the core named that
            // was never pushed or was deleted starts fresh, whatever `created_branch` says (OV4e
            // D7: a continued thread names its old work branch).
            let exists = self
                .worktrees
                .upstream_exists(sandbox, project, name, &spec.branch)
                .map_err(worktree_err)?;
            let mut base = None;
            if let Some(start) = spec.start_from.as_deref() {
                if exists {
                    others.push((project, name, start));
                } else {
                    wanted.get_or_insert(start);
                    if self
                        .worktrees
                        .upstream_exists(sandbox, project, name, start)
                        .map_err(worktree_err)?
                    {
                        start_found = true;
                        base = Some(start.to_owned());
                    }
                }
            }
            plans.push(Plan {
                spec,
                project,
                name,
                rec,
                base: base.or_else(|| exists.then(|| spec.branch.clone())),
                from_base: !exists,
            });
        }
        if let Some(name) = wanted
            && !start_found
        {
            for &(project, repo, start) in &others {
                if self
                    .worktrees
                    .upstream_exists(sandbox, project, repo, start)
                    .map_err(worktree_err)?
                {
                    start_found = true;
                    break;
                }
            }
            if !start_found {
                return Err(SandboxError::InvalidRequest(format!(
                    "{REFUSED_PREFIX}{START_BRANCH_MISSING}: No repository has the branch {name}"
                )));
            }
        }
        for plan in plans {
            let Plan {
                spec,
                project,
                name,
                rec,
                base,
                from_base,
            } = plan;
            let base = base.as_deref().unwrap_or(&spec.base_branch);
            if !made.contains(&rec) {
                made.push(rec.clone());
                self.store.put("worktrees", sandbox, &made)?;
            }
            let dir = self
                .worktrees
                .create_worktree(sandbox, project, name, base)
                .map_err(worktree_err)?;
            if from_base {
                self.set_push_target(sandbox, &dir, &spec.branch)?;
            }
        }
        Ok(())
    }

    /// A branch the core named but that does not exist upstream: the private branch starts at
    /// the base and pushes to the new name.
    fn set_push_target(&self, sandbox: &str, dir: &Path, branch: &str) -> Result<(), SandboxError> {
        let private = WorktreeManager::private_branch(sandbox);
        let env = self
            .worktrees
            .git_env(sandbox, None)
            .map_err(worktree_err)?;
        let out = self
            .exec
            .run(
                &Invocation::new(
                    "git",
                    &[
                        "-C",
                        &dir.to_string_lossy(),
                        "config",
                        "--worktree",
                        &format!("branch.{private}.merge"),
                        &format!("refs/heads/{branch}"),
                    ],
                )
                .with_env(env),
            )
            .map_err(backend)?;
        if out.success() {
            Ok(())
        } else {
            Err(SandboxError::Backend(format!(
                "git config failed: {}",
                out.stderr.trim()
            )))
        }
    }

    fn wait_ready(&self, sandbox: &str, paths: &ThreaddPaths) -> Result<(), SandboxError> {
        let deadline = Instant::now() + self.settings.ready_timeout;
        let socket = paths.run_dir.join("threadd.sock");
        loop {
            let alive = self.runner.observe_one(sandbox).map_err(backend)?.alive;
            if !alive {
                return Err(SandboxError::Boot {
                    failed_units: vec!["wrapt-threadd exited at start".into()],
                });
            }
            if !self.settings.wait_for_socket || self.exec.exists(&socket) {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(SandboxError::Timeout(
                    "waiting for wrapt-threadd to open its sockets".into(),
                ));
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn stop(&self, sandbox: &str) -> Result<(), SandboxError> {
        let tmux = self
            .volume
            .existing(sandbox)
            .map_or_else(PathBuf::new, |m| m.join("tmux.sock"));
        self.runner
            .stop(sandbox, &tmux, self.scope(sandbox).as_ref())
            .map_err(backend)?;
        self.volume.unmount(sandbox).map_err(volume_err)
    }

    fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let _lock = self.store.lock()?;
        let Some(mut mrec) = self.store.get::<MachineRec>("machines", m.id.as_str())? else {
            return Ok(());
        };
        self.fence(mrec.epoch)?;
        match &mrec.attached {
            None => return Ok(()),
            Some(a) if a != ws => {
                return Err(SandboxError::Conflict(
                    "machine is attached to another workspace".into(),
                ));
            }
            Some(_) => {}
        }
        let wrec = self.store.get::<WorkspaceRec>("workspaces", ws.as_str())?;
        if let Some(w) = &wrec {
            self.stop(w.workspace.sandbox.as_str())?;
        }
        mrec.attached = None;
        mrec.port = None;
        self.store.put("machines", m.id.as_str(), &mrec)?;
        if let Some(mut w) = wrec {
            w.attached_to = None;
            self.store.put("workspaces", ws.as_str(), &w)?;
        }
        Ok(())
    }

    fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        let _lock = self.store.lock()?;
        let Some(mrec) = self.store.get::<MachineRec>("machines", m.id.as_str())? else {
            return Ok(());
        };
        self.fence(mrec.epoch)?;
        if let Some(ws) = &mrec.attached
            && let Some(mut w) = self.store.get::<WorkspaceRec>("workspaces", ws.as_str())?
        {
            self.stop(w.workspace.sandbox.as_str())?;
            w.attached_to = None;
            self.store.put("workspaces", ws.as_str(), &w)?;
        }
        self.store.remove("machines", m.id.as_str())?;
        self.store.remove("claims", &mrec.token)?;
        // A claim made the run directory; with no workspace and no other machine for the
        // sandbox nothing owns it any more.
        let sandbox = m.sandbox.as_str();
        let owned = self
            .store
            .all::<WorkspaceRec>("workspaces")?
            .iter()
            .any(|w| w.workspace.sandbox.as_str() == sandbox)
            || self
                .store
                .all::<MachineRec>("machines")?
                .iter()
                .any(|o| o.machine.sandbox.as_str() == sandbox);
        if !owned {
            self.worktrees
                .delete_run_dir(sandbox)
                .map_err(worktree_err)?;
        }
        Ok(())
    }

    fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let _lock = self.store.lock()?;
        let Some(wrec) = self.store.get::<WorkspaceRec>("workspaces", ws.as_str())? else {
            return Ok(());
        };
        self.fence(wrec.epoch)?;
        if wrec.attached_to.is_some() {
            return Err(SandboxError::Conflict("workspace is attached".into()));
        }
        let sandbox = wrec.workspace.sandbox.to_string();
        let others = self
            .store
            .all::<WorkspaceRec>("workspaces")?
            .into_iter()
            .filter(|w| w.workspace.id != *ws && w.workspace.sandbox == wrec.workspace.sandbox)
            .count();
        if others == 0 {
            let made: Vec<WorktreeRec> = self.store.get("worktrees", &sandbox)?.unwrap_or_default();
            for w in &made {
                self.worktrees
                    .delete_workspace(&sandbox, &w.project, &w.repo)
                    .map_err(worktree_err)?;
            }
            self.worktrees
                .delete_run_dir(&sandbox)
                .map_err(worktree_err)?;
            self.store.remove("worktrees", &sandbox)?;
        }
        self.store.remove("workspaces", ws.as_str())
    }

    fn inventory(&self) -> Result<Inventory, SandboxError> {
        let mut inv = Inventory::default();
        let workspaces: Vec<WorkspaceRec> = self.store.all("workspaces")?;
        for m in self.store.all::<MachineRec>("machines")? {
            let running = match &m.attached {
                Some(ws) => workspaces
                    .iter()
                    .find(|w| w.workspace.id == *ws)
                    .is_some_and(|w| {
                        self.runner
                            .observe_one(w.workspace.sandbox.as_str())
                            .is_ok_and(|o| o.alive)
                    }),
                None => false,
            };
            inv.machines.push(MachineEntry {
                id: m.machine.id.clone(),
                sandbox: m.machine.sandbox.clone(),
                zone: m.machine.zone.clone(),
                launch: m.machine.launch.clone(),
                limits: m.machine.limits,
                image: m.machine.image.clone(),
                address: m.attached.is_some().then(Self::address),
                attached_workspace: m.attached.clone(),
                running,
            });
        }
        for w in workspaces {
            inv.workspaces.push(WorkspaceEntry {
                id: w.workspace.id,
                sandbox: w.workspace.sandbox,
                zone: w.workspace.zone,
                size_gb: w.workspace.size_gb,
                launch: w.workspace.launch,
                from: None,
                attached_to: w.attached_to,
            });
        }
        Ok(inv)
    }

    /// The sandbox and memory directory of an attached machine.
    fn attached(&self, m: &Machine) -> Result<(String, PathBuf), SandboxError> {
        let mrec = self.machine_rec(&m.id)?;
        self.fence(mrec.epoch)?;
        let ws = mrec
            .attached
            .ok_or_else(|| SandboxError::Conflict("machine is not attached".into()))?;
        let wrec = self.workspace_rec(&ws)?;
        let sandbox = wrec.workspace.sandbox.to_string();
        let mem = self
            .volume
            .existing(&sandbox)
            .ok_or_else(|| SandboxError::Conflict("the runtime directory is not mounted".into()))?;
        Ok((sandbox, mem))
    }

    fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        self.require_context(m.sandbox.as_str())?;
        let (_, mem) = self.attached(m)?;
        let (path, _owner, mode, contents) = f.into_parts();
        let target = volume::map_runtime_path(&mem, path.as_str()).ok_or_else(|| {
            SandboxError::InvalidRequest("runtime path outside /run/wrapt".into())
        })?;
        if let Some(parent) = target.parent() {
            self.exec.mkdir_p(parent, "700").map_err(backend)?;
        }
        use secrecy::ExposeSecret;
        self.exec
            .put_file(&target, contents.expose_secret(), &format!("{mode:o}"))
            .map_err(backend)
    }

    fn remove_runtime_files(&self, m: &Machine, paths: &[RuntimePath]) -> Result<(), SandboxError> {
        let mrec = self.machine_rec(&m.id)?;
        self.fence(mrec.epoch)?;
        let Some(ws) = mrec.attached else {
            return Ok(());
        };
        let wrec = self.workspace_rec(&ws)?;
        let Some(mem) = self.volume.existing(wrec.workspace.sandbox.as_str()) else {
            return Ok(());
        };
        for p in paths {
            if let Some(target) = volume::map_runtime_path(&mem, p.as_str()) {
                self.exec.remove_all(&target).map_err(backend)?;
            }
        }
        Ok(())
    }

    fn open(&self, m: &Machine) -> Result<std::process::Child, SandboxError> {
        let (sandbox, mem) = self.attached(m)?;
        let run = self.worktrees.run_dir(&sandbox).map_err(worktree_err)?;
        let run_dir = ThreaddPaths::new(&run, &mem).run_dir;
        let inv = Invocation {
            program: self.settings.threadd_binary.to_string_lossy().into_owned(),
            args: vec![
                "relay".into(),
                "--run-dir".into(),
                run_dir.to_string_lossy().into_owned(),
            ],
            env: policy::build_env(
                [("PATH".to_owned(), self.settings.path_env.clone())],
                &self.agent_home(),
                self.runner.tag(&sandbox).value(),
            ),
            stdin: None,
        };
        self.exec.spawn_piped(&inv).map_err(backend)
    }
}

#[async_trait::async_trait]
impl SandboxProvider for HostProvider {
    fn capabilities(&self) -> Capabilities {
        let s = &self.inner.settings;
        Capabilities {
            provider: "host".into(),
            zones: vec![host_zone()],
            sizes: Size::ALL.into(),
            max_limits: self.inner.caps_limits(),
            max_running: Some(s.max_running),
            memory_suspend: false,
            workspace_quota: false,
            snapshots: false,
            runtime_files: true,
            isolation: Isolation::Process,
            persistence: Persistence::Directory,
            snapshot_kind: SnapshotKind::Copy,
            docker_in_thread: if s.config.allow_host_daemon {
                DockerInThread::HostDaemon
            } else {
                DockerInThread::None
            },
            // ADR-0117 principle 4: a console only with a tunnel and the tmux it attaches to.
            console: if s.console_tunnel && toolchain::find_in_path("tmux", &s.path_env).is_some() {
                ConsoleKind::Tunnel
            } else {
                ConsoleKind::None
            },
            egress: EgressKind::Open,
            reachability: Reachability::Lan,
            guest_transport: GuestTransport::Exec,
            secrets: SecretsKind::Memory,
            image: ImageKind::HostToolchain,
            max_session_hours: None,
        }
    }

    async fn claim(&self, req: &ClaimRequest) -> Result<Machine, SandboxError> {
        let req = req.clone();
        self.blocking(move |i| i.claim(&req)).await
    }

    async fn create_workspace(&self, req: &WorkspaceRequest) -> Result<Workspace, SandboxError> {
        let req = req.clone();
        self.blocking(move |i| i.create_workspace(&req)).await
    }

    async fn attach(&self, m: &Machine, ws: &WorkspaceId) -> Result<Machine, SandboxError> {
        let (m, ws) = (m.clone(), ws.clone());
        self.blocking(move |i| i.attach(&m, &ws)).await
    }

    async fn detach(&self, m: &Machine, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let (m, ws) = (m.clone(), ws.clone());
        self.blocking(move |i| i.detach(&m, &ws)).await
    }

    async fn terminate(&self, m: &Machine) -> Result<(), SandboxError> {
        let m = m.clone();
        self.blocking(move |i| i.terminate(&m)).await
    }

    async fn snapshot(
        &self,
        _ws: &WorkspaceId,
        _token: &ClientToken,
    ) -> Result<SnapshotId, SandboxError> {
        Err(SandboxError::Unsupported("snapshots"))
    }

    async fn delete_workspace(&self, ws: &WorkspaceId) -> Result<(), SandboxError> {
        let ws = ws.clone();
        self.blocking(move |i| i.delete_workspace(&ws)).await
    }

    async fn delete_snapshot(&self, _s: &SnapshotId) -> Result<(), SandboxError> {
        // There are no snapshots; an absent one succeeds.
        Ok(())
    }

    async fn inventory(&self) -> Result<Inventory, SandboxError> {
        self.blocking(Inner::inventory).await
    }

    async fn put_runtime_file(&self, m: &Machine, f: RuntimeFile) -> Result<(), SandboxError> {
        let m = m.clone();
        self.blocking(move |i| i.put_runtime_file(&m, f)).await
    }

    async fn remove_runtime_files(
        &self,
        m: &Machine,
        paths: &[RuntimePath],
    ) -> Result<(), SandboxError> {
        let (m, paths) = (m.clone(), paths.to_vec());
        self.blocking(move |i| i.remove_runtime_files(&m, &paths))
            .await
    }
}

#[async_trait::async_trait]
impl GuestLink for HostProvider {
    async fn open(&self, machine: &Machine) -> Result<GuestSession, SandboxError> {
        use tokio::io::AsyncReadExt;
        let m = machine.clone();
        let mut child = self.blocking(move |i| i.open(&m)).await?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| backend("relay has no stdin"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| backend("relay has no stdout"))?;
        let stdin = tokio::process::ChildStdin::from_std(stdin).map_err(backend)?;
        let stdout = tokio::process::ChildStdout::from_std(stdout).map_err(backend)?;
        // Reap the relay when it exits (its stdin closes when the session drops).
        tokio::task::spawn_blocking(move || {
            let _ = child.wait();
        });
        let reader = futures_util::stream::unfold(stdout, |mut out| async move {
            let mut buf = vec![0_u8; 8192];
            match out.read(&mut buf).await {
                Ok(0) => None,
                Ok(n) => {
                    buf.truncate(n);
                    Some((Ok::<_, std::io::Error>(buf), out))
                }
                Err(e) => Some((Err(e), out)),
            }
        });
        Ok(GuestSession::from_streams(reader, stdin))
    }
}
