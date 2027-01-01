//! The manifest type, its validation and the one place that knows the file format.
//!
//! The file is JSON (`wrapt-plugin.json`). [`read`] and [`parse`] are the only functions
//! that touch the format, so a switch to another syntax changes this file only.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

use crate::directory::{DirectoryRule, ProvidesDirectory};
use crate::process::{Database, Process, ProcessRule};

/// The file name of a manifest in a plugin repository.
pub const FILE_NAME: &str = "wrapt-plugin.json";

/// The file name of a manifest before the Wrapt rename (ADR-0115 D7), still read for one release.
pub const LEGACY_FILE_NAME: &str = "workplace-plugin.json"; // legacy (ADR-0124): removed in WR3

/// The manifest file names a reader looks up in a plugin repository, in order: the Wrapt name,
/// then the one written before the rename (ADR-0124, the old name is removed in WR3).
pub const LOOKUP_FILE_NAMES: [&str; 2] = [FILE_NAME, LEGACY_FILE_NAME];

/// Ids reserved for the platform and the first-party plugins (ADR-0115 section 1). Only a
/// validator started with [`Options::first_party`] accepts them. One of our plugins may come as a
/// package of its own ([`CORE_IDS`] may not): from a marketplace of ours, into a server that does
/// not contain the plugin.
pub const RESERVED_IDS: &[&str] = &[
    "wrapt",
    // legacy (ADR-0124): the id before the Wrapt rename stays reserved; removed in WR3
    "workplace",
    "notes",
    "tasks",
    "meetings",
    "boards",
    "crm",
    "campaigns",
    "mail",
    "analytics",
    "web-analytics",
    "product-analytics",
    "revenue",
    "ab-tests",
    "shell",
    "threads",
    "loops",
    "notes-docs-look",
];

/// The reserved ids that are Wrapt itself: no package has one of them.
pub const CORE_IDS: &[&str] = &["wrapt", "workplace", "shell", "threads", "loops"];

/// Why a manifest was refused.
#[derive(Debug, thiserror::Error)]
pub enum ManifestError {
    /// The file could not be read.
    #[error("cannot read {}: {source}", path.display())]
    Io {
        /// The file.
        path: PathBuf,
        /// The cause.
        source: std::io::Error,
    },
    /// The text is not a manifest: bad syntax, a missing, unknown or mistyped field, an unknown
    /// `kind` or `tier`, a version or range that is not semver.
    #[error("invalid manifest: {0}")]
    Parse(String),
    /// `plugin.id` is not lower-case `[a-z0-9-]`.
    #[error(
        "invalid plugin id {0:?}: use lower-case letters, digits and '-', starting with a letter or digit"
    )]
    InvalidId(String),
    /// `plugin.id` is reserved for the platform and first-party plugins.
    #[error("plugin id {0:?} is reserved for first-party plugins")]
    ReservedId(String),
    /// `plugin.core` is set by a third-party manifest: only the built-in catalog is core.
    #[error("invalid /plugin/core: a marketplace plugin cannot be core")]
    CoreNotAllowed,
    /// `plugin.opt_in` is set on a plugin that is not a `connector`, or on a core plugin.
    #[error("invalid /plugin/opt_in: only a non-core connector can be opt-in")]
    OptInNotAllowed,
    /// `provides.directory` breaks one of its rules.
    #[error("invalid /provides/directory: {detail}")]
    DirectoryInvalid {
        /// The rule.
        rule: DirectoryRule,
        /// What is wrong.
        detail: String,
    },
    /// `plugin.foundation` is set on a plugin that is not a `native` `module`.
    #[error("invalid /plugin/foundation: only a native module can be a foundation")]
    FoundationNotAllowed,
    /// `plugin.foundation` is set by a third-party manifest: only first-party plugins can be
    /// foundations (ADR-0126 section 1).
    #[error("invalid /plugin/foundation: a marketplace plugin cannot be a foundation")]
    FoundationNotFirstParty,
    /// `compat.plugin_api` is not a major version number.
    #[error("invalid compat.plugin_api {0:?}: use the SDK major, a whole number")]
    BadPluginApi(String),
    /// A `native` or `service` block on a plugin of another tier.
    #[error("a `{block}` block is only allowed for tier {expected}, not {tier}")]
    BlockNotAllowed {
        /// The block.
        block: &'static str,
        /// The tier the block belongs to.
        expected: Tier,
        /// The plugin's tier.
        tier: Tier,
    },
    /// A `runner` table on a plugin whose kind is not `runner`.
    #[error("a `runner` block is only allowed for kind runner, not {0:?}")]
    RunnerKindMismatch(Kind),
    /// `runner.id` is not lower-case `[a-z0-9-]` of at most 63 characters.
    #[error(
        "invalid runner id {0:?}: use lower-case letters, digits and '-', at most 63 characters"
    )]
    BadRunnerId(String),
    /// `runner.binary` or `runner.config_schema` is not a relative path inside the plugin.
    #[error("invalid runner.{field} {path:?}: use a relative path inside the plugin directory")]
    BadRunnerPath {
        /// The field.
        field: &'static str,
        /// The value.
        path: String,
    },
    /// `runner.capabilities` is not a JSON object.
    #[error("runner.capabilities must be a JSON object")]
    RunnerCapabilitiesNotObject,
    /// An entity key prefix that is not `[A-Z]{1,4}`.
    #[error("invalid key prefix {0:?}: use one to four capital letters")]
    BadKeyPrefix(String),
    /// The same key prefix twice.
    #[error("key prefix {0:?} is listed twice")]
    DuplicateKeyPrefix(String),
    /// A required text is empty.
    #[error("{0} must not be empty")]
    Empty(&'static str),
    /// A service-tier plugin (not a runner) without a `service` block.
    #[error("a service-tier plugin needs a `service` block")]
    ServiceBlockMissing,
    /// `service.endpoint` is not an `http(s)` URL without credentials, query or fragment.
    #[error(
        "invalid service.endpoint {0:?}: use an http(s) URL without credentials, query or fragment"
    )]
    BadServiceEndpoint(String),
    /// A `service` path (`health`, `mcp`, `webhooks`, a panel path) does not start with `/`.
    #[error("invalid service.{field} {value:?}: a path must start with '/'")]
    BadServicePath {
        /// The field.
        field: &'static str,
        /// The value.
        value: String,
    },
    /// A panel with an empty or repeated id or an empty title.
    #[error("invalid service.panels entry: {0}")]
    BadServicePanel(String),
    /// A scope a service plugin may never hold (`plugins:*`, admin, review apply).
    #[error("a service plugin may not hold the scope {0:?}")]
    ServiceScopeForbidden(String),
    /// A permission list only native plugins may use.
    #[error("permissions.{0} is only for native plugins")]
    ServiceNativeOnly(&'static str),
    /// An event published outside the plugin's namespace.
    #[error("event {event:?} is outside the plugin namespace {namespace:?}")]
    ServiceEventNamespace {
        /// The event type.
        event: String,
        /// The required prefix, `<plugin id with - as _>.`.
        namespace: String,
    },
    /// An MCP tool name that is not `<plugin>.<tool>`.
    #[error("mcp tool {0:?} must be a dotted `<plugin>.<tool>` name of this plugin")]
    ServiceToolName(String),
    /// A `permissions.data_collections` entry that is invalid or repeated.
    #[error("invalid permissions.data_collections entry: {0}")]
    BadDataCollection(String),
    /// The manifest of a process plugin breaks one of the tier's rules.
    #[error("invalid {pointer}: {rule}")]
    Process {
        /// JSON pointer of the value.
        pointer: String,
        /// The rule.
        rule: ProcessRule,
    },
    /// `kind = harness` on a tier other than content.
    #[error("a plugin of kind harness must have tier content, not {0}")]
    HarnessKindTier(Tier),
    /// A `harness` block on a plugin whose kind is not `harness`.
    #[error("a `harness` block is only allowed for kind harness, not {0:?}")]
    HarnessBlockKind(Kind),
    /// An id (or key, host, event and command pair) listed twice in one collection.
    #[error("{collection} lists {id:?} twice")]
    HarnessDuplicateId {
        /// The collection, such as `steps`.
        collection: &'static str,
        /// The repeated id.
        id: String,
    },
    /// A literal in an environment value that looks like a secret.
    #[error("{pointer}: a literal that looks like a secret; use a credential reference")]
    HarnessSecretLiteral {
        /// JSON pointer of the value.
        pointer: String,
    },
    /// A hook event outside the allowlist.
    #[error("hook event {event:?} is not allowed; use one of {allowed}", allowed = HOOK_EVENTS.join(", "))]
    HarnessCommandNotAllowed {
        /// The event.
        event: String,
    },
    /// Any other problem inside the `harness` block.
    #[error("invalid {pointer}: {message}")]
    HarnessInvalid {
        /// JSON pointer of the value.
        pointer: String,
        /// What is wrong.
        message: String,
    },
}

impl ManifestError {
    /// The stable refusal code of the harness rules (PL6 plan section 5), if this error has one.
    #[must_use]
    pub fn refusal_code(&self) -> Option<&'static str> {
        match self {
            ManifestError::HarnessKindTier(_) => Some("harness_kind_tier"),
            ManifestError::HarnessDuplicateId { .. } => Some("harness_duplicate_id"),
            ManifestError::HarnessSecretLiteral { .. } => Some("harness_secret_literal"),
            ManifestError::HarnessCommandNotAllowed { .. } => Some("harness_command_not_allowed"),
            _ => None,
        }
    }
}

/// The Claude hook events a harness may use.
pub const HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "Notification",
    "Stop",
];

/// What a plugin is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    /// A product module.
    Module,
    /// A harness (agent tool configuration).
    Harness,
    /// A skin.
    Skin,
    /// Templates.
    TemplatePack,
    /// Skills.
    SkillPack,
    /// An integration connector.
    Connector,
    /// A thread runner.
    Runner,
    /// A provider.
    Provider,
}

/// How a plugin runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Tier {
    /// Rust crates and web code built into the server.
    Native,
    /// A separate service the admin runs.
    Service,
    /// Data only.
    Content,
    /// A program that Wrapt installs, starts and updates on the server itself.
    Process,
}

impl std::fmt::Display for Tier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Tier::Native => "native",
            Tier::Service => "service",
            Tier::Content => "content",
            Tier::Process => "process",
        })
    }
}

/// The `plugin` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginMeta {
    /// Lower-case `[a-z0-9-]`, unique per marketplace.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Semver; equals the git tag `v<version>`.
    pub version: Version,
    /// What the plugin is.
    pub kind: Kind,
    /// How the plugin runs.
    pub tier: Tier,
    /// SPDX licence expression.
    pub license: String,
    /// Where the source lives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
    /// Authors.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub authors: Vec<String>,
    /// One sentence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// An admin may remove the plugin. Defaults to false. `true` only when dependents are all
    /// `optional`, or the plugin is a foundation, and core callers are decoupled.
    #[serde(default)]
    pub removable: bool,
    /// A foundation (ADR-0126 section 1): a first-party native module that holds shared records
    /// other plugins build on. Only a first-party `native` `module` may set it; it may be
    /// `removable` while others `require` it. Defaults to false and is written only when true,
    /// so every existing serialized manifest, lock and hash is unchanged.
    #[serde(default, skip_serializing_if = "is_false")]
    pub foundation: bool,
    /// Part of the core: always installed. Defaults to false.
    #[serde(default)]
    pub core: bool,
    /// Not installed by default (CM6a, ADR-0108): a first-party `connector` that stays inactive
    /// until an admin installs it. Only for kind `connector`; defaults to false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub opt_in: bool,
}

/// The `compat` table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Compat {
    /// Core releases the plugin was built and tested against. The wire key stays `workplace`
    /// until WR4 (rollback safety, ADR-0124); `wrapt` is read as well, and exactly one of the
    /// two may be present.
    #[serde(rename = "workplace", alias = "wrapt")]
    // legacy (ADR-0124): wire key renamed in WR4
    pub wrapt: VersionReq,
    /// The plugin SDK major.
    pub plugin_api: String,
}

impl Compat {
    /// Whether the plugin works with Wrapt `version`.
    ///
    /// A test version such as `0.7.0-rc.1` counts as the `0.7.0` it is made for. By the rules of
    /// SemVer a range such as `>=0.7, <0.8` would leave it out, and no plugin could be tried on it.
    /// A range that names a test version itself, such as `>=0.7.0-rc.2`, is taken at its word.
    #[must_use]
    pub fn fits_wrapt(&self, version: &Version) -> bool {
        let release = Version::new(version.major, version.minor, version.patch);
        let names_a_test_version = self.wrapt.comparators.iter().any(|c| {
            !c.pre.is_empty()
                && (c.major, c.minor, c.patch)
                    == (release.major, Some(release.minor), Some(release.patch))
        });
        self.wrapt.matches(if names_a_test_version {
            version
        } else {
            &release
        })
    }
}

/// The `dependencies` table: plugin id to a semver range of its `-api` contract.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Dependencies {
    /// The plugin cannot load without these.
    #[serde(default)]
    pub requires: BTreeMap<String, VersionReq>,
    /// Used when installed; may form cycles.
    #[serde(default)]
    pub optional: BTreeMap<String, VersionReq>,
}

/// One `extends` entry: an extension point of another plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Extension {
    /// The extension point id.
    pub point: String,
    /// The extension point version.
    pub version: String,
}

/// An extension point a plugin offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionPoint {
    /// The id.
    pub id: String,
    /// The version.
    pub version: String,
}

/// The `provides` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Provides {
    /// Extension points offered to others.
    #[serde(default)]
    pub extension_points: Vec<ExtensionPoint>,
    /// Named capabilities others may require.
    #[serde(default)]
    pub capabilities: Vec<String>,
    /// What the plugin adds to people, organizations and accounts.
    #[serde(default, skip_serializing_if = "ProvidesDirectory::is_empty")]
    pub directory: ProvidesDirectory,
    /// Contracts between plugins this plugin answers, by name and major version (tier process).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contracts: BTreeMap<String, u32>,
}

/// The `uses` table.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Uses {
    /// Contracts of other plugins this plugin calls, by name and major version (tier process).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub contracts: BTreeMap<String, u32>,
    /// Settings of Wrapt or of other plugins this plugin reads, such as `projects.isolation`.
    /// Wrapt delivers their values and changes. Reading any other key is an error in the plugin.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub settings: Vec<String>,
}

impl Uses {
    /// True when the plugin calls no contract and reads no setting of others.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.contracts.is_empty() && self.settings.is_empty()
    }
}

/// The `native` table (tier native only).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Native {
    /// The `-api` crate path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_crate: Option<String>,
    /// The implementation crate path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub impl_crate: Option<String>,
    /// The plugin's own Postgres schema.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// The name a first-party plugin has in today's module lists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub legacy_module: Option<String>,
    /// The migrations folder.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub migrations: Option<String>,
    /// The web module entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub web: Option<String>,
    /// Entity key prefixes, `[A-Z]{1,4}`.
    #[serde(default)]
    pub key_prefixes: Vec<String>,
}

/// The `service` table (tier service only).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    /// Base URL of the service.
    pub endpoint: String,
    /// Health path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
    /// MCP path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp: Option<String>,
    /// Webhook path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub webhooks: Option<String>,
    /// OCI image reference (informational: core never starts the service).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image: Option<String>,
    /// Command line (informational argv).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub command: Vec<String>,
    /// Iframe panels the host may embed (PL8-2).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panels: Vec<Panel>,
}

/// One iframe panel of a service plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Panel {
    /// Panel id, unique within the plugin.
    pub id: String,
    /// Display title.
    pub title: String,
    /// Path under `service.endpoint`, starting with `/`.
    pub path: String,
}

/// A `plugin_data` collection the plugin may use and the data class its documents carry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DataCollection {
    /// `[a-z0-9_.-]{1,64}`.
    pub name: String,
    /// The data class of every document in the collection.
    pub data_class: String,
}

/// The `runner` table (kind runner, tier service): a process the control plane starts and
/// talks to over `runner.v1` on stdio (ADR-0117 section 2).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Runner {
    /// The runner kind id a profile names: lower-case `[a-z0-9-]`, at most 63 characters.
    pub id: String,
    /// The executable, a relative path inside the plugin directory.
    pub binary: String,
    /// Arguments passed to the binary; none is empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// A relative path to the JSON Schema of the runner's `config`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_schema: Option<String>,
    /// The capabilities the runner declares (a JSON object). Kept as JSON: the SDKs do not
    /// share types. The live capabilities from `initialize` are compared with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capabilities: Option<serde_json::Value>,
}

/// The `content` table: path globs inside the plugin repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Content {
    /// Skills.
    #[serde(default)]
    pub skills: Vec<String>,
    /// Agent configuration.
    #[serde(default)]
    pub agent_config: Vec<String>,
    /// Hooks.
    #[serde(default)]
    pub hooks: Vec<String>,
    /// MCP server definitions.
    #[serde(default)]
    pub mcp_servers: Vec<String>,
    /// Templates.
    #[serde(default)]
    pub templates: Vec<String>,
    /// Token skins.
    #[serde(default)]
    pub tokens: Vec<String>,
}

/// What a proxied MCP tool does (PL8 A2). It is the admin's approval, never the plugin's claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolAccess {
    /// Reads only: forwarded at once.
    Read,
    /// Changes something: goes through the review queue first.
    Write,
}

/// One entry of `permissions.mcp_tools`: a plain string (a write tool) or
/// `{"name": ..., "access": "read"|"write", "scopes": [...]}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolEntry {
    /// The dotted tool name `<plugin>.<tool>`.
    pub name: String,
    /// Read or write; a plain string means write.
    pub access: ToolAccess,
    /// What an agent needs to use the tool: scopes, and data classes as `dc:…`. Only for tier
    /// process, where the plugin learns who asks and answers with what they may see. `None`: all
    /// the scopes and data classes of the plugin.
    pub scopes: Option<Vec<String>>,
}

impl McpToolEntry {
    /// The text the permission diff and the plan digest use: the plain name for a write tool
    /// (so digests of existing plugins do not change) and `name:read` for a read tool, then the
    /// scopes that are enough for it.
    #[must_use]
    pub fn key(&self) -> String {
        let name = match self.access {
            ToolAccess::Write => self.name.clone(),
            ToolAccess::Read => format!("{}:read", self.name),
        };
        match &self.scopes {
            None => name,
            Some(scopes) => {
                let scopes: std::collections::BTreeSet<&str> =
                    scopes.iter().map(String::as_str).collect();
                let scopes: Vec<&str> = scopes.into_iter().collect();
                format!("{name} with {}", scopes.join(", "))
            }
        }
    }
}

impl PartialEq<&str> for McpToolEntry {
    fn eq(&self, other: &&str) -> bool {
        self.access == ToolAccess::Write && self.scopes.is_none() && self.name == *other
    }
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RawToolEntry {
    Name(String),
    Full(FullToolEntry),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FullToolEntry {
    name: String,
    #[serde(default = "write")]
    access: ToolAccess,
    #[serde(default)]
    scopes: Option<Vec<String>>,
}

const fn write() -> ToolAccess {
    ToolAccess::Write
}

impl<'de> Deserialize<'de> for McpToolEntry {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(match RawToolEntry::deserialize(d)? {
            RawToolEntry::Name(name) => Self {
                name,
                access: ToolAccess::Write,
                scopes: None,
            },
            RawToolEntry::Full(f) => Self {
                name: f.name,
                access: f.access,
                scopes: f.scopes,
            },
        })
    }
}

impl Serialize for McpToolEntry {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        if self.access == ToolAccess::Write && self.scopes.is_none() {
            return s.serialize_str(&self.name);
        }
        let fields = 2 + usize::from(self.scopes.is_some());
        let mut o = s.serialize_struct("McpToolEntry", fields)?;
        o.serialize_field("name", &self.name)?;
        o.serialize_field("access", &self.access)?;
        if let Some(scopes) = &self.scopes {
            o.serialize_field("scopes", scopes)?;
        }
        o.end()
    }
}

/// When a harness step runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepPhase {
    /// After the repositories are fetched.
    AfterFetchRepos,
    /// Just before the agent starts.
    BeforeAgent,
}

/// `harness.steps[].when`: run only for repositories that opt in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepWhen {
    /// A key of `harness.repository[]`.
    pub repository_key: String,
}

/// What a step runs: a named builtin of threadd or an argv.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum StepRun {
    /// A builtin of threadd's table.
    Builtin {
        /// The builtin name.
        builtin: String,
    },
    /// A command, no shell.
    Argv {
        /// Program and arguments.
        argv: Vec<String>,
    },
}

fn default_timeout() -> u32 {
    120
}

/// One `harness.steps[]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessStep {
    /// Lower-case `[a-z0-9-]`, unique among steps.
    pub id: String,
    /// When it runs.
    pub phase: StepPhase,
    /// Shown title.
    pub title: String,
    /// Repository opt-in.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub when: Option<StepWhen>,
    /// What it runs.
    pub run: StepRun,
    /// Seconds, 1 to 600; default 120.
    #[serde(default = "default_timeout")]
    pub timeout_secs: u32,
    /// A failure aborts the thread. Default false.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fatal: bool,
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The type of a `thread.yaml` `harness.<plugin>.<key>` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryKeyType {
    /// `true` or `false`.
    Bool,
    /// Text.
    String,
}

/// One `harness.repository[]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RepositoryKey {
    /// `[a-z0-9_-]`, unique among keys.
    pub key: String,
    /// The value type.
    #[serde(rename = "type")]
    pub ty: RepositoryKeyType,
    /// What the key does.
    pub description: String,
}

/// The kind of a credential.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialKind {
    /// An API key.
    ApiKey,
}

/// Whose credential it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialLevel {
    /// One per person.
    Person,
    /// One per organisation.
    Organisation,
}

/// One `harness.credentials[]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessCredential {
    /// Unique among credentials.
    pub id: String,
    /// Shown label.
    pub label: String,
    /// The kind.
    pub kind: CredentialKind,
    /// Whose it is.
    pub level: CredentialLevel,
    /// Environment variable name to the credential field that fills it.
    pub env: BTreeMap<String, String>,
    /// An existing integration that satisfies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
}

/// The kind of an onboarding item.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingKind {
    /// Connect an integration.
    Connection,
    /// The person confirms.
    SelfReport,
}

/// One `harness.onboarding[]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessOnboarding {
    /// Unique among onboarding items.
    pub id: String,
    /// Shown title.
    pub title: String,
    /// Shown description.
    pub description: String,
    /// The kind.
    pub kind: OnboardingKind,
    /// The integration to connect.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    /// A `harness.credentials[]` id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
}

/// One `harness.egress[]` entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessEgress {
    /// A DNS name, with at most one leading `*.`.
    pub host: String,
    /// A `harness.credentials[]` id injected for the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<String>,
    /// The header that carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
}

/// An environment value of an MCP server: a credential field or a harmless literal.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum EnvValue {
    /// A field of a credential.
    Credential {
        /// The `harness.credentials[]` id.
        credential: String,
        /// The field.
        field: String,
    },
    /// A literal; refused when it looks like a secret.
    Literal {
        /// The text.
        literal: String,
    },
}

/// One MCP server: `harness.mcp_servers[]` or an entry of an MCP file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpServer {
    /// Unique among MCP servers.
    pub id: String,
    /// A stdio server's program.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Its arguments.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    /// A remote server's URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Environment of the server.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, EnvValue>,
    /// Tool names the agent may use from this server (Codex only; empty means all).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub enabled_tools: Vec<String>,
}

/// One hook: `harness.hooks[]` or an entry of a hooks file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessHook {
    /// One of [`HOOK_EVENTS`].
    pub event: String,
    /// The shell command.
    pub command: String,
}

/// One `harness.tools[]` entry: a pinned binary the image bakes in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HarnessTool {
    /// Unique among tools.
    pub id: String,
    /// An https URL.
    pub url: String,
    /// 64 lower-case hex characters.
    pub sha256: String,
    /// The version.
    pub version: String,
    /// `arm64` or `amd64`; absent means any architecture.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
    /// The name installed in `/usr/local/bin`; absent means the id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// The archive member to extract; absent means the command.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub member: Option<String>,
}

/// The `harness` block (kind harness, tier content; PL6 plan section 4).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Harness {
    /// Thread steps.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<HarnessStep>,
    /// The schema of the `harness.<plugin>` block of `thread.yaml`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repository: Vec<RepositoryKey>,
    /// Credential requirements.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub credentials: Vec<HarnessCredential>,
    /// Onboarding items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub onboarding: Vec<HarnessOnboarding>,
    /// Egress hosts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub egress: Vec<HarnessEgress>,
    /// MCP servers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mcp_servers: Vec<McpServer>,
    /// Hooks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HarnessHook>,
    /// Pinned tools.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<HarnessTool>,
}

/// The `permissions` table: everything the admin approves.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    /// `<module>:<read|write|admin>` and others.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Data classes read.
    #[serde(default)]
    pub data_classes: Vec<String>,
    /// Events published.
    #[serde(default)]
    pub events_publish: Vec<String>,
    /// Events consumed.
    #[serde(default)]
    pub events_consume: Vec<String>,
    /// The shared kinds of link the plugin uses, such as `created_from` (process tier).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub link_kinds: Vec<String>,
    /// Job kinds.
    #[serde(default)]
    pub jobs: Vec<String>,
    /// MCP tools: a plain name (a write tool, the safe default) or `{name, access}`.
    #[serde(default)]
    pub mcp_tools: Vec<McpToolEntry>,
    /// MCP toolsets.
    #[serde(default)]
    pub toolsets: Vec<String>,
    /// Search providers.
    #[serde(default)]
    pub search_providers: Vec<String>,
    /// Review-queue handlers.
    #[serde(default)]
    pub review_handlers: Vec<String>,
    /// Hosts that may be called.
    #[serde(default)]
    pub egress: Vec<String>,
    /// Credential names.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Settings keys.
    #[serde(default)]
    pub settings: Vec<String>,
    /// `plugin_data` collections and their data classes (service tier).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub data_collections: Vec<DataCollection>,
}

/// A parsed and validated `wrapt-plugin.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    /// Optional pointer to the JSON Schema, for editors. It has no meaning.
    #[serde(rename = "$schema", default, skip_serializing_if = "Option::is_none")]
    pub schema: Option<String>,
    /// The `plugin` table.
    pub plugin: PluginMeta,
    /// The `compat` table.
    pub compat: Compat,
    /// The `dependencies` table.
    #[serde(default)]
    pub dependencies: Dependencies,
    /// Extension points of other plugins this plugin extends, by plugin id.
    #[serde(default)]
    pub extends: BTreeMap<String, Extension>,
    /// The `provides` table.
    #[serde(default)]
    pub provides: Provides,
    /// The `native` table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native: Option<Native>,
    /// The `service` table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub service: Option<Service>,
    /// The `process` table (tier process only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub process: Option<Process>,
    /// The `database` table (tier process only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub database: Option<Database>,
    /// The `uses` table (tier process only).
    #[serde(default, skip_serializing_if = "Uses::is_empty")]
    pub uses: Uses,
    /// The `runner` table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runner: Option<Runner>,
    /// The `content` table.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Content>,
    /// The `harness` block (kind harness only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub harness: Option<Harness>,
    /// The `permissions` table.
    #[serde(default)]
    pub permissions: Permissions,
}

/// Validator options.
#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// Accept the reserved first-party ids: the repository's own manifests, and packages from a
    /// marketplace of ours.
    pub first_party: bool,
}

/// Read, parse and validate a manifest file as a third party (reserved ids refused).
///
/// # Errors
/// [`ManifestError`] when the file cannot be read or the manifest is invalid.
pub fn read(path: impl AsRef<Path>) -> Result<Manifest, ManifestError> {
    read_with(path, &Options::default())
}

/// [`read`] with options.
///
/// # Errors
/// As [`read`].
pub fn read_with(path: impl AsRef<Path>, options: &Options) -> Result<Manifest, ManifestError> {
    let path = path.as_ref();
    let text = std::fs::read_to_string(path).map_err(|source| ManifestError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    parse_with(&text, options)
}

/// Parse and validate manifest text as a third party.
///
/// # Errors
/// [`ManifestError`] when the manifest is invalid.
pub fn parse(text: &str) -> Result<Manifest, ManifestError> {
    parse_with(text, &Options::default())
}

/// [`parse`] with options.
///
/// # Errors
/// As [`parse`].
pub fn parse_with(text: &str, options: &Options) -> Result<Manifest, ManifestError> {
    let manifest: Manifest =
        serde_json::from_str(text).map_err(|e| ManifestError::Parse(e.to_string()))?;
    validate(&manifest, options)?;
    Ok(manifest)
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

pub(crate) fn valid_key_prefix(p: &str) -> bool {
    (1..=4).contains(&p.len()) && p.bytes().all(|b| b.is_ascii_uppercase())
}

/// The semantic rules serde cannot express.
fn validate(m: &Manifest, options: &Options) -> Result<(), ManifestError> {
    let p = &m.plugin;
    if !valid_id(&p.id) {
        return Err(ManifestError::InvalidId(p.id.clone()));
    }
    let id = p.id.as_str();
    // Whoever offers it: Wrapt itself does not come as a package.
    let package = p.tier == Tier::Process;
    if (!options.first_party && RESERVED_IDS.contains(&id)) || (package && CORE_IDS.contains(&id)) {
        return Err(ManifestError::ReservedId(p.id.clone()));
    }
    if p.core && (package || !options.first_party) {
        return Err(ManifestError::CoreNotAllowed);
    }
    if p.opt_in && (p.kind != Kind::Connector || p.core) {
        return Err(ManifestError::OptInNotAllowed);
    }
    if p.foundation {
        if p.kind != Kind::Module || p.tier != Tier::Native {
            return Err(ManifestError::FoundationNotAllowed);
        }
        if !options.first_party {
            return Err(ManifestError::FoundationNotFirstParty);
        }
    }
    if p.name.trim().is_empty() {
        return Err(ManifestError::Empty("plugin.name"));
    }
    if p.license.trim().is_empty() {
        return Err(ManifestError::Empty("plugin.license"));
    }
    let api = &m.compat.plugin_api;
    if api.is_empty() || !api.bytes().all(|b| b.is_ascii_digit()) {
        return Err(ManifestError::BadPluginApi(api.clone()));
    }
    if m.native.is_some() && p.tier != Tier::Native {
        return Err(ManifestError::BlockNotAllowed {
            block: "native",
            expected: Tier::Native,
            tier: p.tier,
        });
    }
    if m.service.is_some() && p.tier != Tier::Service {
        return Err(ManifestError::BlockNotAllowed {
            block: "service",
            expected: Tier::Service,
            tier: p.tier,
        });
    }
    crate::process::validate(m)?;
    if let Some(runner) = &m.runner {
        validate_runner(runner, p.kind, p.tier)?;
    }
    if p.kind == Kind::Harness && p.tier != Tier::Content {
        return Err(ManifestError::HarnessKindTier(p.tier));
    }
    validate_data_collections(&m.permissions.data_collections)?;
    crate::directory::validate(m)?;
    // A runner is a stdio process, not an HTTP service (PL8 amendment A4): its manifest keeps
    // the rules it always had.
    if p.tier == Tier::Service && p.kind != Kind::Runner {
        validate_service(m)?;
    }
    if let Some(harness) = &m.harness {
        if p.kind != Kind::Harness {
            return Err(ManifestError::HarnessBlockKind(p.kind));
        }
        check_harness(harness)?;
    }
    if let Some(native) = &m.native {
        let mut seen = std::collections::BTreeSet::new();
        for prefix in &native.key_prefixes {
            if !valid_key_prefix(prefix) {
                return Err(ManifestError::BadKeyPrefix(prefix.clone()));
            }
            if !seen.insert(prefix) {
                return Err(ManifestError::DuplicateKeyPrefix(prefix.clone()));
            }
        }
    }
    Ok(())
}

/// A relative path that stays inside the plugin directory.
fn relative_inside(path: &str) -> bool {
    let bytes = path.as_bytes();
    !path.is_empty()
        && !path.starts_with(['/', '\\'])
        && !(bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
        && !path.split(['/', '\\']).any(|part| part == "..")
}

fn validate_runner(r: &Runner, kind: Kind, tier: Tier) -> Result<(), ManifestError> {
    if kind != Kind::Runner {
        return Err(ManifestError::RunnerKindMismatch(kind));
    }
    if tier != Tier::Service {
        return Err(ManifestError::BlockNotAllowed {
            block: "runner",
            expected: Tier::Service,
            tier,
        });
    }
    if r.id.len() > 63 || !valid_id(&r.id) {
        return Err(ManifestError::BadRunnerId(r.id.clone()));
    }
    if !relative_inside(&r.binary) {
        return Err(ManifestError::BadRunnerPath {
            field: "binary",
            path: r.binary.clone(),
        });
    }
    if let Some(schema) = &r.config_schema
        && !relative_inside(schema)
    {
        return Err(ManifestError::BadRunnerPath {
            field: "config_schema",
            path: schema.clone(),
        });
    }
    if r.args.iter().any(String::is_empty) {
        return Err(ManifestError::Empty("runner.args entry"));
    }
    if let Some(caps) = &r.capabilities
        && !caps.is_object()
    {
        return Err(ManifestError::RunnerCapabilitiesNotObject);
    }
    Ok(())
}

/// Split an `http(s)` URL into `(scheme, host, port, path)` without credentials, query or
/// fragment. The host is returned as written (a bracketed IPv6 literal keeps its brackets) and
/// the port is `None` when absent. Shared with the endpoint comparison in `marketplace`.
pub(crate) fn split_endpoint(url: &str) -> Option<(&str, &str, Option<u16>, &str)> {
    let (scheme, rest) = url.split_once("://")?;
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return None;
    }
    if rest.contains(['?', '#', '\\']) || rest.chars().any(char::is_whitespace) {
        return None;
    }
    let (authority, path) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let end = inner.find(']')?;
        let host = &authority[..end + 2];
        let after = &inner[end + 1..];
        match after {
            "" => (host, None),
            _ => (host, Some(after.strip_prefix(':')?)),
        }
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    if host.is_empty() || host == "[]" || (!host.starts_with('[') && host.contains(':')) {
        return None;
    }
    let port = match port {
        None => None,
        Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()) => {
            Some(p.parse::<u16>().ok()?)
        }
        Some(_) => return None,
    };
    Some((scheme, host, port, path))
}

fn data_name_ok(name: &str) -> bool {
    (1..=64).contains(&name.len())
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

fn validate_data_collections(list: &[DataCollection]) -> Result<(), ManifestError> {
    let mut seen = std::collections::BTreeSet::new();
    for c in list {
        if !data_name_ok(&c.name) {
            return Err(ManifestError::BadDataCollection(format!(
                "name {:?} must be 1 to 64 characters of [a-z0-9_.-]",
                c.name
            )));
        }
        if c.data_class.trim().is_empty() {
            return Err(ManifestError::BadDataCollection(format!(
                "collection {:?} needs a data_class",
                c.name
            )));
        }
        if !seen.insert(&c.name) {
            return Err(ManifestError::BadDataCollection(format!(
                "collection {:?} is listed twice",
                c.name
            )));
        }
    }
    Ok(())
}

fn hbad(pointer: impl Into<String>, message: impl Into<String>) -> ManifestError {
    ManifestError::HarnessInvalid {
        pointer: pointer.into(),
        message: message.into(),
    }
}

fn valid_key(key: &str) -> bool {
    !key.is_empty()
        && !key.starts_with(['-', '_'])
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

fn valid_env_name(name: &str, upper_only: bool) -> bool {
    let letter = |b: u8| b.is_ascii_uppercase() || (!upper_only && b.is_ascii_lowercase());
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|f| letter(f) || (f == b'_' && !upper_only))
        && bytes.all(|b| letter(b) || b.is_ascii_digit() || b == b'_')
}

fn valid_host(host: &str) -> bool {
    let rest = host.strip_prefix("*.").unwrap_or(host);
    !rest.is_empty()
        && host.len() <= 253
        && rest.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

/// A sha256 as 64 lower-case hex characters.
#[must_use]
pub fn valid_sha256(s: &str) -> bool {
    s.len() == 64
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A heuristic for a literal that is really a secret: the variable name ends `TOKEN`, `KEY` or
/// `SECRET` (any literal), the value starts like a well-known token, or it is a long unbroken
/// run of token characters mixing letters and digits.
#[must_use]
pub fn looks_like_secret(name: &str, value: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    if ["TOKEN", "KEY", "SECRET"]
        .iter()
        .any(|s| upper.ends_with(s))
    {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "sk-",
        "ghp_",
        "gho_",
        "ghs_",
        "github_pat_",
        "xox",
        "AKIA",
        "eyJ",
        "glpat-",
        "pk_live_",
        "sk_live_",
    ];
    if value.len() >= 12 && PREFIXES.iter().any(|p| value.starts_with(p)) {
        return true;
    }
    value.len() >= 24
        && value.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+' | b'/' | b'=' | b'.')
        })
        && value.bytes().any(|b| b.is_ascii_digit())
        && value.bytes().any(|b| b.is_ascii_alphabetic())
}

fn unique<'a>(
    collection: &'static str,
    ids: impl Iterator<Item = String> + 'a,
) -> Result<(), ManifestError> {
    let mut seen = std::collections::BTreeSet::new();
    for id in ids {
        if !seen.insert(id.clone()) {
            return Err(ManifestError::HarnessDuplicateId { collection, id });
        }
    }
    Ok(())
}

fn check_path(field: &'static str, value: &str) -> Result<(), ManifestError> {
    if value.starts_with('/') {
        Ok(())
    } else {
        Err(ManifestError::BadServicePath {
            field,
            value: value.to_owned(),
        })
    }
}

/// The rules of an HTTP service plugin (PL8 plan D1).
fn validate_service(m: &Manifest) -> Result<(), ManifestError> {
    let s = m
        .service
        .as_ref()
        .ok_or(ManifestError::ServiceBlockMissing)?;
    if split_endpoint(&s.endpoint).is_none() {
        return Err(ManifestError::BadServiceEndpoint(s.endpoint.clone()));
    }
    for (field, value) in [
        ("health", &s.health),
        ("mcp", &s.mcp),
        ("webhooks", &s.webhooks),
    ] {
        if let Some(v) = value {
            check_path(field, v)?;
        }
    }
    if s.command.iter().any(String::is_empty) {
        return Err(ManifestError::Empty("service.command entry"));
    }
    let mut ids = std::collections::BTreeSet::new();
    for panel in &s.panels {
        if panel.id.trim().is_empty() || panel.title.trim().is_empty() {
            return Err(ManifestError::BadServicePanel(
                "id and title must not be empty".into(),
            ));
        }
        if !ids.insert(&panel.id) {
            return Err(ManifestError::BadServicePanel(format!(
                "panel {:?} is listed twice",
                panel.id
            )));
        }
        check_path("panels.path", &panel.path)?;
    }
    let perms = &m.permissions;
    for scope in &perms.scopes {
        let last = scope.rsplit(':').next().unwrap_or(scope);
        if scope.starts_with("plugins:") || matches!(last, "admin" | "apply") {
            return Err(ManifestError::ServiceScopeForbidden(scope.clone()));
        }
    }
    for (name, list) in [
        ("review_handlers", &perms.review_handlers),
        ("jobs", &perms.jobs),
        ("link_kinds", &perms.link_kinds),
        ("search_providers", &perms.search_providers),
        ("toolsets", &perms.toolsets),
    ] {
        if !list.is_empty() {
            return Err(ManifestError::ServiceNativeOnly(name));
        }
    }
    let namespace = format!("{}.", m.plugin.id.replace('-', "_"));
    for event in &perms.events_publish {
        if !event.starts_with(&namespace) || event.len() == namespace.len() {
            return Err(ManifestError::ServiceEventNamespace {
                event: event.clone(),
                namespace,
            });
        }
    }
    // Tool names are dotted `<plugin>.<tool>`; the plugin part is the id or its `_` form.
    for entry in &perms.mcp_tools {
        let tool = &entry.name;
        let ok = tool.split_once('.').is_some_and(|(plugin, name)| {
            !name.is_empty() && (plugin == m.plugin.id || plugin == m.plugin.id.replace('-', "_"))
        });
        if !ok {
            return Err(ManifestError::ServiceToolName(tool.clone()));
        }
    }
    Ok(())
}

fn check_id(pointer: String, id: &str) -> Result<(), ManifestError> {
    if id.len() > 63 || !valid_id(id) {
        return Err(hbad(
            pointer,
            "use lower-case letters, digits and '-', at most 63 characters",
        ));
    }
    Ok(())
}

/// Check one MCP server (also used for servers read from files).
///
/// # Errors
/// [`ManifestError`] naming the pointer below `base`.
pub fn check_mcp_server(
    base: &str,
    s: &McpServer,
    credentials: Option<&[HarnessCredential]>,
) -> Result<(), ManifestError> {
    check_id(format!("{base}/id"), &s.id)?;
    match (&s.command, &s.url) {
        (Some(c), None) if !c.trim().is_empty() => {}
        (None, Some(u))
            if (u.starts_with("https://") || u.starts_with("http://"))
                && !u.contains(char::is_whitespace) => {}
        _ => {
            return Err(hbad(
                base,
                "set exactly one of a non-empty `command` or an http(s) `url`",
            ));
        }
    }
    if s.url.is_some() && !s.args.is_empty() {
        return Err(hbad(format!("{base}/args"), "a url server has no args"));
    }
    for (name, value) in &s.env {
        let ptr = format!("{base}/env/{name}");
        if !valid_env_name(name, false) {
            return Err(hbad(ptr, "not a valid environment variable name"));
        }
        match value {
            EnvValue::Literal { literal } => {
                if looks_like_secret(name, literal) {
                    return Err(ManifestError::HarnessSecretLiteral { pointer: ptr });
                }
            }
            EnvValue::Credential { credential, field } => {
                if field.trim().is_empty() {
                    return Err(hbad(format!("{ptr}/field"), "must not be empty"));
                }
                if let Some(list) = credentials
                    && !list.iter().any(|c| &c.id == credential)
                {
                    return Err(hbad(
                        format!("{ptr}/credential"),
                        format!("no credential {credential:?} in harness.credentials"),
                    ));
                }
            }
        }
    }
    let mut seen = std::collections::BTreeSet::new();
    for (i, name) in s.enabled_tools.iter().enumerate() {
        let ptr = format!("{base}/enabled_tools/{i}");
        if name.is_empty()
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
        {
            return Err(hbad(ptr, "use letters, digits, '_', '.' and '-'"));
        }
        if !seen.insert(name) {
            return Err(hbad(ptr, "this tool is listed twice"));
        }
    }
    Ok(())
}

/// Check one hook command (also used for hooks read from files).
///
/// # Errors
/// [`ManifestError`] for an event outside [`HOOK_EVENTS`] or an empty command.
pub fn check_hook(base: &str, h: &HarnessHook) -> Result<(), ManifestError> {
    if !HOOK_EVENTS.contains(&h.event.as_str()) {
        return Err(ManifestError::HarnessCommandNotAllowed {
            event: h.event.clone(),
        });
    }
    if h.command.trim().is_empty() {
        return Err(hbad(format!("{base}/command"), "must not be empty"));
    }
    Ok(())
}

/// Check a tool's URL, hash and version.
///
/// # Errors
/// [`ManifestError::HarnessInvalid`].
pub fn check_tool(base: &str, t: &HarnessTool) -> Result<(), ManifestError> {
    check_id(format!("{base}/id"), &t.id)?;
    if !t.url.starts_with("https://") || t.url.contains(char::is_whitespace) || t.url.len() <= 8 {
        return Err(hbad(format!("{base}/url"), "use an https URL"));
    }
    if !valid_sha256(&t.sha256) {
        return Err(hbad(
            format!("{base}/sha256"),
            "use 64 lower-case hex characters",
        ));
    }
    if t.version.trim().is_empty() {
        return Err(hbad(format!("{base}/version"), "must not be empty"));
    }
    if let Some(a) = &t.arch
        && !matches!(a.as_str(), "arm64" | "amd64")
    {
        return Err(hbad(format!("{base}/arch"), "use arm64 or amd64"));
    }
    if let Some(c) = &t.command {
        let b = c.as_bytes();
        let ok = !b.is_empty()
            && (b[0].is_ascii_lowercase() || b[0].is_ascii_digit())
            && b.iter().all(|x| {
                x.is_ascii_lowercase() || x.is_ascii_digit() || matches!(x, b'.' | b'_' | b'-')
            });
        if !ok {
            return Err(hbad(
                format!("{base}/command"),
                "use lower-case letters, digits, '.', '_' and '-', starting with a letter or digit",
            ));
        }
    }
    if let Some(m) = &t.member
        && (m.is_empty()
            || m.starts_with('/')
            || m.contains(char::is_whitespace)
            || m.split('/')
                .any(|seg| seg.is_empty() || seg == ".." || seg == "."))
    {
        return Err(hbad(
            format!("{base}/member"),
            "use a relative path inside the archive, without '..', '.' or empty parts",
        ));
    }
    Ok(())
}

/// The rules of the `harness` block serde cannot express.
///
/// # Errors
/// [`ManifestError`]: `HarnessDuplicateId`, `HarnessSecretLiteral`, `HarnessCommandNotAllowed`
/// or `HarnessInvalid`.
pub fn check_harness(h: &Harness) -> Result<(), ManifestError> {
    unique("steps", h.steps.iter().map(|x| x.id.clone()))?;
    unique("repository", h.repository.iter().map(|x| x.key.clone()))?;
    unique("credentials", h.credentials.iter().map(|x| x.id.clone()))?;
    unique("onboarding", h.onboarding.iter().map(|x| x.id.clone()))?;
    unique("egress", h.egress.iter().map(|x| x.host.clone()))?;
    unique("mcp_servers", h.mcp_servers.iter().map(|x| x.id.clone()))?;
    unique(
        "hooks",
        h.hooks.iter().map(|x| format!("{} {}", x.event, x.command)),
    )?;
    // One entry per architecture: an id may repeat with different `arch` values, and an entry
    // without `arch` (any architecture) clashes with every other entry of its id.
    for (i, t) in h.tools.iter().enumerate() {
        if h.tools[..i]
            .iter()
            .any(|o| o.id == t.id && (o.arch.is_none() || t.arch.is_none() || o.arch == t.arch))
        {
            return Err(ManifestError::HarnessDuplicateId {
                collection: "tools",
                id: t.id.clone(),
            });
        }
    }

    for (i, k) in h.repository.iter().enumerate() {
        if !valid_key(&k.key) || k.key.len() > 63 {
            return Err(hbad(
                format!("/harness/repository/{i}/key"),
                "use lower-case letters, digits, '-' and '_'",
            ));
        }
    }
    for (i, c) in h.credentials.iter().enumerate() {
        let base = format!("/harness/credentials/{i}");
        check_id(format!("{base}/id"), &c.id)?;
        if c.label.trim().is_empty() {
            return Err(hbad(format!("{base}/label"), "must not be empty"));
        }
        for (name, field) in &c.env {
            if !valid_env_name(name, true) || field.trim().is_empty() {
                return Err(hbad(
                    format!("{base}/env/{name}"),
                    "use an upper-case variable name and a non-empty field",
                ));
            }
        }
        if let Some(p) = &c.provider {
            check_id(format!("{base}/provider"), p)?;
        }
    }
    let has_credential = |id: &str| h.credentials.iter().any(|c| c.id == id);
    for (i, o) in h.onboarding.iter().enumerate() {
        let base = format!("/harness/onboarding/{i}");
        check_id(format!("{base}/id"), &o.id)?;
        if o.title.trim().is_empty() {
            return Err(hbad(format!("{base}/title"), "must not be empty"));
        }
        if let Some(c) = &o.credential
            && !has_credential(c)
        {
            return Err(hbad(
                format!("{base}/credential"),
                format!("no credential {c:?} in harness.credentials"),
            ));
        }
    }
    for (i, e) in h.egress.iter().enumerate() {
        let base = format!("/harness/egress/{i}");
        if !valid_host(&e.host) {
            return Err(hbad(
                format!("{base}/host"),
                "use a DNS name, with at most one leading `*.`",
            ));
        }
        if let Some(c) = &e.credential
            && !has_credential(c)
        {
            return Err(hbad(
                format!("{base}/credential"),
                format!("no credential {c:?} in harness.credentials"),
            ));
        }
    }
    for (i, s) in h.mcp_servers.iter().enumerate() {
        check_mcp_server(
            &format!("/harness/mcp_servers/{i}"),
            s,
            Some(&h.credentials),
        )?;
    }
    for (i, hook) in h.hooks.iter().enumerate() {
        check_hook(&format!("/harness/hooks/{i}"), hook)?;
    }
    for (i, s) in h.steps.iter().enumerate() {
        let base = format!("/harness/steps/{i}");
        check_id(format!("{base}/id"), &s.id)?;
        if s.title.trim().is_empty() {
            return Err(hbad(format!("{base}/title"), "must not be empty"));
        }
        if !(1..=600).contains(&s.timeout_secs) {
            return Err(hbad(format!("{base}/timeout_secs"), "use 1 to 600 seconds"));
        }
        match &s.run {
            StepRun::Builtin { builtin } if builtin.trim().is_empty() => {
                return Err(hbad(format!("{base}/run/builtin"), "must not be empty"));
            }
            StepRun::Argv { argv } if argv.is_empty() || argv.iter().any(String::is_empty) => {
                return Err(hbad(
                    format!("{base}/run/argv"),
                    "use a program and non-empty arguments",
                ));
            }
            _ => {}
        }
        if let Some(w) = &s.when
            && !h.repository.iter().any(|k| k.key == w.repository_key)
        {
            return Err(hbad(
                format!("{base}/when/repository_key"),
                format!("no key {:?} in harness.repository", w.repository_key),
            ));
        }
    }
    for (i, t) in h.tools.iter().enumerate() {
        check_tool(&format!("/harness/tools/{i}"), t)?;
    }
    Ok(())
}
