//! The content registry contract (PL6, ADR-0115 section 7): what the validated content of
//! enabled content-tier plugins holds, who is told when it changes, and what the core never lets a
//! harness replace.
//!
//! * [`ContentRegistry`]: the answers (`bundles`, `bundle`), read from the installed versions on
//!   every call, so a disabled, removed or purged plugin disappears at once;
//! * [`ContentSink`]: kind-specific registration fan-out, told after every change;
//! * [`TemplateValidator`]: the semantic check of loop templates the installer runs before it
//!   publishes (the plugins service cannot depend on Loops);
//! * [`CoreInputs`]: what wins over a harness.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use wrapt_core::Ctx;

use crate::dto::PluginState;
use crate::error::PluginsError;

/// The names the core owns, so that a piece of another harness with the same id is dropped (the
/// core wins). Filled by the composition root; the default is empty (nothing is shadowed).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreInputs {
    /// Ids of the core's thread steps.
    pub step_ids: Vec<String>,
    /// Ids of the core's credentials.
    pub credential_ids: Vec<String>,
    /// Ids of the core's onboarding items.
    pub onboarding_ids: Vec<String>,
    /// Names of the built-in skills.
    pub skill_names: Vec<String>,
    /// Providers an existing integration satisfies (a credential naming another is unmet).
    pub satisfied_providers: Vec<String>,
}

/// One file of a skill.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillFilePiece {
    /// Path inside the skill folder.
    pub path: String,
    /// The file has an execute bit.
    pub executable: bool,
    /// UTF-8 text.
    pub content: String,
}

/// A validated skill folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SkillPiece {
    /// The skill name.
    pub name: String,
    /// The folder, plugin-relative.
    pub dir: String,
    /// The frontmatter description.
    pub description: String,
    /// The canonical digest (ADR-0094), lower-case hex.
    pub digest: String,
    /// Total bytes.
    pub size: u64,
    /// The files, sorted by path.
    pub files: Vec<SkillFilePiece>,
}

/// A validated token file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TokenPiece {
    /// Plugin-relative path.
    pub path: String,
    /// `(--name, value)` pairs in file order.
    pub declarations: Vec<TokenDeclaration>,
    /// The file text.
    pub source: String,
}

/// One custom property of a token file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TokenDeclaration {
    /// The property name, `--name`.
    pub name: String,
    /// Its value.
    pub value: String,
}

/// An agent-config Markdown file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AgentConfigPiece {
    /// Plugin-relative path.
    pub path: String,
    /// The Markdown.
    pub markdown: String,
}

/// The `managed-settings.json` fragment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SettingsPiece {
    /// Plugin-relative path.
    pub path: String,
    /// The parsed object (`hooks` and `env` only).
    pub value: serde_json::Value,
}

/// A hook and where it was declared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct HookPiece {
    /// `wrapt-plugin.json` or the file.
    pub origin: String,
    /// The Claude event.
    pub event: String,
    /// The shell command.
    pub command: String,
}

/// An MCP server and where it was declared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct McpServerPiece {
    /// `wrapt-plugin.json` or the file.
    pub origin: String,
    /// The server as declared (`id`, `command` or `url`, `args`, `env`).
    pub server: serde_json::Value,
}

/// A template file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct TemplatePiece {
    /// Plugin-relative path.
    pub path: String,
    /// The text.
    pub source: String,
}

/// Everything a plugin's content holds, validated.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ContentPieces {
    /// Skill folders.
    pub skills: Vec<SkillPiece>,
    /// Token files.
    pub tokens: Vec<TokenPiece>,
    /// Agent-config files.
    pub agent_config: Vec<AgentConfigPiece>,
    /// The settings fragment.
    pub settings: Option<SettingsPiece>,
    /// Hooks from the manifest block and the hook files.
    pub hooks: Vec<HookPiece>,
    /// MCP servers from the manifest block and MCP files.
    pub mcp_servers: Vec<McpServerPiece>,
    /// Templates other than loop templates.
    pub templates: Vec<TemplatePiece>,
    /// Loop templates (TOML).
    pub loop_templates: Vec<TemplatePiece>,
    /// The manifest's `harness` block, as the core may use it (pieces the core owns removed).
    pub harness: Option<serde_json::Value>,
}

/// A piece dropped because the core owns that id.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DroppedPiece {
    /// `step`, `credential`, `onboarding` or `skill`.
    pub kind: String,
    /// The id or name.
    pub id: String,
}

/// A requirement nothing satisfies yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct UnmetRequirement {
    /// `credential`.
    pub kind: String,
    /// The requirement's id.
    pub id: String,
    /// Why it is unmet.
    pub reason: String,
}

/// One content plugin's registered content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ContentBundle {
    /// The plugin id.
    pub plugin_id: String,
    /// The installed version.
    pub version: String,
    /// The content hash of the installed version.
    pub sha256: String,
    /// `harness`, `skill-pack`, `template-pack`, `skin`, ...
    pub kind: String,
    /// The plugin's state; the registry answers only for enabled plugins.
    pub state: PluginState,
    /// Always `false` since OS7d-1: the core no longer shadows any harness. Kept so the wire
    /// shape does not change.
    pub shadowed: bool,
    /// The validated pieces.
    pub pieces: ContentPieces,
    /// Pieces dropped because the core owns the id.
    pub dropped: Vec<DroppedPiece>,
    /// Requirements nothing satisfies.
    pub unmet: Vec<UnmetRequirement>,
}

/// What `bundles` is asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContentFilter {
    /// Only plugins of this kind.
    pub kind: Option<String>,
    /// Also shadowed bundles (for display); delivery paths leave it `false`.
    pub include_shadowed: bool,
}

/// The validated content of enabled content-tier plugins. No tables: it is read from the
/// installed version's manifest and the content-addressed store on every call.
#[wrapt_core::contract]
#[async_trait]
pub trait ContentRegistry: Send + Sync {
    /// The bundles of the enabled content plugins, by plugin id; shadowed ones only on request.
    /// A plugin whose files can no longer be read or validated is left out and logged.
    ///
    /// # Errors
    /// `Unavailable`, `Internal`.
    async fn bundles(
        &self,
        cx: &Ctx,
        filter: &ContentFilter,
    ) -> Result<Vec<ContentBundle>, PluginsError>;

    /// The bundle of one enabled content plugin, `None` when it is not installed, not content
    /// or not enabled.
    ///
    /// # Errors
    /// `Unavailable`, `Internal`.
    async fn bundle(
        &self,
        cx: &Ctx,
        plugin_id: &str,
    ) -> Result<Option<ContentBundle>, PluginsError>;

    /// The content of one installed `version` of a content plugin, whatever the plugin's state
    /// but purged: what a thread that pinned that version (PL6, amendment A9) is served. Older
    /// versions answer while their by-hash directory exists (an upgrade keeps it). `None` when
    /// the plugin, the version or its files are gone (a purge). The bundle's `state` is the
    /// plugin's current one, so a caller that delivers a pin does not look at it.
    ///
    /// # Errors
    /// `Unavailable`, `Internal`.
    async fn bundle_at(
        &self,
        cx: &Ctx,
        plugin_id: &str,
        version: &str,
    ) -> Result<Option<ContentBundle>, PluginsError>;
}

/// Told after the content of a plugin changed: installed, upgraded, enabled (`Some`), or
/// disabled, removed, purged, shadowed (`None`). A sink registers or unregisters the plugin's
/// pieces for its kind and must be idempotent; a failure is logged and never fails the change.
#[wrapt_core::contract]
pub trait ContentSink: Send + Sync {
    /// The plugin's content now, or `None` when nothing of it is registered any more.
    fn on_change(&self, plugin_id: &str, bundle: Option<&ContentBundle>);
}

/// The semantic validation of a loop template (the Loops crate owns the rules). The installer
/// runs it before it publishes a plugin whose content has loop templates.
#[wrapt_core::contract]
pub trait TemplateValidator: Send + Sync {
    /// Checks one template source.
    ///
    /// # Errors
    /// A message that names the rule, never the content.
    fn validate(&self, source: &str) -> Result<(), String>;

    /// Checks the sources of one plugin as a collection, after each passed [`validate`](Self::validate):
    /// the rules that span templates, such as an id used twice. The default accepts any
    /// collection.
    ///
    /// # Errors
    /// A message that names the rule, never the content.
    fn validate_all(&self, _sources: &[String]) -> Result<(), String> {
        Ok(())
    }
}
