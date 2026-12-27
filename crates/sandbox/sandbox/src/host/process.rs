//! The process runner of the host runner (OS4d plan Task 3, amendments B1, B4, M2, M7).
//!
//! * Command construction is pure: a cleared environment, the complete set of `wrapt-threadd`
//!   flags (every credential path under the memory-backed directory), a process group of its
//!   own and, on Linux with systemd, a `systemd-run --user --scope` unit with `MemoryMax` and
//!   `CPUQuota` taken from the sandbox size. (macOS has no `setsid(1)` and no cgroups; the
//!   process group takes the place of the session, and limits are advisory there.)
//! * Stop kills the scope or the group, then `tmux kill-server`, then scans the process table
//!   for everything that still belongs to the sandbox (the `WRAPT_SANDBOX_ID` tag, the
//!   session or group of the daemon, the tmux server and its panes, and their descendants).
//!   Fully detached processes that also scrub their environment can outlive Stop on macOS.
//! * [`ProcessRunner::observe`] only observes. Killing an unwanted tree is the reconcile path's
//!   job (`Worker::observe` and a guarded `terminate`), so lease fencing applies (amendment M4).

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::asuser::{AsUser, Invocation};
use super::policy::canonicalize_lenient;

/// The variable that marks every process of a sandbox; its value is [`SandboxTag::value`].
pub const SANDBOX_TAG: &str = "WRAPT_SANDBOX_ID";

/// Whose a process is: the runner and its sandbox. The sandbox alone is not enough. Two Wrapts
/// on one computer, such as the desktop app and a development server, both have a `th-1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxTag {
    value: String,
    sandbox: String,
    /// What only a process of this sandbox names: its home, and its daemon's data directory.
    /// Empty for a relative root, which can mean another directory in another process.
    owned: Vec<String>,
}

impl SandboxTag {
    /// `root` is the runner's own directory; no other runner uses it. The directory counts, not
    /// how it is written: two runners may both be configured with `var/host`.
    #[must_use]
    pub fn new(root: &Path, sandbox: &str) -> Self {
        let place = std::path::absolute(root).unwrap_or_else(|_| root.to_path_buf());
        let place = canonicalize_lenient(&place);
        let digest = Sha256::digest(place.as_os_str().as_encoded_bytes());
        let runner: String = digest.iter().take(5).map(|b| format!("{b:02x}")).collect();
        Self {
            value: format!("{runner}-{sandbox}"),
            sandbox: sandbox.to_owned(),
            owned: if root.is_absolute() {
                let run = root.join("run").join(sandbox).display().to_string();
                vec![format!("HOME={run}/home"), format!("--data-root {run}")]
            } else {
                Vec::new()
            },
        }
    }

    /// The value of [`SANDBOX_TAG`]: ten hex digits for the runner, `-` and the sandbox.
    #[must_use]
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Whether a line of `ps -E` is a process of this sandbox. Processes started before
    /// 2026-12-26 carry only the sandbox; they count when their home or data directory is the
    /// sandbox's own. Any other path of this runner proves nothing: runners can share a toolchain.
    fn marks(&self, line: &str) -> bool {
        line.split_whitespace()
            .filter_map(|word| word.strip_prefix(SANDBOX_TAG)?.strip_prefix('='))
            .any(|value| {
                value == self.value
                    || (value == self.sandbox && self.owned.iter().any(|o| names(line, o)))
            })
    }
}

/// Whether `line` contains `what` between white space or its ends. (Paths may contain spaces.)
fn names(line: &str, what: &str) -> bool {
    line.match_indices(what).any(|(at, _)| {
        line[..at]
            .chars()
            .next_back()
            .is_none_or(char::is_whitespace)
            && line[at + what.len()..]
                .chars()
                .next()
                .is_none_or(char::is_whitespace)
    })
}

/// Longest path of a Unix socket we accept (`sun_path` is 104 bytes on macOS, 108 on Linux).
pub const MAX_SOCKET_PATH: usize = 100;

// ---------------------------------------------------------------------------------------------
// Command construction
// ---------------------------------------------------------------------------------------------

/// Where threadd's files live for one sandbox. The run directory holds the workspace and the
/// agent's home; everything secret or runtime lives under `mem`, the memory-backed directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThreaddPaths {
    /// `--data-root`: the run directory (`workspace/` and `home/` live in it).
    pub data_root: PathBuf,
    /// `--workdir`
    pub workdir: PathBuf,
    /// `--run-dir`: control and agent sockets, recording spool.
    pub run_dir: PathBuf,
    pub tmux_socket: PathBuf,
    pub cert_dir: PathBuf,
    pub credentials_file: PathBuf,
    pub codex_auth_path: PathBuf,
    pub environment_base_file: PathBuf,
    pub agent_env_file: PathBuf,
    pub tunnel_config: PathBuf,
    pub thread_json: PathBuf,
}

impl ThreaddPaths {
    /// `run` is the sandbox's run directory, `mem` its memory-backed directory.
    #[must_use]
    pub fn new(run: &Path, mem: &Path) -> Self {
        Self {
            data_root: run.to_path_buf(),
            workdir: run.join("workspace"),
            run_dir: mem.join("threadd"),
            tmux_socket: mem.join("tmux.sock"),
            cert_dir: mem.join("tunnel"),
            credentials_file: mem.join("agent-credentials.env"),
            codex_auth_path: mem.join("codex-auth/auth.json"),
            environment_base_file: mem.join("environment.base"),
            agent_env_file: mem.join("agent.env"),
            tunnel_config: mem.join("threadd.json"),
            thread_json: mem.join("thread.json"),
        }
    }

    /// The paths that carry credentials, sockets or runtime state: all under the memory
    /// directory.
    #[must_use]
    pub fn memory_backed(&self) -> Vec<&Path> {
        vec![
            &self.run_dir,
            &self.tmux_socket,
            &self.cert_dir,
            &self.credentials_file,
            &self.codex_auth_path,
            &self.environment_base_file,
            &self.agent_env_file,
            &self.tunnel_config,
            &self.thread_json,
        ]
        .into_iter()
        .map(PathBuf::as_path)
        .collect()
    }

    /// The paths under the run directory (the workspace side).
    #[must_use]
    pub fn workspace_side(&self) -> Vec<&Path> {
        vec![self.data_root.as_path(), self.workdir.as_path()]
    }

    /// Every Unix socket path threadd will create or use.
    #[must_use]
    pub fn socket_paths(&self) -> Vec<PathBuf> {
        vec![
            self.tmux_socket.clone(),
            self.run_dir.join("threadd.sock"),
            self.run_dir.join("control.sock"),
        ]
    }

    /// Refuse a path set whose sockets would not fit in `sun_path`.
    ///
    /// # Errors
    /// The first socket path longer than [`MAX_SOCKET_PATH`].
    pub fn check_socket_lengths(&self) -> Result<(), String> {
        for s in self.socket_paths() {
            if s.as_os_str().len() > MAX_SOCKET_PATH {
                return Err(format!(
                    "the socket path {} is too long (more than {MAX_SOCKET_PATH} bytes); use a shorter run root",
                    s.display()
                ));
            }
        }
        Ok(())
    }
}

/// Everything needed to start one `wrapt-threadd`.
#[derive(Debug, Clone)]
pub struct ThreaddPlan {
    pub tag: SandboxTag,
    pub threadd_binary: PathBuf,
    pub paths: ThreaddPaths,
    /// `--mcp-listen 127.0.0.1:<port>`: a free port per sandbox.
    pub mcp_port: u16,
    pub driver_command: String,
    pub claude_binary: Option<PathBuf>,
    /// `--claude-unusable`: why Claude must not run in a thread here (ADR-0118, amendment
    /// 2026-12-20).
    pub claude_unusable: Option<String>,
    pub codex_binary: Option<PathBuf>,
    pub claude_skills_dir: Option<PathBuf>,
    pub claude_plugins_dir: Option<PathBuf>,
    pub codex_skills_dir: Option<PathBuf>,
    /// The complete child environment (see `policy::build_env`).
    pub env: Vec<(String, String)>,
    /// `--codex-auth-shared-dir`: the runner's memory-backed directory of shared Codex logins
    /// (ADR-0054, 2026-12-09).
    pub codex_auth_shared_dir: Option<PathBuf>,
    /// `(cpus, memory_mib)` for the systemd scope.
    pub limits: Option<(u32, u64)>,
    /// Wrap in `systemd-run --user --scope`.
    pub systemd: bool,
    /// What `systemd-run` needs to reach the target user's manager (see [`bus_env`]); used only
    /// with `systemd`. It is the environment of the `systemd-run` client alone: the daemon is
    /// re-cleared to `env` inside the scope.
    pub bus_env: Vec<(String, String)>,
}

/// A systemd scope to stop: its unit and the environment `systemctl --user` needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scope {
    pub unit: String,
    pub env: Vec<(String, String)>,
}

/// The environment `systemd-run --user` and `systemctl --user` need to reach `runtime_dir`'s
/// user manager: `XDG_RUNTIME_DIR`, the session bus address and a `PATH`.
#[must_use]
pub fn bus_env(runtime_dir: &Path, path_env: &str) -> Vec<(String, String)> {
    vec![
        ("PATH".to_owned(), path_env.to_owned()),
        ("XDG_RUNTIME_DIR".to_owned(), path_arg(runtime_dir)),
        (
            "DBUS_SESSION_BUS_ADDRESS".to_owned(),
            format!("unix:path={}/bus", runtime_dir.display()),
        ),
    ]
}

/// The systemd unit name of a sandbox's scope. The units of one account share their names, so it
/// names the runner too.
#[must_use]
pub fn scope_unit(tag: &SandboxTag) -> String {
    format!("wrapt-host-{}", tag.value())
}

/// The `-p` properties of the scope: `MemoryMax=<MiB>M` and `CPUQuota=<cpus*100>%`.
#[must_use]
pub fn scope_properties(cpus: u32, memory_mib: u64) -> Vec<String> {
    vec![
        "-p".into(),
        format!("MemoryMax={memory_mib}M"),
        "-p".into(),
        format!("CPUQuota={}%", u64::from(cpus) * 100),
    ]
}

fn path_arg(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The recording spool's cap on this runner, in MiB (threadd's default is 64, the whole memory
/// volume on macOS).
pub const RECORDING_SPOOL_MIB: u32 = 16;

/// The arguments of `wrapt-threadd` (amendment M2), `serve` first.
#[must_use]
pub fn threadd_args(plan: &ThreaddPlan) -> Vec<String> {
    let p = &plan.paths;
    // LC1: terminals only (loopback here is the person's computer), the thread's own agent home
    // prepared for the console (no image), and a recording spool that leaves room on the
    // 64 MiB memory volume for the credentials and sockets.
    let mut a: Vec<String> = vec![
        "serve".into(),
        "--repositories-present".into(),
        "--pty-only".into(),
        "--seed-agent-home".into(),
        "--recording-spool-mib".into(),
        RECORDING_SPOOL_MIB.to_string(),
    ];
    for (flag, value) in [
        ("--run-dir", path_arg(&p.run_dir)),
        ("--workdir", path_arg(&p.workdir)),
        ("--data-root", path_arg(&p.data_root)),
        ("--cert-dir", path_arg(&p.cert_dir)),
        ("--tmux-socket", path_arg(&p.tmux_socket)),
        ("--credentials-file", path_arg(&p.credentials_file)),
        ("--codex-auth-path", path_arg(&p.codex_auth_path)),
        (
            "--environment-base-file",
            path_arg(&p.environment_base_file),
        ),
        ("--agent-env-file", path_arg(&p.agent_env_file)),
        ("--tunnel-config", path_arg(&p.tunnel_config)),
        ("--thread-json", path_arg(&p.thread_json)),
        ("--driver-command", plan.driver_command.clone()),
        ("--threadd-binary", path_arg(&plan.threadd_binary)),
        ("--mcp-listen", format!("127.0.0.1:{}", plan.mcp_port)),
    ] {
        a.push(flag.into());
        a.push(value);
    }
    for (flag, value) in [
        ("--claude-binary", &plan.claude_binary),
        ("--codex-binary", &plan.codex_binary),
        ("--claude-skills-dir", &plan.claude_skills_dir),
        ("--claude-plugins-dir", &plan.claude_plugins_dir),
        ("--codex-skills-dir", &plan.codex_skills_dir),
        ("--codex-auth-shared-dir", &plan.codex_auth_shared_dir),
    ] {
        if let Some(v) = value {
            a.push(flag.into());
            a.push(path_arg(v));
        }
    }
    if let Some(reason) = &plan.claude_unusable {
        a.push("--claude-unusable".into());
        a.push(reason.clone());
    }
    a
}

/// The invocation that starts the daemon: threadd itself, or `systemd-run --user --scope` around
/// it. The environment is exactly `plan.env`.
#[must_use]
pub fn launch_invocation(plan: &ThreaddPlan) -> Invocation {
    let mut inner: Vec<String> = vec![path_arg(&plan.threadd_binary)];
    inner.extend(threadd_args(plan));
    if plan.systemd {
        let mut a: Vec<String> = vec![
            "--user".into(),
            "--scope".into(),
            "--quiet".into(),
            "--collect".into(),
            format!("--unit={}", scope_unit(&plan.tag)),
        ];
        if let Some((cpus, mem)) = plan.limits {
            a.extend(scope_properties(cpus, mem));
        }
        a.push("--".into());
        // The scope inherits the environment of the `systemd-run` client, which carries the
        // user bus: `env -i` gives the daemon exactly `plan.env` again.
        a.push("env".into());
        a.push("-i".into());
        a.extend(plan.env.iter().map(|(k, v)| format!("{k}={v}")));
        a.extend(inner);
        return Invocation {
            program: "systemd-run".to_owned(),
            args: a,
            env: plan.bus_env.clone(),
            stdin: None,
        };
    }
    let mut it = inner.into_iter();
    Invocation {
        program: it.next().unwrap_or_default(),
        args: it.collect(),
        env: plan.env.clone(),
        stdin: None,
    }
}

/// A free loopback TCP port (bound and released; another process could take it in between, so
/// the daemon's own bind is the final arbiter and a start failure is reported).
///
/// # Errors
/// No port could be bound.
pub fn free_port() -> std::io::Result<u16> {
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0))?;
    Ok(listener.local_addr()?.port())
}

/// Whether `systemd-run --user` is usable: the binary is on `path_env` and a user manager
/// runtime directory exists.
#[must_use]
pub fn systemd_available(path_env: &str, xdg_runtime_dir: Option<&Path>) -> bool {
    cfg!(target_os = "linux")
        && super::toolchain::find_in_path("systemd-run", path_env).is_some()
        && xdg_runtime_dir.is_some_and(|d| d.join("systemd").is_dir())
}

/// [`systemd_available`] for another account: `runtime_dir` is that user's `/run/user/<uid>`,
/// which only it can read, so the directory is asked about through `exec`. Unlike
/// [`systemd_available`] it does not check the platform.
#[must_use]
pub fn systemd_available_as(exec: &dyn AsUser, path_env: &str, runtime_dir: &Path) -> bool {
    super::toolchain::find_in_path("systemd-run", path_env).is_some()
        && exec.is_dir(&runtime_dir.join("systemd"))
}

// ---------------------------------------------------------------------------------------------
// Process table
// ---------------------------------------------------------------------------------------------

/// One row of the process table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcEntry {
    pub pid: u32,
    pub ppid: u32,
    pub pgid: u32,
    /// Session id; absent on macOS (its `ps` does not report one).
    pub sid: Option<u32>,
    pub zombie: bool,
    /// The process environment carries this sandbox's [`SandboxTag`]. Where `ps` cannot
    /// show a process's environment (macOS hides it for Apple's own binaries) this is false and
    /// the group, session and parent chain still find the process.
    pub tagged: bool,
    /// `lstart`: with the pid it identifies one process, so a recycled pid is never mistaken
    /// for the daemon.
    pub start: String,
}

/// Parse `ps -o pid=,ppid=,pgid=,[sid=,]stat=,lstart=` output.
#[must_use]
pub fn parse_ps_table(text: &str, has_sid: bool) -> Vec<ProcEntry> {
    text.lines()
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let need = if has_sid { 5 } else { 4 };
            if f.len() < need {
                return None;
            }
            let n = |i: usize| f.get(i)?.parse::<u32>().ok();
            let (sid, stat) = if has_sid {
                (Some(n(3)?), *f.get(4)?)
            } else {
                (None, *f.get(3)?)
            };
            Some(ProcEntry {
                pid: n(0)?,
                ppid: n(1)?,
                pgid: n(2)?,
                sid,
                zombie: stat.starts_with('Z'),
                tagged: false,
                start: f[need..].join(" "),
            })
        })
        .collect()
}

/// The pids whose `ps -E` line carries `tag` (as a whole `NAME=value` word).
#[must_use]
pub fn parse_tagged(text: &str, tag: &SandboxTag) -> HashSet<u32> {
    text.lines()
        .filter_map(|line| {
            let line = line.trim_start();
            let (pid, rest) = line.split_once(char::is_whitespace)?;
            tag.marks(rest).then(|| pid.parse::<u32>().ok())?
        })
        .collect()
}

/// Reads the process table.
pub trait ProcScan: Send + Sync {
    /// The table, with `tagged` set for processes carrying `tag`.
    ///
    /// # Errors
    /// `ps` could not be run.
    fn scan(&self, tag: &SandboxTag) -> std::io::Result<Vec<ProcEntry>>;

    /// The processes without a parent whose command line names a path in `dir`.
    ///
    /// # Errors
    /// `ps` could not be run.
    fn orphans_in(&self, dir: &Path) -> std::io::Result<Vec<u32>>;
}

/// The pids of a `ps -o pid=,ppid=,command=` output that have no parent and name a path in `dir`.
#[must_use]
pub fn parse_orphans_in(text: &str, dir: &Path) -> Vec<u32> {
    let inside = format!("{}/", dir.display());
    text.lines()
        .filter_map(|line| {
            let (pid, rest) = line.trim_start().split_once(char::is_whitespace)?;
            let (ppid, command) = rest.trim_start().split_once(char::is_whitespace)?;
            (ppid == "1" && command.contains(&inside)).then(|| pid.parse().ok())?
        })
        .collect()
}

/// [`ProcScan`] over `ps`, run through the agent identity's executor (so the agent's own
/// processes and their environments are readable).
pub struct PsScan {
    exec: Arc<dyn AsUser>,
}

impl PsScan {
    #[must_use]
    pub fn new(exec: Arc<dyn AsUser>) -> Self {
        Self { exec }
    }

    fn ps(&self, args: &[&str]) -> std::io::Result<String> {
        let inv = Invocation::new("ps", args)
            .with_env(vec![("PATH".to_owned(), "/bin:/usr/bin".to_owned())]);
        let out = self.exec.run(&inv)?;
        if out.success() {
            Ok(out.stdout)
        } else {
            Err(std::io::Error::other(format!(
                "ps failed: {}",
                out.stderr.trim()
            )))
        }
    }
}

impl ProcScan for PsScan {
    fn scan(&self, tag: &SandboxTag) -> std::io::Result<Vec<ProcEntry>> {
        let mac = cfg!(target_os = "macos");
        let table = if mac {
            self.ps(&["-ax", "-o", "pid=,ppid=,pgid=,stat=,lstart="])?
        } else {
            self.ps(&["-e", "-o", "pid=,ppid=,pgid=,sid=,stat=,lstart="])?
        };
        let env = if mac {
            self.ps(&["axEww", "-o", "pid=,command="])?
        } else {
            self.ps(&["axeww", "-o", "pid=,args="])?
        };
        let tagged = parse_tagged(&env, tag);
        let mut entries = parse_ps_table(&table, !mac);
        for e in &mut entries {
            e.tagged = tagged.contains(&e.pid);
        }
        Ok(entries)
    }

    fn orphans_in(&self, dir: &Path) -> std::io::Result<Vec<u32>> {
        let all = if cfg!(target_os = "macos") {
            "-axww"
        } else {
            "-eww"
        };
        let table = self.ps(&[all, "-o", "pid=,ppid=,command="])?;
        Ok(parse_orphans_in(&table, dir))
    }
}

/// The pids that belong to a sandbox: every tagged process, every process in the group or
/// session of one of `roots` (and the roots themselves), and all their descendants. Zombies,
/// pid 0 and 1 and this process are never included.
#[must_use]
pub fn reachable(entries: &[ProcEntry], roots: &[u32]) -> Vec<u32> {
    let me = std::process::id();
    let mut members: HashSet<u32> = entries
        .iter()
        .filter(|e| {
            e.tagged
                || roots.contains(&e.pid)
                || roots.contains(&e.pgid)
                || e.sid.is_some_and(|s| roots.contains(&s))
        })
        .map(|e| e.pid)
        .collect();
    loop {
        let before = members.len();
        for e in entries {
            if members.contains(&e.ppid) {
                members.insert(e.pid);
            }
        }
        if members.len() == before {
            break;
        }
    }
    let mut out: Vec<u32> = entries
        .iter()
        .filter(|e| members.contains(&e.pid) && !e.zombie && e.pid > 1 && e.pid != me)
        .map(|e| e.pid)
        .collect();
    out.sort_unstable();
    out
}

// ---------------------------------------------------------------------------------------------
// The runner
// ---------------------------------------------------------------------------------------------

/// Why a process operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ProcessError {
    #[error("{0}")]
    Io(#[from] std::io::Error),
    #[error("could not stop every process of the sandbox: {0:?} still running")]
    Survivors(Vec<u32>),
}

/// What is running for one sandbox (observational).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Observed {
    pub sandbox: String,
    /// The daemon's pid from the pidfile.
    pub leader: Option<u32>,
    /// The daemon is alive and carries the sandbox tag.
    pub alive: bool,
    /// Everything that belongs to the sandbox now.
    pub pids: Vec<u32>,
}

/// Starts and stops the per-sandbox daemons.
pub struct ProcessRunner {
    exec: Arc<dyn AsUser>,
    scan: Arc<dyn ProcScan>,
    root: PathBuf,
    pid_dir: PathBuf,
    children: Mutex<HashMap<u32, std::process::Child>>,
    grace: Duration,
    path_env: String,
}

impl ProcessRunner {
    /// `root` is the runner's own directory. Pidfiles live in its `state/pids`, written by the
    /// controller.
    #[must_use]
    pub fn new(exec: Arc<dyn AsUser>, scan: Arc<dyn ProcScan>, root: &Path) -> Self {
        Self {
            exec,
            scan,
            root: root.to_path_buf(),
            pid_dir: root.join("state/pids"),
            children: Mutex::new(HashMap::new()),
            grace: Duration::from_secs(3),
            path_env: tmux_path(),
        }
    }

    /// The `PATH` `tmux` and `systemctl` are run with.
    #[must_use]
    pub fn with_path(mut self, path_env: &str) -> Self {
        self.path_env = path_env.to_owned();
        self
    }

    /// How long Stop waits after TERM before it sends KILL.
    #[must_use]
    pub fn with_grace(mut self, grace: Duration) -> Self {
        self.grace = grace;
        self
    }

    /// What marks the processes of this runner's `sandbox`.
    #[must_use]
    pub fn tag(&self, sandbox: &str) -> SandboxTag {
        SandboxTag::new(&self.root, sandbox)
    }

    fn table(&self, sandbox: &str) -> std::io::Result<Vec<ProcEntry>> {
        self.scan.scan(&self.tag(sandbox))
    }

    fn pid_file(&self, sandbox: &str) -> PathBuf {
        self.pid_dir.join(format!("{sandbox}.pid"))
    }

    /// The pid recorded for `sandbox`.
    #[must_use]
    pub fn recorded_pid(&self, sandbox: &str) -> Option<u32> {
        std::fs::read_to_string(self.pid_file(sandbox))
            .ok()
            .and_then(|t| t.split('\t').next()?.trim().parse().ok())
    }

    fn recorded_start(&self, sandbox: &str) -> String {
        std::fs::read_to_string(self.pid_file(sandbox))
            .ok()
            .and_then(|t| t.split_once('\t').map(|(_, s)| s.trim().to_owned()))
            .unwrap_or_default()
    }

    /// Start `inv` in the background, log to `log`, and write the pidfile.
    ///
    /// # Errors
    /// The program could not be started or the pidfile written.
    pub fn start(
        &self,
        sandbox: &str,
        inv: &Invocation,
        log: Option<&Path>,
    ) -> Result<u32, ProcessError> {
        std::fs::create_dir_all(&self.pid_dir)?;
        let spawned = self.exec.spawn(inv, log)?;
        // The start time goes into the pidfile with the pid (empty when the process is
        // already gone or unreadable).
        let start = self
            .table(sandbox)
            .ok()
            .and_then(|t| {
                t.into_iter()
                    .find(|e| e.pid == spawned.pid)
                    .map(|e| e.start)
            })
            .unwrap_or_default();
        std::fs::write(self.pid_file(sandbox), format!("{}\t{start}", spawned.pid))?;
        if let (Some(child), Ok(mut kids)) = (spawned.child, self.children.lock()) {
            kids.insert(spawned.pid, child);
        }
        Ok(spawned.pid)
    }

    fn reap(&self) {
        if let Ok(mut kids) = self.children.lock() {
            kids.retain(|_, c| !matches!(c.try_wait(), Ok(Some(_))));
        }
    }

    fn leader_of(&self, sandbox: &str, entries: &[ProcEntry]) -> Option<u32> {
        let pid = self.recorded_pid(sandbox)?;
        let start = self.recorded_start(sandbox);
        // A recycled pid is not ours: the daemon has the recorded start time (or, for an old
        // pidfile without one, the sandbox tag).
        entries
            .iter()
            .any(|e| {
                e.pid == pid
                    && !e.zombie
                    && if start.is_empty() {
                        e.tagged
                    } else {
                        e.start == start
                    }
            })
            .then_some(pid)
    }

    /// What is running for `sandbox`. Observational: nothing is signalled.
    ///
    /// # Errors
    /// The process table could not be read.
    pub fn observe_one(&self, sandbox: &str) -> Result<Observed, ProcessError> {
        self.reap();
        let entries = self.table(sandbox)?;
        let leader = self.leader_of(sandbox, &entries);
        let roots: Vec<u32> = leader.into_iter().collect();
        Ok(Observed {
            sandbox: sandbox.to_owned(),
            leader: self.recorded_pid(sandbox),
            alive: leader.is_some(),
            pids: reachable(&entries, &roots),
        })
    }

    /// Every sandbox with a pidfile, with what is running for it. Observational only: nothing
    /// is signalled (amendment M4).
    ///
    /// # Errors
    /// The pid directory or the process table could not be read.
    pub fn observe(&self) -> Result<Vec<Observed>, ProcessError> {
        let mut names: Vec<String> = match std::fs::read_dir(&self.pid_dir) {
            Ok(rd) => rd
                .filter_map(Result::ok)
                .filter_map(|e| {
                    e.file_name()
                        .to_str()
                        .and_then(|n| n.strip_suffix(".pid"))
                        .map(str::to_owned)
                })
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e.into()),
        };
        names.sort();
        names.iter().map(|n| self.observe_one(n)).collect()
    }

    fn signal(&self, signal: &str, pid: u32) {
        let _ = self
            .exec
            .run(&Invocation::new("kill", &["-s", signal, &pid.to_string()]));
    }

    fn signal_group(&self, signal: &str, pgid: u32) {
        let _ = self.exec.run(&Invocation::new(
            "kill",
            &["-s", signal, "--", &format!("-{pgid}")],
        ));
    }

    fn tmux(&self, socket: &Path, args: &[&str]) -> Option<String> {
        let mut full = vec!["-S".to_owned(), path_arg(socket)];
        full.extend(args.iter().map(|a| (*a).to_owned()));
        let inv = Invocation {
            program: "tmux".into(),
            args: full,
            env: vec![("PATH".to_owned(), self.path_env.clone())],
            stdin: None,
        };
        self.exec
            .run(&inv)
            .ok()
            .filter(super::asuser::Output::success)
            .map(|o| o.stdout)
    }

    /// Stop everything of `sandbox`: the scope or group, the tmux server and every process the
    /// table still shows for it.
    ///
    /// # Errors
    /// [`ProcessError::Survivors`] when processes remain after KILL.
    pub fn stop(
        &self,
        sandbox: &str,
        tmux_socket: &Path,
        scope: Option<&Scope>,
    ) -> Result<Vec<u32>, ProcessError> {
        let runtime = tmux_socket
            .parent()
            .filter(|dir| !dir.as_os_str().is_empty());
        let entries = self.table(sandbox)?;
        let leader = self.leader_of(sandbox, &entries);
        let mut roots: Vec<u32> = leader.into_iter().collect();
        // The tmux server detaches into its own session: take its pid and its panes now.
        if self.exec.exists(tmux_socket) {
            for q in [
                &["display-message", "-p", "#{pid}"][..],
                &["list-panes", "-a", "-F", "#{pane_pid}"][..],
            ] {
                if let Some(text) = self.tmux(tmux_socket, q) {
                    roots.extend(text.lines().filter_map(|l| l.trim().parse::<u32>().ok()));
                }
            }
        }
        let mut victims = reachable(&entries, &roots);
        if let Some(scope) = scope {
            let _ = self.exec.run(
                &Invocation::new(
                    "systemctl",
                    &["--user", "stop", &format!("{}.scope", scope.unit)],
                )
                .with_env(scope.env.clone()),
            );
        }
        if let Some(l) = leader {
            self.signal_group("TERM", l);
        }
        if self.exec.exists(tmux_socket) {
            let _ = self.tmux(tmux_socket, &["kill-server"]);
        }
        for pid in &victims {
            self.signal("TERM", *pid);
        }
        let mut remaining = self.wait_gone(sandbox, &roots, runtime, self.grace)?;
        if !remaining.is_empty() {
            for pid in &remaining {
                self.signal("KILL", *pid);
            }
            remaining = self.wait_gone(sandbox, &roots, runtime, Duration::from_secs(2))?;
        }
        self.reap();
        if !remaining.is_empty() {
            return Err(ProcessError::Survivors(remaining));
        }
        let _ = std::fs::remove_file(self.pid_file(sandbox));
        victims.sort_unstable();
        Ok(victims)
    }

    /// Waits until no process of `sandbox` is left, at most `limit`; returns those that are.
    ///
    /// The last look is for what tmux started while it was being stopped: its recorder is then
    /// nobody's child, macOS does not show its tag, and it may wait for ever to open a pipe in
    /// the `runtime` directory. Only its command line tells whose it is. An eject of the volume
    /// would wait for it, and with it every other disk image of the Mac.
    fn wait_gone(
        &self,
        sandbox: &str,
        roots: &[u32],
        runtime: Option<&Path>,
        limit: Duration,
    ) -> Result<Vec<u32>, ProcessError> {
        let deadline = Instant::now() + limit;
        loop {
            self.reap();
            let mut left = reachable(&self.table(sandbox)?, roots);
            if left.is_empty()
                && let Some(dir) = runtime
            {
                left = self.scan.orphans_in(dir)?;
                for pid in &left {
                    self.signal("TERM", *pid);
                }
            }
            if left.is_empty() || Instant::now() >= deadline {
                return Ok(left);
            }
            std::thread::sleep(Duration::from_millis(100));
        }
    }
}

/// The `PATH` tmux is run with: the usual system directories and the common package prefixes.
fn tmux_path() -> String {
    "/usr/local/bin:/opt/homebrew/bin:/usr/bin:/bin".to_owned()
}
