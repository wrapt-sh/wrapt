//! Plugin harnesses as the binding delivers them (PL6, ADR-0115 section 7).
//!
//! * [`HarnessSource`] is the port Threads reads: the harness content that applies to a thread
//!   now (`applicable`, used once, when the first binding pins it) and the content of a pinned
//!   version (`pinned`, used by every later binding, so a resume delivers what the thread started
//!   with, amendment A9). [`RegistryHarness`] implements it over the plugins service's
//!   [`ContentRegistry`]; [`no_harness`] answers nothing.
//! * [`binding_of`] turns a validated [`ContentBundle`] into the secret-free [`BindingHarness`].
//! * [`step_key`] and [`declares_step`] name and check the step keys harness steps report under.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::Ctx;
use wrapt_plugins_api::{ContentBundle, ContentFilter, ContentRegistry};
use wrapt_threads_api::ThreadsError;
use wrapt_threads_api::internal::{
    BindingAgentConfig, BindingHarness, BindingHarnessSkill, BindingHook, BindingMcpServer,
    BindingRepositoryKey, BindingStep,
};

/// The plugin kinds whose content reaches threads: a harness and a skill pack (its skills are
/// delivered like a harness's skills).
pub const DELIVERED_KINDS: &[&str] = &["harness", "skill-pack"];

/// Where Threads reads plugin harness content from.
#[async_trait]
pub trait HarnessSource: Send + Sync {
    /// The enabled, non-shadowed harness bundles that apply to a thread of `project` right now.
    /// Called when a thread's first binding is built; the answer is pinned.
    ///
    /// # Errors
    /// `Unavailable` when the registry cannot answer.
    async fn applicable(
        &self,
        cx: &Ctx,
        project: Option<Uuid>,
    ) -> Result<Vec<ContentBundle>, ThreadsError>;

    /// The content of `plugin` at `version`, `None` when it is gone (purged).
    ///
    /// # Errors
    /// `Unavailable` when the registry cannot answer.
    async fn pinned(
        &self,
        cx: &Ctx,
        plugin: &str,
        version: &str,
    ) -> Result<Option<ContentBundle>, ThreadsError>;
}

struct NoHarness;

#[async_trait]
impl HarnessSource for NoHarness {
    async fn applicable(
        &self,
        _cx: &Ctx,
        _project: Option<Uuid>,
    ) -> Result<Vec<ContentBundle>, ThreadsError> {
        Ok(Vec::new())
    }

    async fn pinned(
        &self,
        _cx: &Ctx,
        _plugin: &str,
        _version: &str,
    ) -> Result<Option<ContentBundle>, ThreadsError> {
        Ok(None)
    }
}

/// The default [`HarnessSource`]: no plugin content (the plugins service is not part of the
/// build, or in tests that do not exercise harnesses).
#[must_use]
pub fn no_harness() -> Arc<dyn HarnessSource> {
    Arc::new(NoHarness)
}

/// Decides whether a harness plugin applies to a project (ADR-0115: a project picks which
/// harnesses apply; the default is all enabled ones). Arguments: the plugin id and the thread's
/// platform project, if any.
pub type ProjectFilter = Arc<dyn Fn(&str, Option<Uuid>) -> bool + Send + Sync>;

/// A [`HarnessSource`] over the plugins service's content registry.
#[derive(Clone)]
pub struct RegistryHarness {
    registry: Arc<dyn ContentRegistry>,
    applies: ProjectFilter,
}

impl RegistryHarness {
    /// Every enabled harness applies to every project (the ADR-0115 default).
    #[must_use]
    pub fn new(registry: Arc<dyn ContentRegistry>) -> Self {
        Self {
            registry,
            applies: Arc::new(|_, _| true),
        }
    }

    /// Narrows which harness applies to which project.
    #[must_use]
    pub fn with_project_filter(mut self, applies: ProjectFilter) -> Self {
        self.applies = applies;
        self
    }
}

fn unavailable(e: &wrapt_plugins_api::PluginsError) -> ThreadsError {
    tracing::error!(error = %e, "the plugin content registry failed");
    ThreadsError::Unavailable
}

#[async_trait]
impl HarnessSource for RegistryHarness {
    async fn applicable(
        &self,
        cx: &Ctx,
        project: Option<Uuid>,
    ) -> Result<Vec<ContentBundle>, ThreadsError> {
        // The default filter leaves shadowed bundles out: the core wins for those.
        let all = self
            .registry
            .bundles(cx, &ContentFilter::default())
            .await
            .map_err(|e| unavailable(&e))?;
        Ok(all
            .into_iter()
            .filter(|b| {
                !b.shadowed
                    && DELIVERED_KINDS.contains(&b.kind.as_str())
                    && (self.applies)(&b.plugin_id, project)
            })
            .collect())
    }

    async fn pinned(
        &self,
        cx: &Ctx,
        plugin: &str,
        version: &str,
    ) -> Result<Option<ContentBundle>, ThreadsError> {
        self.registry
            .bundle_at(cx, plugin, version)
            .await
            .map_err(|e| unavailable(&e))
    }
}

/// The key a harness step reports under: `<plugin>.<id>`.
#[must_use]
pub fn step_key(plugin: &str, id: &str) -> String {
    format!("{plugin}.{id}")
}

/// Whether `key` is `<plugin>.<id>` of a step the harness binding declares.
#[must_use]
pub fn declares_step(harnesses: &[BindingHarness], key: &str) -> bool {
    harnesses
        .iter()
        .any(|h| h.steps.iter().any(|s| step_key(&h.plugin, &s.id) == key))
}

/// The deliverable form of a bundle: validated pieces mapped to the wire, nothing else. A piece
/// that does not parse (the SDK validated it, so this is a version skew) is left out and logged.
#[must_use]
pub fn binding_of(bundle: &ContentBundle) -> BindingHarness {
    let p = &bundle.pieces;
    let harness = p.harness.as_ref();
    let list = |key: &str| -> Vec<serde_json::Value> {
        harness
            .and_then(|h| h.get(key))
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
    };
    BindingHarness {
        plugin: bundle.plugin_id.clone(),
        version: bundle.version.clone(),
        digest: bundle.sha256.clone(),
        skills: p
            .skills
            .iter()
            .map(|s| BindingHarnessSkill {
                name: s.name.clone(),
                digest: s.digest.clone(),
                size: i64::try_from(s.size).unwrap_or(i64::MAX),
            })
            .collect(),
        agent_config: p
            .agent_config
            .iter()
            .map(|a| BindingAgentConfig {
                name: a.path.rsplit('/').next().unwrap_or(&a.path).to_owned(),
                markdown: a.markdown.clone(),
            })
            .collect(),
        settings: p.settings.as_ref().map(|s| s.value.clone()),
        mcp_servers: p
            .mcp_servers
            .iter()
            .filter_map(|m| {
                serde_json::from_value::<BindingMcpServer>(m.server.clone())
                    .map_err(|_| {
                        tracing::warn!(plugin = %bundle.plugin_id, "an MCP server does not parse; it is left out");
                    })
                    .ok()
            })
            .collect(),
        hooks: p
            .hooks
            .iter()
            .map(|h| BindingHook {
                event: h.event.clone(),
                command: h.command.clone(),
            })
            .collect(),
        steps: list("steps")
            .into_iter()
            .filter_map(|v| {
                serde_json::from_value::<BindingStep>(v)
                    .map_err(|_| {
                        tracing::warn!(plugin = %bundle.plugin_id, "a step does not parse; it is left out");
                    })
                    .ok()
            })
            .collect(),
        repository: list("repository")
            .into_iter()
            .filter_map(|v| serde_json::from_value::<BindingRepositoryKey>(v).ok())
            .collect(),
        egress: list("egress")
            .iter()
            .filter_map(|v| v.get("host").and_then(|h| h.as_str()).map(str::to_owned))
            .collect(),
    }
}

/// Whether a binding harness brings anything threadd must do.
#[must_use]
pub fn has_content(h: &BindingHarness) -> bool {
    !(h.skills.is_empty()
        && h.agent_config.is_empty()
        && h.settings.is_none()
        && h.mcp_servers.is_empty()
        && h.hooks.is_empty()
        && h.steps.is_empty()
        && h.repository.is_empty()
        && h.egress.is_empty())
}

/// One person-level credential a harness declares and an existing provider satisfies
/// (`harness.credentials[]`, ADR-0115 section 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialDecl {
    /// The id inside the harness.
    pub id: String,
    /// The label shown when the person has no connection.
    pub label: String,
    /// The provider whose connection satisfies it.
    pub provider: String,
    /// Environment variable name to credential field.
    pub env: std::collections::BTreeMap<String, String>,
}

/// The credentials a bundle declares that Threads can deliver: person-level ones with a provider.
/// Organisation-level credentials and credentials no provider satisfies are not a person's to
/// deliver here; entries that do not parse are left out (a version skew, as for the other pieces).
#[must_use]
pub fn credential_decls(bundle: &ContentBundle) -> Vec<CredentialDecl> {
    #[derive(serde::Deserialize)]
    struct Raw {
        id: String,
        #[serde(default)]
        label: String,
        #[serde(default)]
        level: String,
        #[serde(default)]
        provider: Option<String>,
        #[serde(default)]
        env: std::collections::BTreeMap<String, String>,
    }
    bundle
        .pieces
        .harness
        .as_ref()
        .and_then(|h| h.get("credentials"))
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|v| serde_json::from_value::<Raw>(v.clone()).ok())
        .filter(|r| r.level == "person")
        .filter_map(|r| {
            Some(CredentialDecl {
                label: if r.label.is_empty() {
                    r.id.clone()
                } else {
                    r.label
                },
                id: r.id,
                provider: r.provider.filter(|p| !p.is_empty())?,
                env: r.env,
            })
        })
        .collect()
}
