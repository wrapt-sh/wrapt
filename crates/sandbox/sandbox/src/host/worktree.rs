//! The worktree manager of the host runner (OS4d, plan Design and amendments M5/M6).
//!
//! Per project a plain bare cache fetches the origin into `refs/upstream/*` (not `--mirror`).
//! Per thread a worktree is made on a private branch `workplace/<sandbox>` with per-worktree
//! configuration so a plain `git push` advances only the requested branch. Git never reads or
//! writes the owner's configuration: the environment is rebuilt for every call.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use super::asuser::{AsUser, AsUserExt, Invocation, Output};

/// Why a worktree operation failed.
#[derive(Debug, thiserror::Error)]
pub enum WorktreeError {
    #[error("invalid name: {0}")]
    InvalidName(String),
    #[error("repository missing")]
    RepositoryMissing,
    #[error("credentials required")]
    CredentialsRequired,
    #[error("branch missing: {0}")]
    BranchMissing(String),
    #[error("git {op} failed: {stderr}")]
    Git { op: String, stderr: String },
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

/// A repository credential: the path of a token file on the memory-backed volume (written by
/// the control plane as a runtime file before attach).
#[derive(Debug, Clone)]
pub struct Credentials {
    pub token_file: PathBuf,
}

/// The `GIT_ASKPASS` script. It holds no secret and no path: the token file comes from the
/// environment. The script is written into the run directory for the fetch and deleted after.
pub const ASKPASS_SCRIPT: &str = "#!/bin/sh\ncase \"$1\" in\n  Username*) printf '%s\\n' \"x-access-token\" ;;\n  *) cat \"$WRAPT_GIT_TOKEN_FILE\" ;;\nesac\n";

fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn valid_repo(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s != "."
        && !s.contains("..")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn valid_branch(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 200
        && !s.starts_with(['-', '/'])
        && !s.ends_with(['/', '.'])
        && !s.contains("..")
        && !s.contains("//")
        && !s.ends_with(".lock")
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
}

fn name_err(kind: &str, v: &str) -> WorktreeError {
    WorktreeError::InvalidName(format!("{kind} {v:?}"))
}

fn cache_lock(path: &Path) -> Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<Mutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = map
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    Arc::clone(guard.entry(path.to_path_buf()).or_default())
}

/// Creates and removes thread worktrees under one run root.
pub struct WorktreeManager {
    root: PathBuf,
    exec: Arc<dyn AsUser>,
    path_env: String,
}

impl WorktreeManager {
    /// `path_env` is the `PATH` git runs with.
    #[must_use]
    pub fn new(root: &Path, exec: Arc<dyn AsUser>, path_env: &str) -> Self {
        Self {
            root: root.to_path_buf(),
            exec,
            path_env: path_env.to_owned(),
        }
    }

    /// `<root>/cache/<project>/<repo>.git`
    ///
    /// # Errors
    /// [`WorktreeError::InvalidName`] for a name that could escape the root.
    pub fn cache_dir(&self, project: &str, repo: &str) -> Result<PathBuf, WorktreeError> {
        if !valid_id(project) {
            return Err(name_err("project", project));
        }
        if !valid_repo(repo) {
            return Err(name_err("repository", repo));
        }
        Ok(self
            .root
            .join("cache")
            .join(project)
            .join(format!("{repo}.git")))
    }

    /// `<root>/run/<sandbox>`
    ///
    /// # Errors
    /// [`WorktreeError::InvalidName`].
    pub fn run_dir(&self, sandbox: &str) -> Result<PathBuf, WorktreeError> {
        if !valid_id(sandbox) {
            return Err(name_err("sandbox", sandbox));
        }
        Ok(self.root.join("run").join(sandbox))
    }

    /// `<root>/run/<sandbox>/workspace/<repo>`
    ///
    /// # Errors
    /// [`WorktreeError::InvalidName`].
    pub fn workspace_dir(&self, sandbox: &str, repo: &str) -> Result<PathBuf, WorktreeError> {
        if !valid_repo(repo) {
            return Err(name_err("repository", repo));
        }
        Ok(self.run_dir(sandbox)?.join("workspace").join(repo))
    }

    /// The private branch of a sandbox.
    #[must_use]
    pub fn private_branch(sandbox: &str) -> String {
        format!("workplace/{sandbox}")
    }

    /// The git environment: nothing from the owner's configuration is read, `HOME` is the run
    /// directory, prompts are off; with credentials, the askpass script and token file.
    ///
    /// Git's automatic maintenance (after a fetch, a commit or `gc --auto`) runs in the
    /// foreground: `gc.autoDetach` and `maintenance.autoDetach` are `false` as command-level
    /// configuration, which wins over a repository's own. A detached maintenance would leave the
    /// controller's process group and go on changing the cache after the call returned; the
    /// managed runner's supervisor releases a lease only once that group has ended (ADR-0117 §5,
    /// amendment 2026-12-10).
    ///
    /// # Errors
    /// [`WorktreeError::InvalidName`].
    pub fn git_env(
        &self,
        sandbox: &str,
        creds: Option<&Credentials>,
    ) -> Result<Vec<(String, String)>, WorktreeError> {
        let run = self.run_dir(sandbox)?;
        let mut env = vec![
            ("PATH".to_owned(), self.path_env.clone()),
            ("HOME".to_owned(), run.to_string_lossy().into_owned()),
            ("GIT_CONFIG_GLOBAL".to_owned(), "/dev/null".to_owned()),
            ("GIT_CONFIG_SYSTEM".to_owned(), "/dev/null".to_owned()),
            ("GIT_CONFIG_NOSYSTEM".to_owned(), "1".to_owned()),
            ("GIT_CONFIG_COUNT".to_owned(), "2".to_owned()),
            ("GIT_CONFIG_KEY_0".to_owned(), "gc.autoDetach".to_owned()),
            ("GIT_CONFIG_VALUE_0".to_owned(), "false".to_owned()),
            (
                "GIT_CONFIG_KEY_1".to_owned(),
                "maintenance.autoDetach".to_owned(),
            ),
            ("GIT_CONFIG_VALUE_1".to_owned(), "false".to_owned()),
            ("GIT_TERMINAL_PROMPT".to_owned(), "0".to_owned()),
            ("LANG".to_owned(), "C".to_owned()),
        ];
        if let Some(c) = creds {
            env.push((
                "GIT_ASKPASS".to_owned(),
                run.join("askpass.sh").to_string_lossy().into_owned(),
            ));
            env.push((
                "WRAPT_GIT_TOKEN_FILE".to_owned(),
                c.token_file.to_string_lossy().into_owned(),
            ));
        }
        Ok(env)
    }

    /// Create the run directory (0700).
    ///
    /// # Errors
    /// Invalid name or the command failed.
    pub fn prepare_run_dir(&self, sandbox: &str) -> Result<PathBuf, WorktreeError> {
        let run = self.run_dir(sandbox)?;
        self.prepare_shared_roots()?;
        self.exec.mkdir_p(&run, "700")?;
        Ok(run)
    }

    /// With an agent user the controller owns the run root and the agent must reach into it:
    /// the root is traversable (0711), and `run/` and `cache/` are for creating in (sticky,
    /// 1733) so the agent makes its own 0700 directories there. Everything below belongs to
    /// the agent, and the controller asks about it through the executor. Without an agent user
    /// the controller is the agent and nothing is needed.
    ///
    /// # Errors
    /// A directory could not be created.
    pub fn prepare_shared_roots(&self) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        if self.exec.user().is_none() {
            return Ok(());
        }
        for (dir, mode) in [
            (self.root.clone(), 0o711),
            (self.root.join("run"), 0o1733),
            (self.root.join("cache"), 0o1733),
        ] {
            std::fs::create_dir_all(&dir)?;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    }

    fn git(
        &self,
        sandbox: &str,
        args: &[&str],
        creds: Option<&Credentials>,
    ) -> Result<Output, WorktreeError> {
        let inv = Invocation::new("git", args).with_env(self.git_env(sandbox, creds)?);
        Ok(self.exec.run(&inv)?)
    }

    fn git_ok(&self, sandbox: &str, args: &[&str]) -> Result<Output, WorktreeError> {
        let out = self.git(sandbox, args, None)?;
        if out.success() {
            Ok(out)
        } else {
            Err(WorktreeError::Git {
                op: args
                    .iter()
                    .find(|a| !a.starts_with('-'))
                    .map_or("", |a| a)
                    .to_owned(),
                stderr: out.stderr.trim().to_owned(),
            })
        }
    }

    /// Make sure the bare cache exists and is fresh: a plain bare repository whose origin is
    /// fetched into `refs/upstream/*`. On a first fetch that fails nothing is left behind.
    ///
    /// # Errors
    /// [`WorktreeError::RepositoryMissing`], [`WorktreeError::CredentialsRequired`] or a
    /// git/io failure.
    pub fn ensure_cache(
        &self,
        sandbox: &str,
        project: &str,
        repo: &str,
        url: &str,
        creds: Option<&Credentials>,
    ) -> Result<PathBuf, WorktreeError> {
        let cache = self.cache_dir(project, repo)?;
        self.prepare_run_dir(sandbox)?;
        let lock = cache_lock(&cache);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cache_s = cache.to_string_lossy().into_owned();
        let fresh = !self.exec.exists(&cache);
        if fresh {
            if let Some(parent) = cache.parent() {
                self.exec.mkdir_p(parent, "700")?;
            }
            self.git_ok(sandbox, &["init", "--bare", "--quiet", &cache_s])?;
            self.git_ok(
                sandbox,
                &["-C", &cache_s, "config", "remote.origin.url", url],
            )?;
            self.git_ok(
                sandbox,
                &[
                    "-C",
                    &cache_s,
                    "config",
                    "remote.origin.fetch",
                    "+refs/heads/*:refs/upstream/*",
                ],
            )?;
        }
        if !fresh && creds.is_some() {
            // An existing cache keeps the origin it was made with, maybe a plain `http://` one
            // from an earlier template. The token goes only to the URL the caller checked.
            self.git_ok(
                sandbox,
                &["-C", &cache_s, "config", "remote.origin.url", url],
            )?;
        }
        let askpass = self.run_dir(sandbox)?.join("askpass.sh");
        if creds.is_some() {
            self.exec
                .put_file(&askpass, ASKPASS_SCRIPT.as_bytes(), "700")?;
        }
        let out = self.git(
            sandbox,
            &["-C", &cache_s, "fetch", "--prune", "--quiet", "origin"],
            creds,
        );
        if out.as_ref().is_ok_and(Output::success) {
            // Before the askpass script goes: asking the remote needs the same credential.
            self.record_default_branch(sandbox, &cache_s, creds);
        }
        if creds.is_some() {
            // Best effort: the script holds no secret, but it is not kept.
            let _ = self.exec.remove_all(&askpass);
        }
        let out = out?;
        if out.success() {
            return Ok(cache);
        }
        if fresh {
            self.exec.remove_all(&cache)?;
        }
        Err(classify_fetch_failure(&out.stderr))
    }

    /// Point `refs/remotes/origin/HEAD` of the cache at the upstream branch the remote's `HEAD`
    /// names, so the repository's default branch is recorded the way threadd's
    /// `default_reference` reads it (`origin/HEAD`, visible from every worktree). The cache's own
    /// `HEAD` cannot point outside `refs/heads` without breaking `git worktree add`. Best effort:
    /// a remote that names no default branch leaves it unset.
    fn record_default_branch(&self, sandbox: &str, cache: &str, creds: Option<&Credentials>) {
        let Ok(out) = self.git(
            sandbox,
            &["-C", cache, "ls-remote", "--symref", "origin", "HEAD"],
            creds,
        ) else {
            return;
        };
        if !out.success() {
            return;
        }
        let Some(branch) = out.stdout.lines().find_map(|l| {
            l.strip_prefix("ref: refs/heads/")
                .and_then(|r| r.split_whitespace().next())
        }) else {
            return;
        };
        if !valid_branch(branch) {
            return;
        }
        let _ = self.git(
            sandbox,
            &[
                "-C",
                cache,
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                &format!("refs/upstream/{branch}"),
            ],
            None,
        );
    }

    /// Whether the cache has `branch` upstream (`refs/upstream/<branch>`).
    ///
    /// # Errors
    /// Invalid names or a git/io failure.
    pub fn upstream_exists(
        &self,
        sandbox: &str,
        project: &str,
        repo: &str,
        branch: &str,
    ) -> Result<bool, WorktreeError> {
        if !valid_branch(branch) {
            return Err(name_err("branch", branch));
        }
        let cache = self.cache_dir(project, repo)?;
        let lock = cache_lock(&cache);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let probe = self.git(
            sandbox,
            &[
                "-C",
                &cache.to_string_lossy(),
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/upstream/{branch}"),
            ],
            None,
        )?;
        Ok(probe.success())
    }

    /// Add the worktree of `sandbox` for `repo` on a new private branch started at the
    /// cache's `refs/upstream/<branch>`, with per-worktree push configuration.
    ///
    /// # Errors
    /// [`WorktreeError::BranchMissing`] when the cache has no such upstream branch, or a
    /// git/io failure.
    pub fn create_worktree(
        &self,
        sandbox: &str,
        project: &str,
        repo: &str,
        branch: &str,
    ) -> Result<PathBuf, WorktreeError> {
        if !valid_branch(branch) {
            return Err(name_err("branch", branch));
        }
        let cache = self.cache_dir(project, repo)?;
        let dir = self.workspace_dir(sandbox, repo)?;
        let lock = cache_lock(&cache);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cache_s = cache.to_string_lossy().into_owned();
        let dir_s = dir.to_string_lossy().into_owned();
        let upstream = format!("refs/upstream/{branch}");
        let probe = self.git(
            sandbox,
            &[
                "-C",
                &cache_s,
                "rev-parse",
                "--verify",
                "--quiet",
                &upstream,
            ],
            None,
        )?;
        if !probe.success() {
            return Err(WorktreeError::BranchMissing(branch.to_owned()));
        }
        let private = Self::private_branch(sandbox);
        if let Some(parent) = dir.parent() {
            self.exec.mkdir_p(parent, "700")?;
        }
        self.git_ok(
            sandbox,
            &[
                "-C",
                &cache_s,
                "config",
                "extensions.worktreeConfig",
                "true",
            ],
        )?;
        // With per-worktree config the bare flag must live in the cache's own config.worktree,
        // or linked worktrees would inherit `core.bare = true` and refuse work-tree commands.
        self.git_ok(
            sandbox,
            &["-C", &cache_s, "config", "--worktree", "core.bare", "true"],
        )?;
        let _ = self.git(
            sandbox,
            &["-C", &cache_s, "config", "--unset", "core.bare"],
            None,
        )?;
        self.git_ok(
            sandbox,
            &[
                "-C",
                &cache_s,
                "worktree",
                "add",
                "--quiet",
                "--no-track",
                "-b",
                &private,
                &dir_s,
                &upstream,
            ],
        )?;
        let merge = format!("refs/heads/{branch}");
        for (key, value) in [
            (format!("branch.{private}.remote"), "origin".to_owned()),
            (format!("branch.{private}.merge"), merge),
            ("push.default".to_owned(), "upstream".to_owned()),
        ] {
            self.git_ok(
                sandbox,
                &["-C", &dir_s, "config", "--worktree", &key, &value],
            )?;
        }
        Ok(dir)
    }

    /// Remove the worktree of `sandbox`, its private branch and its metadata in the cache.
    /// The shared cache itself stays.
    ///
    /// # Errors
    /// Invalid names or a failed removal.
    pub fn delete_workspace(
        &self,
        sandbox: &str,
        project: &str,
        repo: &str,
    ) -> Result<(), WorktreeError> {
        let cache = self.cache_dir(project, repo)?;
        let dir = self.workspace_dir(sandbox, repo)?;
        let lock = cache_lock(&cache);
        let _guard = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.exec.exists(&cache) {
            let cache_s = cache.to_string_lossy().into_owned();
            let dir_s = dir.to_string_lossy().into_owned();
            // Each step is best effort: a half-created worktree must still be cleaned.
            let _ = self.git(
                sandbox,
                &["-C", &cache_s, "worktree", "remove", "--force", &dir_s],
                None,
            )?;
            let _ = self.git(
                sandbox,
                &[
                    "-C",
                    &cache_s,
                    "branch",
                    "-D",
                    &Self::private_branch(sandbox),
                ],
                None,
            )?;
            let _ = self.git(sandbox, &["-C", &cache_s, "worktree", "prune"], None)?;
        }
        self.exec.remove_all(&dir)?;
        Ok(())
    }

    /// Remove the whole run directory of `sandbox`.
    ///
    /// # Errors
    /// Invalid name or a failed removal.
    pub fn delete_run_dir(&self, sandbox: &str) -> Result<(), WorktreeError> {
        let run = self.run_dir(sandbox)?;
        self.exec.remove_all(&run)?;
        Ok(())
    }
}

fn classify_fetch_failure(stderr: &str) -> WorktreeError {
    let s = stderr.to_ascii_lowercase();
    if [
        "could not read username",
        "could not read password",
        "terminal prompts disabled",
        "authentication failed",
    ]
    .iter()
    .any(|p| s.contains(p))
    {
        WorktreeError::CredentialsRequired
    } else if [
        "does not appear to be a git repository",
        "repository not found",
        "not found",
    ]
    .iter()
    .any(|p| s.contains(p))
    {
        WorktreeError::RepositoryMissing
    } else {
        WorktreeError::Git {
            op: "fetch".to_owned(),
            stderr: stderr.trim().to_owned(),
        }
    }
}
