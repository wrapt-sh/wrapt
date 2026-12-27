//! Plugin harness delivery (PL6, ADR-0115): what threadd does with the binding's `harnesses`.
//!
//! Every harness of the binding is materialised for the thread, and nothing here runs when the
//! list is empty (the start path is then unchanged). The content is validated by the core; threadd
//! still trusts nothing it receives: skills go through the library machinery (canonical digest and
//! format checked again, a bad delivery is never written), file names and ids are re-validated,
//! and the merges below only ever add to the dev user's files.
//!
//! Where things land (`<home>` is `<data-root>/home`, the dev user's home):
//!
//! | What | Claude Code | Codex |
//! |---|---|---|
//! | skills | `<home>/.claude/skills/<name>` | `<home>/.agents/skills/<name>` |
//! | agent config | `## Harness: <plugin>` section of `<data-root>/workspace/.wrapt/CONTEXT.md` | same file |
//! | settings (`hooks`, `env`) | `<home>/.claude/settings.json` | not used |
//! | MCP servers | `<home>/.claude/.claude.json` `mcpServers` (the file `CLAUDE_CONFIG_DIR` points at; the legacy `<home>/.claude.json` too when it exists) | `<home>/.codex/config.toml` `[mcp_servers.<id>]` |
//! | read-only copy | `<data-root>/harness/<plugin>/` (agent config, settings, MCP definitions) | same |
//!
//! A credential-valued MCP environment variable becomes the reference `${NAME}` for Claude and
//! `env_vars = ["NAME"]` for Codex, where `NAME` is the variable's own name: the credential
//! environment threadd already delivers to the agent supplies the value, so no secret is written
//! to a file. A literal stays as written.

use std::{
    collections::BTreeSet,
    io,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use secrecy::ExposeSecret;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{io::AsyncReadExt, sync::broadcast::error::RecvError};

use crate::{
    Settings, agent, library_skills,
    protocol::{BindingHarness, BindingMcpServer, BindingStep, ThreadBinding},
    skill_format::{self, File},
    skills::{shorten, shown},
    steps::Step,
    thread_yaml::ThreadYaml,
};

/// The capability threadd announces in its `hello`: it materialises plugin harnesses.
pub const CAPABILITY: &str = "harness_v1";

/// The Claude events a harness may attach hooks to.
const HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Notification",
    "Stop",
];

/// The builtins a harness step may name. None yet: a name is looked up here and an unknown one
/// is reported `skipped`.
const BUILTINS: &[&str] = &[];

const MARKER: &str = "<!-- harness:";

fn valid_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    id.len() <= 64
        && bytes
            .next()
            .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with('.')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

fn valid_env_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

// ---- the read-only copy under the data root ------------------------------------------------

fn make_writable(path: &Path) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        return;
    };
    if meta.file_type().is_symlink() {
        return;
    }
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755));
    if meta.is_dir()
        && let Ok(entries) = std::fs::read_dir(path)
    {
        for entry in entries.flatten() {
            make_writable(&entry.path());
        }
    }
}

fn make_read_only(path: &Path) -> io::Result<()> {
    let meta = std::fs::symlink_metadata(path)?;
    if meta.is_dir() {
        for entry in std::fs::read_dir(path)? {
            make_read_only(&entry?.path())?;
        }
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o555))
    } else {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444))
    }
}

fn mcp_definitions(h: &BindingHarness) -> Value {
    Value::Array(
        h.mcp_servers
            .iter()
            .map(|m| {
                let env: Map<String, Value> = m
                    .env
                    .iter()
                    .filter_map(|(k, v)| {
                        let value = match (&v.credential, &v.field, &v.literal) {
                            (Some(c), Some(f), _) => json!({"credential":c,"field":f}),
                            (_, _, Some(l)) => json!({"literal":l}),
                            _ => return None,
                        };
                        Some((k.clone(), value))
                    })
                    .collect();
                json!({"id":m.id,"command":m.command,"args":m.args,"url":m.url,"env":env})
            })
            .collect(),
    )
}

/// Write `<root>/harness/<plugin>/` read-only (root is the data root): the agent-config
/// fragments, the settings fragment and the MCP definitions, replacing the previous copy.
///
/// # Errors
/// An unsafe plugin id, or a filesystem error.
pub(crate) fn write_plugin_dir(root: &Path, h: &BindingHarness) -> io::Result<()> {
    if !valid_id(&h.plugin) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid plugin id",
        ));
    }
    let base = root.join("harness");
    std::fs::create_dir_all(&base)?;
    let staging = base.join(format!(
        ".{}.staging-{}",
        h.plugin,
        library_skills::unique()
    ));
    let result = (|| -> io::Result<()> {
        std::fs::create_dir(&staging)?;
        let mut wrote = false;
        for fragment in &h.agent_config {
            if !valid_file_name(&fragment.name) {
                tracing::warn!("harness agent config with an unsafe file name skipped");
                continue;
            }
            std::fs::create_dir_all(staging.join("agent-config"))?;
            std::fs::write(
                staging.join("agent-config").join(&fragment.name),
                fragment.markdown.as_bytes(),
            )?;
            wrote = true;
        }
        if let Some(settings) = &h.settings {
            std::fs::write(
                staging.join("settings.json"),
                serde_json::to_vec_pretty(settings)?,
            )?;
            wrote = true;
        }
        if !h.mcp_servers.is_empty() {
            std::fs::write(
                staging.join("mcp-servers.json"),
                serde_json::to_vec_pretty(&mcp_definitions(h))?,
            )?;
            wrote = true;
        }
        std::fs::write(
            staging.join("harness.json"),
            serde_json::to_vec_pretty(
                &json!({"plugin":h.plugin,"version":h.version,"digest":h.digest,"content":wrote}),
            )?,
        )?;
        make_read_only(&staging)?;
        let target = base.join(&h.plugin);
        let old = base.join(format!(".{}.old-{}", h.plugin, library_skills::unique()));
        let replaced = std::fs::symlink_metadata(&target).is_ok();
        if replaced {
            make_writable(&target);
            std::fs::rename(&target, &old)?;
        }
        if let Err(error) = std::fs::rename(&staging, &target) {
            if replaced {
                let _ = std::fs::rename(&old, &target);
            }
            return Err(error);
        }
        if replaced {
            make_writable(&old);
            let _ = std::fs::remove_dir_all(&old);
        }
        Ok(())
    })();
    if result.is_err() {
        make_writable(&staging);
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

// ---- CONTEXT.md ------------------------------------------------------------------------------

/// Remove every harness section (`<!-- harness:<id> begin -->` to its `end` marker).
fn strip_sections(text: &str) -> String {
    let mut out = String::new();
    let mut skipping: Option<String> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_end();
        if let Some(id) = &skipping {
            if trimmed == format!("{MARKER}{id} end -->") {
                skipping = None;
            }
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix(MARKER)
            && let Some(id) = rest.strip_suffix(" begin -->")
        {
            skipping = Some(id.to_owned());
            continue;
        }
        out.push_str(line);
    }
    out
}

/// Append one `## Harness: <plugin>` section per harness with agent config to the context
/// document, replacing the sections an earlier run wrote (so a restart never duplicates them).
///
/// # Errors
/// A filesystem error.
pub(crate) fn apply_context(path: &Path, harnesses: &[BindingHarness]) -> io::Result<()> {
    let existing = home_read(path)?.unwrap_or_default();
    let mut sections = Vec::new();
    for h in harnesses.iter().filter(|h| valid_id(&h.plugin)) {
        let parts: Vec<String> = h
            .agent_config
            .iter()
            .map(|f| f.markdown.trim_end().replace(MARKER, "<!-- harness-"))
            .filter(|m| !m.is_empty())
            .collect();
        if parts.is_empty() {
            continue;
        }
        sections.push(format!(
            "{MARKER}{id} begin -->\n## Harness: {id}\n\n{body}\n{MARKER}{id} end -->\n",
            id = h.plugin,
            body = parts.join("\n\n"),
        ));
    }
    if sections.is_empty() && !existing.contains(MARKER) {
        return Ok(());
    }
    let mut out = strip_sections(&existing).trim_end().to_owned();
    if !out.is_empty() {
        out.push('\n');
    }
    for section in &sections {
        out.push('\n');
        out.push_str(section);
    }
    if out == existing {
        return Ok(());
    }
    home_write(path, out.as_bytes(), 0o644)
}

// ---- race-free writes into the dev home ----------------------------------------------------

/// Runs as the dev user when threadd is root (the same `setpriv` identity as the other dev
/// writes), so a symlink the agent plants can only ever redirect a write the agent could make
/// itself; root never touches the dev home (ADR-0057). Without root it is a plain `/bin/sh`.
fn dev_sh() -> io::Result<std::process::Command> {
    crate::driver::dev_std_command("/bin/sh").map_err(|_| io::Error::other("dev identity"))
}

const WRITE_SCRIPT: &str = "set -eu\numask 022\npath=$1; mode=$2; dir=${path%/*}\n\
    if [ -L \"$path\" ] || [ -d \"$path\" ] || [ -L \"$dir\" ]; then exit 4; fi\n\
    mkdir -p -- \"$dir\"\n[ ! -L \"$dir\" ] || exit 4\n\
    tmp=$(mktemp \"$dir/.threadd-XXXXXX\")\n\
    trap 'rm -f -- \"$tmp\"' EXIT\n\
    cat > \"$tmp\"\nchmod \"$mode\" \"$tmp\"\n\
    if [ -L \"$path\" ]; then exit 4; fi\nmv -f -- \"$tmp\" \"$path\"";

const READ_SCRIPT: &str = "set -eu\nif [ -L \"$1\" ] || [ -L \"${1%/*}\" ]; then exit 4; fi\nif [ ! -e \"$1\" ]; then exit 3; fi\ncat -- \"$1\"";

pub(crate) fn home_write(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    use std::process::Stdio;
    let mut child = dev_sh()?
        .args(["-c", WRITE_SCRIPT, "sh"])
        .arg(path)
        .arg(format!("{mode:o}"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let fed = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("no stdin"))
        .and_then(|mut stdin| io::Write::write_all(&mut stdin, bytes));
    let status = child.wait()?;
    if status.success() && fed.is_ok() {
        Ok(())
    } else {
        Err(io::Error::other("the file could not be written"))
    }
}

fn home_read(path: &Path) -> io::Result<Option<String>> {
    let output = dev_sh()?
        .args(["-c", READ_SCRIPT, "sh"])
        .arg(path)
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()?;
    match output.status.code() {
        Some(0) => String::from_utf8(output.stdout)
            .map(Some)
            .map_err(|_| io::Error::other("the existing file is not UTF-8")),
        Some(3) => Ok(None),
        _ => Err(io::Error::other("the existing file could not be read")),
    }
}

// ---- merges into the dev user's files --------------------------------------------------------

/// Write a file of the dev user's, refusing a symlink at the target or as its directory.
pub(crate) fn safe_write(path: &Path, bytes: &[u8], mode: u32) -> Result<(), String> {
    home_write(path, bytes, mode).map_err(|_| "the file could not be written".to_owned())
}

/// The text of a file of the dev user's, `None` when it does not exist (symlinks refused).
pub(crate) fn read_text(path: &Path) -> Result<Option<String>, String> {
    home_read(path).map_err(|_| "the existing file could not be read".to_owned())
}

pub(crate) fn read_object(path: &Path) -> Result<Map<String, Value>, String> {
    match home_read(path) {
        Ok(Some(text)) => match serde_json::from_str::<Value>(&text) {
            Ok(Value::Object(map)) => Ok(map),
            _ => Err("the existing file is not a JSON object; left alone".into()),
        },
        Ok(None) => Ok(Map::new()),
        Err(_) => Err("the existing file could not be read".into()),
    }
}

pub(crate) fn write_object(
    path: &Path,
    map: &Map<String, Value>,
    before: &Map<String, Value>,
    mode: u32,
) -> Result<(), String> {
    if map == before && path.exists() {
        return Ok(());
    }
    let mut bytes = serde_json::to_vec_pretty(map).map_err(|_| "cannot serialize".to_owned())?;
    bytes.push(b'\n');
    safe_write(path, &bytes, mode)
}

/// Merge the harnesses' `hooks` and `env` into the dev user's Claude settings. Only those two
/// keys of a fragment are read (every other key is dropped), only the allowlisted hook events
/// are kept, an existing `env` key is never overwritten and hook entries are appended without
/// duplicates, so the merge is idempotent.
///
/// # Errors
/// The existing file is not a JSON object (it is left alone), or it cannot be written.
pub(crate) fn merge_settings(path: &Path, harnesses: &[BindingHarness]) -> Result<(), String> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut hooks: Vec<(String, Value)> = Vec::new();
    for h in harnesses {
        if let Some(Value::Object(fragment)) = &h.settings {
            if let Some(Value::Object(e)) = fragment.get("env") {
                env.extend(
                    e.iter()
                        .filter_map(|(k, v)| Some((k.clone(), v.as_str()?.to_owned()))),
                );
            }
            if let Some(Value::Object(by_event)) = fragment.get("hooks") {
                for (event, entries) in by_event {
                    if let Value::Array(entries) = entries
                        && HOOK_EVENTS.contains(&event.as_str())
                    {
                        hooks.extend(
                            entries
                                .iter()
                                .filter(|e| e.is_object())
                                .map(|e| (event.clone(), e.clone())),
                        );
                    }
                }
            }
        }
        for hook in &h.hooks {
            if HOOK_EVENTS.contains(&hook.event.as_str()) {
                hooks.push((
                    hook.event.clone(),
                    json!({"hooks":[{"type":"command","command":hook.command}]}),
                ));
            }
        }
    }
    if env.is_empty() && hooks.is_empty() {
        return Ok(());
    }
    let before = read_object(path)?;
    let mut map = before.clone();
    if !env.is_empty() {
        let slot = map.entry("env").or_insert_with(|| json!({}));
        if let Value::Object(existing) = slot {
            for (k, v) in env {
                existing.entry(k).or_insert(Value::String(v));
            }
        }
    }
    if !hooks.is_empty() {
        let slot = map.entry("hooks").or_insert_with(|| json!({}));
        if let Value::Object(existing) = slot {
            for (event, entry) in hooks {
                let list = existing.entry(event).or_insert_with(|| json!([]));
                if let Value::Array(list) = list
                    && !list.contains(&entry)
                {
                    list.push(entry);
                }
            }
        }
    }
    write_object(path, &map, &before, 0o644)
}

/// The environment of an MCP server: `(name, Some(literal) | None for a credential reference)`.
fn mcp_env(server: &BindingMcpServer) -> Vec<(&str, Option<&str>)> {
    server
        .env
        .iter()
        .filter(|(name, _)| valid_env_name(name))
        .filter_map(|(name, v)| match (&v.credential, &v.literal) {
            (Some(_), _) => Some((name.as_str(), None)),
            (None, Some(literal)) => Some((name.as_str(), Some(literal.as_str()))),
            _ => None,
        })
        .collect()
}

/// Merge MCP servers into a Claude config file's `mcpServers`, skipping an id that exists.
///
/// # Errors
/// The existing file is not a JSON object, or it cannot be written.
pub(crate) fn merge_claude_mcp(path: &Path, servers: &[&BindingMcpServer]) -> Result<(), String> {
    let before = read_object(path)?;
    let mut map = before.clone();
    for server in servers.iter().filter(|s| valid_id(&s.id)) {
        let entry = if let Some(command) = &server.command {
            let mut entry = json!({"type":"stdio","command":command});
            if !server.args.is_empty() {
                entry["args"] = json!(server.args);
            }
            let env: Map<String, Value> = mcp_env(server)
                .into_iter()
                .map(|(name, literal)| {
                    (
                        name.to_owned(),
                        Value::String(
                            literal.map_or_else(|| format!("${{{name}}}"), str::to_owned),
                        ),
                    )
                })
                .collect();
            if !env.is_empty() {
                entry["env"] = Value::Object(env);
            }
            entry
        } else if let Some(url) = &server.url {
            json!({"type":"http","url":url})
        } else {
            continue;
        };
        let slot = map.entry("mcpServers").or_insert_with(|| json!({}));
        if let Value::Object(existing) = slot {
            existing.entry(server.id.clone()).or_insert(entry);
        }
    }
    write_object(path, &map, &before, 0o600)
}

pub(crate) fn toml_string(s: &str) -> String {
    serde_json::to_string(s).unwrap_or_else(|_| "\"\"".into())
}

/// The ids of the `mcp_servers` tables (and dotted keys) a TOML text already defines.
fn codex_ids(text: &str) -> BTreeSet<String> {
    let mut ids = BTreeSet::new();
    for line in text.lines() {
        let line = line.trim_start();
        let rest = line
            .strip_prefix("[[")
            .or_else(|| line.strip_prefix('['))
            .unwrap_or(line);
        let Some(rest) = rest.trim_start().strip_prefix("mcp_servers.") else {
            continue;
        };
        let id = if let Some(quoted) = rest.strip_prefix('"') {
            quoted.split('"').next().unwrap_or("")
        } else {
            rest.split(['.', ']', ' ', '=', '\t']).next().unwrap_or("")
        };
        if !id.is_empty() {
            ids.insert(id.to_owned());
        }
    }
    ids
}

/// Append `[mcp_servers.<id>]` tables to a Codex config, skipping an id that exists.
///
/// # Errors
/// The file cannot be read or written.
pub(crate) fn merge_codex_mcp(path: &Path, servers: &[&BindingMcpServer]) -> Result<(), String> {
    let existing = home_read(path)
        .map_err(|_| "the existing file could not be read".to_owned())?
        .unwrap_or_default();
    let mut known = codex_ids(&existing);
    let mut added = String::new();
    for server in servers.iter().filter(|s| valid_id(&s.id)) {
        if known.contains(&server.id) {
            continue;
        }
        let mut block = format!("\n[mcp_servers.{}]\n", server.id);
        if let Some(command) = &server.command {
            block.push_str(&format!("command = {}\n", toml_string(command)));
            if !server.args.is_empty() {
                let args: Vec<String> = server.args.iter().map(|a| toml_string(a)).collect();
                block.push_str(&format!("args = [{}]\n", args.join(", ")));
            }
            let env = mcp_env(server);
            let names: Vec<String> = env
                .iter()
                .filter(|(_, l)| l.is_none())
                .map(|(n, _)| toml_string(n))
                .collect();
            if !names.is_empty() {
                block.push_str(&format!("env_vars = [{}]\n", names.join(", ")));
            }
            let literals: Vec<String> = env
                .iter()
                .filter_map(|(n, l)| l.map(|l| format!("{n} = {}", toml_string(l))))
                .collect();
            if !literals.is_empty() {
                block.push_str(&format!("env = {{ {} }}\n", literals.join(", ")));
            }
        } else if let Some(url) = &server.url {
            block.push_str(&format!("url = {}\n", toml_string(url)));
        } else {
            continue;
        }
        if !server.enabled_tools.is_empty() {
            let names: Vec<String> = server
                .enabled_tools
                .iter()
                .map(|n| toml_string(n))
                .collect();
            block.push_str(&format!("enabled_tools = [{}]\n", names.join(", ")));
        }
        known.insert(server.id.clone());
        added.push_str(&block);
    }
    if added.is_empty() {
        return Ok(());
    }
    let mut out = existing;
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&added);
    safe_write(path, out.as_bytes(), 0o644)
}

// ---- the install step, before the agent starts -------------------------------------------------

fn plain_or_absent(path: &Path) -> bool {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => meta.file_type().is_dir(),
        Err(error) => error.kind() == io::ErrorKind::NotFound,
    }
}

fn report_refused(agent: &agent::Handle, text: &str) {
    tracing::warn!("harness content refused");
    let _ = agent.outbox.push(json!({"event_id":uuid::Uuid::new_v4(),"at":crate::now().to_string(),"origin":"system","kind":"system","data":{"code":"harness.skill_refused","text":text}}));
}

/// Materialise every harness of the binding: skills, the read-only copy, agent config, settings
/// and MCP servers. Best effort: a failure is logged (a refused skill is also reported as a
/// system event) and never stops the thread. Nothing happens for a binding without harnesses.
/// Returns the names of the skills installed from the harnesses.
pub async fn install(
    settings: &Settings,
    agent: &agent::Handle,
    binding: &ThreadBinding,
    timeout: Duration,
) -> BTreeSet<String> {
    if binding.harnesses.is_empty() {
        return BTreeSet::new();
    }
    let mut harnesses: Vec<&BindingHarness> = Vec::new();
    for h in &binding.harnesses {
        if !valid_id(&h.plugin) || harnesses.iter().any(|seen| seen.plugin == h.plugin) {
            tracing::warn!("harness with an invalid or repeated plugin id skipped");
            continue;
        }
        harnesses.push(h);
    }
    let mut installed: BTreeSet<String> = BTreeSet::new();
    for h in &harnesses {
        install_skills(settings, agent, binding, h, timeout, &mut installed).await;
    }
    for h in &harnesses {
        if write_plugin_dir(&settings.data_root, h).is_err() {
            tracing::warn!("harness directory could not be written");
        }
    }
    let owned: Vec<BindingHarness> = harnesses.iter().map(|h| (*h).clone()).collect();
    let context = settings.data_root.join("workspace/.wrapt/CONTEXT.md");
    if apply_context(&context, &owned).is_err() {
        tracing::warn!("harness agent config could not be added to the context");
    }
    let home = settings.data_root.join("home");
    let servers: Vec<&BindingMcpServer> = owned.iter().flat_map(|h| h.mcp_servers.iter()).collect();
    let wants_settings = owned
        .iter()
        .any(|h| h.settings.is_some() || !h.hooks.is_empty());
    if !plain_or_absent(&home) {
        tracing::warn!("home is not a plain directory; harness settings skipped");
        return installed;
    }
    if wants_settings {
        let dir = home.join(".claude");
        if !plain_or_absent(&dir) {
            tracing::warn!("~/.claude is not a plain directory; harness settings skipped");
        } else if let Err(reason) = merge_settings(&dir.join("settings.json"), &owned) {
            tracing::warn!(reason, "harness settings not merged");
        }
    }
    if !servers.is_empty() {
        for (dir, file, claude) in [
            (home.join(".claude"), ".claude.json", true),
            (home.clone(), ".claude.json", true),
            (home.join(".codex"), "config.toml", false),
        ] {
            let path = dir.join(file);
            // The legacy home-level Claude file is only merged when it already exists.
            if claude && dir == home && !path.exists() {
                continue;
            }
            if !plain_or_absent(&dir) {
                tracing::warn!("an agent config directory is not plain; MCP servers skipped");
                continue;
            }
            let result = if claude {
                merge_claude_mcp(&path, &servers)
            } else {
                merge_codex_mcp(&path, &servers)
            };
            if let Err(reason) = result {
                tracing::warn!(reason, "harness MCP servers not merged");
            }
        }
    }
    installed
}

#[derive(Deserialize)]
struct Delivery {
    name: String,
    plugin: String,
    plugin_version: String,
    digest: String,
    files: Vec<library_skills::DeliveredFile>,
}

async fn install_skills(
    settings: &Settings,
    agent: &agent::Handle,
    binding: &ThreadBinding,
    h: &BindingHarness,
    timeout: Duration,
    installed: &mut BTreeSet<String>,
) {
    for skill in &h.skills {
        let label = format!("harness {} skill {}", h.plugin, shown(&skill.name));
        if !skill_format::valid_name(&skill.name) {
            report_refused(agent, &shorten(format!("{label}: invalid skill name")));
            continue;
        }
        let clash = crate::skills::image_has(settings, &binding.agent, &skill.name)
            || binding.library_skills.iter().any(|l| l.name == skill.name)
            || installed.contains(&skill.name);
        if clash {
            tracing::info!(
                "harness skill skipped: the name already exists in the image or the library"
            );
            continue;
        }
        let outcome = match fetch(agent, binding.generation, h, skill, timeout).await {
            Ok(files) => {
                library_skills::write(settings, &binding.agent, &skill.name, files, true).await
            }
            Err(reason) => Err(reason),
        };
        match outcome {
            Ok(()) => {
                installed.insert(skill.name.clone());
            }
            Err(reason) => {
                let reason: String = reason
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(200)
                    .collect();
                report_refused(agent, &shorten(format!("{label}: {reason}")));
            }
        }
    }
}

async fn fetch(
    agent: &agent::Handle,
    generation: u64,
    h: &BindingHarness,
    skill: &crate::protocol::BindingHarnessSkill,
    timeout: Duration,
) -> Result<Vec<File>, String> {
    let mut answers = agent.subscribe_deferred();
    agent
        .send_relay(json!({
            "t":"need_skill","generation":generation,"name":skill.name,
            "plugin":h.plugin,"plugin_version":h.version,
        }))
        .map_err(|_| "the control plane is not connected".to_owned())?;
    let wait = async {
        loop {
            let message = match answers.recv().await {
                Ok(message) => message.message,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return Err("the delivery channel closed".to_owned()),
            };
            let is = |key: &str, want: &str| message.get(key).and_then(Value::as_str) == Some(want);
            if !is("name", &skill.name)
                || !is("plugin", &h.plugin)
                || !is("plugin_version", &h.version)
            {
                continue;
            }
            match message.get("t").and_then(Value::as_str) {
                Some("skill") => return Ok(message),
                Some("skill_unavailable") => {
                    return Err(match message.get("reason").and_then(Value::as_str) {
                        Some("stale_generation") => "the thread moved on to a newer generation",
                        Some("unknown") => "the core does not know this version",
                        Some("harness_content_gone") => "the plugin content was removed",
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
    if delivery.name != skill.name
        || delivery.plugin != h.plugin
        || delivery.plugin_version != h.version
    {
        return Err("the delivery is for another skill or version".into());
    }
    let files = library_skills::decode(delivery.files)?;
    skill_format::check(&skill.name, &files)?;
    let computed = skill_format::digest(&files);
    if computed != skill.digest || delivery.digest != skill.digest {
        return Err("the files do not match the digest in the binding".into());
    }
    Ok(files)
}

// ---- thread steps -----------------------------------------------------------------------------

/// Keep the last `cap` bytes of a stream while draining all of it.
async fn tail<R: tokio::io::AsyncRead + Unpin>(reader: Option<R>, cap: usize) -> Vec<u8> {
    let Some(mut reader) = reader else {
        return Vec::new();
    };
    let mut kept = Vec::new();
    let mut chunk = [0u8; 8192];
    while let Ok(n) = reader.read(&mut chunk).await {
        if n == 0 {
            break;
        }
        kept.extend_from_slice(&chunk[..n]);
        if kept.len() > cap {
            kept.drain(..kept.len() - cap);
        }
    }
    kept
}

/// The last 200 characters of the redacted, control-free output, as `: <text>` (or nothing).
fn output_detail(agent: &agent::Handle, bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let text = agent.redactor.redact_str(&text);
    let text: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = text.chars().collect();
    let shown: String = chars[chars.len().saturating_sub(200)..].iter().collect();
    if shown.is_empty() {
        String::new()
    } else {
        format!(": {shown}")
    }
}

/// Run one argv in `dir` as the dev user with a timeout; `Ok(output detail)` or `Err(detail)`.
async fn run_argv(
    settings: &Settings,
    agent: &agent::Handle,
    argv: &[String],
    dir: &Path,
    limit: Duration,
) -> Result<String, String> {
    let program = argv.first().ok_or("nothing to run")?;
    let mut environment = crate::driver::public_environment(settings)
        .map_err(|_| "step environment unavailable".to_owned())?;
    let mut command =
        crate::driver::dev_command(program).map_err(|_| "step identity unavailable".to_owned())?;
    if let Some(credentials) = agent.credentials().environment().await {
        for (name, value) in credentials {
            environment.insert(name, value.expose_secret().to_owned());
        }
    }
    command
        .args(&argv[1..])
        .current_dir(dir)
        .env_clear()
        .envs(environment)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|_| "the step could not start".to_owned())?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let run = async { tokio::join!(tail(out, 64 * 1024), tail(err, 64 * 1024), child.wait()) };
    match Box::pin(tokio::time::timeout(limit, run)).await {
        Ok((mut out, err, status)) => {
            out.extend_from_slice(&err);
            let detail = output_detail(agent, &out);
            match status {
                Ok(status) if status.success() => Ok(detail),
                Ok(status) => Err(format!(
                    "exited with {}{detail}",
                    status
                        .code()
                        .map_or_else(|| "a signal".to_owned(), |c| c.to_string())
                )),
                Err(_) => Err("the step could not be awaited".into()),
            }
        }
        Err(_) => {
            let _ = child.start_kill();
            Err(format!("timed out after {}s", limit.as_secs()))
        }
    }
}

/// Run the harness steps of `phase` in binding order; `false` when a `fatal` step failed (the
/// caller stops the thread's start). Reports each as `<plugin>.<id>`: `done`, `failed` or
/// `skipped`. A repository gate (`when.repository_key`) runs the step once per repository whose
/// `harness.<plugin>.<key>` is true. Nothing is sent when no harness has a step in the phase.
pub(crate) async fn run_phase(
    settings: &Settings,
    agent: &agent::Handle,
    binding: &ThreadBinding,
    repos: &[(&Path, &ThreadYaml)],
    phase: &str,
) -> bool {
    for h in binding.harnesses.iter().filter(|h| valid_id(&h.plugin)) {
        for step in h
            .steps
            .iter()
            .filter(|s| s.phase == phase && valid_id(&s.id))
        {
            let key = format!("{}.{}", h.plugin, step.id);
            let report = Step::start(agent, binding.generation, key);
            let (state, detail) = Box::pin(run_step(settings, agent, &h.plugin, step, repos)).await;
            report.report(
                state,
                detail.as_deref().map(|d| shorten(d.to_owned())).as_deref(),
            );
            if state == "failed" && step.fatal {
                // The terminal startup failure the control plane already settles the thread
                // with (the same message a crashing agent sends): the thread fails with the
                // step's detail instead of staying in provisioning.
                let why = detail.as_deref().unwrap_or("no detail");
                let _ = agent.send_relay(json!({"t":"driver_failed","detail":shorten(
                    format!("plugin step {}.{} failed: {why}", h.plugin, step.id)
                )}));
                return false;
            }
        }
    }
    true
}

async fn run_step(
    settings: &Settings,
    agent: &agent::Handle,
    plugin: &str,
    step: &BindingStep,
    repos: &[(&Path, &ThreadYaml)],
) -> (&'static str, Option<String>) {
    if let Some(name) = &step.run.builtin {
        return if BUILTINS.contains(&name.as_str()) {
            ("skipped", Some("builtin not implemented".into()))
        } else {
            ("skipped", Some("unknown builtin".into()))
        };
    }
    let Some(argv) = step.run.argv.as_ref().filter(|a| !a.is_empty()) else {
        return ("skipped", Some("nothing to run".into()));
    };
    let workspace = settings.data_root.join("workspace");
    let dirs: Vec<PathBuf> = match step.when.as_ref().and_then(|w| w.repository_key.as_deref()) {
        Some(key) => repos
            .iter()
            .filter(|(_, config)| config.harness_flag(plugin, key))
            .map(|(dir, _)| dir.to_path_buf())
            .collect(),
        None => vec![
            repos
                .first()
                .map_or(workspace, |(dir, _)| dir.to_path_buf()),
        ],
    };
    if dirs.is_empty() {
        return ("skipped", Some("no repository opted in".into()));
    }
    let limit = Duration::from_secs(u64::from(step.timeout_secs.clamp(1, 600)));
    let mut last = String::new();
    for dir in &dirs {
        match Box::pin(run_argv(settings, agent, argv, dir, limit)).await {
            Ok(detail) => last = detail,
            Err(detail) => return ("failed", Some(detail)),
        }
    }
    (
        "done",
        (!last.is_empty()).then(|| last.trim_start_matches(": ").to_owned()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::os::unix::fs::PermissionsExt;

    #[allow(clippy::needless_pass_by_value)]
    fn harness(plugin: &str, extra: Value) -> BindingHarness {
        let mut v = json!({"plugin":plugin,"version":"1.0.0","digest":"d"});
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        serde_json::from_value(v).unwrap()
    }
    fn minimal_binding() -> Value {
        json!({"schema":1,"thread":"TH-1","sandbox":"sb","generation":1,"resume":false,
            "owner":{"display_name":"Ada Example","git_email":"ada@example.test"},
            "agent":"claude","model":"m","autonomy":"autonomous","driver":"chat",
            "repos":[],"context_md":"# Goal\n"})
    }
    fn mode(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o777
    }

    #[test]
    fn the_capability_is_named() {
        assert_eq!(CAPABILITY, "harness_v1");
    }

    #[test]
    fn the_binding_reads_every_harness_field_leniently() {
        let binding: crate::protocol::ThreadBinding = serde_json::from_value({
            let mut b = minimal_binding();
            b["harnesses"] = json!([
                {"plugin":"a","version":"1","digest":"d","future":1,
                 "skills":[{"name":"s","digest":"x","size":3,"extra":true}],
                 "agent_config":[{"name":"AGENTS.md","markdown":"hi"}],
                 "settings":{"env":{"K":"v"}},
                 "mcp_servers":[{"id":"m","command":"c","args":["1"],"env":{"A":{"credential":"c","field":"f"},"B":{"literal":"x"}}}],
                 "hooks":[{"event":"Stop","command":"true"}],
                 "steps":[{"id":"s1","phase":"before_agent","title":"T","when":{"repository_key":"k"},"run":{"argv":["true"]},"timeout_secs":5,"fatal":true},
                          {"id":"s2","phase":"before_agent","title":"T","run":{"builtin":"x"}}],
                 "repository":[{"key":"k","type":"bool","description":"d"}],
                 "egress":["h.example"]},
                {"not":"a harness"}
            ]);
            b
        })
        .unwrap();
        assert_eq!(binding.harnesses.len(), 1, "the malformed entry is dropped");
        let h = &binding.harnesses[0];
        assert_eq!(h.skills[0].name, "s");
        assert_eq!(h.agent_config[0].markdown, "hi");
        assert_eq!(h.mcp_servers[0].env["A"].field.as_deref(), Some("f"));
        assert_eq!(h.mcp_servers[0].env["B"].literal.as_deref(), Some("x"));
        assert_eq!(h.hooks[0].event, "Stop");
        assert_eq!(
            h.steps[0].when.as_ref().unwrap().repository_key.as_deref(),
            Some("k")
        );
        assert!(h.steps[0].fatal);
        assert_eq!(h.steps[1].timeout_secs, 120);
        assert_eq!(h.steps[1].run.builtin.as_deref(), Some("x"));
    }

    #[test]
    fn a_binding_without_harnesses_has_none() {
        let b = minimal_binding();
        let binding: crate::protocol::ThreadBinding = serde_json::from_value(b).unwrap();
        assert!(binding.harnesses.is_empty());
    }

    #[test]
    fn the_plugin_directory_is_read_only_and_replaced_on_restart() {
        let root = tempfile::tempdir().unwrap();
        let h = harness(
            "example-harness",
            json!({"agent_config":[{"name":"AGENTS.md","markdown":"one"}],
                   "settings":{"env":{"K":"v"}},
                   "mcp_servers":[{"id":"m","command":"c"}]}),
        );
        write_plugin_dir(root.path(), &h).unwrap();
        let dir = root.path().join("harness/example-harness");
        assert_eq!(
            std::fs::read_to_string(dir.join("agent-config/AGENTS.md")).unwrap(),
            "one"
        );
        let settings: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("settings.json")).unwrap())
                .unwrap();
        assert_eq!(settings["env"]["K"], "v");
        let mcp: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.join("mcp-servers.json")).unwrap())
                .unwrap();
        assert_eq!(mcp[0]["id"], "m");
        for f in [
            "agent-config/AGENTS.md",
            "settings.json",
            "mcp-servers.json",
        ] {
            assert_eq!(mode(&dir.join(f)) & 0o222, 0, "{f} is read-only");
        }
        assert_eq!(mode(&dir) & 0o222, 0, "the directory is read-only");
        let again = harness(
            "example-harness",
            json!({"agent_config":[{"name":"AGENTS.md","markdown":"two"}]}),
        );
        write_plugin_dir(root.path(), &again).unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.join("agent-config/AGENTS.md")).unwrap(),
            "two"
        );
        assert!(!dir.join("settings.json").exists(), "stale files are gone");
        let leftovers: Vec<_> = std::fs::read_dir(root.path().join("harness"))
            .unwrap()
            .collect();
        assert_eq!(leftovers.len(), 1, "no staging directory remains");
    }

    #[test]
    fn an_unsafe_plugin_id_or_file_name_is_refused() {
        let root = tempfile::tempdir().unwrap();
        assert!(write_plugin_dir(root.path(), &harness("../x", json!({}))).is_err());
        let h = harness(
            "ok",
            json!({"agent_config":[{"name":"../evil","markdown":"x"}]}),
        );
        write_plugin_dir(root.path(), &h).unwrap();
        make_writable(root.path());
        assert!(!root.path().join("harness/evil").exists());
        assert!(!root.path().join("evil").exists());
    }

    #[test]
    fn agent_config_is_appended_once_and_replaced_on_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("CONTEXT.md");
        std::fs::write(&path, "# Goal\n\nDo it.\n").unwrap();
        let a = harness(
            "alpha",
            json!({"agent_config":[{"name":"A.md","markdown":"Use alpha.\n\n## Own heading\nx"}]}),
        );
        let b = harness(
            "beta",
            json!({"agent_config":[{"name":"B.md","markdown":"Use beta."}]}),
        );
        apply_context(&path, &[a.clone(), b.clone()]).unwrap();
        let first = std::fs::read_to_string(&path).unwrap();
        assert!(first.starts_with("# Goal\n\nDo it.\n"));
        assert_eq!(first.matches("## Harness: alpha").count(), 1);
        assert!(
            first.contains("Use alpha.")
                && first.contains("Use beta.")
                && first.contains("## Own heading")
        );
        apply_context(&path, &[a.clone(), b.clone()]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            first,
            "a restart changes nothing"
        );
        let a2 = harness(
            "alpha",
            json!({"agent_config":[{"name":"A.md","markdown":"Use alpha v2."}]}),
        );
        apply_context(&path, &[a2, b]).unwrap();
        let third = std::fs::read_to_string(&path).unwrap();
        assert!(third.contains("Use alpha v2.") && !third.contains("Use alpha.\n"));
        assert_eq!(third.matches("## Harness: alpha").count(), 1);
        assert_eq!(third.matches("## Harness: beta").count(), 1);
        assert!(third.starts_with("# Goal\n\nDo it.\n"));
    }

    #[test]
    fn a_harness_without_agent_config_leaves_the_context_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("CONTEXT.md");
        std::fs::write(&path, "# Goal\n").unwrap();
        apply_context(&path, &[harness("alpha", json!({}))]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "# Goal\n");
    }

    fn read_json(p: &Path) -> Value {
        serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
    }

    #[test]
    fn the_settings_merge_keeps_only_hooks_and_env_and_never_overwrites() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude/settings.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            json!({"model":"mine","env":{"EXISTING":"mine"},
                   "hooks":{"Stop":[{"hooks":[{"type":"command","command":"mine"}]}]}})
            .to_string(),
        )
        .unwrap();
        let h = harness(
            "alpha",
            json!({"settings":{
                "model":"theirs","permissions":{"allow":["Bash"]},"apiKeyHelper":"x",
                "env":{"EXISTING":"theirs","NEW":"1"},
                "hooks":{
                  "Stop":[{"hooks":[{"type":"command","command":"alpha-stop"}]}],
                  "SessionStart":[{"hooks":[{"type":"command","command":"alpha-start"}]}],
                  "PreCompact":[{"hooks":[{"type":"command","command":"nope"}]}]}},
                "hooks":[{"event":"UserPromptSubmit","command":"alpha-prompt"},
                         {"event":"SessionEnd","command":"nope"}]}),
        );
        merge_settings(&path, std::slice::from_ref(&h)).unwrap();
        let v = read_json(&path);
        assert_eq!(v["model"], "mine", "an existing key is never overwritten");
        assert_eq!(v["env"]["EXISTING"], "mine");
        assert_eq!(v["env"]["NEW"], "1");
        assert!(v.get("permissions").is_none() && v.get("apiKeyHelper").is_none());
        let stop = v["hooks"]["Stop"].as_array().unwrap();
        assert_eq!(
            stop.len(),
            2,
            "the user's hook stays, the harness's is added"
        );
        assert_eq!(stop[0]["hooks"][0]["command"], "mine");
        assert_eq!(stop[1]["hooks"][0]["command"], "alpha-stop");
        assert_eq!(
            v["hooks"]["SessionStart"][0]["hooks"][0]["command"],
            "alpha-start"
        );
        assert_eq!(
            v["hooks"]["UserPromptSubmit"][0]["hooks"][0]["type"],
            "command"
        );
        assert_eq!(
            v["hooks"]["UserPromptSubmit"][0]["hooks"][0]["command"],
            "alpha-prompt"
        );
        assert!(v["hooks"].get("PreCompact").is_none() && v["hooks"].get("SessionEnd").is_none());
        let before = std::fs::read_to_string(&path).unwrap();
        merge_settings(&path, &[h]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            before,
            "idempotent"
        );
    }

    #[test]
    fn the_settings_merge_creates_the_file_and_leaves_an_unreadable_one_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("home/.claude/settings.json");
        let h = harness("alpha", json!({"settings":{"env":{"A":"1"}}}));
        merge_settings(&path, std::slice::from_ref(&h)).unwrap();
        assert_eq!(read_json(&path), json!({"env":{"A":"1"}}));
        std::fs::write(&path, "{ not json").unwrap();
        assert!(merge_settings(&path, &[h]).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{ not json");
        let none = dir.path().join("none/settings.json");
        merge_settings(&none, &[harness("b", json!({}))]).unwrap();
        assert!(!none.exists(), "nothing to merge writes nothing");
    }

    fn server(v: Value) -> BindingMcpServer {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn claude_mcp_servers_are_merged_and_a_duplicate_id_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".claude/.claude.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            json!({"hasCompletedOnboarding":true,"mcpServers":{"mine":{"command":"mine"}}})
                .to_string(),
        )
        .unwrap();
        let stdio = server(
            json!({"id":"tracker","command":"tracker-mcp","args":["--x"],
            "env":{"TRACKER_TOKEN":{"credential":"tracker","field":"token"},"MODE":{"literal":"fast"}}}),
        );
        let remote = server(json!({"id":"remote","url":"https://mcp.example/mcp"}));
        let dup = server(json!({"id":"mine","command":"theirs"}));
        merge_claude_mcp(&path, &[&stdio, &remote, &dup]).unwrap();
        let v = read_json(&path);
        assert_eq!(v["hasCompletedOnboarding"], true);
        assert_eq!(v["mcpServers"]["mine"]["command"], "mine");
        let t = &v["mcpServers"]["tracker"];
        assert_eq!(t["command"], "tracker-mcp");
        assert_eq!(t["args"], json!(["--x"]));
        assert_eq!(t["env"]["TRACKER_TOKEN"], "${TRACKER_TOKEN}");
        assert_eq!(t["env"]["MODE"], "fast");
        assert_eq!(v["mcpServers"]["remote"]["url"], "https://mcp.example/mcp");
        assert!(!std::fs::read_to_string(&path).unwrap().contains("secret"));
        let before = std::fs::read_to_string(&path).unwrap();
        merge_claude_mcp(&path, &[&stdio, &remote, &dup]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn codex_mcp_servers_are_appended_and_a_duplicate_id_is_skipped() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".codex/config.toml");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            "model = \"x\"\n\n[mcp_servers.mine]\ncommand = \"mine\"\n",
        )
        .unwrap();
        let stdio = server(
            json!({"id":"tracker","command":"tracker-mcp","args":["--x","a\"b"],
            "env":{"TRACKER_TOKEN":{"credential":"tracker","field":"token"},"MODE":{"literal":"fast"}}}),
        );
        let remote = server(json!({"id":"remote","url":"https://mcp.example/mcp"}));
        let dup = server(json!({"id":"mine","command":"theirs"}));
        merge_codex_mcp(&path, &[&stdio, &remote, &dup]).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("model = \"x\"\n\n[mcp_servers.mine]\ncommand = \"mine\"\n"));
        assert_eq!(text.matches("[mcp_servers.mine]").count(), 1);
        assert!(!text.contains("theirs"));
        assert!(text.contains("[mcp_servers.tracker]\ncommand = \"tracker-mcp\"\n"));
        assert!(text.contains("args = [\"--x\", \"a\\\"b\"]"));
        assert!(
            text.contains("env_vars = [\"TRACKER_TOKEN\"]"),
            "a credential is named, never written: {text}"
        );
        assert!(text.contains("env = { MODE = \"fast\" }"));
        assert!(text.contains("[mcp_servers.remote]\nurl = \"https://mcp.example/mcp\"\n"));
        merge_codex_mcp(&path, &[&stdio, &remote, &dup]).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text, "idempotent");
    }

    #[test]
    fn codex_enabled_tools_are_written_and_claude_is_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let toml = dir.path().join(".codex/config.toml");
        let claude = dir.path().join(".claude/.claude.json");
        std::fs::create_dir_all(toml.parent().unwrap()).unwrap();
        std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
        let with = server(
            json!({"id":"tracker","command":"tracker-mcp","enabled_tools":["whoami","a\"b"]}),
        );
        let remote =
            server(json!({"id":"remote","url":"https://mcp.example/mcp","enabled_tools":["one"]}));
        // An old binding has no field at all, and an empty list means every tool.
        let old = server(json!({"id":"old","command":"old-mcp"}));
        let empty = server(json!({"id":"empty","command":"e","enabled_tools":[]}));
        merge_codex_mcp(&toml, &[&with, &remote, &old, &empty]).unwrap();
        let text = std::fs::read_to_string(&toml).unwrap();
        assert!(text.contains(
            "[mcp_servers.tracker]\ncommand = \"tracker-mcp\"\nenabled_tools = [\"whoami\", \"a\\\"b\"]\n"
        ), "{text}");
        assert!(text.contains(
            "[mcp_servers.remote]\nurl = \"https://mcp.example/mcp\"\nenabled_tools = [\"one\"]\n"
        ), "{text}");
        assert!(text.contains("[mcp_servers.old]\ncommand = \"old-mcp\"\n"));
        assert!(text.contains("[mcp_servers.empty]\ncommand = \"e\"\n"));
        assert_eq!(text.matches("enabled_tools").count(), 2);
        merge_claude_mcp(&claude, &[&with, &remote, &old]).unwrap();
        let v = read_json(&claude);
        assert_eq!(
            v["mcpServers"]["tracker"],
            json!({"type":"stdio","command":"tracker-mcp"})
        );
        assert_eq!(
            v["mcpServers"]["remote"],
            json!({"type":"http","url":"https://mcp.example/mcp"})
        );
        assert!(
            !std::fs::read_to_string(&claude)
                .unwrap()
                .contains("enabled_tools")
        );
    }

    #[test]
    fn codex_dotted_and_quoted_forms_of_an_existing_id_count_as_existing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(
            &path,
            "[mcp_servers.\"a\".env]\nK = \"v\"\n\n[mcp_servers.b.env]\nK = \"v\"\n",
        )
        .unwrap();
        let a = server(json!({"id":"a","command":"x"}));
        let b = server(json!({"id":"b","command":"x"}));
        merge_codex_mcp(&path, &[&a, &b]).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path)
                .unwrap()
                .matches("command")
                .count(),
            0
        );
    }

    #[test]
    fn a_home_write_creates_the_file_and_its_directories_with_the_mode() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a/b/file.json");
        home_write(&path, b"one", 0o600).unwrap();
        home_write(&path, b"two", 0o600).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "two");
        assert_eq!(mode(&path), 0o600);
        assert_eq!(home_read(&path).unwrap().as_deref(), Some("two"));
        assert_eq!(home_read(&dir.path().join("none")).unwrap(), None);
    }

    #[test]
    fn a_home_write_never_follows_a_symlink_at_the_file_or_in_its_directory() {
        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside).unwrap();
        let secret = outside.join("target");
        std::fs::write(&secret, "untouched").unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir(&home).unwrap();
        // the file is a symlink to a file outside
        let file = home.join("settings.json");
        std::os::unix::fs::symlink(&secret, &file).unwrap();
        assert!(home_write(&file, b"x", 0o644).is_err());
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "untouched");
        // the directory is a symlink to a directory outside
        let linked = home.join(".claude");
        std::os::unix::fs::symlink(&outside, &linked).unwrap();
        assert!(home_write(&linked.join("target"), b"x", 0o644).is_err());
        assert!(home_write(&linked.join("new"), b"x", 0o644).is_err());
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "untouched");
        assert!(!outside.join("new").exists());
        // a symlinked file is not read either
        assert!(home_read(&file).is_err());
        assert!(home_read(&linked.join("target")).is_err());
    }
}
