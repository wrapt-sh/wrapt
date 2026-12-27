//! The home capability checks of plan D3, shared by the root helper (step 2) and the runner
//! agent (`GET /agent/v1/home`). Nothing here changes the machine.

use std::path::Path;

use wrapt_runner_link::agent::{HomeCapability, HomeReason};

use super::{HomeEnv, PROJECT, helper::markers, journal, journal::InstallRecord, programs};
use crate::runner_agent::RunnerKind;

/// The ports the stack needs free.
pub const PORTS: [u16; 4] = [80, 443, 8080, 8090];
const CONTAINERD_STORE: &str = "io.containerd.snapshotter.v1";

/// The two image repositories `/etc/wrapt/home.conf` allows: `(server, web)`.
#[must_use]
pub fn allowed_repositories(env: &HomeEnv) -> Option<(String, String)> {
    let text = std::fs::read_to_string(&env.home_conf).ok()?;
    let value = |key: &str| {
        text.lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| k.trim() == key)
            .map(|(_, v)| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    Some((
        value("server_image_repository")?,
        value("web_image_repository")?,
    ))
}

/// The answer of `GET /agent/v1/home`: available (with the machine's fingerprint) or the first
/// reason in plan D3's order.
#[must_use]
pub fn home_capability(env: &HomeEnv, kind: RunnerKind, fingerprint: &str) -> HomeCapability {
    match check_machine(env, kind, false) {
        Ok(()) => HomeCapability::Available {
            fingerprint: fingerprint.to_owned(),
            os: "ubuntu-24.04".to_owned(),
            kind: "docker".to_owned(),
        },
        Err(reason) => HomeCapability::Unavailable { reason },
    }
}

/// The record whose stack Wrapt has left and that an install may replace (OV4g4 D1b): the only
/// record that owns a stack, whose agent entry carries `left_at`, and either
/// - it is not claimed and the stack home's only marker names it; or
/// - it is claimed by `for_install` or by an install that ended (a replacement that failed), and
///   the stack home holds no marker but its own (an interrupted replacement may have removed
///   the stack home already).
///
/// Without that mark the record stays: Wrapt may still fall back to the machine.
#[must_use]
pub fn left_owner(env: &HomeEnv, for_install: Option<&str>) -> Option<InstallRecord> {
    let records = journal::list_records(&env.home);
    let mut owners = records.iter().filter(|r| r.owns_stack());
    let owner = owners.next()?;
    if owners.next().is_some() {
        return None;
    }
    let left = crate::runner_agent::home_journal::read(&env.state, &owner.grant)
        .is_some_and(|entry| entry.left_at.is_some());
    if !left {
        return None;
    }
    let found = markers(env);
    let only_own = found == [owner.grant.clone()];
    let replaceable = match owner.replaced_by.as_deref() {
        None => only_own,
        Some(claimant) => {
            let claimant_ok = for_install == Some(claimant)
                || records
                    .iter()
                    .any(|r| r.grant == claimant && r.is_terminal());
            claimant_ok && (only_own || found.is_empty())
        }
    };
    replaceable.then(|| owner.clone())
}

/// Runs the checks in plan D3's order. `resuming` is true for an install that already started
/// (its own stack holds the ports and exists): the port and leftover checks are skipped for it.
///
/// # Errors
/// The first failed check's reason.
pub fn check_machine(env: &HomeEnv, kind: RunnerKind, resuming: bool) -> Result<(), HomeReason> {
    check_machine_for(env, kind, resuming, None)
}

/// [`check_machine`] for the install `for_install` (`None` for the capability): the port check
/// is skipped while a stack Wrapt left holds the ports ([`left_owner`]); the install takes it
/// down and checks again.
///
/// # Errors
/// The first failed check's reason.
pub fn check_machine_for(
    env: &HomeEnv,
    kind: RunnerKind,
    resuming: bool,
    for_install: Option<&str>,
) -> Result<(), HomeReason> {
    if kind != RunnerKind::Docker {
        return Err(HomeReason::Kind);
    }
    if allowed_repositories(env).is_none() {
        return Err(HomeReason::NotOffered);
    }
    if !is_ubuntu_2404(&env.os_release) {
        return Err(HomeReason::NotLinux);
    }
    if !env.unit_path.exists() || !env.unit_service.exists() {
        return Err(HomeReason::NoHelper);
    }
    let info = programs::run(&env.docker, &["info", "-f", "{{.DriverStatus}}"], &[]);
    if !info.ok || !info.stdout.contains(CONTAINERD_STORE) {
        return Err(HomeReason::ImageStore);
    }
    let compose = programs::run(&env.docker, &["compose", "version", "--short"], &[]);
    if !compose.ok || !compose_new_enough(&compose.stdout) {
        return Err(HomeReason::ComposeMissing);
    }
    if resuming {
        return Ok(());
    }
    if left_owner(env, for_install).is_none()
        && let Some(port) = listening_port(env)
    {
        tracing::debug!(port, "a port the stack needs is taken");
        return Err(HomeReason::PortsBusy);
    }
    if (env.stack_home().exists() || labelled_resources_exist(env)?)
        && !journal::owns_stack(&env.home)
    {
        return Err(HomeReason::AlreadyInstalled);
    }
    Ok(())
}

/// Whether any container or volume carries the Compose project label `wrapt-home`.
///
/// # Errors
/// [`HomeReason::AlreadyInstalled`] when Docker cannot answer: an unknown state is never
/// treated as empty.
pub fn labelled_resources_exist(env: &HomeEnv) -> Result<bool, HomeReason> {
    let label = format!("label=com.docker.compose.project={PROJECT}");
    for args in [
        ["ps", "-a", "-q", "--filter", label.as_str()],
        ["volume", "ls", "-q", "--filter", label.as_str()],
    ] {
        let ran = programs::run(&env.docker, &args, &[]);
        if !ran.ok {
            return Err(HomeReason::AlreadyInstalled);
        }
        if !ran.stdout.trim().is_empty() {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_ubuntu_2404(path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(path) else {
        return false;
    };
    let field = |key: &str| {
        text.lines()
            .filter_map(|l| l.split_once('='))
            .find(|(k, _)| *k == key)
            .map(|(_, v)| v.trim().trim_matches('"').to_owned())
    };
    field("ID").as_deref() == Some("ubuntu") && field("VERSION_ID").as_deref() == Some("24.04")
}

/// `2.35.1`, `v2.40.0` or `2.35.0-desktop.1`: at least 2.35.
fn compose_new_enough(text: &str) -> bool {
    let version = text.trim().trim_start_matches('v');
    let mut parts = version.split(|c: char| !c.is_ascii_digit());
    let (Some(major), Some(minor)) = (
        parts.next().and_then(|p| p.parse::<u32>().ok()),
        parts.next().and_then(|p| p.parse::<u32>().ok()),
    ) else {
        return false;
    };
    (major, minor) >= (2, 35)
}

/// The first of [`PORTS`] with a LISTEN socket in `/proc/net/tcp*`.
fn listening_port(env: &HomeEnv) -> Option<u16> {
    for file in &env.proc_tcp {
        let Ok(text) = std::fs::read_to_string(file) else {
            continue;
        };
        for line in text.lines().skip(1) {
            let mut fields = line.split_whitespace();
            let (Some(_), Some(local), Some(_), Some(state)) =
                (fields.next(), fields.next(), fields.next(), fields.next())
            else {
                continue;
            };
            if state != "0A" {
                continue;
            }
            let port = local
                .rsplit_once(':')
                .and_then(|(_, p)| u16::from_str_radix(p, 16).ok());
            if let Some(port) = port.filter(|p| PORTS.contains(p)) {
                return Some(port);
            }
        }
    }
    None
}
