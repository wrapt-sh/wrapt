//! Generation-scoped start steps (ADR-0051, PRD-04 THR-FR-10/12/13).
//! The `start_agent` step starts the agent through the supervisor, which first checks that the
//! bundled skills the binding names exist (and links them for Codex; see `skills`) and refuses
//! the start otherwise, so a loop run never begins without its skills.
//! Repository commands never expose captured stderr, argv or credential-bearing URLs.

use std::{
    collections::BTreeMap,
    ffi::OsString,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    process::{Output, Stdio},
    sync::Arc,
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{sync::watch, task::JoinSet};

use crate::{
    ConsoleHandles, Error, Settings, agent,
    binding::Binding,
    credentials::GithubAccess,
    driver,
    protocol::RepoSpec,
    socket,
    thread_yaml::{ThreadYaml, quote},
};

/// How long the repository step waits for the credential delivery of its binding generation
/// before it clones anonymously.
const GITHUB_WAIT: Duration = Duration::from_secs(60);

/// Repository cache location; the workspace is settings.data_root/workspace.
#[derive(Clone)]
pub struct Config {
    /// Optional bare mirrors named `<repo-name>.git`.
    pub mirrors_root: PathBuf,
}
impl Default for Config {
    fn default() -> Self {
        Self {
            mirrors_root: "/opt/wrapt/mirrors".into(),
        }
    }
}

/// One root-owned script with a writable status file on tmpfs.
#[derive(Clone)]
pub struct SetupRun {
    /// Script path (0755); never contains resolved secret declarations.
    pub script: PathBuf,
    /// EXIT records, `<run-id> <code>` per line, appended by the script's EXIT trap.
    pub status: PathBuf,
    run_id: String,
    settings: Settings,
}
impl SetupRun {
    /// A run of `script`, whose EXIT trap appends `<run_id> <code>` to `status` (the generated
    /// script does; other runners and tests write their own).
    #[must_use]
    pub fn new(script: PathBuf, status: PathBuf, run_id: &str, settings: Settings) -> Self {
        Self {
            script,
            status,
            run_id: run_id.to_owned(),
            settings,
        }
    }
    /// Direct execution seam for tests; uses G5's root-to-dev helper and a clean environment.
    ///
    /// # Errors
    /// Returns a safe error if dev identity or the public environment cannot be read.
    pub fn command(&self) -> Result<tokio::process::Command, Error> {
        let mut command = driver::dev_command("/bin/sh")
            .map_err(|_| Error::Message("setup identity unavailable".into()))?;
        command
            .arg(&self.script)
            .env_clear()
            .envs(self.environment()?)
            .stdin(Stdio::null())
            .kill_on_drop(true);
        Ok(command)
    }
    /// Read this script's completion, ignoring late writes from a canceled generation.
    ///
    /// # Errors
    /// Returns an error when the status file cannot be read.
    pub async fn exit_code(&self) -> Result<Option<i32>, Error> {
        let text = tokio::fs::read_to_string(&self.status).await?;
        Ok(text
            .lines()
            .filter_map(|line| {
                let (id, code) = line.split_once(' ')?;
                (id == self.run_id).then(|| code.parse().ok()).flatten()
            })
            .next_back())
    }
    fn environment(&self) -> Result<BTreeMap<String, String>, Error> {
        driver::public_environment(&self.settings)
            .map_err(|_| Error::Message("setup environment unavailable".into()))
    }
}

/// Small setup execution boundary; G6 supervises the future independently of agent startup.
pub trait SetupRunner: Send + Sync {
    /// Run until the status file contains an exit code, with no fixed provisioning timeout.
    fn run(&self, run: SetupRun) -> Pin<Box<dyn Future<Output = Result<i32, Error>> + Send + '_>>;
}

/// Production runner: wait for AG4, run the script in its dev-owned setup window (created for the
/// run when missing), poll script status. After a success the window goes; after a failure it
/// stays, as the console's "Setup failed" tab, until the owner closes it (OS5c-3).
pub struct TmuxSetupRunner {
    console: watch::Receiver<Option<ConsoleHandles>>,
}
impl TmuxSetupRunner {
    /// Use the daemon's independently bootstrapped console handles.
    #[must_use]
    pub fn new(console: watch::Receiver<Option<ConsoleHandles>>) -> Self {
        Self { console }
    }
}
impl SetupRunner for TmuxSetupRunner {
    fn run(&self, run: SetupRun) -> Pin<Box<dyn Future<Output = Result<i32, Error>> + Send + '_>> {
        Box::pin(async move {
            let mut console = self.console.clone();
            let console = loop {
                if let Some(console) = console.borrow_and_update().clone() {
                    break console;
                }
                console
                    .changed()
                    .await
                    .map_err(|_| Error::Message("setup console unavailable".into()))?;
            };
            let (tmux, state) = (console.tmux, console.state);
            // The tmux server and this window run as dev through AG4's setpriv boundary.
            // Pass argv directly: no shell interpolation of environment or script paths.
            let mut args: Vec<OsString> = vec!["/usr/bin/env".into(), "-i".into()];
            args.extend(
                run.environment()?
                    .into_iter()
                    .map(|(k, v)| format!("{k}={v}").into()),
            );
            args.extend(["/bin/sh".into(), run.script.clone().into_os_string()]);
            tmux.start_setup(args, &state)
                .await
                .map_err(|_| Error::Message("setup window launch failed".into()))?;
            let code = loop {
                if let Some(code) = run.exit_code().await? {
                    break code;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            };
            if let Err(error) = tmux.finish_setup(code == 0, &state).await {
                tracing::warn!(%error, "setup window not settled");
            }
            Ok(code)
        })
    }
}

/// Owns generation adoption and all background setup futures.
pub struct Service {
    stop: watch::Sender<bool>,
    task: Option<tokio::task::JoinHandle<()>>,
}
impl Service {
    /// Start the production worker with the real G5 supervisor and tmux setup runner.
    #[must_use]
    pub fn start(
        settings: Settings,
        agent: agent::Handle,
        driver: driver::Handle,
        console: watch::Receiver<Option<ConsoleHandles>>,
    ) -> Self {
        Self::start_with_runner(
            settings,
            agent,
            driver,
            Arc::new(TmuxSetupRunner::new(console)),
            Config::default(),
        )
    }
    /// Start with local setup execution and a configurable mirror directory.
    #[must_use]
    pub fn start_with_runner(
        settings: Settings,
        agent: agent::Handle,
        driver: driver::Handle,
        runner: Arc<dyn SetupRunner>,
        config: Config,
    ) -> Self {
        let (stop, mut stopping) = watch::channel(false);
        let mut bindings = agent.subscribe_binding();
        let mut shutdown = agent.subscribe_shutdown();
        let task = tokio::spawn(async move {
            let mut generation = None;
            let mut tasks = JoinSet::new();
            loop {
                let binding = bindings.borrow_and_update().clone();
                if let Some(binding) = binding
                    && generation.is_none_or(|g| binding.fields.generation > g)
                {
                    generation = Some(binding.fields.generation);
                    tasks.abort_all();
                    while tasks.join_next().await.is_some() {}
                    if !*shutdown.borrow_and_update() {
                        tasks.spawn(run_generation(
                            settings.clone(),
                            config.clone(),
                            agent.clone(),
                            driver.clone(),
                            runner.clone(),
                            binding,
                        ));
                    }
                }
                tokio::select! {
                    () = crate::cancelled(&mut stopping) => break,
                    changed = bindings.changed() => if changed.is_err() { break; },
                    changed = shutdown.changed() => {
                        if changed.is_err() { break; }
                        if *shutdown.borrow_and_update() { tasks.abort_all(); }
                    },
                    Some(result) = tasks.join_next() => if result.is_err_and(|e| !e.is_cancelled()) { tracing::warn!("start steps worker failed"); },
                }
            }
            tasks.abort_all();
            while tasks.join_next().await.is_some() {}
        });
        Self {
            stop,
            task: Some(task),
        }
    }
    /// Cancel start work and wait for its owned tasks. Never kills unrelated processes.
    pub async fn shutdown(mut self) {
        self.stop.send_replace(true);
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}
impl Drop for Service {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

pub(crate) struct Step {
    agent: agent::Handle,
    generation: u64,
    key: String,
    started_at: String,
}
impl Step {
    pub(crate) fn start(agent: &agent::Handle, generation: u64, key: impl Into<String>) -> Self {
        let step = Self {
            agent: agent.clone(),
            generation,
            key: key.into(),
            started_at: crate::now().to_string(),
        };
        step.report("running", None);
        step
    }
    pub(crate) fn report(&self, state: &str, detail: Option<&str>) {
        let mut item = json!({"key":self.key,"state":state,"started_at":self.started_at});
        if state != "running" {
            item["finished_at"] = crate::now().to_string().into();
        }
        if let Some(detail) = detail {
            item["detail"] = detail.into();
        }
        let _ = self
            .agent
            .send_relay(json!({"t":"steps","generation":self.generation,"steps":[item]}));
    }
}

async fn run_generation(
    settings: Settings,
    config: Config,
    agent: agent::Handle,
    driver: driver::Handle,
    runner: Arc<dyn SetupRunner>,
    binding: Binding,
) {
    let generation = binding.fields.generation;
    let fetch = Step::start(&agent, generation, "fetch_repos");
    // Credential barrier: a private clone must not race the delivery of its token. A delivery
    // without a GitHub credential is the explicit "no App" outcome and does not wait.
    let access = if binding.fields.repos.is_empty() || settings.repositories_present {
        None
    } else {
        let access = agent
            .credentials()
            .github_access(generation, GITHUB_WAIT)
            .await;
        if access.is_none() {
            tracing::warn!("no credential delivery in time; cloning anonymously");
        }
        access
    };
    let (repos, start_note) = match fetch_repos(&settings, &config, &binding, access.as_ref()).await
    {
        Ok(fetched) => fetched,
        Err(detail) => {
            fetch.report("failed", Some(&detail));
            return;
        }
    };
    fetch.report("done", start_note.as_deref());
    // The per-harness map is sent only when a repository declares a block.
    let entries: Vec<_> = repos
        .iter()
        .map(|repo| {
            let opt_in = repo.config.harness_opt_in();
            let mut entry = json!({
                "repo": repo.spec.repo,
                "egress": repo.config.egress,
            });
            if !opt_in.is_empty() {
                entry["harness_opt_in"] = json!(opt_in);
            }
            entry
        })
        .collect();
    let _ = agent.send_relay(json!({"t":"repo_config","generation":generation,"repos":entries}));

    // Harness steps (PL6): nothing runs and nothing is reported without a harness. A fatal
    // failure stops the start before anything else is begun.
    let targets: Vec<(&Path, &ThreadYaml)> =
        repos.iter().map(|r| (r.dir.as_path(), &r.config)).collect();
    for phase in ["after_fetch_repos", "before_agent"] {
        if !crate::harness::run_phase(&settings, &agent, &binding.fields, &targets, phase).await {
            return;
        }
    }

    let setup = Step::start(&agent, generation, "run_repo_setup");
    let mut background = JoinSet::new();
    match setup_script(&settings, &repos) {
        Ok(Some(run)) => {
            background.spawn(async move {
                match runner.run(run).await {
                    Ok(0) => setup.report("done", None),
                    Ok(code) => setup_failed(&setup, &format!("setup exited with {code}")),
                    Err(_) => setup_failed(&setup, "setup runner failed"),
                }
            });
        }
        Ok(None) => setup.report("skipped", None),
        Err(_) => setup_failed(&setup, "cannot prepare setup script"),
    }
    let start = Step::start(&agent, generation, "start_agent");
    let started = match driver.start_agent().await {
        Ok(outcome) => {
            start.report(
                if outcome.already_running {
                    "skipped"
                } else {
                    "done"
                },
                None,
            );
            true
        }
        Err(error) => {
            start.report("failed", Some(&error.to_string()));
            false
        }
    };
    let company_data = binding.raw["data_sources"]
        .as_array()
        .is_some_and(|sources| sources.iter().any(|source| source["enabled"] == true));
    Step::start(&agent, generation, "connect_company_data").report(
        if started && company_data {
            "done"
        } else {
            "skipped"
        },
        None,
    );
    if started {
        background.spawn(async move {
            let mut health = driver.subscribe();
            loop {
                let snapshot = health.borrow_and_update().clone();
                if snapshot.status == crate::driver::AgentStatus::Failed {
                    start.report(
                        "failed",
                        snapshot.error.as_ref().map(ToString::to_string).as_deref(),
                    );
                    return;
                }
                if health.changed().await.is_err() {
                    return;
                }
            }
        });
    }
    while background.join_next().await.is_some() {}
}

fn setup_failed(step: &Step, detail: &str) {
    step.report("failed", Some(detail));
    let _ = step.agent.outbox.push(json!({"event_id":uuid::Uuid::new_v4(),"at":crate::now().to_string(),"origin":"system","kind":"system","data":{"code":"setup.failed","text":detail}}));
}

struct Repository {
    spec: RepoSpec,
    dir: PathBuf,
    config: ThreadYaml,
}

pub(crate) fn repo_dir(settings: &Settings, spec: &RepoSpec) -> Option<PathBuf> {
    let (owner, name) = spec.repo.split_once('/')?;
    if owner.is_empty()
        || owner == "."
        || owner == ".."
        || name.is_empty()
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
    {
        return None;
    }
    Some(settings.data_root.join("workspace").join(name))
}

pub(crate) async fn git(settings: &Settings, dir: &Path, args: &[&str]) -> Result<Output, String> {
    let mut command =
        driver::dev_command("git").map_err(|_| "git identity unavailable".to_owned())?;
    command
        .args(args)
        .current_dir(dir)
        .env_clear()
        .envs(
            driver::public_environment(settings)
                .map_err(|_| "git environment unavailable".to_owned())?,
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    command
        .output()
        .await
        .map_err(|_| "git command could not run".into())
}

/// The capability threadd announces in its `hello`: it starts a new work branch from
/// `RepoSpec.start_from` where the repository has that branch upstream (TC3, E6).
pub const START_FROM_CAPABILITY: &str = "start_from_v1";

/// The longest start note: `threads.provision_step.detail` holds 1,000 characters.
const START_NOTE_LIMIT: usize = 900;

/// Clones and checks out every repository. Returns them with the start note: when the binding
/// asks for a start branch, one line naming the base each repository used where a new work
/// branch was made (no URLs, no credentials), else `None`.
async fn fetch_repos(
    settings: &Settings,
    config: &Config,
    binding: &Binding,
    access: Option<&GithubAccess>,
) -> Result<(Vec<Repository>, Option<String>), String> {
    let workspace = settings.data_root.join("workspace");
    let mut repos = Vec::new();
    // Repositories cloned by this call that made a new work branch; they are removed when the
    // requested start branch fails the step.
    let mut new_branches: Vec<PathBuf> = Vec::new();
    // The start branch a new work branch asked for, and whether a repository has it upstream.
    // It fails the step only when no repository of the binding has it: the others (an earlier
    // attempt's checkout, a work branch that exists upstream) are looked at only then.
    let mut wanted: Option<String> = None;
    let mut start_found = false;
    let mut others: Vec<(PathBuf, String)> = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    for spec in &binding.fields.repos {
        let dir = repo_dir(settings, spec).ok_or("invalid repository name")?;
        if settings.repositories_present {
            repos.push(present_repository(settings, binding, spec, dir).await?);
            continue;
        }
        if dir.join(".git").exists() {
            match git(settings, &dir, &["fetch", "origin"]).await {
                Ok(output) if output.status.success() => {}
                Ok(output) if cannot_access(&output, access, &spec.repo) => {
                    return Err(app_cannot_access(&spec.repo));
                }
                _ => tracing::warn!("repository fetch failed; keeping existing working tree"),
            }
            if let Some(start) = &spec.start_from {
                others.push((dir.clone(), start.clone()));
            }
        } else {
            let name = dir
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("invalid repository name")?;
            let mirror = config.mirrors_root.join(format!("{name}.git"));
            let fallback = format!("https://github.com/{}.git", spec.repo);
            let url = binding
                .repo_urls
                .get(&spec.repo)
                .and_then(Value::as_str)
                .unwrap_or(&fallback);
            let mut args = vec!["clone"];
            let mirror_path = mirror.to_str().ok_or("invalid mirror path")?;
            if mirror.is_dir() {
                args.extend(["--reference", mirror_path, "--dissociate"]);
            }
            args.extend(["--", url, dir.to_str().ok_or("invalid workspace path")?]);
            let cloned = git(settings, &workspace, &args).await?;
            if !cloned.status.success() {
                return Err(if cannot_access(&cloned, access, &spec.repo) {
                    app_cannot_access(&spec.repo)
                } else {
                    "repository clone failed".into()
                });
            }
            if spec.branch.starts_with('-')
                || spec.branch.is_empty()
                || spec.base_branch.starts_with('-')
                || spec
                    .start_from
                    .as_deref()
                    .is_some_and(|s| s.is_empty() || s.starts_with('-'))
            {
                return Err("invalid repository branch".into());
            }
            let exists = upstream_has(settings, &dir, &spec.branch).await?;
            let mut base = format!("origin/{}", spec.base_branch);
            let mut used = spec.base_branch.clone();
            if exists {
                if let Some(start) = &spec.start_from {
                    others.push((dir.clone(), start.clone()));
                }
            } else {
                if let Some(start) = spec.start_from.as_deref() {
                    wanted.get_or_insert_with(|| start.to_owned());
                    if upstream_has(settings, &dir, start).await? {
                        start_found = true;
                        base = format!("origin/{start}");
                        used = start.to_owned();
                    }
                }
                new_branches.push(dir.clone());
            }
            let args = if exists {
                vec!["checkout", &spec.branch]
            } else {
                vec!["checkout", "-b", &spec.branch, &base]
            };
            if !git(settings, &dir, &args).await?.status.success() {
                return Err("repository branch checkout failed".into());
            }
            if !exists {
                notes.push(format!("{} from {used}", spec.repo));
            }
        }
        let default = if git(
            settings,
            &dir,
            &["rev-parse", "--verify", "--quiet", "origin/HEAD"],
        )
        .await?
        .status
        .success()
        {
            "origin/HEAD".into()
        } else {
            format!("origin/{}", spec.base_branch)
        };
        let config = if let Some(text) = read_thread_yaml(settings, &dir, &default).await? {
            ThreadYaml::parse(&text).map_err(|e| e.to_string())?
        } else if let Some(text) =
            read_config(settings, &dir, &default, ".devcontainer/devcontainer.json").await?
        {
            ThreadYaml::from_devcontainer(&text).map_err(|e| e.to_string())?
        } else {
            ThreadYaml::default()
        };
        repos.push(Repository {
            spec: spec.clone(),
            dir,
            config,
        });
    }
    if let Some(name) = wanted
        && !start_found
    {
        for (dir, start) in &others {
            // A git that cannot run counts as not found: the clones must still be removed.
            if matches!(upstream_has(settings, dir, start).await, Ok(true)) {
                start_found = true;
                break;
            }
        }
        if !start_found {
            // Nothing may stay behind on the base: a retry would find the clones (a resume)
            // and start without the branch the person asked for.
            for dir in &new_branches {
                let _ = tokio::fs::remove_dir_all(dir).await;
            }
            return Err(format!("No repository has the branch {name}"));
        }
    }
    let note = (binding.fields.repos.iter().any(|r| r.start_from.is_some()) && !notes.is_empty())
        .then(|| {
            let mut note = notes.join("; ");
            if note.len() > START_NOTE_LIMIT {
                let mut end = START_NOTE_LIMIT;
                while !note.is_char_boundary(end) {
                    end -= 1;
                }
                note.truncate(end);
            }
            note
        });
    Ok((repos, note))
}

/// Whether the clone at `dir` has `branch` upstream (`refs/remotes/origin/<branch>`).
async fn upstream_has(settings: &Settings, dir: &Path, branch: &str) -> Result<bool, String> {
    let remote = format!("refs/remotes/origin/{branch}");
    Ok(git(
        settings,
        dir,
        &["rev-parse", "--verify", "--quiet", &remote],
    )
    .await?
    .status
    .success())
}

/// A repository the control plane already checked out as a git worktree (ADR-0117, OS4c): no
/// clone, no fetch. Its configuration is read from the repository's default branch, never from
/// the worktree's `HEAD` (ADR-0051).
async fn present_repository(
    settings: &Settings,
    binding: &Binding,
    spec: &RepoSpec,
    dir: PathBuf,
) -> Result<Repository, String> {
    let missing = || format!("repository missing: {}", spec.repo);
    if !dir.join(".git").exists() {
        return Err(missing());
    }
    let inside = git(settings, &dir, &["rev-parse", "--is-inside-work-tree"]).await?;
    if !inside.status.success() || String::from_utf8_lossy(&inside.stdout).trim() != "true" {
        return Err(missing());
    }
    let head = git(settings, &dir, &["branch", "--show-current"]).await?;
    let head = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    if head.is_empty()
        || (head != spec.branch
            && head != format!("wrapt/{}", binding.fields.sandbox)
            // Worktrees created before the rename carry `workplace/<sandbox>` (ADR-0124).
            && head != format!("workplace/{}", binding.fields.sandbox))
    {
        return Err(format!("repository branch mismatch: {}", spec.repo));
    }
    let (cwd, reference) = default_reference(settings, &dir, spec)
        .await?
        .ok_or("repository default branch unavailable")?;
    let config = if let Some(text) = read_thread_yaml(settings, &cwd, &reference).await? {
        ThreadYaml::parse(&text).map_err(|e| e.to_string())?
    } else if let Some(text) = read_config(
        settings,
        &cwd,
        &reference,
        ".devcontainer/devcontainer.json",
    )
    .await?
    {
        ThreadYaml::from_devcontainer(&text).map_err(|e| e.to_string())?
    } else {
        ThreadYaml::default()
    };
    Ok(Repository {
        spec: spec.clone(),
        dir,
        config,
    })
}

/// Where the default branch lives: `origin/HEAD`, then `HEAD` of the cache the worktree shares
/// (ADR-0051: configuration comes from the repository's default branch, never from the base
/// branch of the work). Returns the directory to run git in and the revision to read.
async fn default_reference(
    settings: &Settings,
    dir: &Path,
    spec: &RepoSpec,
) -> Result<Option<(PathBuf, String)>, String> {
    if spec.base_branch.starts_with('-') {
        return Err("invalid repository branch".into());
    }
    if resolves(settings, dir, "origin/HEAD").await? {
        return Ok(Some((dir.to_owned(), "origin/HEAD".to_owned())));
    }
    let common = git(
        settings,
        dir,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .await?;
    let common = String::from_utf8_lossy(&common.stdout).trim().to_owned();
    if common.is_empty() {
        return Ok(None);
    }
    let cache = PathBuf::from(common);
    Ok(resolves(settings, &cache, "HEAD")
        .await?
        .then(|| (cache, "HEAD".to_owned())))
}

async fn resolves(settings: &Settings, dir: &Path, reference: &str) -> Result<bool, String> {
    let commit = format!("{reference}^{{commit}}");
    Ok(git(
        settings,
        dir,
        &["rev-parse", "--verify", "--quiet", &commit],
    )
    .await?
    .status
    .success())
}

/// PRD-04 §5.16: the step error of a repository the Wrapt GitHub App cannot reach.
fn app_cannot_access(repo: &str) -> String {
    format!("The Wrapt GitHub App cannot access {repo}")
}

/// A failed clone or fetch that is an authentication or not-found failure of a repository the
/// delivered GitHub credential does not cover (denied, or no credential at all). Git's stderr is
/// only classified, never reported.
fn cannot_access(output: &Output, access: Option<&GithubAccess>, repo: &str) -> bool {
    let covered = access.is_some_and(|a| a.covered.iter().any(|c| c.eq_ignore_ascii_case(repo)));
    if covered {
        return false;
    }
    let stderr = String::from_utf8_lossy(&output.stderr).to_ascii_lowercase();
    // Git's and GitHub's wording of a refused or unknown repository over HTTPS. A local path or a
    // network failure is not among them, so an offline fetch keeps its worktree as before.
    [
        "authentication failed",
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "repository not found",
        "' not found",
        "access denied",
        "returned error: 401",
        "returned error: 403",
        "returned error: 404",
    ]
    .iter()
    .any(|marker| stderr.contains(marker))
}

/// `.wrapt/thread.yaml`, else the `.workplace/thread.yaml` of repositories that predate the
/// rename (ADR-0124 shim, removed in WR3).
async fn read_thread_yaml(
    settings: &Settings,
    dir: &Path,
    reference: &str,
) -> Result<Option<String>, String> {
    if let Some(text) = read_config(settings, dir, reference, ".wrapt/thread.yaml").await? {
        return Ok(Some(text));
    }
    read_config(settings, dir, reference, ".workplace/thread.yaml").await // legacy (ADR-0124): removed in WR3
}

async fn read_config(
    settings: &Settings,
    dir: &Path,
    reference: &str,
    path: &str,
) -> Result<Option<String>, String> {
    let output = git(settings, dir, &["show", &format!("{reference}:{path}")]).await?;
    if !output.status.success() {
        return Ok(None);
    }
    String::from_utf8(output.stdout)
        .map(Some)
        .map_err(|_| "repository configuration is not UTF-8".into())
}

fn setup_script(settings: &Settings, repos: &[Repository]) -> Result<Option<SetupRun>, Error> {
    let marker = settings.data_root.join("workspace/.wrapt/setup-done");
    // A workspace set up before the rename carries the old marker (ADR-0124 shim, removed in WR3).
    let legacy_marker = settings.data_root.join("workspace/.workplace/setup-done"); // legacy (ADR-0124): removed in WR3
    let first = !marker.exists() && !legacy_marker.exists();
    if !repos.iter().any(|r| {
        !r.config.start.is_empty()
            || first && (!r.config.setup.is_empty() || !r.config.images.is_empty())
    }) {
        return Ok(None);
    }
    let run = SetupRun {
        script: settings.run_dir.join("setup.sh"),
        status: settings.run_dir.join("setup.status"),
        run_id: uuid::Uuid::new_v4().to_string(),
        settings: settings.clone(),
    };
    let on_exit = format!(
        "code=$?; trap - 0; printf '%s %s\\n' {} \"$code\" >> {}; exit \"$code\"",
        quote(&run.run_id),
        quote(&run.status.to_string_lossy())
    );
    let mut script = format!("#!/bin/sh\nset -e\ntrap {} 0\n", quote(&on_exit));
    let env: BTreeMap<_, _> = repos
        .iter()
        .flat_map(|repo| repo.config.env.iter())
        .collect();
    for (key, value) in env {
        script.push_str(&format!("export {key}={}\n", quote(value)));
    }
    if first {
        // Setup may wait for the console while an older generation finishes. Evidence is
        // checked again by the script, so that completed workspace setup is never repeated.
        script.push_str(&format!(
            "if [ ! -f {} ] && [ ! -f {} ]; then\n",
            quote(&marker.to_string_lossy()),
            quote(&legacy_marker.to_string_lossy())
        ));
        // Pull every repository's images before any setup section starts.
        for repo in repos {
            if !repo.config.images.is_empty() {
                script.push_str(&format!(
                    "(\nset -e\ncd {}\n",
                    quote(&repo.dir.to_string_lossy())
                ));
                for image in &repo.config.images {
                    script.push_str(&format!("docker pull -- {}\n", quote(image)));
                }
                script.push_str(")\n");
            }
        }
        for repo in repos {
            script.push_str(&format!(
                "(\nset -e\ncd {}\n",
                quote(&repo.dir.to_string_lossy())
            ));
            for command in &repo.config.setup {
                script.push_str(command);
                script.push('\n');
            }
            script.push_str(")\n");
        }
        script.push_str(&format!(
            "mkdir -p {}\n: > {}\nfi\n",
            quote(&marker.parent().unwrap_or(Path::new("/")).to_string_lossy()),
            quote(&marker.to_string_lossy())
        ));
    }
    for repo in repos {
        script.push_str(&format!(
            "(\nset -e\ncd {}\n",
            quote(&repo.dir.to_string_lossy())
        ));
        for command in &repo.config.start {
            script.push_str(command);
            script.push('\n');
        }
        script.push_str(")\n");
    }
    socket::atomic_write(&run.script, script.as_bytes(), 0o755)?;
    socket::atomic_write(&run.status, b"", 0o600)?;
    if let Some((uid, gid)) = socket::dev_owner()? {
        std::os::unix::fs::chown(&run.status, Some(uid), Some(gid))?;
    }
    Ok(Some(run))
}

/// Shutdown workspace evidence, after the driver/TUI stop barrier. A repository directory that
/// does not exist (never cloned) holds no work and is clean; any Git error on an existing one is
/// dirty.
pub async fn workspace_dirty(settings: &Settings, binding: &Binding) -> bool {
    for spec in &binding.fields.repos {
        let Some(dir) = repo_dir(settings, spec) else {
            return true;
        };
        if !tokio::fs::try_exists(&dir).await.unwrap_or(true) {
            continue;
        }
        let result = crate::git_status::repo_changes(settings, &dir, spec)
            .await
            .map(|status| status.files_changed > 0 || status.ahead > 0);
        match result {
            Ok(true) => return true,
            Ok(false) => {}
            Err(_) => {
                tracing::warn!("workspace git check failed; treating repository as dirty");
                return true;
            }
        }
    }
    false
}
