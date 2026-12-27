//! The thread image: already there, pulled by digest, or built from a source tree.

use std::path::Path;

use crate::error::{LimaError, clip, one_line};
use crate::tools::Tools;

/// The thread image repository.
pub const THREAD_IMAGE_REPOSITORY: &str = "wrapt-thread";
/// The tag the Docker provider starts threads from.
pub const STABLE_TAG: &str = "stable";
/// The canary tag.
pub const CANARY_TAG: &str = "canary";
/// Whole GiB of free disk the build script itself requires.
pub const BUILD_MIN_FREE_GIB: u64 = 13;

/// `wrapt-thread:stable`.
fn stable_image() -> String {
    format!("{THREAD_IMAGE_REPOSITORY}:{STABLE_TAG}")
}

/// Whether `wrapt-thread:stable` exists in the VM.
///
/// # Errors
/// A tool that cannot start, or a cancel.
pub async fn image_present(tools: &Tools, vm: &str) -> Result<bool, LimaError> {
    if !crate::valid_vm_name(vm) {
        return Err(LimaError::BadArgument(
            "not a Lima instance name".to_owned(),
        ));
    }
    Ok(tools
        .vm_docker(vm, &["image", "inspect", &stable_image()])
        .await?
        .ok)
}

/// `<name>@sha256:<64 lowercase hex>`, with a plain name.
fn pinned(reference: &str) -> bool {
    let Some((name, digest)) = reference.split_once("@sha256:") else {
        return false;
    };
    !name.is_empty()
        && !name.starts_with(['-', '.', '/'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/' | b':'))
        && digest.len() == 64
        && digest
            .bytes()
            .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Pulls a digest-pinned reference in the VM and tags it `stable` and `canary`.
///
/// # Errors
/// [`LimaError::NotPinned`] (before any call) or a failed tool.
pub async fn pull_image(tools: &Tools, vm: &str, reference: &str) -> Result<(), LimaError> {
    if !pinned(reference) {
        return Err(LimaError::NotPinned);
    }
    if !crate::valid_vm_name(vm) {
        return Err(LimaError::BadArgument(
            "not a Lima instance name".to_owned(),
        ));
    }
    tools
        .vm_docker_ok(vm, &["pull", reference], "docker pull in the VM")
        .await?;
    for tag in [STABLE_TAG, CANARY_TAG] {
        let target = format!("{THREAD_IMAGE_REPOSITORY}:{tag}");
        tools
            .vm_docker_ok(vm, &["tag", reference, &target], "docker tag in the VM")
            .await?;
    }
    Ok(())
}

/// Free KiB on the VM's `/var/lib/docker`.
///
/// # Errors
/// A failed tool or output that is not `df -Pk`.
pub async fn vm_free_kib(tools: &Tools, vm: &str) -> Result<u64, LimaError> {
    if !crate::valid_vm_name(vm) {
        return Err(LimaError::BadArgument(
            "not a Lima instance name".to_owned(),
        ));
    }
    let out = tools
        .lima_ok(
            &["shell", vm, "--", "df", "-Pk", "/var/lib/docker"],
            "df in the VM",
        )
        .await?;
    out.lines()
        .nth(1)
        .and_then(|l| l.split_whitespace().nth(3))
        .and_then(|n| n.parse::<u64>().ok())
        .ok_or_else(|| LimaError::Failed {
            what: "df in the VM".to_owned(),
            stderr: format!("unreadable output: {}", clip(&one_line(&out), 120)),
        })
}

fn script_error(what: &str, stderr: &str) -> LimaError {
    let last = stderr
        .lines()
        .rev()
        .map(one_line)
        .find(|l| !l.is_empty())
        .unwrap_or_else(|| "no error output".to_owned());
    LimaError::Script {
        what: what.to_owned(),
        last: clip(&last, 300),
    }
}

fn require_script(source_dir: &Path, name: &str) -> Result<String, LimaError> {
    let relative = format!("images/thread/{name}");
    if source_dir.join(&relative).is_file() {
        Ok(relative)
    } else {
        Err(LimaError::MissingScript(relative))
    }
}

/// The version from the build's last `build.sh: built wrapt-thread:<version> and` line.
fn built_version(stdout: &str) -> Option<String> {
    let prefix = format!("build.sh: built {THREAD_IMAGE_REPOSITORY}:");
    stdout
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix(&prefix))
        .and_then(|rest| rest.split(" and").next())
        .map(str::trim)
        .filter(|v| {
            !v.is_empty()
                && !v.starts_with(['-', '.'])
                && v.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        })
        .map(str::to_owned)
}

/// Builds the thread image from `source_dir` against the VM's Docker (`socket`) and promotes it to
/// `stable`; returns the version. Output lines go to `on_line`.
///
/// # Errors
/// [`LimaError::NoSpace`] below [`BUILD_MIN_FREE_GIB`], a missing or failing script, or a cancel.
pub async fn build_image(
    tools: &Tools,
    vm: &str,
    source_dir: &Path,
    socket: &str,
    on_line: &mut (dyn FnMut(&str) + Send),
) -> Result<String, LimaError> {
    let build = require_script(source_dir, "build.sh")?;
    require_script(source_dir, "promote.sh")?;
    let free_gib = vm_free_kib(tools, vm).await? / (1024 * 1024);
    if free_gib < BUILD_MIN_FREE_GIB {
        return Err(LimaError::NoSpace {
            free_gib,
            need_gib: BUILD_MIN_FREE_GIB,
        });
    }
    let ran = tools
        .script(source_dir, &build, &[], socket, on_line)
        .await?;
    if !ran.ok {
        return Err(script_error("the thread image build", &ran.stderr));
    }
    let version = built_version(&ran.stdout).ok_or(LimaError::NoVersion)?;
    promote_image(tools, source_dir, socket, &version, on_line).await?;
    Ok(version)
}

/// Runs `promote.sh <version>` from `source_dir`.
///
/// # Errors
/// A missing or failing script, or a cancel.
pub async fn promote_image(
    tools: &Tools,
    source_dir: &Path,
    socket: &str,
    version: &str,
    on_line: &mut (dyn FnMut(&str) + Send),
) -> Result<(), LimaError> {
    let promote = require_script(source_dir, "promote.sh")?;
    let ran = tools
        .script(source_dir, &promote, &[version], socket, on_line)
        .await?;
    if ran.ok {
        Ok(())
    } else {
        Err(script_error("promoting the thread image", &ran.stderr))
    }
}
