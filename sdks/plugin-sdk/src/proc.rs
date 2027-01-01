//! Running `git` and `ssh-keygen` with a timeout (std only; the callers wrap these blocking
//! calls in `spawn_blocking`).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::refusal::Refusal;

/// Timeout of a fetch.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(120);
/// Timeout of local git and ssh-keygen work.
pub const LOCAL_TIMEOUT: Duration = Duration::from_secs(60);

/// Most output kept from a command that is not streamed.
const MAX_CAPTURE: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct Output {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub stderr: String,
}

impl Output {
    pub fn stderr_trimmed(&self) -> String {
        let mut s = self.stderr.trim().to_string();
        if s.len() > 2000 {
            s.truncate(2000);
        }
        s
    }
}

/// A `git` command with the safe defaults of D12.
pub(crate) fn git(repo: Option<&Path>, allow_file: bool) -> Command {
    let mut cmd = Command::new("git");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_OBJECT_DIRECTORY",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("LC_ALL", "C")
        .env("LANG", "C");
    if std::env::var_os("GIT_SSH_COMMAND").is_none() {
        cmd.env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes");
    }
    cmd.args([
        "-c",
        "protocol.ext.allow=never",
        "-c",
        "core.hooksPath=/dev/null",
    ]);
    if allow_file {
        cmd.args(["-c", "protocol.file.allow=always"]);
    }
    if let Some(repo) = repo {
        cmd.arg("-C").arg(repo);
    }
    cmd
}

fn drain<R: Read + Send + 'static>(mut r: R) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = (&mut r).take(MAX_CAPTURE).read_to_end(&mut buf);
        // Keep reading so the child never blocks on a full pipe.
        let _ = std::io::copy(&mut r, &mut std::io::sink());
        buf
    })
}

/// Starts a program. A missing one is told apart, because only a person can install it.
fn spawn(cmd: &mut Command) -> Result<Child, Refusal> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    if program == "git" && only_offers_git() {
        return Err(Refusal::ToolMissing(program));
    }
    cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            Refusal::ToolMissing(program)
        } else {
            Refusal::FetchFailed(format!("cannot run {program:?}: {e}"))
        }
    })
}

/// A Mac without Apple's developer tools has a `git` that only opens a window which offers them.
/// Nobody asked for that window when the server looks for updates.
#[cfg(target_os = "macos")]
fn only_offers_git() -> bool {
    static REAL: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    if REAL.get().is_some() {
        return false;
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let first = std::env::split_paths(&path)
        .map(|dir| dir.join("git"))
        .find(|git| git.is_file());
    let real = first.as_deref() != Some(Path::new("/usr/bin/git"))
        || Command::new("/usr/bin/xcode-select")
            .arg("-p")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success());
    if real {
        let _ = REAL.set(());
    }
    !real
}

#[cfg(not(target_os = "macos"))]
fn only_offers_git() -> bool {
    false
}

/// Run a command to completion, feeding `stdin`, killing it after `timeout`.
pub(crate) fn run(
    cmd: &mut Command,
    stdin: Option<&[u8]>,
    timeout: Duration,
) -> Result<Output, Refusal> {
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = spawn(cmd)?;
    let writer = child.stdin.take().map(|mut pipe| {
        let data = stdin.unwrap_or_default().to_vec();
        std::thread::spawn(move || {
            let _ = pipe.write_all(&data);
        })
    });
    let out = child.stdout.take().map(drain);
    let err = child.stderr.take().map(drain);
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Ok(s),
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("{:?} timed out", cmd.get_program()));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => break Err(e.to_string()),
        }
    };
    if let Some(w) = writer {
        let _ = w.join();
    }
    let stdout = out.and_then(|h| h.join().ok()).unwrap_or_default();
    let stderr = err.and_then(|h| h.join().ok()).unwrap_or_default();
    Ok(Output {
        status: status.map_err(Refusal::FetchFailed)?,
        stdout,
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
    })
}

/// A running command whose stdout the caller reads.
pub(crate) struct Streaming {
    pub child: Child,
    stderr: Option<JoinHandle<Vec<u8>>>,
}

impl Streaming {
    pub fn spawn(cmd: &mut Command) -> Result<Self, Refusal> {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = spawn(cmd)?;
        let stderr = child.stderr.take().map(drain);
        Ok(Self { child, stderr })
    }

    pub fn stdout(&mut self) -> Result<std::process::ChildStdout, Refusal> {
        let stdout = self.child.stdout.take();
        stdout.ok_or_else(|| Refusal::FetchFailed("no stdout".to_owned()))
    }

    /// Stop the command (the caller found a reason to give up).
    pub fn abort(mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if let Some(h) = self.stderr.take() {
            let _ = h.join();
        }
    }

    /// Wait for a clean exit; the error carries stderr.
    pub fn finish(mut self) -> Result<(), String> {
        let status = self.child.wait().map_err(|e| e.to_string())?;
        let stderr = self
            .stderr
            .take()
            .and_then(|h| h.join().ok())
            .unwrap_or_default();
        if status.success() {
            Ok(())
        } else {
            Err(String::from_utf8_lossy(&stderr).trim().to_string())
        }
    }
}

/// A temporary directory removed on drop (mode 0700 on unix).
#[derive(Debug)]
pub(crate) struct Scratch {
    path: PathBuf,
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

impl Scratch {
    pub fn new() -> std::io::Result<Self> {
        let base = std::env::temp_dir();
        for _ in 0..100 {
            use std::hash::{BuildHasher, Hasher};
            let nanos = std::hash::RandomState::new().build_hasher().finish();
            let path = base.join(format!(
                "wrapt-sdk-{}-{nanos}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let mut builder = std::fs::DirBuilder::new();
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            match builder.create(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(std::io::Error::other("cannot create a scratch directory"))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn a_program_that_is_not_there_is_named() {
        let mut cmd = Command::new("wrapt-no-such-program");
        let missing = Refusal::ToolMissing("wrapt-no-such-program".to_owned());
        let e = run(&mut cmd, None, LOCAL_TIMEOUT).unwrap_err();
        assert_eq!(e, missing);
        let Err(e) = Streaming::spawn(&mut cmd) else {
            panic!("it started");
        };
        assert_eq!(e, missing);
        // Something that is there and cannot be run is another thing.
        let e = run(&mut Command::new("/"), None, LOCAL_TIMEOUT).unwrap_err();
        assert_eq!(e.code(), "fetch_failed");
    }
}
