//! Live git status of the bound repositories (plan TC8, decision E6): the `git.status` event.
//!
//! threadd reports, per repository of the binding, the branch, the commits ahead, and the
//! changed files with their line counts, after each turn, after a file change (debounced), on
//! the console hooks and when a console or SSH session closes. The core never stores
//! the event and only the newest matters (the outbox keeps one). The shutdown check
//! [`steps::workspace_dirty`] uses the same per-repository function without the line counts,
//! [`repo_changes`].
//!
//! Git runs as `dev` with a cleared environment through [`steps::git`]. Every command here
//! passes `--no-optional-locks`: a plain `git status` refreshes and rewrites `.git/index`
//! under `index.lock`, which would make the agent's own `git commit` fail while a report runs.
//! Paths come from `-z` output, so no quoting is involved.

use std::{
    collections::{HashMap, HashSet},
    future::Future,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Serialize;
use serde_json::{Value, json};
use tokio::{
    sync::{broadcast, watch},
    task::JoinHandle,
    time::Instant,
};

use crate::{
    Settings, agent,
    binding::Binding,
    cancelled, driver,
    hooks::HookEvent,
    protocol::RepoSpec,
    steps::{git, repo_dir},
};

/// The capability the hello announces: the guest sends `git.status` events.
pub const CAPABILITY: &str = "git_status_v1";

/// Most paths listed per repository; the rest is counted in `more`.
pub const MAX_FILES: usize = 200;

/// Most bytes the serialized `data` of one event may have (the line limit is 1 MiB).
pub const MAX_DATA_BYTES: usize = 256 * 1024;

/// One report is allowed at most this often unless a turn or console session just ended.
pub const DEBOUNCE: Duration = Duration::from_secs(5);

/// Upper bound on the git work of one repository, so a huge tree cannot wedge the reporter.
const REPO_TIMEOUT: Duration = Duration::from_secs(30);

/// Untracked paths per `git grep` call (and bytes), well under the argument limit.
const BATCH_PATHS: usize = 2000;
const BATCH_BYTES: usize = 100_000;

/// Why a path is listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Added,
    Modified,
    Deleted,
    Renamed,
    Untracked,
    Conflicted,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Modified => "modified",
            Self::Deleted => "deleted",
            Self::Renamed => "renamed",
            Self::Untracked => "untracked",
            Self::Conflicted => "conflicted",
        }
    }
}

/// One changed path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FileStatus {
    /// Path relative to the repository root (the new path of a rename).
    pub path: String,
    /// Added lines (0 for a binary file).
    pub additions: u64,
    /// Deleted lines (0 for a binary file).
    pub deletions: u64,
    /// `added | modified | deleted | renamed | untracked | conflicted`.
    pub status: String,
}

/// The state of one repository's working tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoStatus {
    /// The binding's `owner/name`.
    pub repo: String,
    /// The current branch, or `None` on a detached HEAD.
    pub branch: Option<String>,
    /// Commits ahead of the upstream, or of `origin/<base branch>` without one.
    pub ahead: u64,
    /// Changed paths, untracked files included.
    pub files_changed: u64,
    /// Added lines over all changed paths.
    pub additions: u64,
    /// Deleted lines over all changed paths.
    pub deletions: u64,
    /// Changed paths sorted by path and capped at [`MAX_FILES`].
    pub files: Vec<FileStatus>,
    /// Changed paths that are not listed.
    pub more: u64,
}

/// What `git status --porcelain=v2 --branch -z` says.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Porcelain {
    pub branch: Option<String>,
    pub ahead: Option<u64>,
    pub unborn: bool,
    pub entries: Vec<(String, Kind)>,
    /// The original path of each rename, by its new path.
    pub originals: HashMap<String, String>,
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn kind_of(xy: &str) -> Kind {
    let mut chars = xy.chars();
    let (x, y) = (chars.next().unwrap_or('.'), chars.next().unwrap_or('.'));
    if x == 'A' {
        Kind::Added
    } else if x == 'D' || y == 'D' {
        Kind::Deleted
    } else if x == 'R' || y == 'R' {
        Kind::Renamed
    } else if x == 'C' || y == 'C' {
        Kind::Added
    } else {
        Kind::Modified
    }
}

/// Parse `git status --porcelain=v2 --branch -z --untracked-files=all`.
pub(crate) fn parse_porcelain(output: &[u8]) -> Porcelain {
    let mut parsed = Porcelain::default();
    let mut records = output.split(|b| *b == 0);
    while let Some(record) = records.next() {
        let text = lossy(record);
        if let Some(header) = text.strip_prefix("# ") {
            if let Some(oid) = header.strip_prefix("branch.oid ") {
                parsed.unborn = oid == "(initial)";
            } else if let Some(head) = header.strip_prefix("branch.head ") {
                parsed.branch = (head != "(detached)").then(|| head.to_owned());
            } else if let Some(ab) = header.strip_prefix("branch.ab ") {
                parsed.ahead = ab
                    .split(' ')
                    .next()
                    .and_then(|a| a.strip_prefix('+'))
                    .and_then(|a| a.parse().ok());
            }
            continue;
        }
        let mut fields = text.chars();
        match fields.next() {
            Some('1') => {
                let parts: Vec<_> = text.splitn(9, ' ').collect();
                if let [_, xy, .., path] = parts[..] {
                    parsed.entries.push((path.to_owned(), kind_of(xy)));
                }
            }
            Some('2') => {
                let parts: Vec<_> = text.splitn(10, ' ').collect();
                // The record after a rename or copy is its original path.
                let original = records.next().map(lossy);
                if let [_, xy, .., path] = parts[..] {
                    let kind = if parts.get(8).is_some_and(|score| score.starts_with('C')) {
                        Kind::Added
                    } else {
                        match kind_of(xy) {
                            Kind::Deleted => Kind::Deleted,
                            _ => Kind::Renamed,
                        }
                    };
                    if let (Kind::Renamed, Some(original)) = (kind, original) {
                        parsed.originals.insert(path.to_owned(), original);
                    }
                    parsed.entries.push((path.to_owned(), kind));
                }
            }
            Some('u') => {
                let parts: Vec<_> = text.splitn(11, ' ').collect();
                if let Some(path) = parts.get(10) {
                    parsed.entries.push(((*path).to_owned(), Kind::Conflicted));
                }
            }
            Some('?') => {
                if let Some(path) = text.strip_prefix("? ") {
                    parsed.entries.push((path.to_owned(), Kind::Untracked));
                }
            }
            _ => {}
        }
    }
    parsed
}

/// Parse `git diff --numstat -z -M`: line counts by (new) path; binary files count 0.
pub(crate) fn parse_numstat(output: &[u8]) -> HashMap<String, (u64, u64)> {
    let mut counts = HashMap::new();
    let mut records = output.split(|b| *b == 0);
    while let Some(record) = records.next() {
        if record.is_empty() {
            continue;
        }
        let text = lossy(record);
        let mut parts = text.splitn(3, '\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let path = if path.is_empty() {
            // A rename: the next two records are the old and the new path.
            let _old = records.next();
            lossy(records.next().unwrap_or_default())
        } else {
            path.to_owned()
        };
        counts.insert(
            path,
            (added.parse().unwrap_or(0), deleted.parse().unwrap_or(0)),
        );
    }
    counts
}

/// Parse `git grep -c -z` output (`path NUL count LF` per file).
pub(crate) fn parse_grep_counts(output: &[u8]) -> HashMap<String, u64> {
    let mut counts = HashMap::new();
    let mut rest = output;
    while let Some(nul) = rest.iter().position(|b| *b == 0) {
        let path = lossy(&rest[..nul]);
        rest = &rest[nul + 1..];
        let end = rest.iter().position(|b| *b == b'\n').unwrap_or(rest.len());
        if let Ok(count) = lossy(&rest[..end]).trim().parse() {
            counts.insert(path, count);
        }
        rest = &rest[(end + 1).min(rest.len())..];
    }
    counts
}

/// Combine the three git answers into a status (everything but the cap is applied here).
pub(crate) fn assemble(
    repo: &str,
    porcelain: Porcelain,
    ahead: u64,
    numstat: &HashMap<String, (u64, u64)>,
    untracked: &HashMap<String, u64>,
) -> RepoStatus {
    let mut files: Vec<FileStatus> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let listed: HashSet<&str> = porcelain.entries.iter().map(|(p, _)| p.as_str()).collect();
    for (path, kind) in &porcelain.entries {
        let path = path.clone();
        let kind = *kind;
        if !seen.insert(path.clone()) {
            continue;
        }
        let (mut additions, mut deletions) = if kind == Kind::Untracked {
            (untracked.get(&path).copied().unwrap_or(0), 0)
        } else {
            numstat.get(&path).copied().unwrap_or((0, 0))
        };
        // A rename the diff did not pair (the file changed too much) lists the old path as
        // deleted there; status lists only the new path, so it takes the old path's lines.
        if let Some(original) = porcelain.originals.get(&path)
            && !listed.contains(original.as_str())
            && let Some((a, d)) = numstat.get(original)
        {
            additions += a;
            deletions += d;
        }
        files.push(FileStatus {
            path,
            additions,
            deletions,
            status: kind.name().to_owned(),
        });
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    let files_changed = files.len() as u64;
    let additions = files.iter().map(|f| f.additions).sum();
    let deletions = files.iter().map(|f| f.deletions).sum();
    files.truncate(MAX_FILES);
    RepoStatus {
        repo: repo.to_owned(),
        branch: porcelain.branch,
        ahead,
        files_changed,
        additions,
        deletions,
        more: files_changed - files.len() as u64,
        files,
    }
}

/// Keep the serialized report within [`MAX_DATA_BYTES`]: files leave the end of the longest
/// list and are counted in its `more`.
pub fn bound(repos: &mut [RepoStatus]) {
    loop {
        let size = serde_json::to_vec(&json!({ "repos": &*repos })).map_or(0, |v| v.len());
        if size <= MAX_DATA_BYTES {
            return;
        }
        let mut excess = size - MAX_DATA_BYTES;
        let mut trimmed = false;
        while excess > 0 {
            let Some(longest) = repos
                .iter_mut()
                .filter(|r| !r.files.is_empty())
                .max_by_key(|r| r.files.len())
            else {
                break;
            };
            let Some(file) = longest.files.pop() else {
                break;
            };
            longest.more += 1;
            trimmed = true;
            // The file and the comma that separated it.
            excess = excess.saturating_sub(serde_json::to_vec(&file).map_or(1, |v| v.len()) + 1);
        }
        if !trimmed {
            return;
        }
    }
}

async fn run(settings: &Settings, dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let output = git(settings, dir, args).await?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err("git command failed".to_owned())
    }
}

/// Lines of untracked files, which `git diff` does not list. Binary and empty files are 0.
async fn count_untracked(
    settings: &Settings,
    dir: &Path,
    paths: &[&str],
) -> Result<HashMap<String, u64>, String> {
    let mut counts = HashMap::new();
    let mut batch: Vec<&str> = Vec::new();
    let mut bytes = 0;
    let mut chunks: Vec<Vec<&str>> = Vec::new();
    for path in paths {
        if !batch.is_empty() && (batch.len() >= BATCH_PATHS || bytes + path.len() > BATCH_BYTES) {
            chunks.push(std::mem::take(&mut batch));
            bytes = 0;
        }
        bytes += path.len() + 1;
        batch.push(path);
    }
    if !batch.is_empty() {
        chunks.push(batch);
    }
    for chunk in chunks {
        let mut args = vec![
            "--no-optional-locks",
            "--literal-pathspecs",
            "grep",
            "--no-color",
            "--untracked",
            "-I",
            "-c",
            "-z",
            "-e",
            "",
            "--",
        ];
        args.extend(chunk);
        let output = git(settings, dir, &args).await?;
        // Exit 1 means no file had a line; anything above is a failure.
        if !output.status.success() && output.status.code() != Some(1) {
            return Err("git grep failed".to_owned());
        }
        counts.extend(parse_grep_counts(&output.stdout));
    }
    Ok(counts)
}

/// The status of one repository directory. Read-only; bounded by a timeout.
///
/// # Errors
/// A safe message when a git command fails or the work takes too long.
pub async fn repo_status(
    settings: &Settings,
    dir: &Path,
    spec: &RepoSpec,
) -> Result<RepoStatus, String> {
    tokio::time::timeout(REPO_TIMEOUT, repo_status_inner(settings, dir, spec, true))
        .await
        .map_err(|_| "git status timed out".to_owned())?
}

/// [`repo_status`] without the line counts (every count is 0): the paths, the branch and the
/// commits ahead. The shutdown check needs no more, so it skips `git diff` and `git grep`.
///
/// # Errors
/// As [`repo_status`].
pub async fn repo_changes(
    settings: &Settings,
    dir: &Path,
    spec: &RepoSpec,
) -> Result<RepoStatus, String> {
    tokio::time::timeout(REPO_TIMEOUT, repo_status_inner(settings, dir, spec, false))
        .await
        .map_err(|_| "git status timed out".to_owned())?
}

async fn repo_status_inner(
    settings: &Settings,
    dir: &Path,
    spec: &RepoSpec,
    lines: bool,
) -> Result<RepoStatus, String> {
    let porcelain = parse_porcelain(
        &run(
            settings,
            dir,
            &[
                "--no-optional-locks",
                "status",
                "--porcelain=v2",
                "--branch",
                "-z",
                "--untracked-files=all",
            ],
        )
        .await?,
    );
    let base = if !lines {
        String::new()
    } else if porcelain.unborn {
        // No commit yet: everything is added relative to the empty tree.
        let tree = run(
            settings,
            dir,
            &[
                "--no-optional-locks",
                "hash-object",
                "-t",
                "tree",
                "/dev/null",
            ],
        )
        .await?;
        lossy(&tree).trim().to_owned()
    } else {
        "HEAD".to_owned()
    };
    let numstat = if !lines {
        HashMap::new()
    } else {
        parse_numstat(
            &run(
                settings,
                dir,
                &[
                    "--no-optional-locks",
                    "diff",
                    "--numstat",
                    "-z",
                    "-M",
                    "--no-ext-diff",
                    "--no-textconv",
                    &base,
                    "--",
                ],
            )
            .await?,
        )
    };
    let untracked_paths: Vec<&str> = porcelain
        .entries
        .iter()
        .filter(|(path, kind)| *kind == Kind::Untracked && !path.ends_with('/'))
        .map(|(path, _)| path.as_str())
        .collect();
    let untracked = if !lines || untracked_paths.is_empty() {
        HashMap::new()
    } else {
        count_untracked(settings, dir, &untracked_paths).await?
    };
    let ahead = match porcelain.ahead {
        Some(ahead) => ahead,
        None if porcelain.unborn => 0,
        None => {
            let count = run(
                settings,
                dir,
                &[
                    "--no-optional-locks",
                    "rev-list",
                    "--count",
                    &format!("origin/{}..HEAD", spec.base_branch),
                ],
            )
            .await?;
            lossy(&count)
                .trim()
                .parse()
                .map_err(|_| "git revision count invalid".to_owned())?
        }
    };
    Ok(assemble(&spec.repo, porcelain, ahead, &numstat, &untracked))
}

/// The status of every repository of the binding, in binding order. A repository that is not
/// on disk is left out. `None` when a repository cannot be read (its git commands fail or time
/// out, or it has no workspace directory): then no report is sent and the last one stands, so a
/// failed read never clears `dirty`, as the shutdown check also counts it dirty. The warning names
/// no path or output.
pub async fn workspace_report(settings: &Settings, binding: &Binding) -> Option<Vec<RepoStatus>> {
    let mut repos = Vec::new();
    for spec in &binding.fields.repos {
        let Some(dir) = repo_dir(settings, spec) else {
            tracing::warn!("git status report skipped: a repository has no workspace directory");
            return None;
        };
        if !tokio::fs::try_exists(&dir).await.unwrap_or(false) {
            continue;
        }
        match repo_status(settings, &dir, spec).await {
            Ok(status) => repos.push(status),
            Err(_) => {
                tracing::warn!("git status report skipped: a repository could not be read");
                return None;
            }
        }
    }
    bound(&mut repos);
    Some(repos)
}

/// A reason to report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitPoke {
    /// Report at once (a turn or a console session ended) and restart the window.
    Now,
    /// Something may have changed; report at most once per window.
    Debounced,
}

/// The reporting schedule: `Now` reports at once and restarts the window; a `Debounced` poke
/// reports at once when the window has passed and otherwise once at its end, however many
/// pokes arrive. A lagged receiver counts as `Now`. Returns when `stop` is set or the poke
/// channel closes. `report` is awaited to completion, never concurrently with itself.
pub async fn run_scheduler<F, Fut>(
    window: Duration,
    mut pokes: broadcast::Receiver<GitPoke>,
    mut stop: watch::Receiver<bool>,
    mut report: F,
) where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut last: Option<Instant> = None;
    let mut due: Option<Instant> = None;
    loop {
        let timer = async {
            match due {
                Some(at) => tokio::time::sleep_until(at).await,
                None => std::future::pending().await,
            }
        };
        let poke = tokio::select! {
            () = cancelled(&mut stop) => return,
            () = timer => None,
            poke = pokes.recv() => match poke {
                Ok(poke) => Some(poke),
                Err(broadcast::error::RecvError::Lagged(_)) => Some(GitPoke::Now),
                Err(broadcast::error::RecvError::Closed) => return,
            },
        };
        let now = Instant::now();
        let run_now = match poke {
            None | Some(GitPoke::Now) => true,
            Some(GitPoke::Debounced) => {
                if due.is_some() {
                    false
                } else {
                    let at = last.map_or(now, |l| l + window);
                    if at <= now {
                        true
                    } else {
                        due = Some(at);
                        false
                    }
                }
            }
        };
        if run_now {
            due = None;
            report().await;
            last = Some(Instant::now());
        }
    }
}

type Memory = Arc<Mutex<Option<(u64, Value)>>>;

/// Build and push one report unless it equals the last one pushed for this generation.
async fn report_once(settings: &Settings, agent: &agent::Handle, memory: &Memory) {
    let Some(binding) = agent.binding() else {
        return;
    };
    let generation = binding.fields.generation;
    let Some(repos) = workspace_report(settings, &binding).await else {
        return;
    };
    let data = json!({ "repos": repos });
    if agent.generation() != Some(generation) {
        return;
    }
    {
        let last = memory
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let previous = match &*last {
            Some((g, previous)) if *g == generation => previous.clone(),
            _ => json!({ "repos": [] }),
        };
        if previous == data {
            return;
        }
    }
    let event = json!({
        "event_id": uuid::Uuid::new_v4(),
        "at": crate::now().to_string(),
        "origin": "system",
        "kind": "git.status",
        "data": data.clone(),
    });
    if agent.outbox.push(event).is_err() {
        tracing::warn!("git status report refused");
        return;
    }
    *memory
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some((generation, data));
}

/// The reporter service: turns turn ends, console hooks, file changes and closed sessions into
/// `git.status` events. With no binding it does nothing.
pub struct Service {
    stop: watch::Sender<bool>,
    tasks: Vec<JoinHandle<()>>,
}

impl Service {
    /// Start the reporter with the production window.
    #[must_use]
    pub fn start(settings: Settings, agent: agent::Handle, driver: &driver::Handle) -> Self {
        Self::start_with_window(settings, agent, driver, DEBOUNCE)
    }

    /// Start with a chosen debounce window (tests shorten it).
    #[must_use]
    pub fn start_with_window(
        settings: Settings,
        agent: agent::Handle,
        driver: &driver::Handle,
        window: Duration,
    ) -> Self {
        let (stop, stopping) = watch::channel(false);
        let state = agent.state.clone();
        let mut activity = driver.subscribe_activity();
        let mut hooks = agent.subscribe_hooks();
        let pokes = state.subscribe_git();
        let mut translate_stop = stopping.clone();
        let translator = tokio::spawn(async move {
            let (mut activity_open, mut hooks_open) = (true, true);
            while activity_open || hooks_open {
                tokio::select! {
                    () = cancelled(&mut translate_stop) => return,
                    event = activity.recv(), if activity_open => match event {
                        Ok(driver::Activity::ChatState { busy: false })
                        | Err(broadcast::error::RecvError::Lagged(_)) => state.poke_git(GitPoke::Now),
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Closed) => activity_open = false,
                    },
                    event = hooks.recv(), if hooks_open => match event {
                        Ok(HookEvent { event, .. }) if event == "Stop" || event == "codex-notify" => {
                            state.poke_git(GitPoke::Now);
                        }
                        Ok(_) => state.poke_git(GitPoke::Debounced),
                        Err(broadcast::error::RecvError::Lagged(_)) => state.poke_git(GitPoke::Now),
                        Err(broadcast::error::RecvError::Closed) => hooks_open = false,
                    },
                }
            }
        });
        let memory: Memory = Arc::new(Mutex::new(None));
        let scheduler = tokio::spawn(run_scheduler(window, pokes, stopping, move || {
            let (settings, agent, memory) = (settings.clone(), agent.clone(), memory.clone());
            async move { report_once(&settings, &agent, &memory).await }
        }));
        Self {
            stop,
            tasks: vec![translator, scheduler],
        }
    }

    /// Stop both tasks and wait for them.
    pub async fn shutdown(mut self) {
        let _ = self.stop.send(true);
        for task in self.tasks.drain(..) {
            let _ = task.await;
        }
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
    }
}
