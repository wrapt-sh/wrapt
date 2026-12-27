//! Bundled skills a thread asks for by name, checked before its agent starts (ADR-0051).
//!
//! The binding's `skills` come from loop authors, so every name is validated before any path is
//! built from it. Claude Code discovers the image's managed and plugin skills itself, so for it
//! "installing" is verifying the skill exists. Codex 0.163 only finds user skills in
//! `~/.agents/skills`, so each requested skill is also linked there, the way `wrapt-data-init`
//! links the image's skills at boot.

use std::{io, path::Path};

use crate::{Settings, socket};

/// Longest detail the control plane accepts for a `driver_failed` report.
const MAX_DETAIL: usize = 500;

/// A skill name is a plain file name: no separators, no `..`, bounded length.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    name.len() <= 100
        && bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        && bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// Name as shown in a detail: debug-escaped (quotes, control characters) and capped.
pub(crate) fn shown(name: &str) -> String {
    if name.chars().count() > 64 {
        let cut: String = name.chars().take(64).collect();
        let escaped = format!("{cut:?}");
        format!("{}…\"", &escaped[..escaped.len() - 1])
    } else {
        format!("{name:?}")
    }
}

enum Linked {
    Yes,
    NotBundled,
    Unsafe,
    /// Something at the link path that is not a skill; left untouched.
    NotASkill,
}

/// Verify (and for Codex link) every requested skill for `agent` (`claude` or `codex`).
///
/// # Errors
/// Returns the step detail: one line per refused name (`unknown skill "<name>": the image does
/// not bundle it for ...`, or a Codex link refusal), joined by `; `, shortened to the control
/// plane's limit.
pub async fn ensure(settings: &Settings, agent: &str, skills: &[String]) -> Result<(), String> {
    let target = match agent {
        "codex" => "Codex",
        "opencode" => "OpenCode",
        _ => "Claude Code",
    };
    let mut refused = Vec::new();
    for name in skills {
        let linked = if !valid_name(name) {
            Linked::NotBundled
        } else if uses_agents_dir(agent) {
            link_codex(settings, name)
                .await
                .unwrap_or(Linked::NotBundled)
        } else if claude_has(settings, name) {
            Linked::Yes
        } else {
            Linked::NotBundled
        };
        match linked {
            Linked::Yes => {}
            Linked::NotBundled => refused.push(format!(
                "unknown skill {}: the image does not bundle it for {target}",
                shown(name)
            )),
            Linked::NotASkill => refused.push(format!(
                "skill {} cannot be linked for {target}: ~/.agents/skills/{} exists and is not a skill",
                shown(name),
                name
            )),
            Linked::Unsafe => refused.push(format!(
                "skill {} cannot be linked for {target}: ~/.agents/skills is not a plain directory",
                shown(name)
            )),
        }
    }
    if refused.is_empty() {
        return Ok(());
    }
    Err(shorten(refused.join("; ")))
}

/// A step detail cut to the control plane's limit at a character boundary.
pub(crate) fn shorten(mut detail: String) -> String {
    if detail.len() > MAX_DETAIL {
        let mut end = MAX_DETAIL;
        while !detail.is_char_boundary(end) {
            end -= 1;
        }
        detail.truncate(end);
    }
    detail
}

fn has_skill_file(dir: &Path) -> bool {
    std::fs::metadata(dir.join("SKILL.md")).is_ok_and(|m| m.is_file())
}

/// A managed skill, or a skill of one of the bundled marketplace plugins.
fn claude_has(settings: &Settings, name: &str) -> bool {
    if has_skill_file(&settings.claude_skills_dir.join(name)) {
        return true;
    }
    std::fs::read_dir(&settings.claude_plugins_dir).is_ok_and(|plugins| {
        plugins
            .flatten()
            .any(|plugin| has_skill_file(&plugin.path().join("skills").join(name)))
    })
}

/// Whether the agent reads its skills from `~/.agents/skills`: Codex, and OpenCode, which reads
/// that directory besides its own (ADR-0118 OS5c-1), so it takes Codex's skills as they are.
pub(crate) fn uses_agents_dir(agent: &str) -> bool {
    matches!(agent, "codex" | "opencode")
}

/// Whether the image bundles a skill of this name for `agent` (`claude`, `codex` or `opencode`).
pub(crate) fn image_has(settings: &Settings, agent: &str, name: &str) -> bool {
    if uses_agents_dir(agent) {
        has_skill_file(&settings.codex_skills_dir.join(name))
    } else {
        claude_has(settings, name)
    }
}

/// A path that is absent or a real directory; a symlink or file is dev-controlled trouble.
fn plain_or_absent(path: &Path) -> io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.file_type().is_dir()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Make `~/.agents/skills/<name>` point at the image's Codex skill.
///
/// `/data/home` belongs to the dev user, who may have replaced any directory below it with a
/// symlink, so root never writes through one (ADR-0057): the directories are checked first and,
/// when threadd is root, every write is done by a child running as dev.
async fn link_codex(settings: &Settings, name: &str) -> io::Result<Linked> {
    let source = settings.codex_skills_dir.join(name);
    if !has_skill_file(&source) {
        return Ok(Linked::NotBundled);
    }
    let owner = socket::dev_owner()?;
    let home = settings.data_root.join("home");
    let skills_dir = home.join(".agents/skills");
    for dir in [&home, &home.join(".agents"), &skills_dir] {
        if !plain_or_absent(dir)? {
            return Ok(Linked::Unsafe);
        }
    }
    let link = skills_dir.join(name);
    match std::fs::symlink_metadata(&link) {
        // A real directory or file is a person's own skill: keep it, never delete it.
        // Only a directory holding a regular SKILL.md loads; never follow a symlinked SKILL.md.
        Ok(meta) if !meta.file_type().is_symlink() => {
            let skill = std::fs::symlink_metadata(link.join("SKILL.md"));
            return Ok(
                if meta.is_dir() && skill.is_ok_and(|m| m.file_type().is_file()) {
                    Linked::Yes
                } else {
                    Linked::NotASkill
                },
            );
        }
        Ok(_) if std::fs::read_link(&link)? == source => return Ok(Linked::Yes),
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    if owner.is_some() {
        // `-n` makes ln replace an existing link rather than descend into what it points at.
        let status = crate::driver::dev_command("/bin/sh")
            .map_err(|_| io::Error::other("dev identity unavailable"))?
            .args([
                "-c",
                "mkdir -p -- \"$1\" && ln -sfn -- \"$2\" \"$1/$3\"",
                "sh",
            ])
            .arg(&skills_dir)
            .arg(&source)
            .arg(name)
            .env_clear()
            .env("PATH", "/usr/bin:/bin")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .status()
            .await?;
        return if status.success() {
            Ok(Linked::Yes)
        } else {
            Err(io::Error::other("skill link failed"))
        };
    }
    std::fs::create_dir_all(&skills_dir)?;
    // Create beside the link and rename over it, so a replaced link is never missing.
    let staging = skills_dir.join(format!(".{name}.link"));
    match std::fs::remove_file(&staging) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    std::os::unix::fs::symlink(&source, &staging)?;
    std::fs::rename(&staging, &link)?;
    Ok(Linked::Yes)
}

#[cfg(test)]
mod tests {
    use super::valid_name;

    #[test]
    fn names_are_plain_file_names() {
        for ok in ["triage", "A1", "weekly-digest", "a.b_c", &"a".repeat(100)] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "",
            "..",
            ".hidden",
            "-x",
            "../x",
            "a/b",
            "a\\b",
            "a b",
            "ä",
            &"a".repeat(101),
        ] {
            assert!(!valid_name(bad), "{bad}");
        }
    }
}
