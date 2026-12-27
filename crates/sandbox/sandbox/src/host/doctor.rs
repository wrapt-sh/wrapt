//! `wrapt runner host doctor`: what the host runner would refuse on this machine, and why
//! (OS4d plan Task 6).
//!
//! [`diagnose`] reads the machine only through a [`DoctorProbe`], so tests run on a fake
//! environment. It never creates anything (no OS user, no directory, no volume) and never runs
//! a command beyond `sudo -n -u <user> true`, version queries and file system tests. The
//! refusals come from the same [`policy`] functions the claim uses, so the wording is the
//! policy's.
//!
//! The doctor judges the configuration side: it assumes a personal instance with one member
//! (the core's member count is only known at claim) and reports what `allowed_users` would
//! change for a larger one.
//!
//! JSON shape of [`DoctorReport::to_json`]:
//!
//! ```json
//! {
//!   "ok": true,                      // exit code 0: nothing would be refused, no check failed
//!   "config_file": "/path/selfhost.toml",
//!   "runs_as": "server-user",        // or the agent user
//!   "checks": [{"id": "git", "status": "ok|warn|fail|note", "detail": "..."}],
//!   "prohibitions": [{
//!     "n": 1, "title": "Shared server",
//!     "status": "enforced|would_refuse",
//!     "reason": null,                // plain sentences when would_refuse
//!     "codes": [],                   // stable refusal codes
//!     "note": ""                     // extra plain words, may be empty
//!   }]
//! }
//! ```

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::asuser::{AsUser, DirectUser, Invocation, SudoUser};
use super::config::HostConfig;
use super::policy::{
    self, BindingKind, Environment, FsTypeProbe, PolicyContext, ProcMountsProbe, ProtectedPaths,
    Refusal, SocketProbe,
};
use super::toolchain::{self, ToolStatus};

/// What the doctor reads from the machine. The real implementation is [`SystemProbe`].
pub trait DoctorProbe {
    /// Effective uid of the control plane (this process).
    fn effective_uid(&self) -> u32;
    fn home(&self) -> Option<PathBuf>;
    fn xdg_runtime_dir(&self) -> Option<PathBuf>;
    fn cwd(&self) -> Option<PathBuf>;
    fn env_var(&self, name: &str) -> Option<String>;
    /// The OS user name this process runs as (what the runner reports for the audit).
    fn current_user(&self) -> Option<String>;
    /// The text of the server configuration file, or the reason it cannot be read.
    ///
    /// # Errors
    /// The reason, as a plain sentence.
    fn read_config(&self, path: &Path) -> Result<String, String>;
    /// The environment the `WRAPT__RUNNERS__HOST__*` overrides are read from.
    fn host_env(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The uid of an OS account; `None` when it does not exist.
    fn user_uid(&self, user: &str) -> Option<u32>;
    /// Login accounts (uid >= 1000 with a login shell); `None` off Linux.
    fn login_accounts(&self) -> Option<u32>;
    /// Detect a tool on the agent identity's `PATH`.
    fn tool(&self, name: &str, version_arg: &str) -> ToolStatus;
    /// Whether the agent identity can read and write the socket.
    fn socket_accessible(&self, socket: &Path) -> bool;
    /// Directories that may hold the memory-backed runtime volume.
    fn runtime_candidates(&self) -> Vec<PathBuf>;
    fn fs_type(&self, path: &Path) -> Option<String>;
    /// Whether `sudo -n -u <user> true` succeeds.
    fn sudo_works(&self, user: &str) -> bool;
    fn systemd_available(&self) -> bool;
    fn is_macos(&self) -> bool;
}

/// The result of one check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStatus {
    Ok,
    /// Works, but the person should know.
    Warn,
    /// The runner cannot work (or would refuse) until this is fixed.
    Fail,
    /// Information only.
    Note,
}

impl CheckStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Warn => "warn",
            Self::Fail => "fail",
            Self::Note => "note",
        }
    }
}

/// One line of the report.
#[derive(Debug, Clone)]
pub struct Check {
    pub id: &'static str,
    pub status: CheckStatus,
    pub detail: String,
}

/// One of the seven prohibitions: enforced, or what it would refuse.
#[derive(Debug, Clone)]
pub struct ProhibitionStatus {
    pub n: u8,
    pub title: &'static str,
    pub refusals: Vec<Refusal>,
    pub note: String,
}

/// Everything the doctor found.
#[derive(Debug, Clone)]
pub struct DoctorReport {
    pub config_file: PathBuf,
    pub runs_as: String,
    pub checks: Vec<Check>,
    pub prohibitions: Vec<ProhibitionStatus>,
}

impl DoctorReport {
    /// A host profile carries a `repo_token` reference: private HTTPS repositories are fetched
    /// with it, so the credentials note becomes `ok`.
    pub fn note_repo_token_configured(&mut self) {
        for check in &mut self.checks {
            if check.id == "private_repositories" {
                check.status = CheckStatus::Ok;
                check.detail = "private HTTPS repositories: a host profile's repo_token is used to fetch worktrees".into();
            }
        }
    }
}

const TITLES: [&str; 7] = [
    "Shared server",
    "Server's own OS user",
    "The server's secrets",
    "Container socket",
    "Unattended Loops",
    "Another person's thread",
    "Skipping the audit",
];

impl DoctorReport {
    /// 0 when nothing would be refused and no check failed, 1 otherwise.
    #[must_use]
    pub fn exit_code(&self) -> u8 {
        let refused = self.prohibitions.iter().any(|p| !p.refusals.is_empty());
        let failed = self.checks.iter().any(|c| c.status == CheckStatus::Fail);
        u8::from(refused || failed)
    }

    /// Plain-text report.
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Host runner doctor");
        let _ = writeln!(
            out,
            "Server configuration file: {}",
            self.config_file.display()
        );
        let _ = writeln!(out, "The agent would run as: {}\n", self.runs_as);
        let _ = writeln!(out, "Checks");
        for c in &self.checks {
            let _ = writeln!(out, "  [{}] {}: {}", c.status.as_str(), c.id, c.detail);
        }
        let _ = writeln!(out, "\nThe seven prohibitions (ADR-0117 section 4)");
        for p in &self.prohibitions {
            if p.refusals.is_empty() {
                if p.note.is_empty() {
                    let _ = writeln!(out, "  {}. {}: enforced", p.n, p.title);
                } else {
                    let _ = writeln!(out, "  {}. {}: enforced ({})", p.n, p.title, p.note);
                }
            } else {
                for r in &p.refusals {
                    let _ = writeln!(out, "  {}. {}: would refuse: {}", p.n, p.title, r.message());
                }
            }
        }
        let refused: usize = self.prohibitions.iter().map(|p| p.refusals.len()).sum();
        if self.exit_code() == 0 {
            let _ = writeln!(out, "\nResult: nothing would be refused.");
        } else if refused > 0 {
            let _ = writeln!(
                out,
                "\nResult: {refused} thing(s) would be refused; fix the lines above."
            );
        } else {
            let _ = writeln!(out, "\nResult: a check failed; fix the lines above.");
        }
        out
    }

    /// The JSON documented in the module comment.
    #[must_use]
    pub fn to_json(&self) -> Value {
        json!({
            "ok": self.exit_code() == 0,
            "config_file": self.config_file.to_string_lossy(),
            "runs_as": self.runs_as,
            "checks": self.checks.iter().map(|c| json!({
                "id": c.id, "status": c.status.as_str(), "detail": c.detail,
            })).collect::<Vec<_>>(),
            "prohibitions": self.prohibitions.iter().map(|p| {
                let reason = if p.refusals.is_empty() {
                    Value::Null
                } else {
                    Value::String(
                        p.refusals.iter().map(Refusal::message).collect::<Vec<_>>().join(" "),
                    )
                };
                json!({
                    "n": p.n,
                    "title": p.title,
                    "status": if p.refusals.is_empty() { "enforced" } else { "would_refuse" },
                    "reason": reason,
                    "codes": p.refusals.iter().map(Refusal::code).collect::<Vec<_>>(),
                    "note": p.note,
                })
            }).collect::<Vec<_>>(),
        })
    }
}

fn check(id: &'static str, status: CheckStatus, detail: impl Into<String>) -> Check {
    Check {
        id,
        status,
        detail: detail.into(),
    }
}

struct ProbeSockets<'a>(&'a dyn DoctorProbe);
impl SocketProbe for ProbeSockets<'_> {
    fn accessible(&self, socket: &Path) -> bool {
        self.0.socket_accessible(socket)
    }
}
struct ProbeFs<'a>(&'a dyn DoctorProbe);
impl FsTypeProbe for ProbeFs<'_> {
    fn fs_type(&self, path: &Path) -> Option<String> {
        self.0.fs_type(path)
    }
}

/// Load `[runners.host]` from text: `Ok(None)` when the section is absent.
fn load_section(text: &str) -> Result<Option<HostConfig>, String> {
    let value: toml::Value = toml::from_str(text).map_err(|e| e.to_string())?;
    let present = value
        .get("runners")
        .and_then(|r| r.get("host"))
        .is_some_and(toml::Value::is_table);
    if !present {
        return Ok(None);
    }
    HostConfig::parse(text).map(Some).map_err(|e| e.to_string())
}

/// Run every check against `probe` for the server file `config_file`.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn diagnose(probe: &dyn DoctorProbe, config_file: &Path) -> DoctorReport {
    let mut checks = Vec::new();
    // A file without the section is only a failure when the environment does not supply it.
    let mut missing_section = false;

    // Config: present, enabled, loaded.
    let cfg = match probe.read_config(config_file) {
        Err(why) => {
            checks.push(check(
                "config",
                CheckStatus::Fail,
                format!(
                    "cannot read {}: {why}; the host runner stays disabled",
                    config_file.display()
                ),
            ));
            HostConfig::default()
        }
        Ok(text) => match load_section(&text) {
            Err(why) => {
                checks.push(check(
                    "config",
                    CheckStatus::Fail,
                    format!(
                        "could not load [runners.host] from {}: {why}",
                        config_file.display()
                    ),
                ));
                HostConfig::default()
            }
            Ok(None) => {
                missing_section = true;
                HostConfig::default()
            }
            Ok(Some(c)) => {
                if c.enabled {
                    checks.push(check("config", CheckStatus::Ok, "loaded; enabled = true"));
                } else {
                    checks.push(check(
                        "config",
                        CheckStatus::Warn,
                        "loaded, but enabled = false: the host runner refuses everything",
                    ));
                }
                c
            }
        },
    };

    // The environment layer of the application's configuration, over the file's section.
    let env = probe.host_env();
    if missing_section && HostConfig::count_env_overrides(&env) == 0 {
        checks.push(check(
            "config",
            CheckStatus::Fail,
            format!(
                "no [runners.host] section in {}; the host runner stays disabled",
                config_file.display()
            ),
        ));
    }
    let cfg = match cfg.with_env_overrides(&env) {
        Ok(c) => {
            let n = HostConfig::count_env_overrides(&env);
            if n > 0 {
                checks.push(check(
                    "config_env",
                    CheckStatus::Ok,
                    format!(
                        "{n} WRAPT__RUNNERS__HOST__* override(s) from the environment; enabled = {}",
                        c.enabled
                    ),
                ));
            }
            c
        }
        Err(why) => {
            checks.push(check(
                "config_env",
                CheckStatus::Fail,
                format!("the WRAPT__RUNNERS__HOST__* environment is invalid: {why}; the host runner stays disabled"),
            ));
            HostConfig::default()
        }
    };

    // Control-plane user.
    let uid = probe.effective_uid();
    if uid == 0 {
        checks.push(check(
            "control_plane_uid",
            CheckStatus::Fail,
            "the control plane runs as root (uid 0); run it as an ordinary user",
        ));
    } else {
        checks.push(check(
            "control_plane_uid",
            CheckStatus::Ok,
            format!("the control plane runs as uid {uid}, not root"),
        ));
    }

    // Members (config side).
    let members = if cfg.allowed_users.is_empty() {
        "personal instance: only the sole member may use the host runner".to_owned()
    } else {
        format!(
            "personal instance: only the sole member may use it; on a larger instance only these handles: {}",
            cfg.allowed_users.join(", ")
        )
    };
    checks.push(check("members", CheckStatus::Ok, members));

    // Agent user and OS accounts.
    let accounts = probe.login_accounts();
    let agent_uid = cfg.agent_user().and_then(|u| probe.user_uid(u));
    let accounts_note = accounts.map_or_else(String::new, |n| format!(" ({n} login accounts)"));
    match cfg.agent_user() {
        None => checks.push(check(
            "agent_user",
            CheckStatus::Warn,
            format!(
                "no agent_user: {}{accounts_note}",
                policy::SERVER_USER_WARNING
            ),
        )),
        Some(user) => match agent_uid {
            None => checks.push(check(
                "agent_user",
                CheckStatus::Fail,
                format!("agent_user {user} does not exist; create it yourself, the doctor never creates it"),
            )),
            Some(0) => checks.push(check(
                "agent_user",
                CheckStatus::Fail,
                format!("agent_user {user} is root (uid 0); pick an ordinary account"),
            )),
            Some(id) => {
                checks.push(check(
                    "agent_user",
                    CheckStatus::Ok,
                    format!("agent_user {user} exists (uid {id}) and is not root{accounts_note}"),
                ));
                if probe.sudo_works(user) {
                    checks.push(check(
                        "agent_user_sudo",
                        CheckStatus::Ok,
                        format!("sudo -n -u {user} works"),
                    ));
                } else {
                    checks.push(check(
                        "agent_user_sudo",
                        CheckStatus::Fail,
                        format!("sudo -n -u {user} true fails; add a sudoers rule (the doctor never creates it)"),
                    ));
                }
            }
        },
    }

    // Policy evaluation on the same functions as the claim.
    let home = probe.home();
    let root = cfg.root.clone().unwrap_or_else(|| {
        home.clone()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(".workplace/runner-host")
    });
    let protected = ProtectedPaths {
        config_dir: config_file.parent().map(Path::to_path_buf),
        data_dir: probe.env_var("WRAPT_DATA_DIR").map(PathBuf::from),
        env_file: probe.cwd().map(|d| d.join(".env")),
        secrets_dir: probe
            .env_var("WRAPT_SANDBOX_SECRETS_DIR")
            .map(PathBuf::from),
        extra: ProtectedPaths::extra_from(
            probe
                .env_var("WRAPT_PROTECTED_DIRS")
                .map(std::ffi::OsString::from)
                .as_deref(),
        ),
    };
    let run_paths = [root.clone(), root.join("cache"), root.join("run")];
    // The agent's sockets are those of its own account, not of the controller's environment.
    let sockets = match agent_uid {
        Some(uid) if cfg.agent_user().is_some() => {
            policy::default_socket_paths(None, Some(Path::new(&format!("/run/user/{uid}"))))
        }
        _ => policy::default_socket_paths(home.as_deref(), probe.xdg_runtime_dir().as_deref()),
    };
    let candidates = probe.runtime_candidates();
    let ctx = PolicyContext {
        owner_handle: "owner".to_owned(),
        binding_owner_handle: None,
        kind: BindingKind::Interactive,
        instance_members: Some(1),
        effective_uid: uid,
        agent_uid,
    };
    let socket_probe = ProbeSockets(probe);
    let fs_probe = ProbeFs(probe);
    let refusals = policy::evaluate(
        &cfg,
        &ctx,
        &Environment {
            protected: &protected,
            run_paths: &run_paths,
            sockets: &sockets,
            socket_probe: &socket_probe,
            login_accounts: accounts,
            runtime_candidates: &candidates,
            fs_probe: &fs_probe,
        },
    );

    // Run root vs the server's secrets.
    match policy::check_paths(&run_paths, &protected) {
        Ok(()) => checks.push(check(
            "run_root",
            CheckStatus::Ok,
            format!(
                "run root {} is clear of the server's configuration, data and secrets",
                root.display()
            ),
        )),
        Err(r) => checks.push(check("run_root", CheckStatus::Fail, r.message())),
    }

    // Runtime volume.
    match policy::pick_runtime_dir(&candidates, &fs_probe) {
        Ok(dir) => {
            let ty = probe.fs_type(&dir).unwrap_or_default();
            checks.push(check(
                "runtime_volume",
                CheckStatus::Ok,
                if probe.is_macos() {
                    "a RAM volume can be created (hdiutil, newfs_hfs and diskutil found); credentials live only there".to_owned()
                } else {
                    format!("{} is memory-backed ({ty})", dir.display())
                },
            ));
        }
        Err(r) => checks.push(check("runtime_volume", CheckStatus::Fail, r.message())),
    }

    // Container sockets as the agent identity.
    let docker = policy::docker_in_thread(&cfg, &ctx).unwrap_or(policy::DockerInThread::None);
    let reachable: Vec<&PathBuf> = sockets
        .iter()
        .filter(|s| probe.socket_accessible(s))
        .collect();
    if reachable.is_empty() {
        checks.push(check(
            "container_sockets",
            CheckStatus::Ok,
            "the agent identity can reach no container daemon socket",
        ));
    } else {
        let names = reachable
            .iter()
            .map(|s| s.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        if docker == policy::DockerInThread::HostDaemon {
            checks.push(check(
                "container_sockets",
                CheckStatus::Warn,
                format!("the agent can reach {names}; allowed by allow_host_daemon on a personal instance"),
            ));
        } else if let Err(r) = policy::check_container_sockets(&sockets, &socket_probe, docker) {
            checks.push(check("container_sockets", CheckStatus::Fail, r.message()));
        }
    }
    match probe.env_var("DOCKER_HOST") {
        Some(v) if !v.is_empty() => checks.push(check(
            "docker_host",
            CheckStatus::Warn,
            "DOCKER_HOST is set in this environment; it is never passed to the agent, but check that the agent's own login does not set it",
        )),
        _ => checks.push(check("docker_host", CheckStatus::Ok, "DOCKER_HOST is not set")),
    }

    // Tools.
    let git = probe.tool("git", "--version");
    checks.push(tool_check(
        "git",
        &git,
        CheckStatus::Fail,
        "git is needed for worktrees",
    ));
    let tmux = probe.tool("tmux", "-V");
    checks.push(tool_check(
        "tmux",
        &tmux,
        CheckStatus::Fail,
        "tmux is needed for the console",
    ));

    // Toolchain bundle.
    match cfg.toolchain_dir.as_deref() {
        None => checks.push(check(
            "toolchain",
            CheckStatus::Warn,
            "no toolchain_dir set; the hooks, skills, wp wrapper and driver come from a bundle",
        )),
        Some(dir) => match toolchain::resolve(dir) {
            Ok(tc) => checks.push(check(
                "toolchain",
                CheckStatus::Ok,
                format!("bundle {} at {}", tc.version, tc.root.display()),
            )),
            Err(problems) => checks.push(check(
                "toolchain",
                CheckStatus::Fail,
                problems
                    .iter()
                    .map(toolchain::ToolchainProblem::message)
                    .collect::<Vec<_>>()
                    .join("; "),
            )),
        },
    }

    // Agent CLIs (ADR-0118 detection).
    let agents: Vec<ToolStatus> = toolchain::AGENT_CLIS
        .iter()
        .map(|a| probe.tool(a, "--version"))
        .collect();
    let found: Vec<String> = agents
        .iter()
        .filter(|a| a.found())
        .map(|a| match &a.version {
            Some(v) => format!("{} ({v})", a.name),
            None => a.name.clone(),
        })
        .collect();
    if found.is_empty() {
        checks.push(check(
            "agent_clis",
            CheckStatus::Warn,
            format!(
                "none of {} found on the agent's PATH",
                toolchain::AGENT_CLIS.join(", ")
            ),
        ));
    } else {
        checks.push(check(
            "agent_clis",
            CheckStatus::Ok,
            format!("found: {}", found.join(", ")),
        ));
    }

    // Limits.
    if probe.is_macos() {
        checks.push(check(
            "limits",
            CheckStatus::Note,
            "macOS has no cgroups: a process group, no resource limits; Size is advisory",
        ));
    } else if probe.systemd_available() {
        checks.push(check(
            "limits",
            CheckStatus::Ok,
            "systemd-run --user scopes apply MemoryMax and CPUQuota from Size",
        ));
    } else {
        checks.push(check(
            "limits",
            CheckStatus::Warn,
            "no systemd user manager: threads run in a process group without resource limits",
        ));
    }

    checks.push(check(
        "private_repositories",
        CheckStatus::Note,
        "private HTTPS repositories: needs credentials route; worktrees are fetched anonymously for now",
    ));

    // Prohibition 7: the runner reports its OS user.
    let os_user = cfg
        .agent_user()
        .map(str::to_owned)
        .or_else(|| probe.current_user());
    let mut refusals = refusals;
    if let Err(r) = policy::check_ready(os_user.as_deref()) {
        refusals.push(r);
    }

    let prohibitions = (1u8..=7)
        .map(|n| ProhibitionStatus {
            n,
            title: TITLES[usize::from(n) - 1],
            refusals: refusals
                .iter()
                .filter(|r| r.prohibition() == n)
                .cloned()
                .collect(),
            note: match n {
                5 if cfg.allow_loops => "Loop runs are allowed by allow_loops = true".to_owned(),
                5 => "Loop runs are refused until allow_loops = true".to_owned(),
                6 => "on a larger instance only the handles in allowed_users may run".to_owned(),
                7 => format!(
                    "the runner reports its OS user ({}) and cannot be ready without it",
                    os_user.as_deref().unwrap_or("unknown")
                ),
                _ => String::new(),
            },
        })
        .collect();

    DoctorReport {
        config_file: config_file.to_path_buf(),
        runs_as: policy::runs_as(&cfg),
        checks,
        prohibitions,
    }
}

fn tool_check(id: &'static str, t: &ToolStatus, missing: CheckStatus, why: &str) -> Check {
    match (&t.path, &t.version) {
        (Some(p), Some(v)) => check(id, CheckStatus::Ok, format!("{v} at {}", p.display())),
        (Some(p), None) => check(id, CheckStatus::Ok, format!("found at {}", p.display())),
        (None, _) => check(
            id,
            missing,
            format!("{id} not found on the agent's PATH; {why}"),
        ),
    }
}

/// The real machine, seen as the agent identity (`agent_user` through `sudo -n -u`, else this
/// process's own user).
pub struct SystemProbe {
    agent_user: Option<String>,
    exec: Arc<dyn AsUser>,
    path_env: String,
}

impl SystemProbe {
    #[must_use]
    pub fn new(agent_user: Option<&str>) -> Self {
        let path_env = std::env::var("PATH")
            .unwrap_or_else(|_| "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin".into());
        let exec: Arc<dyn AsUser> = match agent_user {
            Some(u) => Arc::new(SudoUser::new(u, &path_env)),
            None => Arc::new(DirectUser),
        };
        Self {
            agent_user: agent_user.map(str::to_owned),
            exec,
            path_env,
        }
    }

    /// A probe for the `agent_user` the server file names (fail closed: none when unreadable).
    #[must_use]
    pub fn for_config_file(path: &Path) -> Self {
        let cfg = HostConfig::load_with_process_env(path);
        Self::new(cfg.agent_user())
    }

    fn own(&self, program: &str, args: &[&str]) -> Option<String> {
        DirectUser
            .run(
                &Invocation::new(program, args)
                    .with_env(vec![("PATH".to_owned(), self.path_env.clone())]),
            )
            .ok()
            .filter(super::asuser::Output::success)
            .map(|o| o.stdout)
    }
}

impl DoctorProbe for SystemProbe {
    fn effective_uid(&self) -> u32 {
        super::current_uid()
    }
    fn home(&self) -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }
    fn xdg_runtime_dir(&self) -> Option<PathBuf> {
        std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)
    }
    fn cwd(&self) -> Option<PathBuf> {
        std::env::current_dir().ok()
    }
    fn env_var(&self, name: &str) -> Option<String> {
        // Newest spelling first (ADR-0124), like the runner's own reads.
        wrapt_core::legacy_env::var(name)
    }
    fn current_user(&self) -> Option<String> {
        self.own("id", &["-un"])
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    }
    fn read_config(&self, path: &Path) -> Result<String, String> {
        std::fs::read_to_string(path).map_err(|e| e.to_string())
    }
    fn host_env(&self) -> Vec<(String, String)> {
        std::env::vars().collect()
    }
    fn user_uid(&self, user: &str) -> Option<u32> {
        self.own("id", &["-u", user])
            .and_then(|s| s.trim().parse().ok())
    }
    fn login_accounts(&self) -> Option<u32> {
        if cfg!(target_os = "linux") {
            std::fs::read_to_string("/etc/passwd")
                .ok()
                .map(|t| policy::count_login_accounts(&t))
        } else {
            None
        }
    }
    fn tool(&self, name: &str, version_arg: &str) -> ToolStatus {
        toolchain::detect_tool(self.exec.as_ref(), name, &self.path_env, version_arg)
    }
    fn socket_accessible(&self, socket: &Path) -> bool {
        super::ExecSocketProbe::new(self.exec.clone()).accessible(socket)
    }
    fn runtime_candidates(&self) -> Vec<PathBuf> {
        if cfg!(target_os = "macos") {
            vec![PathBuf::from("/Volumes")]
        } else {
            super::volume::DirVolume::linux_candidates(self.xdg_runtime_dir().as_deref())
        }
    }
    fn fs_type(&self, path: &Path) -> Option<String> {
        if cfg!(target_os = "macos") {
            // The RAM volume is created at start; here the tools that create it are verified, at
            // the paths it runs them from.
            let tools = [
                super::volume::RamVolume::HDIUTIL,
                super::volume::RamVolume::NEWFS,
                super::volume::RamVolume::DISKUTIL,
                super::volume::RamVolume::MOUNT,
            ]
            .iter()
            .all(|t| Path::new(t).is_file());
            Some(if tools { "ramfs" } else { "apfs" }.to_owned())
        } else {
            ProcMountsProbe.fs_type(path)
        }
    }
    fn sudo_works(&self, user: &str) -> bool {
        DirectUser
            .run(
                &Invocation::new("sudo", &["-n", "-u", user, "true"])
                    .with_env(vec![("PATH".to_owned(), self.path_env.clone())]),
            )
            .is_ok_and(|o| o.success())
    }
    fn systemd_available(&self) -> bool {
        super::process::systemd_available(&self.path_env, self.xdg_runtime_dir().as_deref())
    }
    fn is_macos(&self) -> bool {
        cfg!(target_os = "macos")
    }
}

impl SystemProbe {
    /// The agent user this probe looks through, if any.
    #[must_use]
    pub fn agent_user(&self) -> Option<&str> {
        self.agent_user.as_deref()
    }
}
