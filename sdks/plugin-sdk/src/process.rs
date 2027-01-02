//! The tier `process`: a plugin that is a program of its own, which Wrapt installs, starts,
//! watches, updates and removes on the server itself.
//!
//! * [`Process`] and [`Database`] are the manifest blocks of the tier.
//! * [`PROTOCOL`] is the major version of the contract between Wrapt and the program.
//! * [`platform`] names the platform an archive is built for, as Rust target triples.

use std::collections::BTreeSet;

use semver::Version;
use serde::{Deserialize, Serialize};

use crate::manifest::{
    Kind, Manifest, ManifestError, RESERVED_IDS, Tier, ToolAccess, valid_key_prefix,
};

/// The major version of the contract this SDK describes.
pub const PROTOCOL: u32 = 0;

/// The longest id of a process plugin: its database login is `workplace_plugin_<id>`, and
/// Postgres cuts names at 63 bytes.
pub const MAX_ID_LEN: usize = 46;

/// The platforms an archive can be built for: the ones a Wrapt server runs on.
pub const PLATFORMS: [&str; 4] = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "aarch64-unknown-linux-gnu",
    "x86_64-unknown-linux-gnu",
];

/// The platform this program was built for; `None` where no Wrapt server runs.
#[must_use]
pub const fn platform() -> Option<&'static str> {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        Some(PLATFORMS[0])
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        Some(PLATFORMS[1])
    } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
        Some(PLATFORMS[2])
    } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
        Some(PLATFORMS[3])
    } else {
        None
    }
}

/// How people call a platform: "Linux on an ARM processor".
#[must_use]
pub fn platform_name(platform: &str) -> &str {
    match platform {
        "aarch64-apple-darwin" => "a Mac with Apple silicon",
        "x86_64-apple-darwin" => "a Mac with an Intel processor",
        "aarch64-unknown-linux-gnu" => "Linux on an ARM processor",
        "x86_64-unknown-linux-gnu" => "Linux on an Intel or AMD processor",
        other => other,
    }
}

/// The `process` table (tier process only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Process {
    /// The program: a file name in the package's `bin/`.
    pub program: String,
    /// The major version of the contract the program speaks ([`PROTOCOL`]).
    pub protocol: u32,
    /// The public paths the plugin owns, each with everything under it: `/api/v1/counters`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// The paths at which the plugin speaks WebSocket with the browsers of people, each below one
    /// of `paths`: `/api/v1/counters/live`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub websockets: Vec<String>,
}

/// The `database` table (tier process only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Database {
    /// The oldest version of the plugin that can run on the schema of this version. It decides
    /// whether Wrapt may go back without restoring the data.
    pub oldest_program: Version,
    /// The prefixes of the plugin's record keys, `[A-Z]{1,4}`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub key_prefixes: Vec<String>,
    /// The kinds of link between records that the plugin brings, such as `counters_next`. A kind
    /// is one name for the whole of Wrapt, so it starts with the plugin's namespace; only our own
    /// plugins have short ones, such as `blocks`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_kinds: Vec<String>,
    /// The Postgres extensions the schema needs, from [`EXTENSIONS`]. Wrapt creates them; the
    /// plugin's own role cannot.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<String>,
}

/// The Postgres extensions a plugin may ask for. They come with Postgres and need no superuser.
pub const EXTENSIONS: &[&str] = &["pg_trgm", "unaccent"];

/// A rule of the process tier.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ProcessRule {
    /// A `process`, `database`, `uses` or `provides.contracts` block, or the scopes of a tool, on
    /// another tier.
    #[error("only for tier process")]
    OtherTier,
    /// A process plugin without one of the two blocks.
    #[error("a plugin of tier process needs this block")]
    Missing,
    /// The kind has its own way of running.
    #[error("a plugin of kind runner, harness, skin or a pack cannot have tier process")]
    Kind,
    /// The id cannot name a database login and a schema.
    #[error("use at most {MAX_ID_LEN} characters and start with a letter")]
    Id,
    /// `process.program` is not a plain file name.
    #[error("use a file name in bin/: letters, digits, '.', '_' and '-'")]
    Program,
    /// A path that is not `/api/v1/<name>`, or is listed twice.
    #[error("use /api/v1/<name>, each once")]
    Path,
    /// A path of a WebSocket that is not one below a path of the plugin, or is listed twice.
    #[error("use a path below one of process.paths, each once")]
    WebSocket,
    /// `database.oldest_program` is newer than the plugin itself.
    #[error("cannot be newer than the plugin's own version")]
    OldestProgram,
    /// A key prefix that is not `[A-Z]{1,4}` or is listed twice.
    #[error("use one to four capital letters, each prefix once")]
    KeyPrefix,
    /// A kind of link that is not a name of the plugin, or is listed twice.
    #[error("use the plugin's namespace, `_` and a lower-case name, each once")]
    LinkKind,
    /// A Postgres extension that Wrapt does not offer, or one that is listed twice.
    #[error("use pg_trgm or unaccent, each once")]
    Extension,
    /// A setting of others that is not usable: it is the plugin's own or listed twice.
    #[error("use the key of a setting of Wrapt or of another plugin, each once")]
    UsedSetting,
    /// A name outside the plugin's namespace.
    #[error("must start with {0:?}, the plugin's own namespace")]
    Namespace(String),
    /// A scope a plugin may never hold.
    #[error("a plugin may not hold this scope")]
    Scope,
    /// The scopes of a tool leave out the plugin's own, or name one the plugin does not have.
    #[error("name {0}, and only scopes and data classes of the plugin")]
    ToolScopes(String),
    /// What a tool needs is a permission that only plugins have, so no agent could ever use it.
    #[error(
        "no agent can have {0}, and without `scopes` a tool needs all those of the plugin: name \
         the scopes that are enough for an agent"
    )]
    NoAgentHas(String),
    /// A tool that writes, of a plugin that has no right to write its own records.
    #[error("a tool that writes needs {0} among the scopes of the plugin")]
    ToolWrites(String),
    /// A contract name or version that is not usable.
    #[error(
        "use a lower-case name and a major version from 1; a contract the plugin provides begins \
         with the plugin's own name"
    )]
    Contract,
}

impl Manifest {
    /// The plugin's namespace: its id with `-` as `_`. It is the name of its database schema and
    /// the first part of its events, jobs and settings.
    #[must_use]
    pub fn namespace(&self) -> String {
        self.plugin.id.replace('-', "_")
    }

    /// The prefixes of the plugin's record keys, whatever its tier.
    #[must_use]
    pub fn key_prefixes(&self) -> &[String] {
        match (&self.native, &self.database) {
            (Some(native), _) => &native.key_prefixes,
            (None, Some(database)) => &database.key_prefixes,
            (None, None) => &[],
        }
    }

    /// The `process` and `database` blocks of a process plugin; `None` for every other tier.
    #[must_use]
    pub fn process_blocks(&self) -> Option<(&Process, &Database)> {
        match (self.plugin.tier, &self.process, &self.database) {
            (Tier::Process, Some(process), Some(database)) => Some((process, database)),
            _ => None,
        }
    }
}

fn bad(pointer: impl Into<String>, rule: ProcessRule) -> ManifestError {
    ManifestError::Process {
        pointer: pointer.into(),
        rule,
    }
}

pub(crate) fn plain_file_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && !name.starts_with(['.', '-'])
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// `[a-z][a-z0-9_]*`, the form of a kind of link.
fn link_kind(name: &str) -> bool {
    name.len() <= 64
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// One part of a public path: `[a-z0-9][a-z0-9-]*`.
fn path_part(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn public_path(path: &str) -> bool {
    path.strip_prefix("/api/v1/").is_some_and(path_part)
}

/// The rules of the tier that serde cannot express.
pub(crate) fn validate(m: &Manifest) -> Result<(), ManifestError> {
    if m.plugin.tier != Tier::Process {
        for (pointer, present) in [
            ("/process", m.process.is_some()),
            ("/database", m.database.is_some()),
            ("/uses", !m.uses.is_empty()),
            ("/provides/contracts", !m.provides.contracts.is_empty()),
            (
                "/permissions/mcp_tools",
                m.permissions.mcp_tools.iter().any(|t| t.scopes.is_some()),
            ),
        ] {
            if present {
                return Err(bad(pointer, ProcessRule::OtherTier));
            }
        }
        return Ok(());
    }
    if !matches!(
        m.plugin.kind,
        Kind::Module | Kind::Connector | Kind::Provider
    ) {
        return Err(bad("/plugin/kind", ProcessRule::Kind));
    }
    let id = &m.plugin.id;
    if id.len() > MAX_ID_LEN || !id.starts_with(|c: char| c.is_ascii_lowercase()) {
        return Err(bad("/plugin/id", ProcessRule::Id));
    }
    let process = m
        .process
        .as_ref()
        .ok_or_else(|| bad("/process", ProcessRule::Missing))?;
    if !plain_file_name(&process.program) {
        return Err(bad("/process/program", ProcessRule::Program));
    }
    let mut seen = BTreeSet::new();
    for (i, path) in process.paths.iter().enumerate() {
        if !public_path(path) || !seen.insert(path) {
            return Err(bad(format!("/process/paths/{i}"), ProcessRule::Path));
        }
    }
    let mut seen = BTreeSet::new();
    for (i, path) in process.websockets.iter().enumerate() {
        let below = |owned: &String| {
            path.strip_prefix(owned)
                .and_then(|rest| rest.strip_prefix('/'))
                .is_some_and(|rest| rest.split('/').all(path_part))
        };
        if !process.paths.iter().any(below) || !seen.insert(path) {
            return Err(bad(
                format!("/process/websockets/{i}"),
                ProcessRule::WebSocket,
            ));
        }
    }
    let database = m
        .database
        .as_ref()
        .ok_or_else(|| bad("/database", ProcessRule::Missing))?;
    if database.oldest_program > m.plugin.version {
        return Err(bad("/database/oldest_program", ProcessRule::OldestProgram));
    }
    let mut seen = BTreeSet::new();
    for (i, prefix) in database.key_prefixes.iter().enumerate() {
        if !valid_key_prefix(prefix) || !seen.insert(prefix) {
            return Err(bad(
                format!("/database/key_prefixes/{i}"),
                ProcessRule::KeyPrefix,
            ));
        }
    }
    let mut seen = BTreeSet::new();
    for (i, kind) in database.link_kinds.iter().enumerate() {
        // The reserved ids are ours: only a marketplace of ours has packages with them.
        let ours = RESERVED_IDS.contains(&id.as_str()) && link_kind(kind);
        let own = kind
            .strip_prefix(&m.namespace())
            .and_then(|rest| rest.strip_prefix('_'))
            .is_some_and(link_kind);
        if !(own || ours) || !seen.insert(kind) {
            return Err(bad(
                format!("/database/link_kinds/{i}"),
                ProcessRule::LinkKind,
            ));
        }
    }
    let mut seen = BTreeSet::new();
    for (i, extension) in database.extensions.iter().enumerate() {
        if !EXTENSIONS.contains(&extension.as_str()) || !seen.insert(extension) {
            return Err(bad(
                format!("/database/extensions/{i}"),
                ProcessRule::Extension,
            ));
        }
    }
    let own = format!("{}.", m.namespace());
    let mut seen = BTreeSet::new();
    for (i, key) in m.uses.settings.iter().enumerate() {
        let part = |p: &str| {
            p.starts_with(|c: char| c.is_ascii_lowercase())
                && p.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        };
        let ok = key.contains('.') && key.split('.').all(part) && !key.starts_with(&own);
        if !ok || !seen.insert(key) {
            return Err(bad(format!("/uses/settings/{i}"), ProcessRule::UsedSetting));
        }
    }
    for (table, contracts) in [
        ("provides", &m.provides.contracts),
        ("uses", &m.uses.contracts),
    ] {
        for (name, major) in contracts {
            // Whoever answers a contract hears what others say in it, so its name is the owner's.
            let own = name
                .strip_prefix(&m.namespace())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('_'));
            let ok = *major > 0
                && (own || table == "uses")
                && name.starts_with(|c: char| c.is_ascii_lowercase())
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
            if !ok {
                return Err(bad(
                    format!("/{table}/contracts/{name}"),
                    ProcessRule::Contract,
                ));
            }
        }
    }
    permissions(m)
}

/// The modules of permissions that a plugin can have and an agent cannot: `files:read` lets the
/// program ask Wrapt for files, and is nothing that a person gives an agent.
pub const ONLY_FOR_PLUGINS: &[&str] = &["files", "github", "people", "projects", "views"];

fn permissions(m: &Manifest) -> Result<(), ManifestError> {
    let p = &m.permissions;
    for (i, scope) in p.scopes.iter().enumerate() {
        let (module, last) = scope.rsplit_once(':').unwrap_or(("", scope));
        let own = module == m.namespace();
        if scope.starts_with("plugins:") || (!own && matches!(last, "admin" | "apply")) {
            return Err(bad(format!("/permissions/scopes/{i}"), ProcessRule::Scope));
        }
    }
    let namespace = format!("{}.", m.namespace());
    let inside = |name: &str| name.len() > namespace.len() && name.starts_with(&namespace);
    for (list, names) in [
        ("events_publish", &p.events_publish),
        ("jobs", &p.jobs),
        ("settings", &p.settings),
    ] {
        for (i, name) in names.iter().enumerate() {
            if !inside(name) {
                return Err(bad(
                    format!("/permissions/{list}/{i}"),
                    ProcessRule::Namespace(namespace),
                ));
            }
        }
    }
    // `counters`, `counters-write` (the ids of our own plugins) or `counters.<toolset>`.
    let id = &m.plugin.id;
    let own_toolset = |name: &str| {
        inside(name)
            || name
                .strip_prefix(id.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
    };
    if let Some(i) = p.toolsets.iter().position(|name| !own_toolset(name)) {
        return Err(bad(
            format!("/permissions/toolsets/{i}"),
            ProcessRule::Namespace(namespace),
        ));
    }
    let only_plugins = |scope: &&String| {
        let module = scope.split(':').next().unwrap_or_default();
        ONLY_FOR_PLUGINS.contains(&module)
    };
    for (i, tool) in p.mcp_tools.iter().enumerate() {
        let needed = tool.scopes.as_ref().unwrap_or(&p.scopes);
        if let Some(scope) = needed.iter().find(only_plugins) {
            return Err(bad(
                format!("/permissions/mcp_tools/{i}"),
                ProcessRule::NoAgentHas(scope.clone()),
            ));
        }
        if !inside(&tool.name) {
            return Err(bad(
                format!("/permissions/mcp_tools/{i}"),
                ProcessRule::Namespace(namespace),
            ));
        }
        if let Some(scopes) = &tool.scopes {
            let level = match tool.access {
                ToolAccess::Read => "read",
                ToolAccess::Write => "write",
            };
            let least = format!("{}:{level}", m.namespace());
            let has = |scope: &String| {
                let class = scope.strip_prefix("dc:");
                p.scopes.contains(scope)
                    || class.is_some_and(|c| p.data_classes.iter().any(|own| own == c))
            };
            if !scopes.contains(&least) || !scopes.iter().all(has) {
                return Err(bad(
                    format!("/permissions/mcp_tools/{i}/scopes"),
                    ProcessRule::ToolScopes(least),
                ));
            }
        } else if tool.access == ToolAccess::Write {
            // An agent needs the scopes of the plugin then, and one of them must be to write.
            let own = |level: &str| format!("{}:{level}", m.namespace());
            if !["write", "admin"]
                .iter()
                .any(|l| p.scopes.contains(&own(l)))
            {
                return Err(bad(
                    format!("/permissions/mcp_tools/{i}"),
                    ProcessRule::ToolWrites(own("write")),
                ));
            }
        }
    }
    Ok(())
}
