//! The seven prohibitions of ADR-0117 section 4 as pure functions (OS4d), plus the plan
//! review's amendments (B1 memory-backed runtime directory, B2 container-socket access,
//! B3 server-user acknowledgement).
//!
//! Every function returns a [`Refusal`] with a stable code and a plain sentence. Inputs are
//! plain structs and injectable probes, so the same code serves the claim, the attach
//! re-check and the doctor, and tests never touch a real machine state.

use std::collections::HashSet;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use super::config::HostConfig;

/// A refusal to run on the host: a stable `code` and a plain sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// 1: `[runners.host] enabled` is not set in the server file.
    NotEnabled,
    /// 1: the member count is unknown (an older core), so the instance may be shared.
    MembersUnknown,
    /// 1: more than one member and the thread owner is not in `allowed_users`.
    SharedServer { owner: String },
    /// 1: the control plane runs as uid 0.
    ControlPlaneIsRoot,
    /// 2: the agent user is root.
    AgentUserIsRoot,
    /// 2: the agent user does not resolve to an account, so its uid is unknown.
    AgentUserUnresolved { user: String },
    /// 2/B3: no `agent_user` and `acknowledge_server_user` is not set.
    ServerUserUnacknowledged,
    /// 2: several login accounts exist on this Linux host and no `agent_user` is set.
    MultiAccountWithoutAgentUser { accounts: u32 },
    /// 3: a run path is, contains or lies under a path of the server's own secrets.
    PathUnderServerSecrets { path: PathBuf, protected: PathBuf },
    /// 4: the agent identity can reach a container daemon socket.
    ContainerSocketAccessible { socket: PathBuf },
    /// 4: `allow_host_daemon` together with more than one (or unknown) member.
    HostDaemonWithMembers,
    /// 5: a Loop run without `allow_loops`.
    LoopsNotAllowed,
    /// 6: the binding's owner is not the sole member and not in `allowed_users`.
    ForeignOwner { owner: String },
    /// 7: the runner has no OS user to report, so no audit row could be written.
    AuditUserMissing,
    /// B1: no verified memory-backed runtime directory exists.
    NoMemoryBackedRuntimeDir,
    /// B1: the directory is on a disk-backed file system.
    RuntimeDirNotMemory { path: PathBuf, fs_type: String },
}

impl Refusal {
    /// The stable machine-readable code.
    #[must_use]
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotEnabled => "host_not_enabled",
            Self::MembersUnknown => "instance_members_unknown",
            Self::SharedServer { .. } => "shared_server",
            Self::ControlPlaneIsRoot => "control_plane_is_root",
            Self::AgentUserIsRoot => "agent_user_is_root",
            Self::AgentUserUnresolved { .. } => "agent_user_unresolved",
            Self::ServerUserUnacknowledged => "server_user_unacknowledged",
            Self::MultiAccountWithoutAgentUser { .. } => "multi_account_without_agent_user",
            Self::PathUnderServerSecrets { .. } => "path_under_server_secrets",
            Self::ContainerSocketAccessible { .. } => "container_socket_accessible",
            Self::HostDaemonWithMembers => "host_daemon_with_members",
            Self::LoopsNotAllowed => "loops_not_allowed",
            Self::ForeignOwner { .. } => "foreign_owner",
            Self::AuditUserMissing => "audit_user_missing",
            Self::NoMemoryBackedRuntimeDir => "no_memory_backed_runtime_dir",
            Self::RuntimeDirNotMemory { .. } => "runtime_dir_not_memory",
        }
    }

    /// Which of the seven prohibitions this belongs to (0 for the amendments' extra checks).
    #[must_use]
    pub fn prohibition(&self) -> u8 {
        match self {
            Self::NotEnabled
            | Self::MembersUnknown
            | Self::SharedServer { .. }
            | Self::ControlPlaneIsRoot => 1,
            Self::AgentUserIsRoot
            | Self::AgentUserUnresolved { .. }
            | Self::ServerUserUnacknowledged
            | Self::MultiAccountWithoutAgentUser { .. } => 2,
            Self::PathUnderServerSecrets { .. }
            | Self::NoMemoryBackedRuntimeDir
            | Self::RuntimeDirNotMemory { .. } => 3,
            Self::ContainerSocketAccessible { .. } | Self::HostDaemonWithMembers => 4,
            Self::LoopsNotAllowed => 5,
            Self::ForeignOwner { .. } => 6,
            Self::AuditUserMissing => 7,
        }
    }

    /// A plain sentence for people.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::NotEnabled => "The host runner is off: set `enabled = true` under [runners.host] in the server configuration file.".into(),
            Self::MembersUnknown => "The host runner needs to know how many people use this instance, and the core did not say; it refuses to run.".into(),
            Self::SharedServer { owner } => format!("This instance has more than one member and {owner} is not listed in `allowed_users`; the host runner is for personal instances."),
            Self::ControlPlaneIsRoot => "The control plane runs as root; the host runner will not run agents there.".into(),
            Self::AgentUserIsRoot => "`agent_user` is root; pick an ordinary account.".into(),
            Self::AgentUserUnresolved { user } => format!("`agent_user` {user} is not an account on this host (its uid could not be resolved); create it first."),
            Self::ServerUserUnacknowledged => "Without `agent_user` the agent runs as the server's own user with its files; set `acknowledge_server_user = true` to accept that, or set `agent_user`.".into(),
            Self::MultiAccountWithoutAgentUser { accounts } => format!("This host has {accounts} login accounts; set `agent_user` so the agent does not run as the server's user."),
            Self::PathUnderServerSecrets { path, protected } => format!("{} is, contains or lies under {}, which holds the server's own configuration or data.", path.display(), protected.display()),
            Self::ContainerSocketAccessible { socket } => format!("The agent's user can reach the container daemon socket {}; remove that access or set `allow_host_daemon` on a personal instance.", socket.display()),
            Self::HostDaemonWithMembers => "`allow_host_daemon` is only valid on an instance with a single member.".into(),
            Self::LoopsNotAllowed => "Unattended Loop runs are not allowed on the host runner; set `allow_loops = true` to allow them.".into(),
            Self::ForeignOwner { owner } => format!("This thread belongs to {owner}, who is not the sole member and not listed in `allowed_users`."),
            Self::AuditUserMissing => "The runner did not name its OS user, so the start could not be audited; it is not ready.".into(),
            Self::NoMemoryBackedRuntimeDir => "No memory-backed directory is available for credentials; the host runner will not write them to disk.".into(),
            Self::RuntimeDirNotMemory { path, fs_type } => format!("{} is on a {fs_type} file system, not memory; credentials must not touch disk.", path.display()),
        }
    }
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.code(), self.message())
    }
}

impl std::error::Error for Refusal {}

/// What kind of binding a sandbox serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BindingKind {
    Interactive,
    Loop,
}

/// The facts about one claim or attach, built by the caller from the command.
#[derive(Debug, Clone)]
pub struct PolicyContext {
    /// Handle of the thread's owner (the one claiming).
    pub owner_handle: String,
    /// Handle of the binding's owner when it differs (attach re-check); `None` = same.
    pub binding_owner_handle: Option<String>,
    pub kind: BindingKind,
    /// Members of the instance; `None` when the core did not say.
    pub instance_members: Option<u32>,
    /// Effective uid of the control plane.
    pub effective_uid: u32,
    /// uid of the agent user when known (`None` for the server's user or unknown).
    pub agent_uid: Option<u32>,
}

/// Prohibition 1: enabled, and not running as root, and not a shared server.
///
/// # Errors
/// The first [`Refusal`] that applies.
pub fn check_enable_gate(cfg: &HostConfig, ctx: &PolicyContext) -> Result<(), Refusal> {
    if !cfg.enabled {
        return Err(Refusal::NotEnabled);
    }
    if ctx.effective_uid == 0 {
        return Err(Refusal::ControlPlaneIsRoot);
    }
    match ctx.instance_members {
        None => Err(Refusal::MembersUnknown),
        Some(n) if n <= 1 || cfg.allows_user(&ctx.owner_handle) => Ok(()),
        Some(_) => Err(Refusal::SharedServer {
            owner: ctx.owner_handle.clone(),
        }),
    }
}

/// Count login accounts in `/etc/passwd` text: uid >= 1000 with a shell that is not
/// `nologin` or `false`.
#[must_use]
pub fn count_login_accounts(passwd: &str) -> u32 {
    let n = passwd
        .lines()
        .filter(|l| !l.trim_start().starts_with('#'))
        .filter(|line| {
            let f: Vec<&str> = line.split(':').collect();
            let uid_ok = f
                .get(2)
                .and_then(|u| u.parse::<u32>().ok())
                .is_some_and(|u| u >= 1000);
            let shell = f.get(6).copied().unwrap_or("").trim();
            let shell_ok =
                !shell.is_empty() && !shell.ends_with("/nologin") && !shell.ends_with("/false");
            uid_ok && shell_ok
        })
        .count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// Prohibition 2: the agent user is not root; running as the server's user needs the
/// acknowledgement; several login accounts on Linux need an `agent_user`.
/// `login_accounts` is `None` off Linux or when `/etc/passwd` could not be read.
///
/// # Errors
/// The first [`Refusal`] that applies.
pub fn check_agent_identity(
    cfg: &HostConfig,
    ctx: &PolicyContext,
    login_accounts: Option<u32>,
) -> Result<(), Refusal> {
    if let Some(user) = cfg.agent_user() {
        if user == "root" || ctx.agent_uid == Some(0) {
            return Err(Refusal::AgentUserIsRoot);
        }
        if ctx.agent_uid.is_none() {
            return Err(Refusal::AgentUserUnresolved {
                user: user.to_owned(),
            });
        }
        return Ok(());
    }
    if let Some(accounts) = login_accounts.filter(|n| *n > 1) {
        return Err(Refusal::MultiAccountWithoutAgentUser { accounts });
    }
    if !cfg.acknowledge_server_user {
        return Err(Refusal::ServerUserUnacknowledged);
    }
    Ok(())
}

/// The `runs_as` value for capabilities and the profile view: `server-user` or the agent user.
#[must_use]
pub fn runs_as(cfg: &HostConfig) -> String {
    cfg.agent_user()
        .map_or_else(|| "server-user".to_owned(), str::to_owned)
}

/// The badge text shown when the agent runs as the server's user.
pub const SERVER_USER_WARNING: &str = "Runs as the server's user with its files";

/// Paths that hold the server's own configuration, data and secrets (prohibition 3).
#[derive(Debug, Clone, Default)]
pub struct ProtectedPaths {
    pub config_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub env_file: Option<PathBuf>,
    pub secrets_dir: Option<PathBuf>,
    /// More directories the server owns (its local files directory), from
    /// `WRAPT_PROTECTED_DIRS`.
    pub extra: Vec<PathBuf>,
}

impl ProtectedPaths {
    /// The directories of a `:`-separated path list (`WRAPT_PROTECTED_DIRS`).
    #[must_use]
    pub fn extra_from(list: Option<&std::ffi::OsStr>) -> Vec<PathBuf> {
        list.map(|l| {
            std::env::split_paths(l)
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        })
        .unwrap_or_default()
    }

    fn all(&self) -> impl Iterator<Item = &PathBuf> {
        [
            &self.config_dir,
            &self.data_dir,
            &self.env_file,
            &self.secrets_dir,
        ]
        .into_iter()
        .flatten()
        .chain(self.extra.iter())
    }
}

/// Canonicalise `p`, following symlinks as far as the path exists; the missing tail is
/// appended after the last existing ancestor.
#[must_use]
pub fn canonicalize_lenient(p: &Path) -> PathBuf {
    let mut missing: Vec<std::ffi::OsString> = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(real) = std::fs::canonicalize(&cur) {
            let mut out = real;
            for part in missing.iter().rev() {
                out.push(part);
            }
            return normalize(&out);
        }
        match (
            cur.file_name().map(ToOwned::to_owned),
            cur.parent().map(Path::to_path_buf),
        ) {
            (Some(name), Some(parent)) => {
                missing.push(name);
                cur = parent;
            }
            _ => return normalize(p),
        }
    }
}

fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Prohibition 3: none of `paths` (run root, workspace, bare cache) may be, contain or lie
/// under a protected path; symlinks are followed.
///
/// # Errors
/// [`Refusal::PathUnderServerSecrets`] for the first overlap.
pub fn check_paths(paths: &[PathBuf], protected: &ProtectedPaths) -> Result<(), Refusal> {
    for path in paths {
        let real = canonicalize_lenient(path);
        for prot in protected.all() {
            let prot_real = canonicalize_lenient(prot);
            if real.starts_with(&prot_real) || prot_real.starts_with(&real) {
                return Err(Refusal::PathUnderServerSecrets {
                    path: path.clone(),
                    protected: prot.clone(),
                });
            }
        }
    }
    Ok(())
}

/// Prohibition 3, environment: an allow list. Only `PATH`, `LANG`, `LC_*` and `TERM` are taken
/// from `parent`; `HOME` is the agent user's home; `WRAPT_SANDBOX_ID` is the sandbox's tag
/// ([`SandboxTag`](super::process::SandboxTag)). Everything
/// else, including `WRAPT__*` and `DOCKER_HOST`, is dropped.
#[must_use]
pub fn build_env<I>(parent: I, agent_home: &Path, sandbox_tag: &str) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (String, String)>,
{
    let mut out: Vec<(String, String)> = parent
        .into_iter()
        .filter(|(k, _)| matches!(k.as_str(), "PATH" | "LANG" | "TERM") || k.starts_with("LC_"))
        .collect();
    out.push(("HOME".to_owned(), agent_home.to_string_lossy().into_owned()));
    out.push(("WRAPT_SANDBOX_ID".to_owned(), sandbox_tag.to_owned()));
    out
}

/// What a thread may do with a container daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockerInThread {
    None,
    HostDaemon,
}

/// Prohibition 4: `docker_in_thread` is `none`; `host-daemon` only with `allow_host_daemon`
/// and at most one member.
///
/// # Errors
/// [`Refusal::HostDaemonWithMembers`] when allowed but the instance is not single-member.
pub fn docker_in_thread(cfg: &HostConfig, ctx: &PolicyContext) -> Result<DockerInThread, Refusal> {
    if !cfg.allow_host_daemon {
        return Ok(DockerInThread::None);
    }
    match ctx.instance_members {
        Some(n) if n <= 1 => Ok(DockerInThread::HostDaemon),
        _ => Err(Refusal::HostDaemonWithMembers),
    }
}

/// Whether the agent identity can reach a socket (`access(2)` as that identity).
pub trait SocketProbe {
    fn accessible(&self, socket: &Path) -> bool;
}

/// The known daemon sockets: docker, rootless docker and podman, for `home` and the
/// runtime directory `xdg_runtime_dir`.
#[must_use]
pub fn default_socket_paths(home: Option<&Path>, xdg_runtime_dir: Option<&Path>) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = [
        "/var/run/docker.sock",
        "/run/docker.sock",
        "/run/podman/podman.sock",
        "/var/run/podman/podman.sock",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Some(h) = home {
        v.push(h.join(".docker/run/docker.sock"));
    }
    if let Some(x) = xdg_runtime_dir {
        v.push(x.join("docker.sock"));
        v.push(x.join("podman/podman.sock"));
    }
    v
}

/// Prohibition 4, identity side: refuse when any socket in `sockets` is reachable, unless the
/// host daemon is deliberately allowed (`docker` = [`DockerInThread::HostDaemon`]).
///
/// # Errors
/// [`Refusal::ContainerSocketAccessible`] naming the first reachable socket.
pub fn check_container_sockets(
    sockets: &[PathBuf],
    probe: &dyn SocketProbe,
    docker: DockerInThread,
) -> Result<(), Refusal> {
    if docker == DockerInThread::HostDaemon {
        return Ok(());
    }
    match sockets.iter().find(|s| probe.accessible(s)) {
        Some(s) => Err(Refusal::ContainerSocketAccessible { socket: s.clone() }),
        None => Ok(()),
    }
}

/// Prohibition 5.
///
/// # Errors
/// [`Refusal::LoopsNotAllowed`] for a Loop binding without `allow_loops`.
pub fn check_loop(cfg: &HostConfig, ctx: &PolicyContext) -> Result<(), Refusal> {
    if ctx.kind == BindingKind::Loop && !cfg.allow_loops {
        return Err(Refusal::LoopsNotAllowed);
    }
    Ok(())
}

/// Prohibition 6: the binding's owner is the sole member or listed in `allowed_users`.
///
/// # Errors
/// [`Refusal::MembersUnknown`] or [`Refusal::ForeignOwner`].
pub fn check_owner(cfg: &HostConfig, ctx: &PolicyContext) -> Result<(), Refusal> {
    let owner = ctx
        .binding_owner_handle
        .as_deref()
        .unwrap_or(&ctx.owner_handle);
    match ctx.instance_members {
        None => Err(Refusal::MembersUnknown),
        Some(n) if n <= 1 || cfg.allows_user(owner) => Ok(()),
        Some(_) => Err(Refusal::ForeignOwner {
            owner: owner.to_owned(),
        }),
    }
}

/// Prohibition 7: the runner may report ready only with the OS user it runs as.
///
/// # Errors
/// [`Refusal::AuditUserMissing`] when `runner_user` is absent or blank.
pub fn check_ready(runner_user: Option<&str>) -> Result<(), Refusal> {
    match runner_user.map(str::trim) {
        Some(u) if !u.is_empty() => Ok(()),
        _ => Err(Refusal::AuditUserMissing),
    }
}

/// The file system type holding a path, from a probe (injectable).
pub trait FsTypeProbe {
    fn fs_type(&self, path: &Path) -> Option<String>;
}

/// File system types that are memory.
pub const MEMORY_FS_TYPES: [&str; 2] = ["tmpfs", "ramfs"];

/// The type of the mount holding `path` in `/proc/mounts` text: the longest matching mount
/// point wins.
#[must_use]
pub fn fs_type_from_mounts(mounts: &str, path: &Path) -> Option<String> {
    mounts
        .lines()
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let mp = Path::new(f.get(1)?);
            let ty = (*f.get(2)?).to_owned();
            path.starts_with(mp).then(|| (mp.components().count(), ty))
        })
        .max_by_key(|(n, _)| *n)
        .map(|(_, t)| t)
}

/// Reads `/proc/mounts` (Linux).
#[derive(Debug, Clone, Copy, Default)]
pub struct ProcMountsProbe;

impl FsTypeProbe for ProcMountsProbe {
    fn fs_type(&self, path: &Path) -> Option<String> {
        let mounts = std::fs::read_to_string("/proc/mounts").ok()?;
        fs_type_from_mounts(&mounts, &canonicalize_lenient(path))
    }
}

/// B1: `path` must be on a verified memory file system.
///
/// # Errors
/// [`Refusal::RuntimeDirNotMemory`] when the type is not `tmpfs` or `ramfs` or unknown.
pub fn verify_memory_backed(path: &Path, probe: &dyn FsTypeProbe) -> Result<(), Refusal> {
    let ty = probe.fs_type(path).unwrap_or_else(|| "unknown".to_owned());
    if MEMORY_FS_TYPES.contains(&ty.as_str()) {
        Ok(())
    } else {
        Err(Refusal::RuntimeDirNotMemory {
            path: path.to_path_buf(),
            fs_type: ty,
        })
    }
}

/// B1: the first candidate that verifies as memory-backed; none means refuse (fail closed,
/// no fallback to the run directory).
///
/// # Errors
/// [`Refusal::NoMemoryBackedRuntimeDir`].
pub fn pick_runtime_dir(
    candidates: &[PathBuf],
    probe: &dyn FsTypeProbe,
) -> Result<PathBuf, Refusal> {
    candidates
        .iter()
        .find(|c| verify_memory_backed(c, probe).is_ok())
        .cloned()
        .ok_or(Refusal::NoMemoryBackedRuntimeDir)
}

/// Everything the combined evaluation looks at besides the config and the context.
pub struct Environment<'a> {
    pub protected: &'a ProtectedPaths,
    /// Run root, workspace and bare cache.
    pub run_paths: &'a [PathBuf],
    pub sockets: &'a [PathBuf],
    pub socket_probe: &'a dyn SocketProbe,
    pub login_accounts: Option<u32>,
    /// Candidates for the memory-backed runtime directory.
    pub runtime_candidates: &'a [PathBuf],
    pub fs_probe: &'a dyn FsTypeProbe,
}

/// Evaluate every check and return all refusals, de-duplicated and in prohibition order
/// (the doctor prints all of them; the claim refuses on the first).
#[must_use]
pub fn evaluate(cfg: &HostConfig, ctx: &PolicyContext, env: &Environment<'_>) -> Vec<Refusal> {
    let mut out = Vec::new();
    let mut push = |r: Result<(), Refusal>| {
        if let Err(e) = r {
            out.push(e);
        }
    };
    push(check_enable_gate(cfg, ctx));
    push(check_agent_identity(cfg, ctx, env.login_accounts));
    push(check_paths(env.run_paths, env.protected));
    push(pick_runtime_dir(env.runtime_candidates, env.fs_probe).map(|_| ()));
    match docker_in_thread(cfg, ctx) {
        Ok(d) => push(check_container_sockets(env.sockets, env.socket_probe, d)),
        Err(e) => push(Err(e)),
    }
    push(check_loop(cfg, ctx));
    push(check_owner(cfg, ctx));
    let mut seen = HashSet::new();
    out.retain(|r| seen.insert(r.code()));
    out.sort_by_key(Refusal::prohibition);
    out
}
