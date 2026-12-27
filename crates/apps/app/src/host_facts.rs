//! The host facts behind the environment check (OV1 A3, ADR-0123): which tools the machine has,
//! whether the server runs in a container or as root, and whether a Docker daemon answers.
//!
//! Every run goes through an [`Executor`] and every file or variable read through a [`HostFs`], so
//! tests inject fakes. The real executor ([`ProcessExecutor`]) never uses a shell: a fixed
//! argument vector, an environment cleared to `PATH` and `HOME`, a timeout, `kill_on_drop`, at
//! most 4 KiB of output. Nothing it reads is logged.

use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::sync::Mutex;
use wrapt_shell::{DockerDaemonView, ToolState, ToolsView};

/// How long one run may take.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
/// How long a tool snapshot is reused.
pub const TOOL_TTL: Duration = Duration::from_secs(30);
/// The most output read from one run.
pub const MAX_OUTPUT: usize = 4096;
/// The longest version string kept.
pub const MAX_VERSION: usize = 64;
/// The Docker daemon label that marks a Threads VM (as `LocalProvider::connect` requires).
const THREADS_VM_LABEL: &str = "harness.threads-vm=true";

/// What one run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Run {
    /// It started, exited successfully (or was cut after filling the output limit) and printed
    /// this on stdout (at most [`MAX_OUTPUT`] bytes).
    Done(String),
    /// It could not start, exited unsuccessfully or ran past the timeout.
    Unavailable,
}

/// Runs a program with a fixed argument vector.
#[async_trait]
pub trait Executor: Send + Sync {
    /// Runs `program` with `args`.
    async fn run(&self, program: &str, args: &[&str]) -> Run;
}

/// What the host looks like: files, variables, the operating system.
pub trait HostFs: Send + Sync {
    /// The operating system (`std::env::consts::OS`).
    fn os(&self) -> String;
    /// The CPU architecture (`std::env::consts::ARCH`).
    fn arch(&self) -> String;
    /// Whether the path exists.
    fn exists(&self, path: &str) -> bool;
    /// The text of a file.
    ///
    /// # Errors
    /// The read error.
    fn read_to_string(&self, path: &str) -> io::Result<String>;
    /// An environment variable of this process.
    fn env_var(&self, name: &str) -> Option<String>;
}

/// The real [`Executor`]: `tokio::process::Command`, never a shell.
#[derive(Debug, Clone)]
pub struct ProcessExecutor {
    timeout: Duration,
}

impl ProcessExecutor {
    /// An executor with the production timeout.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_timeout(PROBE_TIMEOUT)
    }

    /// An executor with a different timeout (tests use a short one).
    #[must_use]
    pub const fn with_timeout(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl Default for ProcessExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl Executor for ProcessExecutor {
    async fn run(&self, program: &str, args: &[&str]) -> Run {
        let mut command = Command::new(program);
        command
            .args(args)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        for name in ["PATH", "HOME"] {
            if let Some(value) = std::env::var_os(name) {
                command.env(name, value);
            }
        }
        let Ok(mut child) = command.spawn() else {
            return Run::Unavailable;
        };
        let Some(stdout) = child.stdout.take() else {
            return Run::Unavailable;
        };
        let work = async move {
            let mut buf = Vec::with_capacity(256);
            let mut limited = stdout.take(MAX_OUTPUT as u64);
            if limited.read_to_end(&mut buf).await.is_err() {
                return Run::Unavailable;
            }
            // Dropping the pipe (inside `limited`) lets a chatty child end on a broken pipe; a
            // full buffer counts as output, whatever the child does next.
            let full = buf.len() >= MAX_OUTPUT;
            drop(limited);
            if full {
                return Run::Done(String::from_utf8_lossy(&buf).into_owned());
            }
            match child.wait().await {
                Ok(status) if status.success() => {
                    Run::Done(String::from_utf8_lossy(&buf).into_owned())
                }
                _ => Run::Unavailable,
            }
        };
        // On a timeout the future, and with it the child, is dropped: `kill_on_drop` ends it.
        tokio::time::timeout(self.timeout, work)
            .await
            .unwrap_or(Run::Unavailable)
    }
}

/// The real [`HostFs`].
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemHost;

impl HostFs for SystemHost {
    fn os(&self) -> String {
        std::env::consts::OS.to_owned()
    }

    fn arch(&self) -> String {
        std::env::consts::ARCH.to_owned()
    }

    fn exists(&self, path: &str) -> bool {
        Path::new(path).exists()
    }

    fn read_to_string(&self, path: &str) -> io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn env_var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// The tools and the Docker daemon, probed together and cached together.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolFacts {
    /// The tools.
    pub tools: ToolsView,
    /// The Docker daemon.
    pub docker_daemon: DockerDaemonView,
}

/// The host facts: the tool probes (cached) and the container and root checks (per request).
pub struct HostFacts {
    exec: Arc<dyn Executor>,
    fs: Arc<dyn HostFs>,
    ttl: Duration,
    cache: Mutex<Option<(Instant, ToolFacts)>>,
    hv_cache: Mutex<Option<(Instant, bool)>>,
}

impl std::fmt::Debug for HostFacts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostFacts")
            .field("ttl", &self.ttl)
            .finish_non_exhaustive()
    }
}

impl HostFacts {
    /// Facts over an executor and a host, with the production cache time.
    #[must_use]
    pub fn new(exec: Arc<dyn Executor>, fs: Arc<dyn HostFs>) -> Self {
        Self::with_ttl(exec, fs, TOOL_TTL)
    }

    /// As [`Self::new`] with another cache time (tests).
    #[must_use]
    pub fn with_ttl(exec: Arc<dyn Executor>, fs: Arc<dyn HostFs>, ttl: Duration) -> Self {
        Self {
            exec,
            fs,
            ttl,
            cache: Mutex::new(None),
            hv_cache: Mutex::new(None),
        }
    }

    /// The real machine.
    #[must_use]
    pub fn system() -> Self {
        Self::new(Arc::new(ProcessExecutor::new()), Arc::new(SystemHost))
    }

    /// The operating system.
    #[must_use]
    pub fn os(&self) -> String {
        self.fs.os()
    }

    /// The CPU architecture.
    #[must_use]
    pub fn arch(&self) -> String {
        self.fs.arch()
    }

    /// Whether the path exists on the host.
    #[must_use]
    pub fn exists(&self, path: &str) -> bool {
        self.fs.exists(path)
    }

    /// Whether this Mac can run virtual machines: `sysctl -n kern.hv_support` prints `1`. A probe
    /// that fails counts as no. Cached for the same time as the tool probes.
    pub async fn hv_support(&self) -> bool {
        let mut cache = self.hv_cache.lock().await;
        if let Some((at, answer)) = cache.as_ref()
            && at.elapsed() < self.ttl
        {
            return *answer;
        }
        let answer = matches!(
            self.exec.run("sysctl", &["-n", "kern.hv_support"]).await,
            Run::Done(out) if out.trim() == "1"
        );
        *cache = Some((Instant::now(), answer));
        answer
    }

    /// Whether this process runs as root: the effective uid from `id -u` (no shell, fixed
    /// argv). Fails closed: a run that fails or prints anything but a plain number counts as
    /// root.
    pub async fn is_root(&self) -> bool {
        match self.exec.run("id", &["-u"]).await {
            Run::Done(out) => out.trim().parse::<u32>().map_or(true, |uid| uid == 0),
            Run::Unavailable => true,
        }
    }

    /// Whether the server runs in a container: `Some(true)` when a marker is present, `Some(false)`
    /// only with positive evidence of a native root. The markers: `/.dockerenv`,
    /// `/run/.containerenv`, `KUBERNETES_SERVICE_HOST`, and a runtime named in `/proc/1/cgroup`.
    /// On Linux the root mount of `/proc/self/mountinfo` must also be found and must not be
    /// `overlay`; unreadable or without a root line counts as a container (fail closed).
    #[must_use]
    pub fn in_container(&self) -> Option<bool> {
        if self.fs.exists("/.dockerenv")
            || self.fs.exists("/run/.containerenv")
            || self
                .fs
                .env_var("KUBERNETES_SERVICE_HOST")
                .is_some_and(|v| !v.is_empty())
        {
            return Some(true);
        }
        if self.fs.os() != "linux" {
            return Some(false);
        }
        if let Ok(cgroup) = self.fs.read_to_string("/proc/1/cgroup")
            && ["docker", "containerd", "kubepods", "libpod", "crio", "lxc"]
                .iter()
                .any(|runtime| cgroup.contains(runtime))
        {
            return Some(true);
        }
        let native = self
            .fs
            .read_to_string("/proc/self/mountinfo")
            .ok()
            .and_then(|info| root_fs_type(&info))
            .is_some_and(|fstype| fstype != "overlay");
        Some(!native)
    }

    /// The tools and the Docker daemon. A snapshot younger than the cache time is reused; a call
    /// that finds none probes, and a concurrent call waits for it.
    pub async fn tools(&self) -> ToolFacts {
        let mut cache = self.cache.lock().await;
        if let Some((at, facts)) = cache.as_ref()
            && at.elapsed() < self.ttl
        {
            return facts.clone();
        }
        let facts = self.probe().await;
        *cache = Some((Instant::now(), facts.clone()));
        facts
    }

    /// Asks a tool for its version with its own fixed argument: `tmux` only knows `-V`.
    async fn version(&self, tool: &str) -> ToolState {
        let arg = if tool == "tmux" { "-V" } else { "--version" };
        match self.exec.run(tool, &[arg]).await {
            Run::Done(out) => ToolState {
                found: true,
                version: first_line(&out),
            },
            Run::Unavailable => ToolState::default(),
        }
    }

    async fn probe(&self) -> ToolFacts {
        let (git, tmux, node, claude, codex, opencode, limactl, docker) = tokio::join!(
            self.version("git"),
            self.version("tmux"),
            self.version("node"),
            self.version("claude"),
            self.version("codex"),
            self.version("opencode"),
            self.version("limactl"),
            self.version("docker"),
        );
        let docker_daemon = if docker.found {
            self.daemon().await
        } else {
            DockerDaemonView::default()
        };
        ToolFacts {
            tools: ToolsView {
                git,
                tmux,
                node,
                claude,
                codex,
                opencode,
                limactl,
                docker,
            },
            docker_daemon,
        }
    }

    async fn daemon(&self) -> DockerDaemonView {
        let version = self
            .exec
            .run("docker", &["version", "--format", "{{.Server.Version}}"])
            .await;
        if !matches!(&version, Run::Done(out) if !out.trim().is_empty()) {
            return DockerDaemonView::default();
        }
        let threads_vm = match self
            .exec
            .run("docker", &["info", "--format", "{{json .Labels}}"])
            .await
        {
            Run::Done(out) => serde_json::from_str::<Vec<String>>(out.trim())
                .is_ok_and(|labels| labels.iter().any(|l| l == THREADS_VM_LABEL)),
            Run::Unavailable => false,
        };
        DockerDaemonView {
            reachable: true,
            threads_vm,
        }
    }
}

/// The filesystem type of the `/` mount in `/proc/self/mountinfo` text: the field after the
/// ` - ` separator of the line whose mount point (5th field) is `/`. The last such line wins
/// (a later mount hides an earlier one).
fn root_fs_type(info: &str) -> Option<String> {
    info.lines()
        .filter_map(|line| {
            let (head, tail) = line.split_once(" - ")?;
            if head.split_whitespace().nth(4)? != "/" {
                return None;
            }
            tail.split_whitespace().next().map(str::to_owned)
        })
        .next_back()
}

/// The first non-empty line, at most [`MAX_VERSION`] characters.
fn first_line(out: &str) -> Option<String> {
    out.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .map(|l| l.chars().take(MAX_VERSION).collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// Answers by `program args` and records every argv.
    #[derive(Default)]
    struct Rec {
        answers: std::sync::Mutex<BTreeMap<String, Run>>,
        calls: std::sync::Mutex<Vec<Vec<String>>>,
    }

    impl Rec {
        fn answer(self, line: &str, run: Run) -> Self {
            self.answers.lock().unwrap().insert(line.to_owned(), run);
            self
        }
    }

    #[async_trait]
    impl Executor for Rec {
        async fn run(&self, program: &str, args: &[&str]) -> Run {
            let argv: Vec<String> = std::iter::once(program)
                .chain(args.iter().copied())
                .map(str::to_owned)
                .collect();
            let line = argv.join(" ");
            self.calls.lock().unwrap().push(argv);
            self.answers
                .lock()
                .unwrap()
                .get(&line)
                .cloned()
                .unwrap_or(Run::Unavailable)
        }
    }

    struct Fs {
        os: &'static str,
        files: BTreeMap<&'static str, &'static str>,
    }

    impl HostFs for Fs {
        fn os(&self) -> String {
            self.os.to_owned()
        }
        fn arch(&self) -> String {
            "x86_64".to_owned()
        }
        fn exists(&self, _: &str) -> bool {
            false
        }
        fn read_to_string(&self, path: &str) -> io::Result<String> {
            self.files
                .get(path)
                .map(|t| (*t).to_owned())
                .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such file"))
        }
        fn env_var(&self, _: &str) -> Option<String> {
            None
        }
    }

    fn done(s: &str) -> Run {
        Run::Done(s.to_owned())
    }

    async fn root_with(answer: Option<Run>) -> (bool, Vec<Vec<String>>) {
        let mut rec = Rec::default();
        if let Some(run) = answer {
            rec = rec.answer("id -u", run);
        }
        let rec = Arc::new(rec);
        let fs = Fs {
            os: "linux",
            files: BTreeMap::new(),
        };
        let host = HostFacts::new(rec.clone(), Arc::new(fs));
        let root = host.is_root().await;
        let calls = rec.calls.lock().unwrap().clone();
        (root, calls)
    }

    #[tokio::test]
    async fn is_root_reads_the_effective_uid_through_id_u_and_fails_closed() {
        let (root, calls) = root_with(Some(done("0\n"))).await;
        assert!(root);
        assert_eq!(calls, vec![vec!["id".to_owned(), "-u".to_owned()]]);
        assert!(!root_with(Some(done("501\n"))).await.0);
        assert!(root_with(None).await.0, "a failed run counts as root");
        assert!(root_with(Some(done("garbage"))).await.0);
        assert!(root_with(Some(done(""))).await.0);
        assert!(root_with(Some(done("-1"))).await.0);
    }

    fn linux(files: &[(&'static str, &'static str)]) -> HostFacts {
        let fs = Fs {
            os: "linux",
            files: files.iter().copied().collect(),
        };
        HostFacts::new(Arc::new(Rec::default()), Arc::new(fs))
    }

    const CGROUP: (&str, &str) = ("/proc/1/cgroup", "0::/init.scope\n");
    const EXT4: &str = "26 1 8:1 / / rw,relatime shared:1 - ext4 /dev/sda1 rw\n\
                        27 26 0:5 / /proc rw - proc proc rw\n";
    const OVERLAY: &str = "26 1 0:40 / / rw,relatime master:1 - overlay overlay rw,lowerdir=/a\n\
                           27 26 0:5 / /proc rw - proc proc rw\n";

    #[test]
    fn in_container_needs_a_native_root_filesystem_on_linux() {
        let host = linux(&[CGROUP, ("/proc/self/mountinfo", EXT4)]);
        assert_eq!(host.in_container(), Some(false));
        let host = linux(&[CGROUP, ("/proc/self/mountinfo", OVERLAY)]);
        assert_eq!(host.in_container(), Some(true));
        // Unreadable or without a root line: no positive evidence, so not native.
        let host = linux(&[CGROUP]);
        assert_ne!(host.in_container(), Some(false));
        let host = linux(&[
            CGROUP,
            (
                "/proc/self/mountinfo",
                "27 26 0:5 / /proc rw - proc proc rw\n",
            ),
        ]);
        assert_ne!(host.in_container(), Some(false));
        let host = linux(&[CGROUP, ("/proc/self/mountinfo", "garbage\n")]);
        assert_ne!(host.in_container(), Some(false));
    }

    #[tokio::test]
    async fn tools_are_probed_with_their_own_flags() {
        let rec = Arc::new(Rec::default().answer("tmux -V", done("tmux 3.4\n")));
        let fs = Fs {
            os: "linux",
            files: BTreeMap::new(),
        };
        let host = HostFacts::new(rec.clone(), Arc::new(fs));
        let facts = host.tools().await;
        assert!(facts.tools.tmux.found, "tmux answers to -V only");
        assert_eq!(facts.tools.tmux.version.as_deref(), Some("tmux 3.4"));
        assert!(!facts.tools.git.found);
        let calls = rec.calls.lock().unwrap().clone();
        for tool in [
            "git", "node", "claude", "codex", "opencode", "limactl", "docker",
        ] {
            assert!(
                calls.contains(&vec![tool.to_owned(), "--version".to_owned()]),
                "{tool}"
            );
        }
        assert!(calls.contains(&vec!["tmux".to_owned(), "-V".to_owned()]));
        assert!(!calls.contains(&vec!["tmux".to_owned(), "--version".to_owned()]));
    }
}
