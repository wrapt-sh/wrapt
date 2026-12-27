//! The VM: version, template, create or start, mounts, socket, guard, Sysbox.

use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::error::{LimaError, one_line};
use crate::tools::Tools;

/// The VM template (a byte copy of `dev/threads-vm/harness-threads.yaml`; a test compares them).
pub const TEMPLATE: &str = include_str!("../assets/harness-threads.yaml");
/// The host guard (a byte copy of `dev/threads-vm/host-guard.sh`).
pub const GUARD: &str = include_str!("../assets/vm-host-guard.sh");
/// The label the template's `daemon.json` gives the VM's Docker daemon.
pub const THREADS_VM_LABEL: &str = "harness.threads-vm=true";

/// Sizes of a new VM.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    /// CPUs.
    pub cpus: u32,
    /// Memory in GiB.
    pub memory_gib: u32,
    /// Disk in GiB.
    pub disk_gib: u32,
}

/// What to do with a VM of this name that already exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existing {
    /// Use it (the CLI).
    Reuse,
    /// Use it only when the caller owns it (`true`); else [`LimaError::VmNameTaken`], before any
    /// start or shell.
    RefuseUnlessOwned(bool),
}

/// What [`ensure_vm`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmOutcome {
    /// It was running.
    Reused,
    /// It was stopped and is started.
    Started,
    /// It did not exist and is created and started.
    Created,
}

impl VmOutcome {
    /// `reused`, `started` or `created`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reused => "reused",
            Self::Started => "started",
            Self::Created => "created",
        }
    }
}

/// What [`write_template`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateWrite {
    /// The file was absent.
    Written,
    /// The file differed.
    Updated,
    /// The file was already current.
    Unchanged,
}

impl TemplateWrite {
    /// `written`, `updated` or `unchanged`.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Written => "written",
            Self::Updated => "updated",
            Self::Unchanged => "unchanged",
        }
    }
}

/// Lima 2.2.0 up to, not including, 3.
#[must_use]
pub fn version_ok(text: &str) -> bool {
    text.split_whitespace()
        .find(|t| t.starts_with(|c: char| c.is_ascii_digit()))
        .is_some_and(|token| {
            let mut parts = token.split('.').map(|p| {
                p.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u32>()
            });
            matches!((parts.next(), parts.next(), parts.next()),
                (Some(Ok(2)), Some(Ok(minor)), Some(Ok(_))) if minor >= 2)
        })
}

/// A Lima instance name: letters, digits, `_`, `.` and `-`, starting with a letter or digit, up to
/// 63 characters.
#[must_use]
pub fn valid_vm_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 63
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Comma-separated TCP ports from 1 to 65535, possibly empty.
#[must_use]
pub fn valid_ports(ports: &str) -> bool {
    ports.is_empty()
        || ports.split(',').all(|p| {
            !p.is_empty()
                && p.len() <= 5
                && p.bytes().all(|b| b.is_ascii_digit())
                && p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
        })
}

fn vm_name(name: &str) -> Result<&str, LimaError> {
    if valid_vm_name(name) {
        Ok(name)
    } else {
        Err(LimaError::BadArgument(
            "a Lima instance name is letters, digits, `_`, `.` and `-`, starting with a letter or digit, up to 63 characters"
                .to_owned(),
        ))
    }
}

/// `limactl --version`, checked; returns the version text.
///
/// # Errors
/// [`LimaError::Version`] or a failed tool.
pub async fn check_version(tools: &Tools) -> Result<String, LimaError> {
    let version = tools.lima_ok(&["--version"], "limactl --version").await?;
    if version_ok(&version) {
        Ok(version)
    } else {
        Err(LimaError::Version(one_line(&version)))
    }
}

fn io_error(what: &str, path: &Path, e: &std::io::Error) -> LimaError {
    LimaError::Io {
        what: what.to_owned(),
        path: path.display().to_string(),
        message: e.to_string(),
    }
}

/// Writes the template (0600 in a 0700 directory) when it is absent or different.
///
/// # Errors
/// [`LimaError::Io`] or [`LimaError::BadArgument`].
pub fn write_template(dir: &Path, name: &str) -> Result<(PathBuf, TemplateWrite), LimaError> {
    use std::io::Write as _;
    #[cfg(unix)]
    use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
    let name = vm_name(name)?;
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    builder.mode(0o700);
    builder
        .create(dir)
        .map_err(|e| io_error("create", dir, &e))?;
    #[cfg(unix)]
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| io_error("restrict", dir, &e))?;
    let file = dir.join(format!("{name}.yaml"));
    let result = match std::fs::read_to_string(&file) {
        Ok(text) if text == TEMPLATE => TemplateWrite::Unchanged,
        Ok(_) => TemplateWrite::Updated,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => TemplateWrite::Written,
        Err(e) => return Err(io_error("read", &file, &e)),
    };
    if result != TemplateWrite::Unchanged {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut handle = options
            .open(&file)
            .map_err(|e| io_error("write", &file, &e))?;
        handle
            .write_all(TEMPLATE.as_bytes())
            .map_err(|e| io_error("write", &file, &e))?;
    }
    #[cfg(unix)]
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
        .map_err(|e| io_error("restrict", &file, &e))?;
    Ok((file, result))
}

/// Creates (then starts), starts or reuses the VM; sizes of an existing VM are kept.
///
/// # Errors
/// [`LimaError::VmNameTaken`], [`LimaError::BadArgument`], or a failed tool.
pub async fn ensure_vm(
    tools: &Tools,
    name: &str,
    sizes: Sizes,
    template: &Path,
    existing: Existing,
) -> Result<VmOutcome, LimaError> {
    let name = vm_name(name)?;
    let listed = tools
        .lima_ok(&["list", "--format", "{{.Name}}"], "limactl list")
        .await?;
    if listed.lines().any(|l| l.trim() == name) {
        if existing == Existing::RefuseUnlessOwned(false) {
            return Err(LimaError::VmNameTaken(name.to_owned()));
        }
        let status = tools
            .lima_ok(&["list", name, "--format", "{{.Status}}"], "limactl list")
            .await?;
        if status.trim() == "Running" {
            Ok(VmOutcome::Reused)
        } else {
            tools.lima_ok(&["start", name], "limactl start").await?;
            Ok(VmOutcome::Started)
        }
    } else {
        let template = template.display().to_string();
        tools
            .lima_ok(
                &[
                    "create",
                    &format!("--name={name}"),
                    &format!("--cpus={}", sizes.cpus),
                    &format!("--memory={}", sizes.memory_gib),
                    &format!("--disk={}", sizes.disk_gib),
                    &template,
                ],
                "limactl create",
            )
            .await?;
        tools.lima_ok(&["start", name], "limactl start").await?;
        Ok(VmOutcome::Created)
    }
}

/// Starts a stopped VM or reuses a running one, and never creates one (the server's pre-start at
/// every runner start).
///
/// # Errors
/// [`LimaError::VmMissing`] when `limactl list` does not show the VM, [`LimaError::BadArgument`],
/// or a failed tool.
pub async fn start_vm(tools: &Tools, name: &str) -> Result<VmOutcome, LimaError> {
    let name = vm_name(name)?;
    let listed = tools
        .lima_ok(&["list", "--format", "{{.Name}}"], "limactl list")
        .await?;
    if !listed.lines().any(|l| l.trim() == name) {
        return Err(LimaError::VmMissing(name.to_owned()));
    }
    let status = tools
        .lima_ok(&["list", name, "--format", "{{.Status}}"], "limactl list")
        .await?;
    if status.trim() == "Running" {
        Ok(VmOutcome::Reused)
    } else {
        tools.lima_ok(&["start", name], "limactl start").await?;
        Ok(VmOutcome::Started)
    }
}

/// Refuses a VM with host mounts; null or empty mounts pass.
///
/// # Errors
/// [`LimaError::Mounts`], [`LimaError::MountsUnreadable`] or a failed tool.
pub async fn check_mounts(tools: &Tools, name: &str) -> Result<(), LimaError> {
    let name = vm_name(name)?;
    let text = tools
        .lima_ok(
            &["list", name, "--format", "{{json .Config.Mounts}}"],
            "limactl list",
        )
        .await?;
    let mounts: Value =
        serde_json::from_str(text.trim()).map_err(|_| LimaError::MountsUnreadable)?;
    if mounts.is_null() || mounts.as_array().is_some_and(Vec::is_empty) {
        Ok(())
    } else {
        Err(LimaError::Mounts {
            vm: name.to_owned(),
            mounts: one_line(&mounts.to_string()),
        })
    }
}

/// `unix://<dir>/sock/docker.sock` of the VM.
///
/// # Errors
/// [`LimaError::NoDir`] or a failed tool.
pub async fn socket(tools: &Tools, name: &str) -> Result<String, LimaError> {
    let name = vm_name(name)?;
    let dir = tools
        .lima_ok(&["list", name, "--format", "{{.Dir}}"], "limactl list")
        .await?;
    let dir = dir.trim();
    if !dir.starts_with('/') || dir.contains('\n') {
        return Err(LimaError::NoDir(name.to_owned()));
    }
    Ok(format!("unix://{dir}/sock/docker.sock"))
}

/// Applies the host guard in the VM with these Mac TCP ports (possibly empty).
///
/// # Errors
/// [`LimaError::Guard`], [`LimaError::BadArgument`] or a failed tool.
pub async fn apply_guard(tools: &Tools, name: &str, ports: &str) -> Result<(), LimaError> {
    let name = vm_name(name)?;
    if !valid_ports(ports) {
        return Err(LimaError::BadArgument(
            "ports are comma-separated TCP ports from 1 to 65535, or empty".to_owned(),
        ));
    }
    let ran = tools
        .lima_stdin(
            &["shell", name, "--", "sudo", "bash", "-s", "--", ports],
            GUARD.as_bytes(),
        )
        .await?;
    if ran.ok {
        Ok(())
    } else {
        Err(LimaError::Guard(one_line(&ran.stderr)))
    }
}

/// Whether the VM's Docker lists the `sysbox-runc` runtime.
///
/// # Errors
/// A failed tool.
pub async fn sysbox_available(tools: &Tools, name: &str) -> Result<bool, LimaError> {
    let name = vm_name(name)?;
    let info = tools
        .vm_docker_ok(
            name,
            &["info", "--format", "{{json .Runtimes}}"],
            "docker info in the VM",
        )
        .await?;
    Ok(serde_json::from_str::<Value>(info.trim())
        .ok()
        .and_then(|v| v.as_object().map(|m| m.contains_key("sysbox-runc")))
        .unwrap_or(false))
}

/// [`sysbox_available`], or [`LimaError::NoSysbox`].
///
/// # Errors
/// [`LimaError::NoSysbox`] or a failed tool.
pub async fn require_sysbox(tools: &Tools, name: &str) -> Result<(), LimaError> {
    if sysbox_available(tools, name).await? {
        Ok(())
    } else {
        Err(LimaError::NoSysbox(name.to_owned()))
    }
}
