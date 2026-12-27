//! Running the external tools: fixed argv (never a shell), a cleared environment plus an
//! allow-list, output capped, every command in its own process group, and a cancel that stops the
//! whole group (SIGTERM, then SIGKILL after five seconds).

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::process::{Child, Command};
use tokio_util::sync::CancellationToken;

use crate::error::{LimaError, one_line};

/// The most output kept per stream.
pub const OUTPUT_CAP: usize = 256 * 1024;

/// Environment variables a tool may inherit.
const ALLOWED_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "LIMA_HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
];

/// The longest a line may grow before it is cut and handed on.
const LINE_CAP: usize = 64 * 1024;
/// How long a cancelled group gets between SIGTERM and SIGKILL.
const GRACE: Duration = Duration::from_secs(5);

/// What one command printed.
#[derive(Debug, Clone)]
pub struct Ran {
    /// Whether it exited with 0.
    pub ok: bool,
    /// Standard output (the first [`OUTPUT_CAP`] bytes).
    pub stdout: String,
    /// Standard error (the last [`OUTPUT_CAP`] bytes).
    pub stderr: String,
}

/// The tools a setup uses.
#[derive(Debug, Clone)]
pub struct Tools {
    limactl: PathBuf,
    docker: Option<PathBuf>,
    cancel: CancellationToken,
}

/// One command to run.
struct Spec<'a> {
    program: &'a Path,
    args: &'a [&'a str],
    stdin: Option<&'a [u8]>,
    cwd: Option<&'a Path>,
    env: Vec<(&'a str, String)>,
    path_first: Option<&'a Path>,
}

impl<'a> Spec<'a> {
    fn new(program: &'a Path, args: &'a [&'a str]) -> Self {
        Self {
            program,
            args,
            stdin: None,
            cwd: None,
            env: Vec::new(),
            path_first: None,
        }
    }
}

impl Tools {
    /// Tools with this `limactl` and no `docker`.
    #[must_use]
    pub fn new(limactl: impl Into<PathBuf>) -> Self {
        Self {
            limactl: limactl.into(),
            docker: None,
            cancel: CancellationToken::new(),
        }
    }

    /// The `docker` command-line tool (its directory goes first on the `PATH` of a build).
    #[must_use]
    pub fn with_docker(mut self, docker: impl Into<PathBuf>) -> Self {
        self.docker = Some(docker.into());
        self
    }

    /// A token that stops every command of these tools: the whole process group gets SIGTERM, then
    /// SIGKILL after five seconds, and the call returns [`LimaError::Cancelled`].
    #[must_use]
    pub fn with_cancel(mut self, token: CancellationToken) -> Self {
        self.cancel = token;
        self
    }

    /// The `limactl` path.
    #[must_use]
    pub fn limactl(&self) -> &Path {
        &self.limactl
    }

    /// The `docker` path, if any.
    #[must_use]
    pub fn docker(&self) -> Option<&Path> {
        self.docker.as_deref()
    }

    /// Runs `limactl args...`.
    ///
    /// # Errors
    /// [`LimaError::Start`] or [`LimaError::Cancelled`].
    pub async fn lima(&self, args: &[&str]) -> Result<Ran, LimaError> {
        run(&self.cancel, Spec::new(&self.limactl, args), None).await
    }

    /// Runs `limactl args...` with `stdin`.
    ///
    /// # Errors
    /// [`LimaError::Start`] or [`LimaError::Cancelled`].
    pub async fn lima_stdin(&self, args: &[&str], stdin: &[u8]) -> Result<Ran, LimaError> {
        let mut spec = Spec::new(&self.limactl, args);
        spec.stdin = Some(stdin);
        run(&self.cancel, spec, None).await
    }

    /// Runs `limactl args...`; a failure is [`LimaError::Failed`] naming `what`.
    ///
    /// # Errors
    /// As [`Tools::lima`], and [`LimaError::Failed`].
    pub async fn lima_ok(&self, args: &[&str], what: &str) -> Result<String, LimaError> {
        ok_or_failed(self.lima(args).await?, what)
    }

    /// Runs `docker args...` inside the VM: `limactl shell <vm> -- docker args...`.
    ///
    /// # Errors
    /// [`LimaError::Start`] or [`LimaError::Cancelled`].
    pub async fn vm_docker(&self, vm: &str, args: &[&str]) -> Result<Ran, LimaError> {
        let mut full = vec!["shell", vm, "--", "docker"];
        full.extend_from_slice(args);
        self.lima(&full).await
    }

    /// As [`Tools::vm_docker`]; a failure is [`LimaError::Failed`] naming `what`.
    ///
    /// # Errors
    /// As [`Tools::vm_docker`], and [`LimaError::Failed`].
    pub async fn vm_docker_ok(
        &self,
        vm: &str,
        args: &[&str],
        what: &str,
    ) -> Result<String, LimaError> {
        ok_or_failed(self.vm_docker(vm, args).await?, what)
    }

    /// Runs `bash <script> args...` from a source tree, streaming its lines to `on_line`. The
    /// Docker client talks to `docker_host`; `DOCKER_CONTEXT`, `DOCKER_TLS*` and
    /// `DOCKER_CERT_PATH` are absent, `WRAPT_THREAD_MIN_FREE_GB` is 0 (the caller checked the
    /// space) and the `docker` directory is first on the `PATH`.
    pub(crate) async fn script(
        &self,
        source_dir: &Path,
        script: &str,
        args: &[&str],
        docker_host: &str,
        on_line: &mut (dyn FnMut(&str) + Send),
    ) -> Result<Ran, LimaError> {
        let mut full = vec![script];
        full.extend_from_slice(args);
        let mut spec = Spec::new(Path::new("bash"), &full);
        spec.cwd = Some(source_dir);
        spec.env = vec![
            ("DOCKER_HOST", docker_host.to_owned()),
            ("WRAPT_THREAD_MIN_FREE_GB", "0".to_owned()),
        ];
        spec.path_first = self.docker.as_deref().and_then(Path::parent);
        run(&self.cancel, spec, Some(on_line)).await
    }
}

fn ok_or_failed(ran: Ran, what: &str) -> Result<String, LimaError> {
    if ran.ok {
        Ok(ran.stdout)
    } else {
        Err(LimaError::Failed {
            what: what.to_owned(),
            stderr: one_line(&ran.stderr),
        })
    }
}

fn start_error(program: &Path, e: &std::io::Error) -> LimaError {
    LimaError::Start {
        program: program.display().to_string(),
        message: one_line(&e.to_string()),
    }
}

/// Keeps the head (stdout) or the tail (stderr) of a stream and hands whole lines on.
struct Sink {
    kept: Vec<u8>,
    keep_tail: bool,
    pending: Vec<u8>,
}

impl Sink {
    fn new(keep_tail: bool) -> Self {
        Self {
            kept: Vec::new(),
            keep_tail,
            pending: Vec::new(),
        }
    }

    fn push(&mut self, chunk: &[u8], on_line: &mut Option<&mut (dyn FnMut(&str) + Send)>) {
        if self.keep_tail {
            self.kept.extend_from_slice(chunk);
            if self.kept.len() > OUTPUT_CAP {
                let cut = self.kept.len() - OUTPUT_CAP;
                self.kept.drain(..cut);
            }
        } else if self.kept.len() < OUTPUT_CAP {
            let room = OUTPUT_CAP - self.kept.len();
            self.kept.extend_from_slice(&chunk[..chunk.len().min(room)]);
        }
        let Some(callback) = on_line.as_deref_mut() else {
            return;
        };
        for &byte in chunk {
            if byte == b'\n' {
                callback(String::from_utf8_lossy(&self.pending).trim_end_matches('\r'));
                self.pending.clear();
            } else {
                self.pending.push(byte);
                if self.pending.len() >= LINE_CAP {
                    callback(&String::from_utf8_lossy(&self.pending));
                    self.pending.clear();
                }
            }
        }
    }

    fn finish(mut self, on_line: &mut Option<&mut (dyn FnMut(&str) + Send)>) -> String {
        if let Some(callback) = on_line.as_deref_mut()
            && !self.pending.is_empty()
        {
            callback(&String::from_utf8_lossy(&self.pending));
            self.pending.clear();
        }
        String::from_utf8_lossy(&self.kept).into_owned()
    }
}

async fn run(
    cancel: &CancellationToken,
    spec: Spec<'_>,
    mut on_line: Option<&mut (dyn FnMut(&str) + Send)>,
) -> Result<Ran, LimaError> {
    if cancel.is_cancelled() {
        return Err(LimaError::Cancelled);
    }
    let mut command = Command::new(spec.program);
    command
        .args(spec.args)
        .env_clear()
        .stdin(if spec.stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    for name in ALLOWED_ENV {
        if let Some(value) = std::env::var_os(name) {
            if *name == "PATH"
                && let Some(first) = spec.path_first
            {
                let mut paths = vec![first.to_path_buf()];
                paths.extend(std::env::split_paths(&value));
                if let Ok(joined) = std::env::join_paths(paths) {
                    command.env(name, joined);
                    continue;
                }
            }
            command.env(name, value);
        }
    }
    if std::env::var_os("PATH").is_none()
        && let Some(first) = spec.path_first
    {
        command.env("PATH", first);
    }
    for (name, value) in &spec.env {
        command.env(name, value);
    }
    if let Some(cwd) = spec.cwd {
        command.current_dir(cwd);
    }
    let mut child = command.spawn().map_err(|e| start_error(spec.program, &e))?;
    if let (Some(bytes), Some(mut pipe)) = (spec.stdin, child.stdin.take()) {
        // A tool that exits early closes the pipe; its exit status tells the story.
        let _ = pipe.write_all(bytes).await;
        drop(pipe);
    }
    let (Some(mut out), Some(mut err)) = (child.stdout.take(), child.stderr.take()) else {
        return Err(LimaError::Start {
            program: spec.program.display().to_string(),
            message: "no output pipes".to_owned(),
        });
    };
    let (mut out_sink, mut err_sink) = (Sink::new(false), Sink::new(true));
    let (mut out_buf, mut err_buf) = (vec![0_u8; 8192], vec![0_u8; 8192]);
    let (mut out_open, mut err_open) = (true, true);
    while out_open || err_open {
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                stop_group(&mut child).await;
                return Err(LimaError::Cancelled);
            }
            read = out.read(&mut out_buf), if out_open => match read {
                Ok(n) if n > 0 => out_sink.push(&out_buf[..n], &mut on_line),
                _ => out_open = false,
            },
            read = err.read(&mut err_buf), if err_open => match read {
                Ok(n) if n > 0 => err_sink.push(&err_buf[..n], &mut on_line),
                _ => err_open = false,
            },
        }
    }
    let status = tokio::select! {
        biased;
        () = cancel.cancelled() => {
            stop_group(&mut child).await;
            return Err(LimaError::Cancelled);
        }
        status = child.wait() => status.map_err(|e| start_error(spec.program, &e))?,
    };
    Ok(Ran {
        ok: status.success(),
        stdout: out_sink.finish(&mut on_line),
        stderr: err_sink.finish(&mut on_line),
    })
}

/// SIGTERM to the whole group, SIGKILL after the grace time (or once the leader is gone, for any
/// descendant that ignored the TERM), then reaps the child.
async fn stop_group(child: &mut Child) {
    if let Some(pid) = child.id() {
        signal_group(pid, "TERM").await;
        let deadline = tokio::time::Instant::now() + GRACE;
        while tokio::time::Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        signal_group(pid, "KILL").await;
    }
    let _ = child.kill().await;
}

async fn signal_group(pid: u32, signal: &str) {
    let _ = Command::new("kill")
        .args(["-s", signal, "--", &format!("-{pid}")])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
}
