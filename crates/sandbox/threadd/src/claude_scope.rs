//! What keeps the person's own Claude setup out of a thread on their computer (ADR-0118,
//! amendment 2026-12-20).
//!
//! On the host runner a thread's folder is inside the person's home, and Claude Code reads its
//! configuration in the working folder and in every folder above it. Three switches stop that and
//! keep what the thread's repositories bring:
//!
//! | Switch | What it does |
//! |---|---|
//! | project configuration root `/` | settings, hooks, skills, agents, commands and `.mcp.json` come from there. Only root can write to `/` |
//! | instruction excludes | instruction files are still looked up from the working folder, so those of the folders above it are named |
//! | skill folders | the root switches off finding a repository's skills, so each repository gets a folder that holds only a link to them. The repository itself is not named: Claude Code would also start the plugins its settings turn on |
//!
//! The chat gets them in the driver's start message, the console on its command line and in its
//! settings file. In a container nothing is above the workspace, so its threads have no scope.

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{
    Settings, host_home,
    protocol::{RepoSpec, ThreadBinding},
    steps::repo_dir,
};

/// Where Claude Code takes project configuration from.
const CONFIG_ROOT: &str = "/";

/// The repositories' skill folders, in the thread's data root.
const SKILL_FOLDERS: &str = "home/.wrapt/repository-skills";

/// Every instruction file Claude Code reads in a folder above its own, besides the rules.
const INSTRUCTION_FILES: [&str; 5] = [
    "CLAUDE.md",
    "CLAUDE.local.md",
    ".claude/CLAUDE.md",
    "AGENTS.md",
    ".claude/AGENTS.md",
];

/// Prepares the scope of a Claude thread on the host runner and returns it for the driver's start
/// message; `None` for another agent and in a container.
///
/// # Errors
/// This computer's Claude Code cannot be scoped, or the scope could not be written. Claude must
/// not start then: it would read the person's own setup. The text is for the person.
pub(crate) fn prepare(
    settings: &Settings,
    binding: &ThreadBinding,
) -> Result<Option<Value>, String> {
    let Some(console_settings) = settings.claude_console_settings() else {
        return Ok(None);
    };
    if binding.agent != "claude" {
        return Ok(None);
    }
    if let Some(reason) = &settings.claude_unusable {
        return Err(reason.clone());
    }
    let failed = |e: std::io::Error| {
        format!(
            "Claude did not start: what keeps your own Claude setup out of this thread could not be written ({e})."
        )
    };
    let workspace = settings.data_root.join("workspace");
    let excludes = instruction_excludes(&workspace);
    link_skills(settings, &binding.repos).map_err(failed)?;
    host_home::write_console_settings(
        &console_settings,
        &settings.threadd_binary,
        &excludes,
        in_git(&workspace),
    )
    .map_err(failed)?;
    Ok(Some(json!({
        "config_root": CONFIG_ROOT,
        "instruction_excludes": excludes,
        "skill_dirs": skill_dirs(settings, &binding.repos),
    })))
}

/// The console's part of the scope that has no setting. The skill folders exist since [`prepare`].
pub(crate) fn console_args(settings: &Settings, repos: &[RepoSpec]) -> Vec<String> {
    let mut args = vec!["--project-config-root".to_owned(), CONFIG_ROOT.to_owned()];
    for dir in skill_dirs(settings, repos) {
        args.extend(["--add-dir".to_owned(), dir.display().to_string()]);
    }
    args
}

/// The instruction files of every folder above `workspace`, as given and by its canonical path.
fn instruction_excludes(workspace: &Path) -> Vec<String> {
    let mut excludes = Vec::new();
    for path in host_home::trust_paths(workspace) {
        for dir in Path::new(&path).ancestors().skip(1) {
            let dir = dir.display().to_string();
            let dir = dir.trim_end_matches('/');
            let files = INSTRUCTION_FILES.map(|file| format!("{dir}/{file}"));
            let rules = format!("{}/.claude/rules/**", glob_literal(dir));
            for exclude in files.into_iter().chain([rules]) {
                if !excludes.contains(&exclude) {
                    excludes.push(exclude);
                }
            }
        }
    }
    excludes
}

/// `path` for use in a glob: `?` (any one character) for each character that means something
/// there. A backslash does not escape them in Claude Code.
fn glob_literal(path: &str) -> String {
    path.replace(
        [
            '\\', '*', '?', '[', ']', '{', '}', '(', ')', '!', '+', '@', '|', '"',
        ],
        "?",
    )
}

/// Whether a git repository holds `workspace`, as given or by its canonical path (a home kept in
/// git). It is never the thread's own: those are below the workspace.
fn in_git(workspace: &Path) -> bool {
    host_home::trust_paths(workspace).iter().any(|path| {
        let above = Path::new(path).ancestors().skip(1);
        above.into_iter().any(|dir| dir.join(".git").exists())
    })
}

/// One folder per repository: `<data-root>/home/.wrapt/repository-skills/<repository>`.
fn skill_dirs(settings: &Settings, repos: &[RepoSpec]) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for repo in repos.iter().filter_map(|spec| repo_dir(settings, spec)) {
        if let Some(name) = repo.file_name() {
            let dir = settings.data_root.join(SKILL_FOLDERS).join(name);
            if !dirs.contains(&dir) {
                dirs.push(dir);
            }
        }
    }
    dirs
}

/// Makes the skill folders anew, each with the link `.claude/skills` to its repository's own. A
/// link to nothing is fine: the repository may get skills later.
fn link_skills(settings: &Settings, repos: &[RepoSpec]) -> std::io::Result<()> {
    // Removes a link in its place, and never what a link points to.
    match std::fs::remove_dir_all(settings.data_root.join(SKILL_FOLDERS)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    for dir in skill_dirs(settings, repos) {
        let Some(name) = dir.file_name() else {
            continue;
        };
        let skills = settings
            .data_root
            .join("workspace")
            .join(name)
            .join(".claude/skills");
        std::fs::create_dir_all(dir.join(".claude"))?;
        std::os::unix::fs::symlink(skills, dir.join(".claude/skills"))?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn repos(names: &[&str]) -> Vec<RepoSpec> {
        names
            .iter()
            .map(|name| {
                serde_json::from_value(json!({"repo": name, "branch": "b", "base_branch": "main"}))
                    .unwrap()
            })
            .collect()
    }

    fn settings(root: &Path) -> Settings {
        Settings {
            data_root: root.to_path_buf(),
            ..Settings::default()
        }
    }

    #[test]
    fn every_folder_above_the_workspace_is_excluded_and_nothing_below() {
        let excludes = instruction_excludes(Path::new("/home/ada/run/workspace"));
        for dir in ["", "/home", "/home/ada", "/home/ada/run"] {
            for file in [
                "CLAUDE.md",
                "CLAUDE.local.md",
                ".claude/CLAUDE.md",
                ".claude/rules/**",
                "AGENTS.md",
                ".claude/AGENTS.md",
            ] {
                assert!(excludes.contains(&format!("{dir}/{file}")), "{dir}/{file}");
            }
        }
        assert_eq!(excludes.len(), 4 * 6);
        assert!(!excludes.iter().any(|e| e.contains("workspace")));
    }

    #[test]
    fn a_linked_home_is_excluded_by_both_paths() {
        let dir = tempfile::tempdir().unwrap();
        let real = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::create_dir_all(real.join("real/workspace")).unwrap();
        std::os::unix::fs::symlink(real.join("real"), real.join("link")).unwrap();
        let excludes = instruction_excludes(&real.join("link/workspace"));
        for home in ["real", "link"] {
            let file = real.join(home).join("CLAUDE.md").display().to_string();
            assert!(excludes.contains(&file), "{file}");
        }
    }

    /// Files are compared as paths, so only the rules' glob replaces special characters.
    #[test]
    fn special_characters_in_a_folder_name_do_not_break_the_rules_glob() {
        let excludes = instruction_excludes(Path::new("/home/ada (work) [x]/workspace"));
        assert!(excludes.contains(&"/home/ada (work) [x]/CLAUDE.md".to_owned()));
        assert!(excludes.contains(&"/home/ada ?work? ?x?/.claude/rules/**".to_owned()));
    }

    #[test]
    fn skill_folders_hold_only_a_link_and_are_made_anew() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(dir.path());
        let root = dir.path().join(SKILL_FOLDERS);
        link_skills(&settings, &repos(&["acme/shop", "acme/docs"])).unwrap();
        std::fs::write(root.join("shop/.claude/settings.json"), "{}").unwrap();
        // The repository `docs` left the thread, and `shop` exists under two owners.
        let now = repos(&["acme/shop", "other/shop", "../x", "acme/.."]);
        link_skills(&settings, &now).unwrap();
        assert_eq!(skill_dirs(&settings, &now), [root.join("shop")]);
        assert!(!root.join("docs").exists());
        let entries: Vec<_> = std::fs::read_dir(root.join("shop/.claude"))
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(entries, ["skills"]);
        assert_eq!(
            std::fs::read_link(root.join("shop/.claude/skills")).unwrap(),
            dir.path().join("workspace/shop/.claude/skills")
        );
    }

    #[test]
    fn a_link_in_the_folders_place_is_replaced_and_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("keep.txt"), "keep").unwrap();
        let root = dir.path().join(SKILL_FOLDERS);
        std::fs::create_dir_all(root.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(other.path(), &root).unwrap();
        link_skills(&settings(dir.path()), &repos(&["acme/shop"])).unwrap();
        assert!(!root.is_symlink());
        assert_eq!(std::fs::read_dir(other.path()).unwrap().count(), 1);
    }

    #[test]
    fn only_a_repository_above_the_workspace_hides_the_git_status() {
        let dir = tempfile::tempdir().unwrap();
        let workspace = dir.path().join("run/workspace");
        std::fs::create_dir_all(workspace.join("shop/.git")).unwrap();
        assert!(!in_git(&workspace));
        std::fs::create_dir(dir.path().join(".git")).unwrap();
        assert!(in_git(&workspace));
    }

    #[test]
    fn a_home_kept_in_git_is_noticed_behind_a_link_too() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("checkout/home");
        std::fs::create_dir_all(home.join("th-1/workspace")).unwrap();
        std::fs::create_dir(tmp.path().join("run")).unwrap();
        std::os::unix::fs::symlink(&home, tmp.path().join("run/link")).unwrap();
        let workspace = tmp.path().join("run/link/th-1/workspace");
        assert!(!in_git(&workspace));
        std::fs::create_dir(tmp.path().join("checkout/.git")).unwrap();
        assert!(in_git(&workspace));
    }
}
