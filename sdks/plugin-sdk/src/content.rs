//! Validation of the content of an extracted content-tier plugin (PL6 plan section 3).
//!
//! [`validate_tree`] resolves the `content.*` globs of a manifest inside a directory (no `..`,
//! no links, size and count limits), validates every file by kind and returns the parsed pieces
//! as a [`Validated`]. Every problem is a typed [`ContentRefusal`]. [`executable_commands`]
//! lists everything that would run code, for the permission review.
//!
//! Nothing here executes content; it only reads files.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::Path;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::manifest::{
    HOOK_EVENTS, Harness, HarnessHook, Manifest, ManifestError, McpServer, Tier, check_harness,
    check_hook, check_mcp_server, looks_like_secret,
};
use crate::skill_frontmatter::parse_frontmatter;

/// The skill format limits (ADR-0094). Copies of the constants in
/// `crates/modules/threads/impl/src/skills_format.rs` and
/// `crates/sandbox/threadd/src/skill_format.rs`; a test proves they are equal.
pub mod limits {
    /// Longest skill name.
    pub const MAX_NAME: usize = 64;
    /// Longest description.
    pub const MAX_DESCRIPTION: usize = 1024;
    /// Largest `SKILL.md`.
    pub const MAX_SKILL_MD: usize = 64 * 1024;
    /// Largest file of a skill.
    pub const MAX_FILE: usize = 128 * 1024;
    /// Most files in a skill.
    pub const MAX_FILES: usize = 30;
    /// Most bytes in a skill.
    pub const MAX_TOTAL: usize = 384 * 1024;
    /// Deepest path in a skill, in segments.
    pub const MAX_DEPTH: usize = 4;
    /// Longest path in a skill.
    pub const MAX_PATH: usize = 200;
    /// Longest path segment.
    pub const MAX_SEGMENT: usize = 100;
    /// Largest frontmatter.
    pub const MAX_FRONTMATTER: usize = 16 * 1024;
    /// The frontmatter keys a skill may use.
    pub const ALLOWED_KEYS: [&str; 5] = [
        "name",
        "description",
        "license",
        "compatibility",
        "metadata",
    ];
    /// Largest agent-config Markdown file, settings fragment or token file.
    pub const MAX_TEXT_FILE: usize = 64 * 1024;
    /// Largest hooks, MCP or template file.
    pub const MAX_DATA_FILE: usize = 128 * 1024;
    /// The agent-config Markdown, the settings fragment and the MCP definitions of one plugin,
    /// serialized, together: the thread binding carries them inline and the guest accepts one
    /// JSON line of at most 1 MiB, shared by every plugin of the thread.
    pub const MAX_BINDING_CONTENT: usize = 192 * 1024;
    /// Most files the globs of one plugin may match (skill files included).
    pub const MAX_CONTENT_FILES: usize = 500;
    /// Most bytes the matched files of one plugin may have.
    pub const MAX_CONTENT_TOTAL: usize = 4 * 1024 * 1024;
    /// Most entries the tree walk visits.
    pub const MAX_TREE_ENTRIES: usize = 20_000;
    /// Deepest folder the tree walk enters.
    pub const MAX_TREE_DEPTH: usize = 16;
}

const MANIFEST_FILE: &str = "wrapt-plugin.json";
const SETTINGS_FILE: &str = "managed-settings.json";

/// One problem in a plugin's content.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentRefusal {
    /// A stable code: `content_invalid`, `content_too_large`, `content_unsafe_path`,
    /// `harness_secret_literal`, `harness_duplicate_id` or `harness_command_not_allowed`.
    pub code: &'static str,
    /// The plugin-relative file (the manifest for a glob or a `harness` block problem).
    pub path: String,
    /// A JSON pointer into the file, `line:N` for a text file, or empty.
    pub pointer: String,
    /// What is wrong, without file content.
    pub reason: String,
}

impl fmt::Display for ContentRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} in {}", self.code, self.path)?;
        if !self.pointer.is_empty() {
            write!(f, " at {}", self.pointer)?;
        }
        write!(f, ": {}", self.reason)
    }
}

fn refuse(
    code: &'static str,
    path: &str,
    pointer: impl Into<String>,
    reason: impl Into<String>,
) -> ContentRefusal {
    ContentRefusal {
        code,
        path: path.to_owned(),
        pointer: pointer.into(),
        reason: reason.into(),
    }
}

fn invalid(path: &str, pointer: impl Into<String>, reason: impl Into<String>) -> ContentRefusal {
    refuse("content_invalid", path, pointer, reason)
}

/// One file of a skill.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SkillFile {
    /// Path inside the skill folder, `/`-separated.
    pub path: String,
    /// The file has an execute bit.
    pub executable: bool,
    /// UTF-8 text.
    pub content: String,
}

/// A validated skill folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skill {
    /// The folder name, equal to the frontmatter name.
    pub name: String,
    /// The folder, plugin-relative.
    pub dir: String,
    /// The frontmatter description.
    pub description: String,
    /// The files sorted by path.
    pub files: Vec<SkillFile>,
    /// The canonical digest (ADR-0094) as lower-case hex.
    pub digest: String,
    /// Total bytes of the files.
    pub size: usize,
}

/// A validated token file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenFile {
    /// Plugin-relative path.
    pub path: String,
    /// `(--name, value)` in file order.
    pub declarations: Vec<(String, String)>,
    /// The file text.
    pub source: String,
}

/// An agent-config Markdown file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    /// Plugin-relative path.
    pub path: String,
    /// The Markdown.
    pub markdown: String,
}

/// The `managed-settings.json` fragment: only `hooks` and `env`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SettingsFragment {
    /// Plugin-relative path.
    pub path: String,
    /// The parsed JSON object.
    pub value: serde_json::Value,
    /// The hook commands in it, `(event, command)`.
    pub hooks: Vec<HarnessHook>,
}

/// A hook and where it was declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEntry {
    /// `wrapt-plugin.json` or the file.
    pub origin: String,
    /// The hook.
    pub hook: HarnessHook,
}

/// An MCP server and where it was declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpEntry {
    /// `wrapt-plugin.json` or the file.
    pub origin: String,
    /// The server.
    pub server: McpServer,
}

/// A template file whose syntax was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateFile {
    /// Plugin-relative path.
    pub path: String,
    /// The text.
    pub source: String,
}

/// Everything a plugin's content holds, parsed and validated.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Validated {
    /// Skill folders.
    pub skills: Vec<Skill>,
    /// Token files.
    pub tokens: Vec<TokenFile>,
    /// Agent-config Markdown files.
    pub agent_config: Vec<AgentConfig>,
    /// The settings fragment.
    pub settings: Option<SettingsFragment>,
    /// Hooks from the block and from files.
    pub hooks: Vec<HookEntry>,
    /// MCP servers from the block and from files.
    pub mcp_servers: Vec<McpEntry>,
    /// Templates other than loop templates (syntax checked).
    pub templates: Vec<TemplateFile>,
    /// Loop templates (TOML under a `templates/loops/` folder), for the semantic validator.
    pub loop_templates: Vec<TemplateFile>,
    /// The manifest's `harness` block.
    pub harness: Option<Harness>,
}

/// What kind of code an [`ExecutableCommand`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum CommandKind {
    /// A hook command.
    Hook,
    /// A stdio MCP server.
    McpServer,
    /// A thread step's argv.
    Step,
}

/// One command that would run in a sandbox, for the permission review.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ExecutableCommand {
    /// What it is.
    pub kind: CommandKind,
    /// `wrapt-plugin.json` or the file that declares it.
    pub origin: String,
    /// The event, server id or step id.
    pub id: String,
    /// The command exactly as written: whitespace and newlines are meaningful to a shell, so they
    /// are never collapsed (argv commands single-quote arguments with spaces).
    pub command: String,
}

fn quote(arg: &str) -> String {
    if arg.is_empty() || arg.contains(char::is_whitespace) || arg.contains('\'') {
        format!("'{}'", arg.replace('\'', "'\\''"))
    } else {
        arg.to_owned()
    }
}

fn join_argv(argv: &[String]) -> String {
    argv.iter().map(|a| quote(a)).collect::<Vec<_>>().join(" ")
}

/// Every command in the content: hooks (block, files and the settings fragment), stdio MCP
/// servers and step argv, sorted and without repeats (amendment A7).
#[must_use]
pub fn executable_commands(v: &Validated) -> Vec<ExecutableCommand> {
    let mut out = BTreeSet::new();
    for h in &v.hooks {
        out.insert(ExecutableCommand {
            kind: CommandKind::Hook,
            origin: h.origin.clone(),
            id: h.hook.event.clone(),
            command: h.hook.command.clone(),
        });
    }
    if let Some(s) = &v.settings {
        for h in &s.hooks {
            out.insert(ExecutableCommand {
                kind: CommandKind::Hook,
                origin: s.path.clone(),
                id: h.event.clone(),
                command: h.command.clone(),
            });
        }
    }
    for m in &v.mcp_servers {
        if let Some(c) = &m.server.command {
            let mut argv = vec![c.clone()];
            argv.extend(m.server.args.iter().cloned());
            out.insert(ExecutableCommand {
                kind: CommandKind::McpServer,
                origin: m.origin.clone(),
                id: m.server.id.clone(),
                command: join_argv(&argv),
            });
        }
    }
    if let Some(h) = &v.harness {
        for s in &h.steps {
            if let crate::manifest::StepRun::Argv { argv } = &s.run {
                out.insert(ExecutableCommand {
                    kind: CommandKind::Step,
                    origin: MANIFEST_FILE.to_owned(),
                    id: s.id.clone(),
                    command: join_argv(argv),
                });
            }
        }
    }
    out.into_iter().collect()
}

// ---- the tree ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    File,
    Dir,
    Link,
}

#[derive(Debug, Clone)]
struct Entry {
    rel: String,
    kind: EntryKind,
    size: u64,
    executable: bool,
}

fn walk(root: &Path) -> Result<Vec<Entry>, Vec<ContentRefusal>> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new(), 0usize)];
    while let Some((dir, prefix, depth)) = stack.pop() {
        let read = fs::read_dir(&dir)
            .map_err(|e| vec![invalid("", "", format!("cannot read the plugin tree: {e}"))])?;
        for item in read {
            let item = item
                .map_err(|e| vec![invalid("", "", format!("cannot read the plugin tree: {e}"))])?;
            let name = item.file_name().to_string_lossy().into_owned();
            if depth == 0 && name == ".git" {
                continue;
            }
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            let meta = fs::symlink_metadata(item.path())
                .map_err(|e| vec![invalid(&rel, "", format!("cannot stat: {e}"))])?;
            if out.len() >= limits::MAX_TREE_ENTRIES {
                return Err(vec![refuse(
                    "content_too_large",
                    "",
                    "",
                    "the plugin has too many files",
                )]);
            }
            let ft = meta.file_type();
            let kind = if ft.is_symlink() {
                EntryKind::Link
            } else if ft.is_dir() {
                EntryKind::Dir
            } else if ft.is_file() {
                EntryKind::File
            } else {
                // Sockets, devices and the like are links in spirit.
                EntryKind::Link
            };
            #[cfg(unix)]
            let executable = {
                use std::os::unix::fs::PermissionsExt;
                meta.permissions().mode() & 0o111 != 0
            };
            #[cfg(not(unix))]
            let executable = false;
            if kind == EntryKind::Dir {
                if depth + 1 > limits::MAX_TREE_DEPTH {
                    return Err(vec![refuse(
                        "content_too_large",
                        &rel,
                        "",
                        "the folders are nested too deep",
                    )]);
                }
                stack.push((item.path(), rel.clone(), depth + 1));
            }
            out.push(Entry {
                rel,
                kind,
                size: meta.len(),
                executable,
            });
        }
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

// ---- globs ----

fn segment_match(pat: &[u8], text: &[u8]) -> bool {
    match pat.split_first() {
        None => text.is_empty(),
        Some((b'*', rest)) => (0..=text.len()).any(|i| segment_match(rest, &text[i..])),
        Some((b'?', rest)) => !text.is_empty() && segment_match(rest, &text[1..]),
        Some((c, rest)) => text.first() == Some(c) && segment_match(rest, &text[1..]),
    }
}

fn glob_match(pat: &[&str], path: &[&str]) -> bool {
    match pat.split_first() {
        None => path.is_empty(),
        Some((&"**", rest)) => (0..=path.len()).any(|i| glob_match(rest, &path[i..])),
        Some((p, rest)) => {
            path.first()
                .is_some_and(|s| segment_match(p.as_bytes(), s.as_bytes()))
                && glob_match(rest, &path[1..])
        }
    }
}

fn glob_is_safe(glob: &str) -> bool {
    let b = glob.as_bytes();
    !glob.is_empty()
        && !glob.starts_with(['/', '\\'])
        && !glob.contains(['\\', '\0'])
        && !(b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
        && !glob
            .split('/')
            .any(|s| s == ".." || s == "." || s.is_empty())
}

struct Ctx<'a> {
    root: &'a Path,
    entries: Vec<Entry>,
    errors: Vec<ContentRefusal>,
    files: usize,
    bytes: u64,
}

impl Ctx<'_> {
    fn err(&mut self, r: ContentRefusal) {
        self.errors.push(r);
    }

    /// The entries of the wanted kind that the globs of `field` match, in path order.
    fn matches(&mut self, field: &str, globs: &[String], want: EntryKind) -> Vec<Entry> {
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        for (i, glob) in globs.iter().enumerate() {
            let pointer = format!("/content/{field}/{i}");
            if !glob_is_safe(glob) {
                self.err(refuse(
                    "content_unsafe_path",
                    MANIFEST_FILE,
                    pointer,
                    "use a relative glob inside the plugin without `..`",
                ));
                continue;
            }
            let pat: Vec<&str> = glob.split('/').collect();
            let mut any = false;
            let found: Vec<Entry> = self
                .entries
                .iter()
                .filter(|e| {
                    let segs: Vec<&str> = e.rel.split('/').collect();
                    glob_match(&pat, &segs)
                })
                .cloned()
                .collect();
            for e in found {
                if e.kind == EntryKind::Link {
                    self.err(refuse(
                        "content_unsafe_path",
                        &e.rel,
                        "",
                        "links are not allowed in plugin content",
                    ));
                    any = true;
                } else if e.kind == want {
                    any = true;
                    if seen.insert(e.rel.clone()) {
                        out.push(e);
                    }
                }
            }
            if !any {
                self.err(invalid(MANIFEST_FILE, pointer, "the glob matches nothing"));
            }
        }
        out.sort_by(|a, b| a.rel.cmp(&b.rel));
        out
    }

    /// Count a file against the limits; false when it is over.
    fn count(&mut self, rel: &str, size: u64) -> bool {
        self.files += 1;
        self.bytes += size;
        if self.files > limits::MAX_CONTENT_FILES {
            if self.files == limits::MAX_CONTENT_FILES + 1 {
                self.err(refuse(
                    "content_too_large",
                    rel,
                    "",
                    format!(
                        "the globs match more than {} files",
                        limits::MAX_CONTENT_FILES
                    ),
                ));
            }
            return false;
        }
        if self.bytes > limits::MAX_CONTENT_TOTAL as u64 {
            if self.bytes - size <= limits::MAX_CONTENT_TOTAL as u64 {
                self.err(refuse(
                    "content_too_large",
                    rel,
                    "",
                    "the matched files are larger than 4 MiB in total",
                ));
            }
            return false;
        }
        true
    }

    /// Read a regular file of at most `limit` bytes as UTF-8 text without control characters.
    fn read_text(&mut self, e: &Entry, limit: usize) -> Option<String> {
        if !self.count(&e.rel, e.size) {
            return None;
        }
        if e.size > limit as u64 {
            self.err(refuse(
                "content_too_large",
                &e.rel,
                "",
                format!("a file of this kind has at most {} KiB", limit / 1024),
            ));
            return None;
        }
        let bytes = match fs::read(self.root.join(&e.rel)) {
            Ok(b) => b,
            Err(err) => {
                self.err(invalid(&e.rel, "", format!("cannot read: {err}")));
                return None;
            }
        };
        match String::from_utf8(bytes) {
            Ok(t) if valid_text(&t) => Some(t),
            _ => {
                self.err(invalid(
                    &e.rel,
                    "",
                    "use UTF-8 text without control characters",
                ));
                None
            }
        }
    }
}

fn valid_text(content: &str) -> bool {
    let mut chars = content.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' if chars.peek() != Some(&'\n') => return false,
            '\n' | '\r' | '\t' => {}
            c if c.is_control() => return false,
            _ => {}
        }
    }
    true
}

fn extension(rel: &str) -> &str {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.rsplit_once('.').map_or("", |(_, ext)| ext)
}

fn file_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

// ---- entry point ----

/// Validate the content of a content-tier plugin extracted at `dir`.
///
/// # Errors
/// Every [`ContentRefusal`] found; the list is never empty.
pub fn validate_tree(manifest: &Manifest, dir: &Path) -> Result<Validated, Vec<ContentRefusal>> {
    if manifest.plugin.tier != Tier::Content {
        return Err(vec![invalid(
            MANIFEST_FILE,
            "/plugin/tier",
            "only content-tier plugins have content to validate",
        )]);
    }
    let entries = walk(dir)?;
    let mut ctx = Ctx {
        root: dir,
        entries,
        errors: Vec::new(),
        files: 0,
        bytes: 0,
    };
    let mut v = Validated::default();

    if let Some(h) = &manifest.harness {
        if let Err(e) = check_harness(h) {
            ctx.err(from_manifest_error(&e, MANIFEST_FILE, None));
        }
        v.harness = Some(h.clone());
    }
    let empty = Vec::new();
    let content = manifest.content.clone().unwrap_or_default();
    let credentials = manifest.harness.as_ref().map_or(&empty, |h| &h.credentials);

    skills(&mut ctx, &content.skills, &mut v);
    agent_config(&mut ctx, &content.agent_config, &mut v);
    tokens(&mut ctx, &content.tokens, &mut v);
    hooks(&mut ctx, &content.hooks, manifest, &mut v);
    mcp_servers(
        &mut ctx,
        &content.mcp_servers,
        credentials,
        manifest,
        &mut v,
    );
    templates(&mut ctx, &content.templates, &mut v);
    binding_content_cap(&mut ctx, &v);

    if ctx.errors.is_empty() {
        Ok(v)
    } else {
        Err(ctx.errors)
    }
}

/// What the thread binding carries inline for this plugin must fit the budget.
fn binding_content_cap(ctx: &mut Ctx<'_>, v: &Validated) {
    let mut total: usize = v.agent_config.iter().map(|a| a.markdown.len()).sum();
    if let Some(s) = &v.settings {
        total += s.value.to_string().len();
    }
    total += v
        .mcp_servers
        .iter()
        .map(|m| serde_json::to_string(&m.server).map_or(0, |t| t.len()))
        .sum::<usize>();
    if total > limits::MAX_BINDING_CONTENT {
        ctx.err(refuse(
            "content_too_large",
            MANIFEST_FILE,
            "",
            format!(
                "agent config, settings and MCP servers together are larger than {} KiB",
                limits::MAX_BINDING_CONTENT / 1024
            ),
        ));
    }
}

fn from_manifest_error(e: &ManifestError, path: &str, pointer: Option<&str>) -> ContentRefusal {
    match e {
        ManifestError::HarnessInvalid { pointer, message } => {
            invalid(path, pointer.clone(), message.clone())
        }
        ManifestError::HarnessSecretLiteral { pointer } => refuse(
            "harness_secret_literal",
            path,
            pointer.clone(),
            "a literal that looks like a secret; use a credential reference",
        ),
        ManifestError::HarnessDuplicateId { collection, id } => refuse(
            "harness_duplicate_id",
            path,
            "",
            format!("{collection} lists {id:?} twice"),
        ),
        ManifestError::HarnessCommandNotAllowed { event } => refuse(
            "harness_command_not_allowed",
            path,
            pointer.unwrap_or("/harness/hooks"),
            format!(
                "hook event {event:?} is not allowed; use one of {}",
                HOOK_EVENTS.join(", ")
            ),
        ),
        other => invalid(path, pointer.unwrap_or(""), other.to_string()),
    }
}

// ---- skills ----

fn skill_names_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= limits::MAX_NAME
        && name.split('-').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        })
}

fn valid_skill_path(path: &str) -> Result<(), &'static str> {
    if path.is_empty() || path.len() > limits::MAX_PATH {
        return Err("use a path of 1 to 200 characters");
    }
    if path.starts_with('/') || path.contains('\\') || path.chars().any(char::is_control) {
        return Err("use a relative path with forward slashes and no control characters");
    }
    let segments: Vec<&str> = path.split('/').collect();
    if segments.len() > limits::MAX_DEPTH {
        return Err("use at most 4 folders deep");
    }
    for s in &segments {
        if s.is_empty() || *s == "." || *s == ".." {
            return Err("a path has no empty, `.` or `..` segments");
        }
        if s.len() > limits::MAX_SEGMENT {
            return Err("a path segment has at most 100 characters");
        }
    }
    Ok(())
}

/// The canonical digest (ADR-0094): SHA-256 over the files sorted by path, each as
/// `len(path) ‖ path ‖ executable ‖ len(content) ‖ content` with big-endian `u64` lengths.
#[must_use]
pub fn skill_digest(files: &[SkillFile]) -> String {
    let mut sorted: Vec<&SkillFile> = files.iter().collect();
    sorted.sort_by(|a, b| a.path.cmp(&b.path));
    let mut h = Sha256::new();
    for f in sorted {
        h.update((f.path.len() as u64).to_be_bytes());
        h.update(f.path.as_bytes());
        h.update([u8::from(f.executable)]);
        h.update((f.content.len() as u64).to_be_bytes());
        h.update(f.content.as_bytes());
    }
    format!("{:x}", h.finalize())
}

fn skills(ctx: &mut Ctx<'_>, globs: &[String], v: &mut Validated) {
    let dirs = ctx.matches("skills", globs, EntryKind::Dir);
    let mut names = BTreeSet::new();
    for d in dirs {
        let name = file_name(&d.rel).to_owned();
        if !skill_names_ok(&name) {
            ctx.err(invalid(
                &d.rel,
                "",
                "the folder name must be lowercase letters, digits and single hyphens, at most 64 characters",
            ));
            continue;
        }
        if !names.insert(name.clone()) {
            ctx.err(invalid(&d.rel, "", "two skill folders have the same name"));
            continue;
        }
        let prefix = format!("{}/", d.rel);
        let under: Vec<Entry> = ctx
            .entries
            .iter()
            .filter(|e| e.rel.starts_with(&prefix))
            .cloned()
            .collect();
        if let Some(link) = under.iter().find(|e| e.kind == EntryKind::Link) {
            ctx.err(refuse(
                "content_unsafe_path",
                &link.rel,
                "",
                "links are not allowed in plugin content",
            ));
            continue;
        }
        let files: Vec<Entry> = under
            .into_iter()
            .filter(|e| e.kind == EntryKind::File)
            .collect();
        if let Some(skill) = skill(ctx, &d.rel, &name, &files) {
            v.skills.push(skill);
        }
    }
}

fn skill(ctx: &mut Ctx<'_>, dir: &str, name: &str, files: &[Entry]) -> Option<Skill> {
    let skill_md_path = format!("{dir}/SKILL.md");
    if files.len() > limits::MAX_FILES {
        ctx.err(refuse(
            "content_too_large",
            dir,
            "",
            "a skill has at most 30 files",
        ));
        return None;
    }
    let total: u64 = files.iter().map(|f| f.size).sum();
    if total > limits::MAX_TOTAL as u64 {
        ctx.err(refuse(
            "content_too_large",
            dir,
            "",
            "a skill has at most 384 KiB in total",
        ));
        return None;
    }
    let mut ok = true;
    let mut out_files = Vec::new();
    let mut seen = BTreeSet::new();
    for f in files {
        let inner = &f.rel[dir.len() + 1..];
        if let Err(m) = valid_skill_path(inner) {
            ctx.err(invalid(&f.rel, "", m));
            ok = false;
            continue;
        }
        if !seen.insert(inner.to_lowercase()) {
            ctx.err(invalid(&f.rel, "", "each path appears once, ignoring case"));
            ok = false;
            continue;
        }
        let limit = if inner == "SKILL.md" {
            limits::MAX_SKILL_MD
        } else {
            limits::MAX_FILE
        };
        let before = ctx.errors.len();
        let Some(content) = ctx.read_text(f, limit) else {
            // The file's own refusal is recorded; skill-level failure follows.
            let _ = before;
            ok = false;
            continue;
        };
        out_files.push(SkillFile {
            path: inner.to_owned(),
            executable: f.executable,
            content,
        });
    }
    if !ok {
        return None;
    }
    let Some(md) = out_files.iter().find(|f| f.path == "SKILL.md") else {
        ctx.err(invalid(dir, "", "a skill needs a SKILL.md at its top"));
        return None;
    };
    let front = match parse_frontmatter(&md.content) {
        Ok(f) => f,
        Err(m) => {
            ctx.err(invalid(&skill_md_path, "", m));
            return None;
        }
    };
    if front.name != name {
        ctx.err(invalid(
            &skill_md_path,
            "",
            "the frontmatter name must equal the folder name",
        ));
        return None;
    }
    out_files.sort_by(|a, b| a.path.cmp(&b.path));
    let digest = skill_digest(&out_files);
    let size = out_files.iter().map(|f| f.content.len()).sum();
    Some(Skill {
        name: name.to_owned(),
        dir: dir.to_owned(),
        description: front.description,
        files: out_files,
        digest,
        size,
    })
}

// ---- agent config ----

const SETTINGS_KEYS: [&str; 2] = ["hooks", "env"];

fn agent_config(ctx: &mut Ctx<'_>, globs: &[String], v: &mut Validated) {
    for e in ctx.matches("agent_config", globs, EntryKind::File) {
        let is_settings = file_name(&e.rel) == SETTINGS_FILE;
        match (is_settings, extension(&e.rel)) {
            (true, _) => {
                if v.settings.is_some() {
                    ctx.err(invalid(
                        &e.rel,
                        "",
                        "only one managed-settings.json is allowed",
                    ));
                    continue;
                }
                let Some(text) = ctx.read_text(&e, limits::MAX_TEXT_FILE) else {
                    continue;
                };
                match settings_fragment(&e.rel, &text) {
                    Ok(s) => v.settings = Some(s),
                    Err(r) => ctx.err(r),
                }
            }
            (false, "md") => {
                if let Some(markdown) = ctx.read_text(&e, limits::MAX_TEXT_FILE) {
                    v.agent_config.push(AgentConfig {
                        path: e.rel.clone(),
                        markdown,
                    });
                }
            }
            _ => ctx.err(invalid(
                &e.rel,
                "",
                "agent config is Markdown (.md) or managed-settings.json",
            )),
        }
    }
}

fn settings_fragment(path: &str, text: &str) -> Result<SettingsFragment, ContentRefusal> {
    let value: serde_json::Value = serde_json::from_str(text)
        .map_err(|e| invalid(path, format!("line:{}", e.line()), format!("not JSON: {e}")))?;
    let Some(obj) = value.as_object() else {
        return Err(invalid(path, "", "the fragment is a JSON object"));
    };
    for key in obj.keys() {
        if !SETTINGS_KEYS.contains(&key.as_str()) {
            return Err(invalid(
                path,
                format!("/{key}"),
                "the settings fragment may only have `hooks` and `env`",
            ));
        }
    }
    if let Some(env) = obj.get("env") {
        let Some(env) = env.as_object() else {
            return Err(invalid(path, "/env", "`env` is an object of strings"));
        };
        for (name, val) in env {
            let Some(s) = val.as_str() else {
                return Err(invalid(
                    path,
                    format!("/env/{name}"),
                    "env values are strings",
                ));
            };
            if looks_like_secret(name, s) {
                return Err(refuse(
                    "harness_secret_literal",
                    path,
                    format!("/env/{name}"),
                    "an env value that looks like a secret",
                ));
            }
        }
    }
    let mut hooks = Vec::new();
    if let Some(h) = obj.get("hooks") {
        let Some(events) = h.as_object() else {
            return Err(invalid(path, "/hooks", "`hooks` is an object of events"));
        };
        for (event, groups) in events {
            let ptr = format!("/hooks/{event}");
            if !HOOK_EVENTS.contains(&event.as_str()) {
                return Err(refuse(
                    "harness_command_not_allowed",
                    path,
                    ptr,
                    format!(
                        "hook event {event:?} is not allowed; use one of {}",
                        HOOK_EVENTS.join(", ")
                    ),
                ));
            }
            let Some(groups) = groups.as_array() else {
                return Err(invalid(path, ptr, "an event holds a list of groups"));
            };
            for (gi, g) in groups.iter().enumerate() {
                let gp = format!("{ptr}/{gi}");
                let Some(g) = g.as_object() else {
                    return Err(invalid(path, gp, "a group is an object"));
                };
                if let Some(k) = g
                    .keys()
                    .find(|k| !["matcher", "hooks"].contains(&k.as_str()))
                {
                    return Err(invalid(
                        path,
                        format!("{gp}/{k}"),
                        "unknown key in a hook group",
                    ));
                }
                let Some(list) = g.get("hooks").and_then(|l| l.as_array()) else {
                    return Err(invalid(
                        path,
                        format!("{gp}/hooks"),
                        "a group has a `hooks` list",
                    ));
                };
                for (hi, item) in list.iter().enumerate() {
                    let hp = format!("{gp}/hooks/{hi}");
                    let Some(item) = item.as_object() else {
                        return Err(invalid(path, hp, "a hook is an object"));
                    };
                    if let Some(k) = item
                        .keys()
                        .find(|k| !["type", "command", "timeout"].contains(&k.as_str()))
                    {
                        return Err(invalid(path, format!("{hp}/{k}"), "unknown key in a hook"));
                    }
                    let command = item.get("command").and_then(|c| c.as_str());
                    if item.get("type").and_then(|t| t.as_str()) != Some("command")
                        || command.is_none_or(|c| c.trim().is_empty())
                    {
                        return Err(invalid(path, hp, "a hook is `{type: command, command}`"));
                    }
                    hooks.push(HarnessHook {
                        event: event.clone(),
                        command: command.unwrap_or_default().to_owned(),
                    });
                }
            }
        }
    }
    Ok(SettingsFragment {
        path: path.to_owned(),
        value,
        hooks,
    })
}

// ---- tokens ----

fn tokens(ctx: &mut Ctx<'_>, globs: &[String], v: &mut Validated) {
    for e in ctx.matches("tokens", globs, EntryKind::File) {
        if extension(&e.rel) != "css" {
            ctx.err(invalid(&e.rel, "", "a token file is CSS (.css)"));
            continue;
        }
        let Some(text) = ctx.read_text(&e, limits::MAX_TEXT_FILE) else {
            continue;
        };
        match parse_tokens(&text) {
            Ok(declarations) => v.tokens.push(TokenFile {
                path: e.rel.clone(),
                declarations,
                source: text,
            }),
            Err((line, reason)) => ctx.err(invalid(&e.rel, format!("line:{line}"), reason)),
        }
    }
}

/// Only `--name: value;` declarations (and comments) are allowed.
fn parse_tokens(text: &str) -> Result<Vec<(String, String)>, (usize, String)> {
    // Blank out comments, keeping line breaks.
    let mut clean = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(i) = rest.find("/*") {
        clean.push_str(&rest[..i]);
        let after = &rest[i + 2..];
        let Some(j) = after.find("*/") else {
            let line = clean.matches('\n').count() + 1;
            return Err((line, "an unterminated comment".to_owned()));
        };
        clean.extend(
            after[..j]
                .chars()
                .map(|c| if c == '\n' { '\n' } else { ' ' }),
        );
        rest = &after[j + 2..];
    }
    clean.push_str(rest);

    let mut out = Vec::new();
    let mut line = 1usize;
    for stmt in clean.split(';') {
        let lead = stmt.len() - stmt.trim_start().len();
        let start_line = line + stmt[..lead].matches('\n').count();
        line += stmt.matches('\n').count();
        let s = stmt.trim();
        if s.is_empty() {
            continue;
        }
        let lower = s.to_ascii_lowercase();
        for bad in [
            "url(",
            "@",
            "expression(",
            "{",
            "}",
            "\\",
            "<",
            "javascript:",
        ] {
            if lower.contains(bad) {
                return Err((
                    start_line,
                    format!(
                        "`{bad}` is not allowed in a token file; only `--name: value;` declarations"
                    ),
                ));
            }
        }
        let Some((name, value)) = s.split_once(':') else {
            return Err((
                start_line,
                "write each token as `--name: value;`".to_owned(),
            ));
        };
        let name = name.trim();
        let value = value.trim();
        if !name.starts_with("--")
            || name.len() <= 2
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err((
                start_line,
                "a token name is `--` and letters, digits, `-` or `_`".to_owned(),
            ));
        }
        if value.is_empty() {
            return Err((start_line, "a token has a value".to_owned()));
        }
        out.push((name.to_owned(), value.to_owned()));
    }
    Ok(out)
}

// ---- hooks, MCP servers, templates ----

fn parse_data_file(
    ctx: &mut Ctx<'_>,
    e: &Entry,
    what: &str,
) -> Option<(String, serde_json::Value)> {
    let ext = extension(&e.rel);
    if ext != "toml" && ext != "json" {
        ctx.err(invalid(
            &e.rel,
            "",
            format!("{what} files are .toml or .json"),
        ));
        return None;
    }
    let text = ctx.read_text(e, limits::MAX_DATA_FILE)?;
    let value: Result<serde_json::Value, ContentRefusal> = if ext == "json" {
        serde_json::from_str(&text).map_err(|er| {
            invalid(
                &e.rel,
                format!("line:{}", er.line()),
                format!("not JSON: {er}"),
            )
        })
    } else {
        toml::from_str::<serde_json::Value>(&text).map_err(|er| {
            let line = er.span().map_or(0, |s| {
                text[..s.start.min(text.len())].matches('\n').count() + 1
            });
            invalid(
                &e.rel,
                format!("line:{line}"),
                format!("not TOML: {}", er.message()),
            )
        })
    };
    match value {
        Ok(v) => Some((text, v)),
        Err(r) => {
            ctx.err(r);
            None
        }
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HooksFile {
    hooks: Vec<HarnessHook>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ServersFile {
    servers: Vec<McpServer>,
}

fn hooks(ctx: &mut Ctx<'_>, globs: &[String], manifest: &Manifest, v: &mut Validated) {
    if let Some(h) = &manifest.harness {
        for hook in &h.hooks {
            v.hooks.push(HookEntry {
                origin: MANIFEST_FILE.to_owned(),
                hook: hook.clone(),
            });
        }
    }
    let mut seen: BTreeSet<(String, String)> = v
        .hooks
        .iter()
        .map(|h| (h.hook.event.clone(), h.hook.command.clone()))
        .collect();
    for e in ctx.matches("hooks", globs, EntryKind::File) {
        let Some((_, value)) = parse_data_file(ctx, &e, "hooks") else {
            continue;
        };
        let file: HooksFile = match serde_json::from_value(value) {
            Ok(f) => f,
            Err(err) => {
                ctx.err(invalid(
                    &e.rel,
                    "",
                    format!("expected `hooks = [{{event, command}}]`: {err}"),
                ));
                continue;
            }
        };
        for (i, hook) in file.hooks.into_iter().enumerate() {
            if let Err(err) = check_hook(&format!("/hooks/{i}"), &hook) {
                ctx.err(from_manifest_error(
                    &err,
                    &e.rel,
                    Some(&format!("/hooks/{i}/event")),
                ));
                continue;
            }
            if !seen.insert((hook.event.clone(), hook.command.clone())) {
                ctx.err(refuse(
                    "harness_duplicate_id",
                    &e.rel,
                    format!("/hooks/{i}"),
                    "this hook is declared twice",
                ));
                continue;
            }
            v.hooks.push(HookEntry {
                origin: e.rel.clone(),
                hook,
            });
        }
    }
}

fn mcp_servers(
    ctx: &mut Ctx<'_>,
    globs: &[String],
    credentials: &[crate::manifest::HarnessCredential],
    manifest: &Manifest,
    v: &mut Validated,
) {
    if let Some(h) = &manifest.harness {
        for s in &h.mcp_servers {
            v.mcp_servers.push(McpEntry {
                origin: MANIFEST_FILE.to_owned(),
                server: s.clone(),
            });
        }
    }
    let mut seen: BTreeSet<String> = v.mcp_servers.iter().map(|m| m.server.id.clone()).collect();
    for e in ctx.matches("mcp_servers", globs, EntryKind::File) {
        let Some((_, value)) = parse_data_file(ctx, &e, "MCP server") else {
            continue;
        };
        let file: ServersFile = match serde_json::from_value(value) {
            Ok(f) => f,
            Err(err) => {
                ctx.err(invalid(
                    &e.rel,
                    "",
                    format!("expected `servers = [{{id, command | url}}]`: {err}"),
                ));
                continue;
            }
        };
        for (i, server) in file.servers.into_iter().enumerate() {
            let base = format!("/servers/{i}");
            if let Err(err) = check_mcp_server(&base, &server, Some(credentials)) {
                ctx.err(from_manifest_error(&err, &e.rel, None));
                continue;
            }
            if !seen.insert(server.id.clone()) {
                ctx.err(refuse(
                    "harness_duplicate_id",
                    &e.rel,
                    format!("{base}/id"),
                    format!("MCP server {:?} is declared twice", server.id),
                ));
                continue;
            }
            v.mcp_servers.push(McpEntry {
                origin: e.rel.clone(),
                server,
            });
        }
    }
}

fn is_loop_template(rel: &str) -> bool {
    let segs: Vec<&str> = rel.split('/').collect();
    segs.len() >= 3
        && segs[..segs.len() - 1]
            .windows(2)
            .any(|w| w[0] == "templates" && w[1] == "loops")
}

fn templates(ctx: &mut Ctx<'_>, globs: &[String], v: &mut Validated) {
    for e in ctx.matches("templates", globs, EntryKind::File) {
        let loops = is_loop_template(&e.rel);
        if loops && extension(&e.rel) != "toml" {
            ctx.err(invalid(&e.rel, "", "a loop template is TOML (.toml)"));
            continue;
        }
        let Some((text, _)) = parse_data_file(ctx, &e, "template") else {
            continue;
        };
        let file = TemplateFile {
            path: e.rel.clone(),
            source: text,
        };
        if loops {
            v.loop_templates.push(file);
        } else {
            v.templates.push(file);
        }
    }
}
