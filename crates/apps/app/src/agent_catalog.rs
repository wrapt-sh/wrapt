//! The agents' own model listings on this computer (OS5b-1, plan
//! `2026-12-10-threads-model-picker-providers` D1): the Threads port
//! [`AgentCatalogSource`] for a server that runs where the host-worktree runner runs its threads
//! (the desktop app, `wrapt server run --no-docker`).
//!
//! It is available only where the managed local runner's toolchain bundle resolves on this
//! machine; a container server has none, and every thread there uses the image catalog. A listing
//! runs `<node> <toolchain>/agent-driver/src/main.ts --catalog <agent>`, where `<node>` is the
//! bundle's own `node/bin/node` when it has one, else `node` on the `PATH` the managed local
//! runner's child gets ([`crate::local_runner::doctor_env`]). These are the binaries a worktree
//! thread runs.
//!
//! Every run goes through a [`CatalogExecutor`], so tests inject fakes. The real one
//! ([`ProcessCatalogExecutor`]) never uses a shell: a fixed argument vector, an environment
//! cleared to `PATH`, a fresh `HOME` and `TMPDIR` (removed afterwards), `LANG` and the
//! `WRAPT_*_BINARY` paths found on that `PATH`, so no credential of the server's environment
//! reaches the CLI; stdin closed, stderr dropped, a 60-second timeout, `kill_on_drop` and at most
//! 256 KiB of output. Nothing it reads is logged.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use wrapt_host_toolchain::{asuser::DirectUser, toolchain};
use wrapt_threads::agent_catalog::{AgentCatalogSource, CatalogOutcome};
use wrapt_threads_api::ThreadAgent;

use crate::local_runner::{EnvSpec, doctor_env};

/// How long one listing may run.
pub const CATALOG_TIMEOUT: Duration = Duration::from_secs(60);
/// The most output read from one listing.
pub const CATALOG_MAX_OUTPUT: usize = 256 * 1024;

/// One listing's command: the program, its argument vector and its whole environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogCommand {
    /// The program (`node`).
    pub program: PathBuf,
    /// Its arguments.
    pub args: Vec<String>,
    /// The whole environment; nothing else is inherited.
    pub env: Vec<(String, String)>,
}

/// What one run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogRun {
    /// It ended and printed this on stdout.
    Output(Vec<u8>),
    /// The program could not be started.
    NotStarted,
    /// It ran past the timeout and was ended.
    TimedOut,
    /// It printed more than the cap and was ended.
    TooLarge,
    /// Its output could not be read.
    Failed,
}

/// Runs a catalog command.
#[async_trait]
pub trait CatalogExecutor: Send + Sync {
    /// Runs `command` to its end, within the executor's limits.
    async fn run(&self, command: &CatalogCommand) -> CatalogRun;
}

/// The real [`CatalogExecutor`]: `tokio::process::Command`, never a shell.
#[derive(Debug, Clone)]
pub struct ProcessCatalogExecutor {
    timeout: Duration,
    max_output: usize,
}

impl ProcessCatalogExecutor {
    /// The production limits: 60 seconds, 256 KiB.
    #[must_use]
    pub const fn new() -> Self {
        Self::with_limits(CATALOG_TIMEOUT, CATALOG_MAX_OUTPUT)
    }

    /// Other limits (tests use small ones).
    #[must_use]
    pub const fn with_limits(timeout: Duration, max_output: usize) -> Self {
        Self {
            timeout,
            max_output,
        }
    }
}

impl Default for ProcessCatalogExecutor {
    fn default() -> Self {
        Self::new()
    }
}

#[async_trait]
impl CatalogExecutor for ProcessCatalogExecutor {
    async fn run(&self, command: &CatalogCommand) -> CatalogRun {
        let mut process = Command::new(&command.program);
        process
            .args(&command.args)
            .env_clear()
            .envs(command.env.iter().map(|(k, v)| (k.as_str(), v.as_str())))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let Ok(mut child) = process.spawn() else {
            return CatalogRun::NotStarted;
        };
        let Some(stdout) = child.stdout.take() else {
            return CatalogRun::Failed;
        };
        let cap = self.max_output;
        let work = async move {
            let mut buf = Vec::with_capacity(1024);
            let mut limited = stdout.take(u64::try_from(cap).unwrap_or(u64::MAX).saturating_add(1));
            if limited.read_to_end(&mut buf).await.is_err() {
                return CatalogRun::Failed;
            }
            // Past the cap the child is ended (`kill_on_drop`) when this future drops it.
            if buf.len() > cap {
                return CatalogRun::TooLarge;
            }
            drop(limited);
            let _ = child.wait().await;
            CatalogRun::Output(buf)
        };
        // On a timeout the future, and with it the child, is dropped: `kill_on_drop` ends it.
        tokio::time::timeout(self.timeout, work)
            .await
            .unwrap_or(CatalogRun::TimedOut)
    }
}

/// The agent CLIs and the variable the driver reads each one's path from.
const BINARIES: [(&str, &str); 3] = [
    ("claude", "WRAPT_CLAUDE_BINARY"),
    ("codex", "WRAPT_CODEX_BINARY"),
    ("opencode", "WRAPT_OPENCODE_BINARY"),
];

/// The `PATH` the managed local runner's child gets.
fn child_path(spec: &EnvSpec) -> String {
    doctor_env(spec)
        .into_iter()
        .find(|(k, _)| k == "PATH")
        .map(|(_, v)| v)
        .unwrap_or_default()
}

/// The toolchain bundle, when it resolves on this machine.
fn bundle(spec: &EnvSpec) -> Option<toolchain::Toolchain> {
    spec.toolchain_dir
        .as_deref()
        .and_then(|dir| toolchain::resolve(dir).ok())
}

/// The listing's environment: `PATH`, `HOME`, `TMPDIR`, `LANG` and the agent CLIs found on `PATH`.
/// Nothing of the server's own environment besides these.
#[must_use]
pub fn catalog_env(
    path: &str,
    home: &Path,
    tmp: &Path,
    lang: Option<&str>,
) -> Vec<(String, String)> {
    let mut env = vec![
        ("PATH".to_owned(), path.to_owned()),
        ("HOME".to_owned(), home.display().to_string()),
        ("TMPDIR".to_owned(), tmp.display().to_string()),
    ];
    if let Some(lang) = lang.filter(|l| !l.is_empty()) {
        env.push(("LANG".to_owned(), lang.to_owned()));
    }
    for (tool, var) in BINARIES {
        if let Some(found) = toolchain::find_in_path(tool, path) {
            env.push((var.to_owned(), found.display().to_string()));
        }
    }
    env
}

/// Reads the catalog mode's line for `agent`: the last non-empty line of the output.
#[must_use]
pub fn parse_line(agent: ThreadAgent, output: &[u8]) -> CatalogOutcome {
    let text = String::from_utf8_lossy(output);
    let Some(line) = text.lines().map(str::trim).rfind(|l| !l.is_empty()) else {
        return CatalogOutcome::Failed(format!("{} printed no listing", agent.as_str()));
    };
    let Ok(value) = serde_json::from_str::<Value>(line) else {
        return CatalogOutcome::Failed(format!("{} printed a malformed listing", agent.as_str()));
    };
    if value.get("v").and_then(Value::as_u64) != Some(1)
        || value.get("agent").and_then(Value::as_str) != Some(agent.as_str())
    {
        return CatalogOutcome::Failed(format!(
            "{} printed a listing of another version or agent",
            agent.as_str()
        ));
    }
    match value.get("error") {
        None | Some(Value::Null) => CatalogOutcome::Listed(value),
        Some(error) => {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("the listing failed")
                .to_owned();
            if error.get("code").and_then(Value::as_str) == Some("cli_not_found") {
                CatalogOutcome::CliNotFound(message)
            } else {
                CatalogOutcome::Failed(message)
            }
        }
    }
}

/// A fresh private directory (0700) with a `tmp` inside, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(root: &Path) -> std::io::Result<Self> {
        use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
        let dir = root.join(format!("wrapt-catalog-{}", uuid::Uuid::now_v7().simple()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir)?;
        let scratch = Self(dir);
        std::fs::set_permissions(&scratch.0, std::fs::Permissions::from_mode(0o700))?;
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(scratch.tmp())?;
        Ok(scratch)
    }

    fn home(&self) -> &Path {
        &self.0
    }

    fn tmp(&self) -> PathBuf {
        self.0.join("tmp")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The server's [`AgentCatalogSource`]: the agent driver's catalog mode with the managed local
/// runner's toolchain and `PATH`, resolved again at every listing.
pub struct HostCatalogSource {
    spec: Arc<dyn Fn() -> EnvSpec + Send + Sync>,
    exec: Arc<dyn CatalogExecutor>,
    scratch_root: PathBuf,
}

impl std::fmt::Debug for HostCatalogSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostCatalogSource").finish_non_exhaustive()
    }
}

impl HostCatalogSource {
    /// A source over the child environment `spec` resolves, running through `exec`, with fresh
    /// directories under `scratch_root`.
    #[must_use]
    pub fn new(
        spec: Arc<dyn Fn() -> EnvSpec + Send + Sync>,
        exec: Arc<dyn CatalogExecutor>,
        scratch_root: PathBuf,
    ) -> Self {
        Self {
            spec,
            exec,
            scratch_root,
        }
    }

    /// The command that lists `agent`, given the bundle's driver, the program and the
    /// environment.
    #[must_use]
    pub fn command(
        node: PathBuf,
        driver: &Path,
        agent: ThreadAgent,
        env: Vec<(String, String)>,
    ) -> CatalogCommand {
        let mut args = vec![
            driver.display().to_string(),
            "--catalog".to_owned(),
            agent.as_str().to_owned(),
        ];
        // This computer's own models too (OS5d-1 D1). The image's catalog is listed without it.
        if agent == ThreadAgent::Opencode {
            args.push("--local".to_owned());
        }
        CatalogCommand {
            program: node,
            args,
            env,
        }
    }
}

#[async_trait]
impl AgentCatalogSource for HostCatalogSource {
    async fn available(&self) -> bool {
        bundle(&(self.spec)()).is_some()
    }

    async fn list(&self, agent: ThreadAgent) -> CatalogOutcome {
        let spec = (self.spec)();
        let Some(bundle) = bundle(&spec) else {
            return CatalogOutcome::Unavailable;
        };
        let path = child_path(&spec);
        let own_node = bundle.root.join("node/bin/node");
        let node = if own_node.is_file() {
            own_node
        } else if let Some(found) = toolchain::find_in_path("node", &path) {
            found
        } else {
            return CatalogOutcome::Failed("node is not installed on this computer".to_owned());
        };
        let Ok(scratch) = Scratch::new(&self.scratch_root) else {
            return CatalogOutcome::Failed("no temporary directory could be made".to_owned());
        };
        let mut env = catalog_env(
            &path,
            scratch.home(),
            &scratch.tmp(),
            spec.parent_env.get("LANG").map(String::as_str),
        );
        // The copy a thread on this computer runs (ADR-0118, amendment 2026-12-20).
        if agent == ThreadAgent::Claude {
            let (asked, with) = (Instant::now(), env.clone());
            // Gone when this listing is given up: then the question ends too.
            let listing = Arc::new(());
            let waiting = Arc::downgrade(&listing);
            let claude = tokio::task::spawn_blocking(move || {
                toolchain::claude_for_threads(&DirectUser, &path, &with, &|| {
                    waiting.strong_count() > 0 && asked.elapsed() < toolchain::CLAUDE_ANSWER_LIMIT
                })
            })
            .await
            .unwrap_or_default();
            drop(listing);
            if let Some(reason) = claude.unusable {
                return CatalogOutcome::Failed(reason);
            }
            if let Some(binary) = claude.binary {
                let binary = binary.display().to_string();
                for (_, value) in env.iter_mut().filter(|(k, _)| k == "WRAPT_CLAUDE_BINARY") {
                    value.clone_from(&binary);
                }
            }
        }
        let command = Self::command(node, &bundle.driver_main(), agent, env);
        let name = agent.as_str();
        let outcome = match self.exec.run(&command).await {
            CatalogRun::Output(out) => parse_line(agent, &out),
            CatalogRun::NotStarted => {
                CatalogOutcome::Failed("the agent driver could not be started".to_owned())
            }
            CatalogRun::TimedOut => {
                CatalogOutcome::Failed(format!("{name} timed out listing its models"))
            }
            CatalogRun::TooLarge => {
                CatalogOutcome::Failed(format!("{name} printed a listing larger than 256 KiB"))
            }
            CatalogRun::Failed => {
                CatalogOutcome::Failed(format!("{name} listing could not be read"))
            }
        };
        drop(scratch);
        outcome
    }
}

/// The source of this server: the host source over the managed local runner's seam.
#[must_use]
pub fn host_source(p: &crate::Platform) -> Arc<dyn AgentCatalogSource> {
    let local_runner = p.threads.local_runner.clone();
    Arc::new(HostCatalogSource::new(
        Arc::new(move || local_runner.env_spec()),
        Arc::new(ProcessCatalogExecutor::new()),
        std::env::temp_dir(),
    ))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    /// A bundle that `toolchain::resolve` accepts, with `node` and an agent CLI in `bin`.
    fn bundle_dir(root: &Path, own_node: bool) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let dir = root.join("toolchain");
        for d in [
            "hooks",
            "skills/claude",
            "skills/codex",
            "bin",
            "agent-driver/src",
            "path",
        ] {
            std::fs::create_dir_all(dir.join(d)).unwrap();
        }
        std::fs::write(dir.join("VERSION"), "0.0.0-fictional\n").unwrap();
        let exe = |p: PathBuf| {
            std::fs::write(&p, "#!/bin/sh\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        exe(dir.join("bin/wrapt"));
        std::fs::write(dir.join("agent-driver/src/main.ts"), "").unwrap();
        exe(dir.join("path/node"));
        exe(dir.join("path/codex"));
        if own_node {
            std::fs::create_dir_all(dir.join("node/bin")).unwrap();
            exe(dir.join("node/bin/node"));
        }
        dir
    }

    fn spec(toolchain_dir: Option<PathBuf>, path: &Path) -> EnvSpec {
        let parent_env: BTreeMap<String, String> = [
            ("PATH", path.display().to_string()),
            ("HOME", "/Users/fictional".to_owned()),
            ("LANG", "en_US.UTF-8".to_owned()),
            ("USER", "fictional".to_owned()),
            // Never passed on, whatever the server's environment holds.
            ("ANTHROPIC_API_KEY", "sk-ant-api03-fictional-key".to_owned()),
            ("OPENAI_API_KEY", "sk-proj-fictional-key".to_owned()),
            ("CODEX_HOME", "/Users/fictional/.codex".to_owned()),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect();
        EnvSpec {
            sandbox_program: PathBuf::from("wrapt-sandbox"),
            server_config: PathBuf::from("/srv/wrapt/config/default.toml"),
            run_root: PathBuf::from("/srv/wrapt/runner"),
            toolchain_dir,
            parent_env,
            protected_dirs: Vec::new(),
            extra_path: String::new(),
            wp_bin: None,
            rebind_from: "host:fictional".to_owned(),
        }
    }

    /// Records the command and answers what it was told.
    struct FakeExec {
        answer: Mutex<CatalogRun>,
        seen: Mutex<Vec<(CatalogCommand, bool)>>,
    }

    impl FakeExec {
        fn answering(answer: CatalogRun) -> Arc<Self> {
            Arc::new(Self {
                answer: Mutex::new(answer),
                seen: Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait]
    impl CatalogExecutor for FakeExec {
        async fn run(&self, command: &CatalogCommand) -> CatalogRun {
            let home = command
                .env
                .iter()
                .find(|(k, _)| k == "HOME")
                .map(|(_, v)| PathBuf::from(v))
                .unwrap();
            self.seen
                .lock()
                .unwrap()
                .push((command.clone(), home.join("tmp").is_dir()));
            self.answer.lock().unwrap().clone()
        }
    }

    fn source(spec: EnvSpec, exec: Arc<FakeExec>, scratch: &Path) -> HostCatalogSource {
        HostCatalogSource::new(Arc::new(move || spec.clone()), exec, scratch.to_path_buf())
    }

    fn line(value: &Value) -> CatalogRun {
        CatalogRun::Output(format!("{value}\n").into_bytes())
    }

    #[tokio::test]
    async fn a_listing_runs_the_drivers_catalog_mode_with_a_cleared_environment() {
        let root = tempfile::tempdir().unwrap();
        let dir = bundle_dir(root.path(), false);
        let scratch = root.path().join("scratch");
        std::fs::create_dir_all(&scratch).unwrap();
        let listing = json!({"v": 1, "agent": "codex", "version": "0.163.0",
            "default_model": "gpt-6.1-sol", "models": [{"id": "gpt-6.1-sol", "label": "GPT-6.1-Sol",
            "efforts": ["low"], "default_effort": "low", "fast": false}]});
        let exec = FakeExec::answering(line(&listing));
        let src = source(
            spec(Some(dir.clone()), &dir.join("path")),
            exec.clone(),
            &scratch,
        );
        assert!(src.available().await);
        assert_eq!(
            src.list(ThreadAgent::Codex).await,
            CatalogOutcome::Listed(listing)
        );
        let (command, tmp_existed) = exec.seen.lock().unwrap()[0].clone();
        assert_eq!(
            command.program,
            dir.join("path/node"),
            "node on the child's PATH"
        );
        assert_eq!(
            command.args,
            [
                dir.join("agent-driver/src/main.ts").display().to_string(),
                "--catalog".to_owned(),
                "codex".to_owned()
            ]
        );
        // OpenCode's listing also asks for this computer's own models (OS5d-1 D1).
        src.list(ThreadAgent::Opencode).await;
        let opencode = exec.seen.lock().unwrap()[1].0.clone();
        assert_eq!(opencode.args[1..], ["--catalog", "opencode", "--local"]);
        let env: BTreeMap<String, String> = command.env.iter().cloned().collect();
        let keys: Vec<&str> = env.keys().map(String::as_str).collect();
        assert_eq!(
            keys,
            ["HOME", "LANG", "PATH", "TMPDIR", "WRAPT_CODEX_BINARY"]
        );
        assert_eq!(env["PATH"], dir.join("path").display().to_string());
        assert_eq!(env["LANG"], "en_US.UTF-8");
        assert_eq!(
            env["WRAPT_CODEX_BINARY"],
            dir.join("path/codex").display().to_string()
        );
        let home = PathBuf::from(&env["HOME"]);
        assert!(home.starts_with(&scratch), "a fresh HOME, not the server's");
        assert_eq!(PathBuf::from(&env["TMPDIR"]), home.join("tmp"));
        assert!(tmp_existed);
        assert!(!home.exists(), "removed after the listing");
        assert!(
            !command.env.iter().any(|(k, v)| k.contains("KEY")
                || v.contains("fictional-key")
                || k == "CODEX_HOME"),
            "{:?}",
            command.env
        );
    }

    /// ADR-0118, amendment 2026-12-20: the models are those of the Claude Code a thread will run, not
    /// of an older copy that comes first on the `PATH`.
    #[tokio::test]
    async fn claudes_listing_runs_the_copy_a_thread_runs() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = bundle_dir(root.path(), true);
        let claude = |folder: &str, answer: &str| {
            let path = root.path().join(folder).join("claude");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("#!/bin/sh\necho \"{answer}\" >&2\nexit 1\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let old = claude("old", "error: unknown option '$1'");
        let pinned = claude("pinned", "Error: $1 must be an absolute local path");
        let folder = |p: &Path| p.parent().unwrap().display().to_string();
        let exec = FakeExec::answering(CatalogRun::Output(Vec::new()));

        let both = PathBuf::from(format!("{}:{}", folder(&old), folder(&pinned)));
        let src = source(spec(Some(dir.clone()), &both), exec.clone(), root.path());
        src.list(ThreadAgent::Claude).await;
        let env: BTreeMap<_, _> = exec.seen.lock().unwrap()[0].0.env.iter().cloned().collect();
        assert_eq!(env["WRAPT_CLAUDE_BINARY"], pinned.display().to_string());

        let only_old = PathBuf::from(folder(&old));
        let src = source(spec(Some(dir), &only_old), exec.clone(), root.path());
        let CatalogOutcome::Failed(reason) = src.list(ThreadAgent::Claude).await else {
            panic!("an old Claude has no listing");
        };
        assert!(reason.contains("claude update"), "{reason}");
        assert_eq!(exec.seen.lock().unwrap().len(), 1, "the driver was not run");
    }

    /// A look that is given up (the server stops, or nobody waits) leaves no Claude behind that does
    /// not answer.
    #[tokio::test]
    async fn a_claude_that_hangs_ends_with_the_listing_that_asked_it() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let dir = bundle_dir(root.path(), true);
        let (claude, pid) = (root.path().join("claude"), root.path().join("pid"));
        std::fs::write(
            &claude,
            format!("#!/bin/sh\necho $$ > '{}'\n/bin/sleep 60\n", pid.display()),
        )
        .unwrap();
        std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
        let exec = FakeExec::answering(CatalogRun::Output(Vec::new()));
        let src = source(spec(Some(dir), root.path()), exec, root.path());
        let alive = |pid: &str| {
            std::process::Command::new("kill")
                .args(["-0", pid])
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        };
        let listing = tokio::spawn(async move { src.list(ThreadAgent::Claude).await });
        let started = async {
            loop {
                match std::fs::read_to_string(&pid) {
                    Ok(text) if text.ends_with('\n') => break text.trim().to_owned(),
                    _ => tokio::time::sleep(Duration::from_millis(20)).await,
                }
            }
        };
        let pid = tokio::time::timeout(Duration::from_secs(20), started)
            .await
            .unwrap();
        assert!(alive(&pid));
        listing.abort();
        for _ in 0..250 {
            if !alive(&pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        std::process::Command::new("kill")
            .arg(&pid)
            .status()
            .unwrap();
        panic!("Claude still runs after the listing was given up");
    }

    #[tokio::test]
    async fn the_bundles_own_node_comes_first_and_no_bundle_means_no_source() {
        let root = tempfile::tempdir().unwrap();
        let dir = bundle_dir(root.path(), true);
        let exec = FakeExec::answering(CatalogRun::Output(Vec::new()));
        let src = source(
            spec(Some(dir.clone()), &dir.join("path")),
            exec.clone(),
            root.path(),
        );
        src.list(ThreadAgent::Claude).await;
        assert_eq!(
            exec.seen.lock().unwrap()[0].0.program,
            dir.join("node/bin/node")
        );
        let none = source(spec(None, &dir.join("path")), exec.clone(), root.path());
        assert!(!none.available().await);
        assert_eq!(
            none.list(ThreadAgent::Claude).await,
            CatalogOutcome::Unavailable
        );
        let broken = root.path().join("not-a-bundle");
        std::fs::create_dir_all(&broken).unwrap();
        let none = source(
            spec(Some(broken), &dir.join("path")),
            exec.clone(),
            root.path(),
        );
        assert!(!none.available().await);
        assert_eq!(
            exec.seen.lock().unwrap().len(),
            1,
            "nothing ran without a bundle"
        );
        // Without node anywhere the listing fails without running.
        let bare = bundle_dir(&root.path().join("bare"), false);
        std::fs::remove_file(bare.join("path/node")).unwrap();
        let src = source(
            spec(Some(bare.clone()), &bare.join("path")),
            exec.clone(),
            root.path(),
        );
        assert!(matches!(
            src.list(ThreadAgent::Codex).await,
            CatalogOutcome::Failed(_)
        ));
        assert_eq!(exec.seen.lock().unwrap().len(), 1);
    }

    #[test]
    fn the_line_is_parsed_into_a_listing_a_missing_cli_or_a_failure() {
        let ok = json!({"v": 1, "agent": "claude", "models": []});
        assert_eq!(
            parse_line(ThreadAgent::Claude, format!("noise\n{ok}\n\n").as_bytes()),
            CatalogOutcome::Listed(ok)
        );
        let missing = json!({"v": 1, "agent": "claude", "error": {"code": "cli_not_found", "message": "claude is not installed on this computer"}});
        assert_eq!(
            parse_line(ThreadAgent::Claude, missing.to_string().as_bytes()),
            CatalogOutcome::CliNotFound("claude is not installed on this computer".to_owned())
        );
        let failed = json!({"v": 1, "agent": "claude", "error": {"code": "failed", "message": "claude timed out listing its models"}});
        assert_eq!(
            parse_line(ThreadAgent::Claude, failed.to_string().as_bytes()),
            CatalogOutcome::Failed("claude timed out listing its models".to_owned())
        );
        for bad in [
            String::new(),
            "not json".to_owned(),
            json!({"v": 2, "agent": "claude", "models": []}).to_string(),
            json!({"v": 1, "agent": "codex", "models": []}).to_string(),
        ] {
            assert!(
                matches!(
                    parse_line(ThreadAgent::Claude, bad.as_bytes()),
                    CatalogOutcome::Failed(_)
                ),
                "{bad}"
            );
        }
    }

    #[tokio::test]
    async fn a_run_that_cannot_start_times_out_or_prints_too_much_is_a_failure() {
        let root = tempfile::tempdir().unwrap();
        let dir = bundle_dir(root.path(), false);
        for (run, words) in [
            (CatalogRun::NotStarted, "could not be started"),
            (CatalogRun::TimedOut, "timed out"),
            (CatalogRun::TooLarge, "larger than 256 KiB"),
            (CatalogRun::Failed, "could not be read"),
        ] {
            let exec = FakeExec::answering(run);
            let src = source(
                spec(Some(dir.clone()), &dir.join("path")),
                exec,
                root.path(),
            );
            match src.list(ThreadAgent::Opencode).await {
                CatalogOutcome::Failed(message) => assert!(message.contains(words), "{message}"),
                other => panic!("{other:?}"),
            }
        }
    }

    fn system_tool(name: &str) -> PathBuf {
        toolchain::find_in_path(name, "/bin:/usr/bin").unwrap()
    }

    #[tokio::test]
    async fn the_process_executor_ends_a_run_at_the_timeout() {
        let exec = ProcessCatalogExecutor::with_limits(Duration::from_millis(200), 1024);
        let started = std::time::Instant::now();
        let run = exec
            .run(&CatalogCommand {
                program: system_tool("sleep"),
                args: vec!["5".to_owned()],
                env: Vec::new(),
            })
            .await;
        assert_eq!(run, CatalogRun::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[tokio::test]
    async fn the_process_executor_caps_the_output_and_reads_a_short_one() {
        let exec = ProcessCatalogExecutor::with_limits(Duration::from_secs(10), 1024);
        let run = exec
            .run(&CatalogCommand {
                program: system_tool("yes"),
                args: Vec::new(),
                env: Vec::new(),
            })
            .await;
        assert_eq!(run, CatalogRun::TooLarge);
        let run = exec
            .run(&CatalogCommand {
                program: system_tool("echo"),
                args: vec!["one line".to_owned()],
                env: Vec::new(),
            })
            .await;
        assert_eq!(run, CatalogRun::Output(b"one line\n".to_vec()));
        let run = exec
            .run(&CatalogCommand {
                program: PathBuf::from("/nonexistent/fictional-node"),
                args: Vec::new(),
                env: Vec::new(),
            })
            .await;
        assert_eq!(run, CatalogRun::NotStarted);
    }

    #[tokio::test]
    async fn the_process_executor_passes_only_the_given_environment() {
        let exec = ProcessCatalogExecutor::with_limits(Duration::from_secs(10), 4096);
        let run = exec
            .run(&CatalogCommand {
                program: system_tool("env"),
                args: Vec::new(),
                env: vec![("PATH".to_owned(), "/bin:/usr/bin".to_owned())],
            })
            .await;
        let CatalogRun::Output(out) = run else {
            panic!("{run:?}");
        };
        assert_eq!(String::from_utf8(out).unwrap(), "PATH=/bin:/usr/bin\n");
    }
}
