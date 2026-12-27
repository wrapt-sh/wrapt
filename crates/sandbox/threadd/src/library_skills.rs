//! Library skills (ADR-0094 decisions 8 and 9): the binding lists the skills a thread pinned
//! (name, version, digest, size, never content); before the agent starts, each is fetched from
//! the core through the control plane (`need_skill`, answered by `skill` or
//! `skill_unavailable`), verified and installed in the dev user's skills directory:
//! `~/.claude/skills/<name>` for Claude Code, `~/.agents/skills/<name>` for Codex.
//!
//! Nothing here trusts the delivery. The canonical digest must equal the manifest's, and the
//! name, the `SKILL.md` frontmatter allowlist, the path rules and the limits are checked again
//! (`skill_format`), because Claude Code reads `allowed-tools` and `hooks` as grants and
//! executable hooks. Every skill is fetched and checked before the first one is written, so a
//! failure leaves nothing half installed. A file is written into a staging directory beside the
//! target and renamed over it, so an agent never sees a half-written skill. A symlink or a
//! non-skill at the target is refused, never followed or deleted. No file content reaches a
//! detail or a log; a failure becomes the step detail `skill "<name>": <reason>`.

use std::{
    io::{self, Write},
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;

use crate::{
    Settings, agent,
    protocol::{BindingLibrarySkill, ThreadBinding},
    skill_format::{self, File},
    skills::{shorten, shown},
    socket,
};

/// The capability threadd announces in its `hello`: it receives library skills.
pub const CAPABILITY: &str = "skills_v1";

/// A file may not be larger than this in base64 (128 KiB of content).
const MAX_FILE_B64: usize = 128 * 1024 / 3 * 4 + 8;
const MAX_FILES: usize = 30;

#[derive(Deserialize)]
struct Delivery {
    name: String,
    version: i32,
    digest: String,
    files: Vec<DeliveredFile>,
}
#[derive(Deserialize)]
pub(crate) struct DeliveredFile {
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) executable: bool,
    pub(crate) content_b64: String,
}

/// Fetch, verify and install every library skill of the binding for its agent.
///
/// # Errors
/// The step detail `skill "<name>": <reason>` of the first failing skill, shortened to the
/// control plane's limit.
pub async fn install(
    settings: &Settings,
    agent: &agent::Handle,
    binding: &ThreadBinding,
    timeout: Duration,
) -> Result<(), String> {
    if binding.library_skills.is_empty() {
        return Ok(());
    }
    let mut verified = Vec::new();
    for manifest in &binding.library_skills {
        let files = fetch(agent, binding.generation, manifest, timeout)
            .await
            .map_err(|reason| detail(&manifest.name, &reason))?;
        verified.push((manifest, files));
    }
    for (manifest, files) in verified {
        write(settings, &binding.agent, &manifest.name, files, false)
            .await
            .map_err(|reason| detail(&manifest.name, &reason))?;
    }
    Ok(())
}

fn detail(name: &str, reason: &str) -> String {
    let reason: String = reason
        .chars()
        .filter(|c| !c.is_control())
        .take(200)
        .collect();
    shorten(format!("skill {}: {reason}", shown(name)))
}

/// Ask for one skill and wait, bounded, for its answer; returns the verified files.
async fn fetch(
    agent: &agent::Handle,
    generation: u64,
    manifest: &BindingLibrarySkill,
    timeout: Duration,
) -> Result<Vec<File>, String> {
    if !skill_format::valid_name(&manifest.name) {
        return Err("invalid skill name".into());
    }
    // Subscribe first, so the answer cannot arrive before anyone listens.
    let mut answers = agent.subscribe_deferred();
    agent
        .send_relay(json!({
            "t":"need_skill","generation":generation,
            "name":manifest.name,"version":manifest.version,
        }))
        .map_err(|_| "the control plane is not connected".to_owned())?;
    let wait = async {
        loop {
            let message = match answers.recv().await {
                Ok(message) => message.message,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return Err("the delivery channel closed".to_owned()),
            };
            if message.get("name").and_then(Value::as_str) != Some(manifest.name.as_str())
                || message.get("version").and_then(Value::as_i64)
                    != Some(i64::from(manifest.version))
            {
                continue;
            }
            match message.get("t").and_then(Value::as_str) {
                Some("skill") => return Ok(message),
                Some("skill_unavailable") => {
                    return Err(match message.get("reason").and_then(Value::as_str) {
                        Some("stale_generation") => "the thread moved on to a newer generation",
                        Some("unknown") => "the core does not know this version",
                        _ => "the core could not deliver it",
                    }
                    .to_owned());
                }
                _ => {}
            }
        }
    };
    let message = tokio::time::timeout(timeout, wait)
        .await
        .map_err(|_| "no answer in time".to_owned())??;
    let delivery: Delivery =
        serde_json::from_value(message).map_err(|_| "the delivery is malformed".to_owned())?;
    verify(manifest, delivery)
}

/// The files of a delivery decoded: counts, sizes, base64 and UTF-8 checked.
pub(crate) fn decode(delivered: Vec<DeliveredFile>) -> Result<Vec<File>, String> {
    if delivered.len() > MAX_FILES {
        return Err("a skill has 1 to 30 files".into());
    }
    let mut files = Vec::with_capacity(delivered.len());
    for f in delivered {
        if f.content_b64.len() > MAX_FILE_B64 {
            return Err("a file is over 128 KiB".into());
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(f.content_b64.as_bytes())
            .map_err(|_| "a file is not valid base64".to_owned())?;
        let content = String::from_utf8(bytes)
            .map_err(|_| "a file is not UTF-8 text without control characters".to_owned())?;
        files.push(File {
            path: f.path,
            executable: f.executable,
            content,
        });
    }
    Ok(files)
}

/// The delivery against the manifest: format first, then the canonical digest.
fn verify(manifest: &BindingLibrarySkill, delivery: Delivery) -> Result<Vec<File>, String> {
    if delivery.name != manifest.name || delivery.version != manifest.version {
        return Err("the delivery is for another skill or version".into());
    }
    let files = decode(delivery.files)?;
    skill_format::check(&manifest.name, &files)?;
    let computed = skill_format::digest(&files);
    if computed != manifest.digest || delivery.digest != manifest.digest {
        return Err("the files do not match the digest in the binding".into());
    }
    Ok(files)
}

/// The directories to keep plain (never symlinks), outermost first, and the skills directory.
fn target_dirs(settings: &Settings, agent: &str) -> (Vec<PathBuf>, PathBuf) {
    let home = settings.data_root.join("home");
    let (configured, hidden, leaf) = if crate::skills::uses_agents_dir(agent) {
        (&settings.codex_library_skills_dir, ".agents", "skills")
    } else {
        (&settings.claude_library_skills_dir, ".claude", "skills")
    };
    match configured {
        Some(dir) => (vec![dir.clone()], dir.clone()),
        None => {
            let skills = home.join(hidden).join(leaf);
            (
                vec![home.clone(), home.join(hidden), skills.clone()],
                skills,
            )
        }
    }
}

fn plain_or_absent(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_dir()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

fn io_reason(_: io::Error) -> String {
    "the skill directory could not be written".to_owned()
}

/// Refuse a symlink or a non-skill at `target`; a real skill directory may be replaced.
fn check_target(target: &Path) -> Result<bool, String> {
    match std::fs::symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => {
            Err("refusing to replace a symlink in the skills directory".into())
        }
        Ok(meta)
            if meta.is_dir()
                && std::fs::symlink_metadata(target.join("SKILL.md"))
                    .is_ok_and(|m| m.file_type().is_file()) =>
        {
            Ok(true)
        }
        Ok(_) => Err("the path exists in the skills directory and is not a skill".into()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(io_reason(error)),
    }
}

/// Write `files` into `dir` (which exists and is empty): directories 0755, files 0644 or 0755.
fn write_tree(dir: &Path, files: &[File], readonly: bool) -> io::Result<()> {
    for f in files {
        let path = dir.join(&f.path);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o755))?;
        }
        let mode = match (f.executable, readonly) {
            (true, false) => 0o755,
            (false, false) => 0o644,
            (true, true) => 0o555,
            (false, true) => 0o444,
        };
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&path)?;
        file.write_all(f.content.as_bytes())?;
        file.flush()?;
        // The umask may have narrowed the mode.
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))?;
    }
    Ok(())
}

pub(crate) fn unique() -> String {
    let mut bytes = [0u8; 6];
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) async fn write(
    settings: &Settings,
    agent: &str,
    name: &str,
    files: Vec<File>,
    readonly: bool,
) -> Result<(), String> {
    let (plain, skills) = target_dirs(settings, agent);
    for dir in &plain {
        if !plain_or_absent(dir).map_err(io_reason)? {
            return Err("the skills directory is not a plain directory".into());
        }
    }
    let target = skills.join(name);
    check_target(&target)?;
    let owner = socket::dev_owner().map_err(io_reason)?;
    if owner.is_some() {
        return write_as_dev(settings, &skills, name, &files, readonly).await;
    }
    std::fs::create_dir_all(&skills).map_err(io_reason)?;
    let staging = skills.join(format!(".{name}.staging-{}", unique()));
    let result = (|| -> Result<(), String> {
        std::fs::create_dir(&staging).map_err(io_reason)?;
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))
            .map_err(io_reason)?;
        write_tree(&staging, &files, readonly).map_err(io_reason)?;
        let replaced = check_target(&target)?;
        let old = skills.join(format!(".{name}.old-{}", unique()));
        if replaced {
            std::fs::rename(&target, &old).map_err(io_reason)?;
        }
        if let Err(error) = std::fs::rename(&staging, &target) {
            if replaced {
                let _ = std::fs::rename(&old, &target);
            }
            return Err(io_reason(error));
        }
        if replaced {
            let _ = std::fs::remove_dir_all(&old);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

/// As root, `/data/home` belongs to the dev user, who may have swapped any directory below it
/// for a symlink, so root never writes there (ADR-0057): the tree is written to a root-owned
/// staging directory and a child running as dev copies and renames it into place.
async fn write_as_dev(
    settings: &Settings,
    skills: &Path,
    name: &str,
    files: &[File],
    readonly: bool,
) -> Result<(), String> {
    let staging = settings.run_dir.join(format!("skill-{name}-{}", unique()));
    let result = async {
        std::fs::create_dir_all(&settings.run_dir).map_err(io_reason)?;
        std::fs::create_dir(&staging).map_err(io_reason)?;
        std::fs::set_permissions(&staging, std::fs::Permissions::from_mode(0o755))
            .map_err(io_reason)?;
        write_tree(&staging, files, readonly).map_err(io_reason)?;
        let status = crate::driver::dev_command("/bin/sh")
            .map_err(|_| "the dev identity is unavailable".to_owned())?
            .args([
                "-c",
                // Copy beside the target, move a previous skill aside, move the copy in; never
                // move onto something that appeared in the meantime.
                "set -eu\nparent=$1; src=$2; name=$3\nmkdir -p -- \"$parent\"\ntmp=$(mktemp -d \"$parent/.$name.XXXXXX\")\nchmod 755 \"$tmp\"\ncp -RP -- \"$src/.\" \"$tmp/\"\nold=\nif [ -d \"$parent/$name\" ] && [ ! -L \"$parent/$name\" ]; then old=\"$tmp.old\"; mv -- \"$parent/$name\" \"$old\"; fi\nif [ -e \"$parent/$name\" ] || [ -L \"$parent/$name\" ]; then rm -rf -- \"$tmp\"; exit 3; fi\nmv -- \"$tmp\" \"$parent/$name\"\nif [ -n \"$old\" ]; then rm -rf -- \"$old\"; fi",
                "sh",
            ])
            .arg(skills)
            .arg(&staging)
            .arg(name)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .status()
            .await
            .map_err(io_reason)?;
        if status.success() {
            Ok(())
        } else {
            Err("the skill directory could not be written".to_owned())
        }
    }
    .await;
    let _ = std::fs::remove_dir_all(&staging);
    result
}
