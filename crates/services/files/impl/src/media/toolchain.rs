//! Running ffmpeg and ffprobe (CC3 plan D1). [`MediaToolchain`] is the seam: `Process` runs
//! binaries on the host or in the container the server runs in, `Docker` runs each tool in a
//! throwaway container of the pinned `wrapt-media` image, `None` is the default and answers
//! "unavailable". Arguments are argv vectors; no shell is involved anywhere.
//!
//! A tool runs with the work directory as its current directory (`Process`) or mounted at
//! `/work` (`Docker`), so every path in an argument vector is relative to it.

use std::fmt;
use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use wrapt_files_api::MediaToolchainStatus;

/// The most stdout a tool may produce (ffprobe documents are far smaller).
const STDOUT_CAP: usize = 16 * 1024 * 1024;
/// How much of a failed tool's stderr is kept for logs.
const STDERR_TAIL: usize = 4096;

/// Which binary to run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    /// `ffmpeg`.
    Ffmpeg,
    /// `ffprobe`.
    Ffprobe,
}

impl Tool {
    /// The binary name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::Ffprobe => "ffprobe",
        }
    }
}

/// What a finished tool wrote to stdout.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolOutput {
    /// Standard output (ffprobe's JSON).
    pub stdout: Vec<u8>,
}

/// Why a tool run did not succeed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ToolchainError {
    /// No toolchain, no Docker, or no image: nothing was run.
    #[error("the media toolchain is unavailable: {0}")]
    Unavailable(String),
    /// The tool ran and failed.
    #[error("{tool} failed (exit {code:?}): {stderr}")]
    Failed {
        /// `ffmpeg` or `ffprobe`.
        tool: &'static str,
        /// The exit code, `None` when a signal ended it.
        code: Option<i32>,
        /// The last bytes of stderr.
        stderr: String,
    },
    /// The tool ran past its time limit and was stopped.
    #[error("{0} timed out")]
    TimedOut(&'static str),
}

/// Runs ffmpeg and ffprobe.
#[async_trait]
pub trait MediaToolchain: Send + Sync + fmt::Debug {
    /// What is configured, for health lines.
    fn status(&self) -> MediaToolchainStatus;

    /// Runs `tool` with `args` in `work_dir` and waits at most `timeout`. Dropping the future
    /// stops the tool (a Docker container is killed by name).
    async fn run(
        &self,
        tool: Tool,
        work_dir: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<ToolOutput, ToolchainError>;
}

/// The default: nothing is configured.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoToolchain;

#[async_trait]
impl MediaToolchain for NoToolchain {
    fn status(&self) -> MediaToolchainStatus {
        MediaToolchainStatus {
            mode: "none".to_owned(),
            available: false,
        }
    }

    async fn run(
        &self,
        _: Tool,
        _: &Path,
        _: &[String],
        _: Duration,
    ) -> Result<ToolOutput, ToolchainError> {
        Err(ToolchainError::Unavailable(
            "no media toolchain is configured ([files.media] toolchain)".to_owned(),
        ))
    }
}

fn tail(bytes: &[u8]) -> String {
    let start = bytes.len().saturating_sub(STDERR_TAIL);
    String::from_utf8_lossy(&bytes[start..]).trim().to_owned()
}

/// Runs a prepared command to completion within `timeout`.
async fn execute(
    mut command: tokio::process::Command,
    tool: Tool,
    timeout: Duration,
) -> Result<ToolOutput, ExecError> {
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let child = command.spawn().map_err(|e| {
        ExecError::Unavailable(format!("cannot start `{}`: {}", tool.name(), e.kind()))
    })?;
    match tokio::time::timeout(timeout, child.wait_with_output()).await {
        Err(_) => Err(ExecError::TimedOut),
        Ok(Err(e)) => Err(ExecError::Unavailable(format!(
            "waiting for `{}` failed: {}",
            tool.name(),
            e.kind()
        ))),
        Ok(Ok(out)) if out.status.success() => {
            if out.stdout.len() > STDOUT_CAP {
                return Err(ExecError::Exit(None, "the output is too large".to_owned()));
            }
            Ok(ToolOutput { stdout: out.stdout })
        }
        Ok(Ok(out)) => Err(ExecError::Exit(out.status.code(), tail(&out.stderr))),
    }
}

enum ExecError {
    Unavailable(String),
    TimedOut,
    Exit(Option<i32>, String),
}

impl ExecError {
    fn into_toolchain(self, tool: Tool) -> ToolchainError {
        match self {
            Self::Unavailable(why) => ToolchainError::Unavailable(why),
            Self::TimedOut => ToolchainError::TimedOut(tool.name()),
            Self::Exit(code, stderr) => ToolchainError::Failed {
                tool: tool.name(),
                code,
                stderr,
            },
        }
    }
}

/// Binaries on `PATH` (or at configured paths), for a server that runs inside a container that
/// has ffmpeg.
#[derive(Debug, Clone)]
pub struct ProcessToolchain {
    ffmpeg: String,
    ffprobe: String,
}

impl ProcessToolchain {
    /// A toolchain that runs `ffmpeg` and `ffprobe`.
    #[must_use]
    pub fn new(ffmpeg: impl Into<String>, ffprobe: impl Into<String>) -> Self {
        Self {
            ffmpeg: ffmpeg.into(),
            ffprobe: ffprobe.into(),
        }
    }
}

#[async_trait]
impl MediaToolchain for ProcessToolchain {
    fn status(&self) -> MediaToolchainStatus {
        MediaToolchainStatus {
            mode: "process".to_owned(),
            available: true,
        }
    }

    async fn run(
        &self,
        tool: Tool,
        work_dir: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<ToolOutput, ToolchainError> {
        let binary = match tool {
            Tool::Ffmpeg => &self.ffmpeg,
            Tool::Ffprobe => &self.ffprobe,
        };
        let mut command = tokio::process::Command::new(binary);
        command.args(args).current_dir(work_dir);
        execute(command, tool, timeout)
            .await
            .map_err(|e| e.into_toolchain(tool))
    }
}

/// Each tool in a throwaway container: no network, the caller's uid, the work directory the
/// only mount, no image pulls.
#[derive(Debug, Clone)]
pub struct DockerToolchain {
    docker: String,
    image: Option<String>,
}

/// Kills a named container when dropped while armed (a cancelled run).
struct KillOnDrop {
    docker: String,
    name: String,
    armed: bool,
}

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if self.armed {
            kill_container_blocking(&self.docker, &self.name);
        }
    }
}

fn kill_container_blocking(docker: &str, name: &str) {
    // The named container only; failure (it already ended) is fine.
    let _ = std::process::Command::new(docker)
        .args(["kill", name])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}

impl DockerToolchain {
    /// A toolchain that runs `image` through the `docker` CLI at that path. Without an image
    /// every run is `Unavailable`.
    #[must_use]
    pub fn new(docker: impl Into<String>, image: Option<String>) -> Self {
        Self {
            docker: docker.into(),
            image: image.filter(|i| !i.is_empty()),
        }
    }

    /// The `docker` argument vector for one run: `run --rm --name <name> --network none --user
    /// <uid>:<gid> -v <work_dir>:/work -w /work <image> <tool> <args…>`, plus `--pull never` and
    /// the hardening flags. No shell: the tool and its arguments are separate argv elements.
    #[must_use]
    pub fn run_argv(
        image: &str,
        name: &str,
        work_dir: &Path,
        uid: u32,
        gid: u32,
        tool: Tool,
        args: &[String],
    ) -> Vec<String> {
        let mut argv: Vec<String> = [
            "run",
            "--rm",
            "--pull",
            "never",
            "--name",
            name,
            "--network",
            "none",
            "--cap-drop",
            "ALL",
            "--security-opt",
            "no-new-privileges",
            "--user",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        argv.push(format!("{uid}:{gid}"));
        argv.push("-v".to_owned());
        argv.push(format!("{}:/work", work_dir.display()));
        argv.push("-w".to_owned());
        argv.push("/work".to_owned());
        argv.push(image.to_owned());
        argv.push(tool.name().to_owned());
        argv.extend(args.iter().cloned());
        argv
    }
}

#[async_trait]
impl MediaToolchain for DockerToolchain {
    fn status(&self) -> MediaToolchainStatus {
        MediaToolchainStatus {
            mode: "docker".to_owned(),
            available: self.image.is_some(),
        }
    }

    async fn run(
        &self,
        tool: Tool,
        work_dir: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<ToolOutput, ToolchainError> {
        use std::os::unix::fs::MetadataExt as _;

        let Some(image) = &self.image else {
            return Err(ToolchainError::Unavailable(
                "no media image is configured ([files.media] image)".to_owned(),
            ));
        };
        let shown = work_dir.display().to_string();
        if shown.contains(':') || shown.contains(',') {
            return Err(ToolchainError::Unavailable(
                "the work directory path cannot be mounted".to_owned(),
            ));
        }
        let meta = std::fs::metadata(work_dir).map_err(|e| {
            ToolchainError::Unavailable(format!("the work directory is unreadable: {}", e.kind()))
        })?;
        let name = format!("wrapt-media-{}", uuid::Uuid::now_v7().simple());
        let argv = Self::run_argv(image, &name, work_dir, meta.uid(), meta.gid(), tool, args);
        let mut command = tokio::process::Command::new(&self.docker);
        command.args(&argv);
        let mut guard = KillOnDrop {
            docker: self.docker.clone(),
            name: name.clone(),
            armed: true,
        };
        let result = execute(command, tool, timeout).await;
        guard.armed = false;
        match result {
            Ok(out) => Ok(out),
            Err(ExecError::TimedOut) => {
                kill_container(&self.docker, &name).await;
                Err(ToolchainError::TimedOut(tool.name()))
            }
            // `docker run` itself failing (no daemon, no such image) exits 125.
            Err(ExecError::Exit(Some(125..=127), stderr)) => {
                tracing::warn!(stderr = %stderr, "files media: docker could not start the tool");
                Err(ToolchainError::Unavailable(
                    "docker could not run the media image".to_owned(),
                ))
            }
            Err(other) => {
                // The client died or errored: make sure the container is gone.
                kill_container(&self.docker, &name).await;
                Err(other.into_toolchain(tool))
            }
        }
    }
}

async fn kill_container(docker: &str, name: &str) {
    let _ = tokio::process::Command::new(docker)
        .args(["kill", name])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn docker_toolchain_builds_safe_argv() {
        let args = vec![
            "-i".to_owned(),
            "source.bin".to_owned(),
            "x; rm -rf /".to_owned(),
        ];
        let argv = DockerToolchain::run_argv(
            "wrapt-media:dev",
            "wrapt-media-abc",
            Path::new("/var/work/job-1"),
            501,
            20,
            Tool::Ffmpeg,
            &args,
        );
        let at = |flag: &str| argv.iter().position(|a| a == flag).unwrap();
        assert_eq!(argv[0], "run");
        assert!(argv.contains(&"--rm".to_owned()));
        assert_eq!(argv[at("--name") + 1], "wrapt-media-abc");
        assert_eq!(argv[at("--network") + 1], "none");
        assert_eq!(argv[at("--user") + 1], "501:20");
        assert_eq!(argv[at("-v") + 1], "/var/work/job-1:/work");
        assert_eq!(argv[at("-w") + 1], "/work");
        assert_eq!(argv[at("--pull") + 1], "never");
        // The image comes right before the tool, and the tool's arguments follow untouched.
        let image = at("wrapt-media:dev");
        assert_eq!(argv[image + 1], "ffmpeg");
        assert_eq!(&argv[image + 2..], &args[..]);
        // No shell anywhere.
        for shell in ["sh", "bash", "-c", "/bin/sh"] {
            assert!(!argv.contains(&shell.to_owned()), "{shell}");
        }
        // ffprobe is a tool name, not an argument.
        let probe =
            DockerToolchain::run_argv("img", "n", Path::new("/w"), 1, 2, Tool::Ffprobe, &[]);
        assert_eq!(probe.last().unwrap(), "ffprobe");
    }

    #[tokio::test]
    async fn a_docker_toolchain_without_an_image_or_binary_is_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let none = DockerToolchain::new("docker", None);
        assert!(!none.status().available);
        let err = none
            .run(Tool::Ffprobe, dir.path(), &[], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolchainError::Unavailable(_)), "{err}");
        let missing = DockerToolchain::new("/nonexistent/docker-cli", Some("img".to_owned()));
        let err = missing
            .run(Tool::Ffprobe, dir.path(), &[], Duration::from_secs(5))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolchainError::Unavailable(_)), "{err}");
        assert_eq!(NoToolchain.status().mode, "none");
    }
}
