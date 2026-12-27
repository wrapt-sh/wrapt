//! The root helper (plan D4, D4a): reads the agent's spool, verifies each grant again, keeps the
//! journal and runs the install or the removal with fixed argv. Each run (the path trigger and
//! boot) first takes in new requests, then drives every entry that is not terminal; the steps are
//! idempotent, so an interrupted entry simply runs again.
//!
//! A request that does not verify (signature, pairing, fingerprint, window, already spent,
//! grammar, images, a symlink, too large, not JSON) runs nothing, leaves **no entry** and its
//! file is deleted. A verified grant the machine then refuses (a failed check) or fails ends as a
//! `failed` entry.

use std::{
    io::{Read, Write},
    net::TcpStream,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    time::Duration,
};

use wrapt_runner_link::agent::{
    GrantContext, GrantOp, HomeGrant, HomeReason, InstallState, SPOOL_MAX, SpoolRequest,
    verify_grant,
};

use super::{
    HomeEnv, INTERRUPTED_AFTER_SECS, PROJECT,
    checks::{self, allowed_repositories},
    identity::{MachineIdentity, load_identity},
    journal::{self, InstallRecord},
    programs,
};
use crate::runner_agent::RunnerKind;

const MARKER_PREFIX: &str = "install-";

/// One run of the helper: takes in the spool, then resumes every entry that is not terminal.
///
/// # Errors
/// The I/O error of creating the helper's directories.
pub fn run_helper(env: &HomeEnv, now: i64) -> std::io::Result<()> {
    journal::ensure_dirs(&env.home)?;
    accept_spool(env, now);
    for record in journal::list_records(&env.home) {
        if !record.is_terminal() {
            execute(env, record, now);
        }
    }
    Ok(())
}

// ---- the spool ----

fn accept_spool(env: &HomeEnv, now: i64) {
    // The spool is the agent's directory: it must be a real directory, never a link into
    // somewhere the root helper would then read and delete.
    let real_dir = std::fs::symlink_metadata(&env.spool).is_ok_and(|m| m.file_type().is_dir());
    if !real_dir {
        return;
    }
    let Ok(dir) = std::fs::read_dir(&env.spool) else {
        return;
    };
    let mut names: Vec<_> = dir.filter_map(Result::ok).map(|e| e.path()).collect();
    names.sort();
    let identity = load_identity(&env.state);
    let repositories = allowed_repositories(env);
    for path in names {
        let is_dir = std::fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_dir());
        if is_dir
            || path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        {
            continue;
        }
        if let (Some(identity), Some((server, web))) = (&identity, &repositories) {
            take_in(env, &path, identity, server, web, now);
        }
        // Whatever the outcome, the request is consumed: a rejected one must not retrigger the
        // path unit forever, an accepted one is in the journal.
        let _ = std::fs::remove_file(&path);
    }
}

/// Reads with `O_NOFOLLOW`, at most [`SPOOL_MAX`] bytes.
fn read_request(path: &Path) -> Option<Vec<u8>> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
        .ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(SPOOL_MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() <= SPOOL_MAX).then_some(bytes)
}

fn take_in(
    env: &HomeEnv,
    path: &Path,
    identity: &MachineIdentity,
    server_repository: &str,
    web_repository: &str,
    now: i64,
) {
    let Some(bytes) = read_request(path) else {
        return;
    };
    let Ok(request) = SpoolRequest::from_bytes(&bytes) else {
        return;
    };
    let ctx = GrantContext {
        wrapt_key: &identity.wrapt_key,
        pairing: &identity.pairing,
        fingerprint: &identity.fingerprint,
        now,
        server_repository,
        web_repository,
    };
    let Ok(grant) = verify_grant(&request.signed, &ctx, |g| journal::is_spent(&env.home, g)) else {
        return;
    };
    let record = InstallRecord::accepted(&grant, now);
    if let Err(error) = journal::accept(&env.home, &grant, &record) {
        tracing::warn!(%error, "could not journal an accepted grant");
    }
}

// ---- driving an entry ----

/// Why a step stopped.
struct Stop(HomeReason);

impl From<std::io::Error> for Stop {
    fn from(_: std::io::Error) -> Self {
        Self(HomeReason::StartFailed)
    }
}

type Step = Result<(), Stop>;

fn message(reason: HomeReason) -> &'static str {
    match reason {
        HomeReason::Kind => "This machine's runner cannot host Wrapt.",
        HomeReason::NotOffered => "This machine was not set up to host Wrapt.",
        HomeReason::NotLinux => "Only Ubuntu 24.04 can host Wrapt.",
        HomeReason::NoHelper => "The machine's install helper is missing.",
        HomeReason::ImageStore => "Docker on this machine does not use the containerd image store.",
        HomeReason::ComposeMissing => "Docker Compose 2.35 or newer is missing.",
        HomeReason::PortsBusy => "Something already listens on a port Wrapt needs.",
        HomeReason::AlreadyInstalled => "A Wrapt stack already exists on this machine.",
        HomeReason::ImageWithoutCli => "The Wrapt image does not contain the wrapt program.",
        HomeReason::PullFailed => "The Wrapt images could not be downloaded.",
        HomeReason::StartFailed => "Wrapt could not be started.",
        HomeReason::PortFailed => "The firewall port could not be opened.",
        HomeReason::NotReady => "Wrapt did not become ready in time.",
        HomeReason::Interrupted => "The install was interrupted and ran out of time.",
        HomeReason::RemoveRefused => "The stack could not be removed.",
        HomeReason::GrantSignature
        | HomeReason::GrantPairing
        | HomeReason::GrantFingerprint
        | HomeReason::GrantExpired
        | HomeReason::GrantUsed
        | HomeReason::GrantInvalid
        | HomeReason::ImageNotAllowed => "The request was refused.",
    }
}

fn execute(env: &HomeEnv, mut record: InstallRecord, now: i64) {
    let Some(grant) = journal::read_grant(&env.home, &record.grant) else {
        finish_failed(env, &mut record, HomeReason::GrantInvalid, now);
        return;
    };
    if now.saturating_sub(record.accepted_at) > INTERRUPTED_AFTER_SECS {
        finish_failed(env, &mut record, HomeReason::Interrupted, now);
        return;
    }
    let result = match grant.op {
        GrantOp::Install => install(env, &mut record, &grant, now),
        GrantOp::Remove => remove(env, &mut record, &grant, now),
    };
    match result {
        Ok(()) => {
            set_state(env, &mut record, InstallState::Ready, now).ok();
        }
        Err(Stop(reason)) => finish_failed(env, &mut record, reason, now),
    }
}

fn set_state(env: &HomeEnv, record: &mut InstallRecord, state: InstallState, now: i64) -> Step {
    record.state = state;
    record.updated_at = now;
    journal::write_record(&env.home, record)?;
    Ok(())
}

fn finish_failed(env: &HomeEnv, record: &mut InstallRecord, reason: HomeReason, now: i64) {
    if record.op == GrantOp::Install {
        cleanup(env, record);
    }
    record.state = InstallState::Failed;
    record.reason = Some(reason);
    record.message = Some(message(reason).to_owned());
    record.updated_at = now;
    if let Err(error) = journal::write_record(&env.home, record) {
        tracing::warn!(%error, "could not journal a failed install");
    }
}

fn run_wrapt(env: &HomeEnv, args: &[&str], vars: &[(String, String)]) -> bool {
    let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    programs::run(&env.wrapt_bin(), args, &vars).ok
}

/// Takes down the stack this install created and deletes the firewall rule it added. Never names
/// another Compose project.
fn cleanup(env: &HomeEnv, record: &mut InstallRecord) {
    if record.stack_started {
        let vars = wrapt_vars(env);
        let down = run_wrapt(
            env,
            &[
                "server",
                "down",
                "--project",
                PROJECT,
                "--delete-data",
                "--yes",
            ],
            &vars,
        );
        if down {
            remove_stack_home(env, &record.grant, false);
            record.stack_started = false;
        }
    }
    if record.ufw_added && programs::run(&env.ufw, &["delete", "allow", "443/tcp"], &[]).ok {
        record.ufw_added = false;
    }
}

/// The variables of the `wrapt` program: the two images and the stack home, nothing else.
fn wrapt_vars(env: &HomeEnv) -> Vec<(String, String)> {
    let (server, web) = allowed_repositories(env).unwrap_or_default();
    vec![
        (
            "WRAPT_SERVER_HOME".to_owned(),
            env.stack_home().to_string_lossy().into_owned(),
        ),
        ("WRAPT_IMAGE".to_owned(), server),
        ("WRAPT_WEB_IMAGE".to_owned(), web),
    ]
}

fn marker_path(env: &HomeEnv, grant: &str) -> std::path::PathBuf {
    env.stack_home().join(format!("{MARKER_PREFIX}{grant}"))
}

/// The markers in the stack home: `install-<grant>` files.
pub(super) fn markers(env: &HomeEnv) -> Vec<String> {
    std::fs::read_dir(env.stack_home())
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .filter_map(|e| e.file_name().to_str().map(str::to_owned))
        .filter_map(|n| n.strip_prefix(MARKER_PREFIX).map(str::to_owned))
        .collect()
}

/// Removes the stack home when (and only when) its only marker names `grant`, or, for an install
/// whose stack was already taken down (`taken_down`), when it holds no marker at all: a
/// `remove_dir_all` that was cut can have taken the marker first.
fn remove_stack_home(env: &HomeEnv, grant: &str, taken_down: bool) {
    let found = markers(env);
    if found == [grant.to_owned()] || (taken_down && found.is_empty()) {
        let _ = std::fs::remove_dir_all(env.stack_home());
    }
}

// ---- install ----

fn install(env: &HomeEnv, record: &mut InstallRecord, grant: &HomeGrant, now: i64) -> Step {
    let (Some(server_image), Some(web_image), Some(tag), Some(domain), Some(hash)) = (
        grant.server_image.as_deref(),
        grant.web_image.as_deref(),
        grant.tag.as_deref(),
        grant.domain.as_deref(),
        grant.setup_token_sha256.as_deref(),
    ) else {
        return Err(Stop(HomeReason::GrantInvalid));
    };
    let (server_repository, web_repository) =
        allowed_repositories(env).ok_or(Stop(HomeReason::NotOffered))?;
    let home_network = grant.home_network.unwrap_or(false);

    // Step 2: the capability checks again.
    set_state(env, record, InstallState::Checking, now)?;
    let resuming = record.stack_started || marker_path(env, &record.grant).exists();
    checks::check_machine_for(env, RunnerKind::Docker, resuming, Some(&record.grant))
        .map_err(Stop)?;
    if !resuming
        && journal::list_records(&env.home)
            .iter()
            .any(|r| r.grant != record.grant && r.owns_stack())
    {
        // Another install owns a stack: only one Wrapt has left (OV4g4) is replaced.
        let left = checks::left_owner(env, Some(&record.grant))
            .ok_or(Stop(HomeReason::AlreadyInstalled))?;
        replace_left(env, left, &record.grant, now)?;
        checks::check_machine_for(env, RunnerKind::Docker, false, Some(&record.grant))
            .map_err(Stop)?;
    }

    // Step 3: pull and tag.
    set_state(env, record, InstallState::Pulling, now)?;
    let docker = |args: &[&str]| programs::run(&env.docker, args, &[]);
    for image in [server_image, web_image] {
        if !docker(&["pull", image]).ok {
            return Err(Stop(HomeReason::PullFailed));
        }
    }
    for (image, repository) in [
        (server_image, &server_repository),
        (web_image, &web_repository),
    ] {
        let local = format!("{repository}:{tag}");
        if !docker(&["tag", image, &local]).ok {
            return Err(Stop(HomeReason::PullFailed));
        }
    }

    // Step 4: the `wrapt` program, from the pinned image.
    extract_cli(env, server_image)?;

    // Step 5 and the marker: the setup hash and the claim on the stack home.
    set_state(env, record, InstallState::Starting, now)?;
    write_setup_hash(env, hash)?;
    if !resuming && checks::labelled_resources_exist(env).map_err(Stop)? {
        return Err(Stop(HomeReason::AlreadyInstalled));
    }
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o755)
        .create(env.stack_home())?;
    journal::write_durable(
        &marker_path(env, &record.grant),
        record.grant.as_bytes(),
        0o644,
    )?;

    // Step 6: the stack. `stack_started` is journaled first, so a crash inside it cleans up.
    record.stack_started = true;
    journal::write_record(&env.home, record)?;
    let setup_file = env.setup_token_file.to_string_lossy().into_owned();
    let mut argv: Vec<&str> = vec!["server", "up", "--project", PROJECT, "--domain", domain];
    if let Some(files) = grant.files_domain.as_deref() {
        argv.extend(["--files-domain", files]);
    }
    if home_network {
        argv.push("--home-network");
    }
    argv.extend([
        "--setup-token-sha256-file",
        &setup_file,
        "--runner-links",
        "--version",
        tag,
    ]);
    let vars = wrapt_vars(env);
    if !run_wrapt(env, &argv, &vars) {
        return Err(Stop(HomeReason::StartFailed));
    }

    // Step 7: the firewall.
    set_state(env, record, InstallState::OpeningPort, now)?;
    let status = programs::run(&env.ufw, &["status"], &[]);
    if status.ok && status.stdout.contains("Status: active") {
        record.ufw_added = true;
        journal::write_record(&env.home, record)?;
        if !programs::run(
            &env.ufw,
            &["allow", "443/tcp", "comment", "wrapt-server"],
            &[],
        )
        .ok
        {
            return Err(Stop(HomeReason::PortFailed));
        }
    }

    // Step 8: ready.
    if !wait_ready(env) {
        return Err(Stop(HomeReason::NotReady));
    }
    Ok(())
}

/// OV4g4 D1c: takes down the stack of `old`, an install Wrapt left, for the install `new`. Three
/// journaled phases, each repeatable: the claim (`replaced_by`) first, so a crash anywhere
/// after it leaves `old` replaceable by `new` (or by the next install once `new` ended); then
/// the takedown with the program that started the stack; then `old` is marked removed. Both
/// files of `old` stay, so its grant stays spent. A step that fails leaves the stack in place
/// and fails the install as `already_installed`.
///
/// The takedown is journaled too (`taken_down_at`), after `server down` and before anything of
/// the stack home is deleted. A takedown that is journaled never runs again: the real `server
/// down` needs the stack home with its Compose file and `.env`, and a `remove_dir_all` that was
/// cut leaves none of them reliably. The stack home of such a takedown is removed when its only
/// marker is `old`'s or it has none.
///
/// Recovery for a record journaled by an older helper (no `taken_down_at`): the stack home is
/// removed only after a successful `server down` (and the firewall step), so in a claimed
/// replacement whose stack home is already gone, a teardown that finished is recognised by
/// Docker showing no resource of the project: `server down` is then skipped and the rest is
/// finished. When Docker still shows resources, or cannot answer, nothing changes and the
/// install is refused.
fn replace_left(env: &HomeEnv, mut old: InstallRecord, new: &str, now: i64) -> Step {
    let refused = || Stop(HomeReason::AlreadyInstalled);
    // 1. The claim.
    old.replaced_by = Some(new.to_owned());
    old.updated_at = now;
    journal::write_record(&env.home, &old).map_err(|_| refused())?;
    // 2. The takedown, as `remove` does it.
    let vars = wrapt_vars(env);
    let down = [
        "server",
        "down",
        "--project",
        PROJECT,
        "--delete-data",
        "--yes",
    ];
    let taken_down = old.taken_down_at.is_some()
        || (!env.stack_home().exists()
            && !checks::labelled_resources_exist(env).map_err(|_| refused())?);
    if !taken_down && !run_wrapt(env, &down, &vars) {
        return Err(refused());
    }
    if old.taken_down_at.is_none() {
        old.taken_down_at = Some(now);
        journal::write_record(&env.home, &old).map_err(|_| refused())?;
    }
    if old.ufw_added {
        if !programs::run(&env.ufw, &["delete", "allow", "443/tcp"], &[]).ok {
            return Err(refused());
        }
        old.ufw_added = false;
        journal::write_record(&env.home, &old).map_err(|_| refused())?;
    }
    remove_stack_home(env, &old.grant, true);
    let _ = std::fs::remove_file(&env.setup_token_file);
    // 3. `old` owns nothing any more.
    old.stack_started = false;
    old.removed = true;
    old.updated_at = now;
    journal::write_record(&env.home, &old).map_err(|_| refused())?;
    Ok(())
}

fn extract_cli(env: &HomeEnv, server_image: &str) -> Step {
    let created = programs::run(&env.docker, &["create", server_image], &[]);
    let id = created.stdout.trim().to_owned();
    if !created.ok || id.is_empty() || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(Stop(HomeReason::PullFailed));
    }
    let tmp = env.home.join("bin").join("wrapt.tmp");
    let _ = std::fs::remove_file(&tmp);
    let source = format!("{id}:/usr/local/bin/wrapt");
    let copied = programs::run(&env.docker, &["cp", &source, &tmp.to_string_lossy()], &[]).ok;
    let _ = programs::run(&env.docker, &["rm", &id], &[]);
    if !copied || !tmp.is_file() {
        let _ = std::fs::remove_file(&tmp);
        return Err(Stop(HomeReason::ImageWithoutCli));
    }
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755))?;
    std::fs::rename(&tmp, env.wrapt_bin())?;
    Ok(())
}

fn write_setup_hash(env: &HomeEnv, hash: &str) -> Step {
    if let Some(dir) = env.setup_token_file.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o755)
            .create(dir)?;
    }
    journal::write_durable(&env.setup_token_file, format!("{hash}\n").as_bytes(), 0o600)?;
    Ok(())
}

// ---- readiness ----

fn wait_ready(env: &HomeEnv) -> bool {
    for attempt in 0..env.health_attempts {
        if ready_once(&env.health_url) {
            return true;
        }
        if attempt + 1 < env.health_attempts {
            std::thread::sleep(env.health_interval);
        }
    }
    false
}

/// One plain HTTP `GET` to a loopback URL; ready on a `200`.
fn ready_once(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let (host, path) = rest.split_once('/').map_or((rest, ""), |(h, p)| (h, p));
    let Ok(mut stream) = TcpStream::connect(host) else {
        return false;
    };
    let timeout = Some(Duration::from_secs(5));
    let _ = stream.set_read_timeout(timeout);
    let _ = stream.set_write_timeout(timeout);
    let request = format!("GET /{path} HTTP/1.0\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut head = [0_u8; 32];
    let mut filled = 0;
    while filled < head.len() {
        match stream.read(&mut head[filled..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => filled += n,
        }
    }
    let line = String::from_utf8_lossy(&head[..filled]);
    line.split_whitespace().nth(1) == Some("200")
}

// ---- remove ----

/// Removes the stack of the install `grant` names, in journaled phases on the target's record,
/// each repeatable, so a removal cut anywhere is finished by the next run (or by a later removal
/// grant of the same install): the claim (`removal_by`, after the marker check and before
/// anything is taken down), the takedown (`server down`, then `taken_down_at`, then the firewall
/// rule with `ufw_added = false`, then the stack home and the setup-hash file) and last the
/// target `removed`. A foreign marker always refuses. `server down` never runs again once
/// `taken_down_at` is set, and is skipped when the stack home is gone and Docker shows nothing
/// of the project; with the stack home gone and resources left, or Docker not answering, the
/// removal is refused and nothing changes. An install an older helper left half removed (stack
/// home gone, nothing in Docker, no claim) is finished without a claim.
fn remove(env: &HomeEnv, record: &mut InstallRecord, grant: &HomeGrant, now: i64) -> Step {
    let refused = || Stop(HomeReason::RemoveRefused);
    let target_id = grant.install.as_deref().ok_or_else(refused)?;
    let mut target = journal::read_record(&env.home, target_id).ok_or_else(refused)?;
    if target.op != GrantOp::Install {
        return Err(refused());
    }
    set_state(env, record, InstallState::Starting, now)?;
    if target.removed {
        return Ok(());
    }
    if !target.stack_started {
        // No stack to take down (it never started, or the install's own cleanup took it down):
        // the removal succeeds, so Wrapt can release the machine. The firewall rule goes only
        // when this install added it and no other install owns a stack that needs it.
        let shared = journal::list_records(&env.home)
            .iter()
            .any(|r| r.grant != target_id && r.owns_stack());
        if target.ufw_added
            && !shared
            && !programs::run(&env.ufw, &["delete", "allow", "443/tcp"], &[]).ok
        {
            return Err(refused());
        }
        target.ufw_added = false;
        target.removed = true;
        target.updated_at = now;
        journal::write_record(&env.home, &target)?;
        return Ok(());
    }
    // An install broken by an older helper: its removal took the stack home away and was cut
    // before the last write, and there is no claim. With the stack home gone and nothing of the
    // project left in Docker there is no stack to protect: only the firewall rule and the last
    // write remain. Anything left (or Docker not answering) is refused below.
    let resumed = target.removal_by.is_some() || target.taken_down_at.is_some();
    let home_gone = !env.stack_home().exists();
    if !resumed && home_gone && !checks::labelled_resources_exist(env).map_err(|_| refused())? {
        return finish_removal(env, &mut target, now);
    }
    // Only a stack whose marker names exactly this install. A resumed removal also accepts a
    // stack home without any marker: a cut `remove_dir_all` may have taken it first.
    let found = markers(env);
    if found != [target_id.to_owned()] && !(resumed && found.is_empty()) {
        return Err(refused());
    }
    // 1. The claim, journaled before anything is taken down. Wrapt mints a new grant for each
    // removal call: the latest one owns the claim.
    if target.removal_by.as_deref() != Some(record.grant.as_str()) {
        target.removal_by = Some(record.grant.clone());
        target.updated_at = now;
        journal::write_record(&env.home, &target).map_err(|_| refused())?;
    }
    // 2. The takedown, each step repeatable. `server down` needs the stack home with its
    // Compose file and `.env`: it is skipped once journaled (`taken_down_at`), and when the
    // stack home is gone and Docker shows nothing of the project (a teardown that finished).
    // With the stack home gone and resources left nothing can take them down: refused.
    if target.taken_down_at.is_none() {
        if home_gone {
            if checks::labelled_resources_exist(env).map_err(|_| refused())? {
                return Err(refused());
            }
        } else {
            let vars = wrapt_vars(env);
            let down = [
                "server",
                "down",
                "--project",
                PROJECT,
                "--delete-data",
                "--yes",
            ];
            if !run_wrapt(env, &down, &vars) {
                return Err(refused());
            }
        }
        target.taken_down_at = Some(now);
        target.updated_at = now;
        journal::write_record(&env.home, &target).map_err(|_| refused())?;
    }
    finish_removal(env, &mut target, now)
}

/// The end of a removal, each step repeatable: the firewall rule (`ufw_added = false` is
/// journaled at once, so a resumed removal does not delete it twice), the stack home (when its
/// only marker is the target's, or it has none and the target is taken down), the setup-hash
/// file, then the target `removed`.
fn finish_removal(env: &HomeEnv, target: &mut InstallRecord, now: i64) -> Step {
    let refused = || Stop(HomeReason::RemoveRefused);
    if target.ufw_added {
        if !programs::run(&env.ufw, &["delete", "allow", "443/tcp"], &[]).ok {
            return Err(refused());
        }
        target.ufw_added = false;
        journal::write_record(&env.home, target).map_err(|_| refused())?;
    }
    remove_stack_home(env, &target.grant, true);
    let _ = std::fs::remove_file(&env.setup_token_file);
    target.stack_started = false;
    target.removed = true;
    target.updated_at = now;
    journal::write_record(&env.home, target)?;
    Ok(())
}
