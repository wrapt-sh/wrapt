//! The thread's own agent home on the host-worktree runner (ADR-0117 "LC1 as built").
//!
//! In a container the image prepares the console's native TUIs: `wrapt-data-init` marks Claude's
//! onboarding done and the workspace trusted, `/etc/claude-code/managed-settings.json` gives
//! Claude threadd's hooks, and `/etc/codex/config.toml` gives Codex its policy and the trust of
//! `/data/workspace`. The host has none of that, so with `--seed-agent-home` threadd does the
//! same for the thread's **own** home (`<data-root>/home`), never the person's `~/.claude` or
//! `~/.codex`:
//!
//! | Agent | What | Where |
//! |---|---|---|
//! | Claude | `hasCompletedOnboarding`, the workspace's `hasTrustDialogAccepted` (merged; every other key kept) | `<home>/.claude/.claude.json`, and the legacy `<home>/.claude.json` when it exists |
//! | Claude | threadd's hooks, `DISABLE_AUTOUPDATER` and what keeps the person's own setup out (`claude_scope`), for the console only (`claude --settings`) | `<run-dir>/claude-console-settings.json` |
//! | Codex | the workspace's `trust_level = "trusted"` (a table appended once; nothing else touched) | `<home>/.codex/config.toml` |
//!
//! Codex's policy keys are given on its command line instead (`driver::tui`), so an existing
//! `config.toml` cannot miss them. Everything here is best effort: a failure is logged and the
//! agent still starts. The console settings are the exception: `claude_scope` writes them, and
//! Claude does not start without. The driver calls [`seed`] first in its `prepare`, in the same task as the
//! harness and skill installs, so no two writers of the agent home run at once.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::Settings;

/// The console's Claude settings file in the run directory.
pub(crate) const CONSOLE_SETTINGS: &str = "claude-console-settings.json";

/// The Claude hook events the image's managed settings route to threadd.
const HOOK_EVENTS: [&str; 6] = [
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Notification",
    "Stop",
];

/// Prepares the thread's agent home for the console (see the module documentation).
pub(crate) fn seed(settings: &Settings) {
    let home = settings.data_root.join("home");
    let workspaces = trust_paths(&settings.data_root.join("workspace"));
    let claude = home.join(".claude");
    if let Err(reason) = merge_claude_state(&claude.join(".claude.json"), &workspaces) {
        tracing::warn!(reason, "the console's Claude onboarding was not recorded");
    }
    let legacy = home.join(".claude.json");
    if legacy.exists()
        && let Err(reason) = merge_claude_state(&legacy, &workspaces)
    {
        tracing::warn!(reason, "the legacy Claude file was not updated");
    }
    if let Err(reason) = add_codex_trust(&home.join(".codex").join("config.toml"), &workspaces) {
        tracing::warn!(
            reason,
            "the console's Codex workspace trust was not recorded"
        );
    }
}

/// The workspace as the TUI is started in it, and its canonical path when that differs (the
/// agents may record either).
#[must_use]
pub(crate) fn trust_paths(workspace: &Path) -> Vec<String> {
    let mut paths = vec![workspace.display().to_string()];
    if let Ok(real) = std::fs::canonicalize(workspace) {
        let real = real.display().to_string();
        if !paths.contains(&real) {
            paths.push(real);
        }
    }
    paths
}

/// Merges Claude's onboarding and the workspaces' trust into the JSON object at `path`.
///
/// # Errors
/// The file is not a JSON object (or its `projects` is not one): it is left alone. It cannot be
/// read or written.
pub(crate) fn merge_claude_state(path: &Path, workspaces: &[String]) -> Result<(), String> {
    let before = crate::harness::read_object(path)?;
    let mut map = before.clone();
    map.insert("hasCompletedOnboarding".into(), Value::Bool(true));
    let projects = map
        .entry("projects")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(projects) = projects else {
        return Err("projects is not an object; left alone".into());
    };
    for workspace in workspaces {
        let entry = projects
            .entry(workspace.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(entry) = entry {
            entry.insert("hasTrustDialogAccepted".into(), Value::Bool(true));
        }
    }
    crate::harness::write_object(path, &map, &before, 0o600)
}

/// Appends `[projects."<workspace>"] trust_level = "trusted"` to the Codex configuration at
/// `path` for each workspace it does not configure yet; a missing file is created with just
/// that. The result is checked to parse before it is written.
///
/// # Errors
/// The existing file is not valid TOML, the result would not be, or it cannot be read or written.
pub(crate) fn add_codex_trust(path: &Path, workspaces: &[String]) -> Result<(), String> {
    let text = crate::harness::read_text(path)?.unwrap_or_default();
    let table: toml::Table =
        toml::from_str(&text).map_err(|_| "the existing file is not valid TOML; left alone")?;
    let known = table.get("projects").and_then(toml::Value::as_table);
    let mut out = text.clone();
    for workspace in workspaces {
        if known.is_some_and(|p| p.contains_key(workspace.as_str())) {
            continue;
        }
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(&format!(
            "[projects.{}]\ntrust_level = \"trusted\"\n",
            crate::harness::toml_string(workspace)
        ));
    }
    if out == text {
        return Ok(());
    }
    toml::from_str::<toml::Table>(&out)
        .map_err(|_| "the trust table cannot be added to this file; left alone")?;
    crate::harness::safe_write(path, out.as_bytes(), 0o600)
}

/// The console's Claude settings: threadd's hooks (the absolute binary, quoted for the shell
/// Claude runs them with), no self-update of the person's Claude installation, the instruction
/// files to skip and, when `hide_git`, no status of the git repository around the workspace.
#[must_use]
pub(crate) fn console_settings(
    threadd_binary: &Path,
    instruction_excludes: &[String],
    hide_git: bool,
) -> Value {
    let program = shell_quote(&threadd_binary.display().to_string());
    let mut hooks = Map::new();
    for event in HOOK_EVENTS {
        let command = json!({
            "type": "command",
            "command": format!("{program} hook {event}"),
            "timeout": 5,
        });
        let entry = if matches!(event, "PreToolUse" | "PostToolUse") {
            json!({"matcher": "*", "hooks": [command]})
        } else {
            json!({"hooks": [command]})
        };
        hooks.insert(event.into(), json!([entry]));
    }
    let mut settings = json!({
        "env": {"DISABLE_AUTOUPDATER": "1"},
        "hooks": hooks,
        "claudeMdExcludes": instruction_excludes,
    });
    if hide_git {
        settings["includeGitInstructions"] = Value::Bool(false);
    }
    settings
}

/// Writes [`console_settings`] to `path` (threadd's own run directory, 0600).
///
/// # Errors
/// The file cannot be written.
pub(crate) fn write_console_settings(
    path: &Path,
    threadd_binary: &Path,
    instruction_excludes: &[String],
    hide_git: bool,
) -> std::io::Result<()> {
    let settings = console_settings(threadd_binary, instruction_excludes, hide_git);
    let mut bytes = serde_json::to_vec_pretty(&settings)?;
    bytes.push(b'\n');
    crate::secret_file::write(path, &bytes, false)
}

/// `value` as one single-quoted shell word.
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', r"'\''"))
}

/// The console settings file of `settings`, when the home is seeded (`--seed-agent-home`).
#[must_use]
pub(crate) fn console_settings_path(settings: &Settings) -> Option<PathBuf> {
    settings
        .seed_agent_home
        .then(|| settings.run_dir.join(CONSOLE_SETTINGS))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    fn read_json(path: &Path) -> Value {
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
    }

    #[test]
    fn claude_state_is_merged_keeping_other_keys_and_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude").join(".claude.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"theme":"dark","projects":{"/elsewhere":{"allowedTools":["x"]}}}"#,
        )
        .unwrap();
        let ws = vec!["/fictional/run/workspace".to_owned()];
        merge_claude_state(&path, &ws).unwrap();
        merge_claude_state(&path, &ws).unwrap();
        let v = read_json(&path);
        assert_eq!(v["theme"], "dark");
        assert_eq!(v["hasCompletedOnboarding"], true);
        assert_eq!(v["projects"]["/elsewhere"]["allowedTools"][0], "x");
        assert_eq!(
            v["projects"]["/fictional/run/workspace"]["hasTrustDialogAccepted"],
            true
        );
        assert_eq!(v["projects"].as_object().unwrap().len(), 2);
    }

    #[test]
    fn a_claude_file_that_is_not_an_object_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude.json");
        std::fs::write(&path, "[1, 2]").unwrap();
        assert!(merge_claude_state(&path, &["/w".to_owned()]).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[1, 2]");
    }

    #[test]
    fn a_missing_codex_file_gets_only_the_trust_table() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".codex").join("config.toml");
        add_codex_trust(&path, &["/fictional/run/workspace".to_owned()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "[projects.\"/fictional/run/workspace\"]\ntrust_level = \"trusted\"\n"
        );
    }

    #[test]
    fn an_existing_mcp_only_codex_file_keeps_its_content_and_gets_the_table_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        // What `harness::merge_codex_mcp` writes for a plugin's MCP server.
        let mcp = "[mcp_servers.fictional]\ncommand = \"fictional-mcp\"\n";
        std::fs::write(&path, mcp).unwrap();
        let ws = vec!["/fictional/run/workspace".to_owned()];
        add_codex_trust(&path, &ws).unwrap();
        add_codex_trust(&path, &ws).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with(mcp));
        assert_eq!(text.matches("[projects.").count(), 1);
        let table: toml::Table = toml::from_str(&text).unwrap();
        assert_eq!(
            table["projects"]["/fictional/run/workspace"]["trust_level"].as_str(),
            Some("trusted")
        );
        assert_eq!(
            table["mcp_servers"]["fictional"]["command"].as_str(),
            Some("fictional-mcp")
        );
    }

    #[test]
    fn a_workspace_codex_already_trusts_in_another_spelling_is_not_added_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        let text = "[projects]\n'/fictional/run/workspace' = { trust_level = \"trusted\" }\n";
        std::fs::write(&path, text).unwrap();
        add_codex_trust(&path, &["/fictional/run/workspace".to_owned()]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
    }

    #[test]
    fn an_invalid_codex_file_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "not = [valid").unwrap();
        assert!(add_codex_trust(&path, &["/w".to_owned()]).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not = [valid");
    }

    #[test]
    fn the_console_settings_route_the_six_hooks_to_the_quoted_binary() {
        let excludes = ["/home/ada/CLAUDE.md".to_owned()];
        let binary = Path::new("/Fictional Apps/it's/wrapt-threadd");
        assert_eq!(
            console_settings(binary, &excludes, true)["includeGitInstructions"],
            false
        );
        let v = console_settings(binary, &excludes, false);
        assert_eq!(v["claudeMdExcludes"], json!(excludes));
        assert!(v.get("includeGitInstructions").is_none());
        assert_eq!(v["env"]["DISABLE_AUTOUPDATER"], "1");
        let hooks = v["hooks"].as_object().unwrap();
        assert_eq!(hooks.len(), 6);
        assert_eq!(
            v["hooks"]["Stop"][0]["hooks"][0]["command"],
            r"'/Fictional Apps/it'\''s/wrapt-threadd' hook Stop"
        );
        assert_eq!(v["hooks"]["PreToolUse"][0]["matcher"], "*");
        assert!(v["hooks"]["Stop"][0].get("matcher").is_none());
    }

    #[test]
    fn seed_prepares_the_thread_home_and_the_settings_file() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            data_root: dir.path().join("data"),
            run_dir: dir.path().join("run"),
            threadd_binary: "/fictional/bin/wrapt-threadd".into(),
            seed_agent_home: true,
            ..Settings::default()
        };
        std::fs::create_dir_all(settings.data_root.join("workspace")).unwrap();
        std::fs::create_dir_all(&settings.run_dir).unwrap();
        seed(&settings);
        let ws = settings.data_root.join("workspace").display().to_string();
        let claude = read_json(&settings.data_root.join("home/.claude/.claude.json"));
        assert_eq!(claude["hasCompletedOnboarding"], true);
        assert_eq!(claude["projects"][&ws]["hasTrustDialogAccepted"], true);
        let codex: toml::Table = toml::from_str(
            &std::fs::read_to_string(settings.data_root.join("home/.codex/config.toml")).unwrap(),
        )
        .unwrap();
        assert_eq!(
            codex["projects"][ws.as_str()]["trust_level"].as_str(),
            Some("trusted")
        );
        assert!(!settings.data_root.join("home/.claude.json").exists());
        let path = console_settings_path(&settings).unwrap();
        write_console_settings(&path, &settings.threadd_binary, &[], false).unwrap();
        assert_eq!(read_json(&path)["hooks"].as_object().unwrap().len(), 6);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }
}
