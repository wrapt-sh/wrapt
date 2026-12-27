//! The host toolchain bundle and the tools it relies on (OS4d, ADR-0117 section 4).
//!
//! Layout of one bundle, `<toolchain_dir>/<version>/` (or `<toolchain_dir>` itself when it
//! holds a `VERSION` file):
//!
//! | Path | What |
//! |---|---|
//! | `VERSION` | the bundle version, one line |
//! | `hooks/` | the hook scripts of `images/thread` |
//! | `skills/claude/`, `skills/codex/` | managed skills per agent |
//! | `plugins/` | the Claude Code plugin marketplace |
//! | `bin/wrapt` | the `wrapt` CLI wrapper |
//! | `agent-driver/src/main.ts` | the headless agent driver (run by `node`) |
//!
//! The agent CLIs (`claude`, `codex`, `opencode`), `git` and `tmux` are the person's own installations and
//! are detected on the agent's `PATH`; the doctor of a later group reuses these helpers.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

use crate::asuser::{AsUser, Invocation};

/// The agent CLIs detected on `PATH` (ADR-0118 built-in provider ids).
pub const AGENT_CLIS: [&str; 3] = ["claude", "codex", "opencode"];

/// A verified bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolchain {
    pub root: PathBuf,
    pub version: String,
}

/// One thing wrong with a bundle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolchainProblem {
    /// The directory does not exist or holds no bundle.
    NoBundle { dir: PathBuf },
    /// `VERSION` is missing or empty.
    NoVersion { path: PathBuf },
    /// A required entry is missing.
    Missing { what: &'static str, path: PathBuf },
}

impl ToolchainProblem {
    /// A plain sentence.
    #[must_use]
    pub fn message(&self) -> String {
        match self {
            Self::NoBundle { dir } => format!("no toolchain bundle in {}", dir.display()),
            Self::NoVersion { path } => {
                format!(
                    "the toolchain version file {} is missing or empty",
                    path.display()
                )
            }
            Self::Missing { what, path } => {
                format!("the toolchain has no {what} at {}", path.display())
            }
        }
    }
}

impl Toolchain {
    #[must_use]
    pub fn hooks_dir(&self) -> PathBuf {
        self.root.join("hooks")
    }
    #[must_use]
    pub fn claude_skills_dir(&self) -> PathBuf {
        self.root.join("skills/claude")
    }
    #[must_use]
    pub fn codex_skills_dir(&self) -> PathBuf {
        self.root.join("skills/codex")
    }
    #[must_use]
    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join("plugins")
    }
    #[must_use]
    pub fn bin_dir(&self) -> PathBuf {
        self.root.join("bin")
    }
    #[must_use]
    pub fn wp(&self) -> PathBuf {
        self.root.join("bin/wrapt")
    }
    #[must_use]
    pub fn driver_main(&self) -> PathBuf {
        self.root.join("agent-driver/src/main.ts")
    }

    /// The headless driver command line threadd splits on whitespace (so no path with spaces).
    #[must_use]
    pub fn driver_command(&self) -> String {
        format!(
            "node --disable-warning=ExperimentalWarning {}",
            self.driver_main().display()
        )
    }
}

fn read_version(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

/// Verify the layout of the bundle at `root`.
///
/// # Errors
/// Every problem found, so the doctor can list them all.
pub fn verify(root: &Path) -> Result<Toolchain, Vec<ToolchainProblem>> {
    if !root.is_dir() {
        return Err(vec![ToolchainProblem::NoBundle {
            dir: root.to_path_buf(),
        }]);
    }
    let mut problems = Vec::new();
    let version_path = root.join("VERSION");
    let version = read_version(&version_path);
    if version.is_none() {
        problems.push(ToolchainProblem::NoVersion { path: version_path });
    }
    let tc = Toolchain {
        root: root.to_path_buf(),
        version: version.clone().unwrap_or_default(),
    };
    for (what, path, dir) in [
        ("hooks directory", tc.hooks_dir(), true),
        ("Claude skills directory", tc.claude_skills_dir(), true),
        ("Codex skills directory", tc.codex_skills_dir(), true),
        ("wp wrapper", tc.wp(), false),
        ("agent driver", tc.driver_main(), false),
    ] {
        let ok = if dir { path.is_dir() } else { path.is_file() };
        if !ok {
            problems.push(ToolchainProblem::Missing { what, path });
        }
    }
    if problems.is_empty() {
        Ok(tc)
    } else {
        Err(problems)
    }
}

/// Find the bundle under `dir`: `dir` itself when it holds a `VERSION` file, otherwise its
/// newest version directory (the last name in sorted order that holds a `VERSION` file).
///
/// # Errors
/// [`ToolchainProblem::NoBundle`] or the layout problems of [`verify`].
pub fn resolve(dir: &Path) -> Result<Toolchain, Vec<ToolchainProblem>> {
    if dir.join("VERSION").is_file() {
        return verify(dir);
    }
    let mut versions: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|rd| {
            rd.filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.join("VERSION").is_file())
                .collect()
        })
        .unwrap_or_default();
    versions.sort();
    match versions.pop() {
        Some(root) => verify(&root),
        None => Err(vec![ToolchainProblem::NoBundle {
            dir: dir.to_path_buf(),
        }]),
    }
}

/// What detection found for one tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolStatus {
    pub name: String,
    pub path: Option<PathBuf>,
    pub version: Option<String>,
}

impl ToolStatus {
    #[must_use]
    pub fn found(&self) -> bool {
        self.path.is_some()
    }
}

/// Everything detection reports; the doctor prints it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detected {
    pub git: ToolStatus,
    pub tmux: ToolStatus,
    pub agents: Vec<ToolStatus>,
    pub systemd_run: ToolStatus,
}

/// Find `name` in the `:`-separated `path_env` as an executable file.
#[must_use]
pub fn find_in_path(name: &str, path_env: &str) -> Option<PathBuf> {
    all_in_path(name, path_env).next()
}

/// Every executable file `name` in `path_env`, in its order.
fn all_in_path<'a>(name: &'a str, path_env: &'a str) -> impl Iterator<Item = PathBuf> + 'a {
    use std::os::unix::fs::PermissionsExt;
    path_env
        .split(':')
        .filter(move |d| !d.is_empty() && !name.is_empty() && !name.contains('/'))
        .map(move |d| Path::new(d).join(name))
        .filter(|p| {
            std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

/// This computer's Claude Code for a thread (see [`claude_for_threads`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClaudeForThreads {
    /// The copy to run, when there is one.
    pub binary: Option<PathBuf>,
    /// Why no thread may run it, for the person.
    pub unusable: Option<String>,
}

/// How long [`claude_for_threads`] should wait for answers that usually take less than a second.
pub const CLAUDE_ANSWER_LIMIT: Duration = Duration::from_secs(10);

/// Everything `binary` prints, or `None` when it did not start, or when `wait` said no before it
/// ended: then it is killed with everything it started.
fn ask(
    exec: &dyn AsUser,
    binary: &Path,
    args: &[&str],
    env: &[(String, String)],
    wait: &dyn Fn() -> bool,
) -> Option<String> {
    let binary = binary.to_string_lossy();
    let mut full = vec!["-c", r#"exec "$0" "$@" 2>&1"#, &*binary];
    full.extend(args);
    let mut child = exec
        .spawn_piped(&Invocation::new("/bin/sh", &full).with_env(env.to_vec()))
        .ok()?;
    let pid = child.id();
    let mut stdout = child.stdout.take()?;
    let (answer, answered) = mpsc::channel();
    std::thread::spawn(move || {
        drop(child.stdin.take());
        let mut text = Vec::new();
        let _ = stdout.read_to_end(&mut text);
        let _ = child.wait();
        let _ = answer.send(text);
    });
    loop {
        match answered.recv_timeout(Duration::from_millis(20)) {
            Ok(text) => return Some(String::from_utf8_lossy(&text).into_owned()),
            Err(RecvTimeoutError::Timeout) if wait() => {}
            Err(_) => {
                let group = format!("-{pid}");
                let _ = exec.run(&Invocation::new("kill", &["-s", "KILL", "--", &group]));
                return None;
            }
        }
    }
}

/// The first Claude Code in `path_env` that can be kept out of the person's own setup (ADR-0118,
/// amendment 2026-12-20): it knows `--project-config-root`, since 2.1.275. So Wrapt's pinned
/// copy is used when the person's own is older. If none knows it, the first one is returned with
/// the reason it must not run. Each is asked with a command that fails before it does anything (a
/// relative folder); any other answer than "unknown option" counts as yes, so that an unrelated
/// problem is reported by the thread itself. `env` is the whole environment of the question. A copy
/// that does not answer is ended as soon as `wait` says no.
#[must_use]
pub fn claude_for_threads(
    exec: &dyn AsUser,
    path_env: &str,
    env: &[(String, String)],
    wait: &dyn Fn() -> bool,
) -> ClaudeForThreads {
    let ask = |binary: &Path, args: &[&str]| ask(exec, binary, args, env, wait);
    let mut first = None;
    for binary in all_in_path("claude", path_env) {
        let old = ask(&binary, &["--project-config-root", "relative", "-p", "x"])
            .is_some_and(|answer| answer.contains("unknown option"));
        if !old {
            return ClaudeForThreads {
                binary: Some(binary),
                unusable: None,
            };
        }
        first.get_or_insert(binary);
    }
    let unusable = first.as_deref().map(|binary| {
        let version = ask(binary, &["--version"])
            .and_then(|answer| answer.split_whitespace().next().map(|v| format!(" {v}")))
            .unwrap_or_default();
        format!(
            "Claude Code{version} on this computer cannot keep your own Claude setup out of a thread. \
             Update it with `claude update`, then try again."
        )
    });
    ClaudeForThreads {
        binary: first,
        unusable,
    }
}

/// Detect one tool as the agent identity: look it up in `path_env` and ask it for
/// `--version` through `exec`. A missing tool is a status, not an error.
#[must_use]
pub fn detect_tool(exec: &dyn AsUser, name: &str, path_env: &str, version_arg: &str) -> ToolStatus {
    let env = vec![("PATH".to_owned(), path_env.to_owned())];
    // `command -v` with the name as a positional parameter: no interpolation.
    let found = exec
        .run(&Invocation::new("sh", &["-c", "command -v \"$1\"", "sh", name]).with_env(env.clone()))
        .ok()
        .filter(crate::asuser::Output::success)
        .map(|o| o.stdout.trim().to_owned())
        .filter(|p| p.starts_with('/'))
        .map(PathBuf::from);
    let version = found.as_ref().and_then(|p| {
        exec.run(&Invocation::new(&p.to_string_lossy(), &[version_arg]).with_env(env))
            .ok()
            .filter(crate::asuser::Output::success)
            .and_then(|o| o.stdout.lines().next().map(|l| l.trim().to_owned()))
            .filter(|l| !l.is_empty())
    });
    ToolStatus {
        name: name.to_owned(),
        path: found,
        version,
    }
}

/// Detect `git`, `tmux`, the agent CLIs and `systemd-run` on `path_env`.
#[must_use]
pub fn detect_all(exec: &dyn AsUser, path_env: &str) -> Detected {
    Detected {
        git: detect_tool(exec, "git", path_env, "--version"),
        tmux: detect_tool(exec, "tmux", path_env, "-V"),
        agents: AGENT_CLIS
            .iter()
            .map(|a| detect_tool(exec, a, path_env, "--version"))
            .collect(),
        systemd_run: detect_tool(exec, "systemd-run", path_env, "--version"),
    }
}
