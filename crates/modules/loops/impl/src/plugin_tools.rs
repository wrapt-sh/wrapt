//! Plugin tools in loop definitions (PL8-4, ADR-0115): the catalog of what the installed, enabled
//! service plugins offer, the checks a save and a publish make against it, and the run's check
//! that what the version names is still there.
//!
//! A reference is `<plugin id>.<tool>`, the gateway's doc name. The catalog is fallible: a
//! lookup that fails is not an absence.

use std::sync::Arc;

use async_trait::async_trait;
use uuid::Uuid;
use wrapt_core::principal::{DataClass, ModuleOff, Principal, Scope, ScopeLevel};
use wrapt_core::{Ctx, FieldError};
use wrapt_loops_api::{LoopDefinition, PluginToolAccess};

use crate::definition::{PluginRefKind, plugin_refs};
use crate::engine::RunError;
use crate::engine::grant;

/// One tool of an enabled service plugin, as the catalog knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogTool {
    /// The doc name `<plugin id>.<tool>`.
    pub name: String,
    /// The plugin id.
    pub plugin: String,
    /// The plugin's display name.
    pub plugin_name: String,
    /// A short title.
    pub title: String,
    /// What the tool does.
    pub description: String,
    /// Read or write, as the admin approved it.
    pub access: PluginToolAccess,
    /// The scopes a caller must hold (`notes:read`, `plugins:write`, ...).
    pub scopes: Vec<String>,
    /// The data classes a caller must hold.
    pub data_classes: Vec<DataClass>,
}

/// The catalog could not be read (a database failure, not an absence).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("the plugin tool catalog is unavailable: {0}")]
pub struct CatalogError(pub String);

/// Where Loops finds the tools of enabled service plugins. The answer is the same for every
/// caller: names of tools are not secret; a person's access is enforced by the save checks and
/// the gateway at call time.
#[async_trait]
pub trait PluginToolCatalog: Send + Sync {
    /// The tools of the plugins that are installed, enabled and of the service tier, whose
    /// approved manifest lists them, sorted by name.
    ///
    /// # Errors
    /// [`CatalogError`] when the catalog cannot be read.
    async fn tools(&self, cx: &Ctx) -> Result<Vec<CatalogTool>, CatalogError>;
}

/// The catalog of a deployment without service plugins: it offers nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPluginTools;

#[async_trait]
impl PluginToolCatalog for NoPluginTools {
    async fn tools(&self, _cx: &Ctx) -> Result<Vec<CatalogTool>, CatalogError> {
        Ok(Vec::new())
    }
}

impl NoPluginTools {
    /// As the deps field wants it.
    #[must_use]
    pub fn handle() -> Arc<dyn PluginToolCatalog> {
        Arc::new(Self)
    }
}

fn field(pointer: String, code: &str, message: String) -> FieldError {
    FieldError::new(pointer, code, message)
}

fn level_rank(level: ScopeLevel) -> u8 {
    match level {
        ScopeLevel::Read => 0,
        ScopeLevel::Write => 1,
        ScopeLevel::Admin => 2,
    }
}

/// The scopes `tool` needs that the grant the loop would get does not hold, as strings.
fn missing_scopes(tool: &CatalogTool, granted: &[Scope]) -> Vec<String> {
    tool.scopes
        .iter()
        .filter(|raw| match raw.parse::<Scope>() {
            Ok(Scope::Module { module, level }) => !granted.iter().any(|g| {
                matches!(g, Scope::Module { module: m, level: l }
                    if *m == module && level_rank(*l) >= level_rank(level))
            }),
            // A data class is judged with the classes, a project scope has no meaning here.
            Ok(Scope::DataClass(_)) => false,
            Ok(Scope::Project(_)) | Err(_) => true,
        })
        .cloned()
        .collect()
}

/// The classes `tool` needs that a run of `def` by `owner` would not hold.
fn missing_classes(tool: &CatalogTool, owner: &Principal, def: &LoopDefinition) -> Vec<DataClass> {
    let held = grant::run_classes(owner, def);
    tool.data_classes
        .iter()
        .copied()
        .filter(|c| !held.contains(c))
        .collect()
}

/// Why `tool` cannot run in `project` (PL8-5 T1): `modules_off` switches off its plugin, or a
/// module a scope of the tool names (`notes:read` -> `notes`). `None` when it can, and
/// when there is no project to judge.
pub(crate) fn module_off_reason(
    tool: &CatalogTool,
    modules_off: &[ModuleOff],
    project: Option<Uuid>,
) -> Option<String> {
    let project = project?;
    let off = |module: &str| {
        modules_off
            .iter()
            .any(|o| o.project == project && o.module == module)
    };
    if off(&tool.plugin) {
        return Some(format!(
            "the {} plugin is switched off in the loop's project",
            tool.plugin
        ));
    }
    tool.scopes.iter().find_map(|raw| {
        let Ok(Scope::Module { module, .. }) = raw.parse::<Scope>() else {
            return None;
        };
        let module = module.to_string();
        // Every module a scope names counts, not only the default read list (`boards` is
        // switchable and not in it); `plugins` is not a switchable module.
        (module.as_str() != wrapt_plugins_api::MODULE && off(&module))
            .then(|| format!("the {module} module is switched off in the loop's project"))
    })
}

fn names(classes: &[DataClass]) -> String {
    classes
        .iter()
        .map(|c| c.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The problems of the plugin tools `def` names, judged against `tools` (PL8-4 D3). `base` is the
/// pointer of the definition in the request. A reference the catalog does not have is
/// `plugin_tool_unavailable` unless `keep_unavailable`; every other check applies to the ones it
/// has. `owner` is the principal whose classes the run would hold.
pub(crate) fn check(
    def: &LoopDefinition,
    tools: &[CatalogTool],
    owner: &Principal,
    base: &str,
    keep_unavailable: bool,
    project: Option<Uuid>,
) -> Vec<FieldError> {
    let refs = plugin_refs(def);
    if refs.is_empty() {
        return Vec::new();
    }
    // Issued scopes: registering `plugins` makes `plugins:write` parse in this process.
    let granted = grant::scopes(def);
    let mut errors = Vec::new();
    for (kind, name) in refs {
        let pointer = match kind {
            PluginRefKind::Read => format!(
                "{base}/reads/plugin_tools/{}",
                def.reads
                    .plugin_tools
                    .iter()
                    .position(|t| t == name)
                    .unwrap_or(0)
            ),
            PluginRefKind::Write => format!(
                "{base}/writes/{}",
                def.writes.iter().position(|w| w == name).unwrap_or(0)
            ),
        };
        let Some(tool) = tools.iter().find(|t| t.name == name) else {
            if !keep_unavailable {
                errors.push(field(
                    pointer,
                    "plugin_tool_unavailable",
                    format!("{name} is not available: the plugin is not installed, enabled or does not offer it."),
                ));
            }
            continue;
        };
        if let Some(reason) = module_off_reason(tool, &owner.modules_off, project) {
            errors.push(field(
                pointer,
                "plugin_tool_module_off",
                format!("{name} is not available: {reason}."),
            ));
            continue;
        }
        match (kind, tool.access) {
            (PluginRefKind::Read, PluginToolAccess::Write) => {
                errors.push(field(
                    pointer,
                    "plugin_tool_not_read",
                    format!("{name} writes; name it under writes."),
                ));
                continue;
            }
            (PluginRefKind::Write, PluginToolAccess::Read) => {
                errors.push(field(
                    pointer,
                    "plugin_tool_not_write",
                    format!("{name} only reads; name it under reads."),
                ));
                continue;
            }
            _ => {}
        }
        let lacking = missing_scopes(tool, &granted);
        if !lacking.is_empty() {
            errors.push(field(
                pointer.clone(),
                "plugin_tool_scope",
                format!(
                    "{name} needs {}, which this loop would not hold.",
                    lacking.join(", ")
                ),
            ));
        }
        let classes = missing_classes(tool, owner, def);
        if !classes.is_empty() {
            errors.push(field(
                pointer,
                "plugin_tool_class",
                format!(
                    "{name} needs access to {} data, which a run of this loop would not hold.",
                    names(&classes)
                ),
            ));
        }
    }
    errors
}

/// The run's check (PL8-4 D5): everything `def` names is still offered with the declared access,
/// and a run of `owner` holds the classes each needs. A failed lookup is `Store` (the engine
/// retries), never an absence.
///
/// # Errors
/// `Store` when the catalog fails; `ExecutorError("plugin_tool_unavailable: ...")` for a tool
/// that is gone or changed access; `ExecutorError("plugin_tool_class: ...")` for a missing class.
pub(crate) async fn ensure(
    catalog: &dyn PluginToolCatalog,
    cx: &Ctx,
    def: &LoopDefinition,
    owner: &Principal,
    project: Option<Uuid>,
) -> Result<(), RunError> {
    let refs = plugin_refs(def);
    if refs.is_empty() {
        return Ok(());
    }
    let tools = catalog.tools(cx).await.map_err(|e| {
        tracing::error!(error = %e, "loops plugin tool catalog failed");
        RunError::Store("the plugin tool catalog is unavailable".to_owned())
    })?;
    for (kind, name) in refs {
        let Some(tool) = tools.iter().find(|t| t.name == name) else {
            return Err(RunError::ExecutorError(format!(
                "plugin_tool_unavailable: {name}: the plugin is not installed or enabled, or no longer offers the tool."
            )));
        };
        if let Some(reason) = module_off_reason(tool, &owner.modules_off, project) {
            return Err(RunError::ExecutorError(format!(
                "plugin_tool_unavailable: {name}: {reason}."
            )));
        }
        let wanted = match kind {
            PluginRefKind::Read => PluginToolAccess::Read,
            PluginRefKind::Write => PluginToolAccess::Write,
        };
        if tool.access != wanted {
            return Err(RunError::ExecutorError(format!(
                "plugin_tool_unavailable: {name}: the tool changed from what the version declares."
            )));
        }
        let classes = missing_classes(tool, owner, def);
        if !classes.is_empty() {
            return Err(RunError::ExecutorError(format!(
                "plugin_tool_class: {name}: the run would not hold {} data.",
                names(&classes)
            )));
        }
    }
    Ok(())
}

/// The doc names the definition declares.
pub(crate) fn declared(def: &LoopDefinition) -> Vec<&str> {
    plugin_refs(def).into_iter().map(|(_, n)| n).collect()
}

/// The agent step's check (PL8-4 D5), made after the toolbelt is built: every plugin tool the
/// version names is in the list the run's principal sees and the live principal holds the
/// classes it needs, because the gateway leaves class checks to the call.
///
/// The gateway turns a failed lookup into an empty list, so a missing entry is not yet an
/// absence: the fallible catalog is asked again. A tool it no longer offers, or one hidden by the
/// plugin being switched off in the loop's `project`, fails the run with its reason; a tool it
/// still offers means the listing was a transient gap, and the step retries.
///
/// # Errors
/// `Store` when the catalog fails or the listing is a gap; `ExecutorError(
/// "plugin_tool_unavailable: ...")` or `ExecutorError("plugin_tool_class: ...")`.
pub(crate) async fn ensure_in_belt(
    catalog: &dyn PluginToolCatalog,
    cx: &Ctx,
    def: &LoopDefinition,
    offered: &[wrapt_mcp_api::ToolInfo],
    principal: &Principal,
    project: Option<uuid::Uuid>,
) -> Result<(), RunError> {
    let mut listed: Option<Vec<CatalogTool>> = None;
    for name in declared(def) {
        let tool = offered.iter().find(|t| t.name == name);
        ensure_one(
            catalog,
            cx,
            def,
            name,
            tool,
            principal,
            project,
            &mut listed,
        )
        .await?;
    }
    Ok(())
}

/// The check of one declared plugin tool `name` (PL8-4 D5, shared by the agent step and the
/// sandbox gate, PL8-5 D4): `offered` is the tool as the run's principal sees it now, `None` when
/// the listing does not have it. `listed` caches the fallible catalog read across calls of one
/// check.
///
/// The catalog is always read, so a plugin or scope module switched off in `project` (by the
/// catalog tool's scopes) and an access that no longer matches the declaration are caught whether
/// or not the listing still shows the tool. A tool the listing lacks but the catalog still offers
/// is a transient gap (`Store`), unless the plugin is switched off.
///
/// # Errors
/// `Store` when the catalog fails or the listing is a gap; `ExecutorError(
/// "plugin_tool_unavailable: ...")` or `ExecutorError("plugin_tool_class: ...")`.
#[allow(
    clippy::too_many_arguments,
    reason = "one check over the run's collaborators"
)]
pub(crate) async fn ensure_one(
    catalog: &dyn PluginToolCatalog,
    cx: &Ctx,
    def: &LoopDefinition,
    name: &str,
    offered: Option<&wrapt_mcp_api::ToolInfo>,
    principal: &Principal,
    project: Option<Uuid>,
    listed: &mut Option<Vec<CatalogTool>>,
) -> Result<(), RunError> {
    if listed.is_none() {
        *listed = Some(catalog.tools(cx).await.map_err(|e| {
            tracing::error!(error = %e, "loops plugin tool catalog failed");
            RunError::Store("the plugin tool catalog is unavailable".to_owned())
        })?);
    }
    let known = listed.iter().flatten().find(|t| t.name == name);
    let Some(known) = known else {
        return Err(RunError::ExecutorError(format!(
            "plugin_tool_unavailable: {name}: the plugin is not installed or enabled, or no longer offers the tool."
        )));
    };
    if let Some(reason) = module_off_reason(known, &principal.modules_off, project) {
        return Err(RunError::ExecutorError(format!(
            "plugin_tool_unavailable: {name}: {reason}."
        )));
    }
    if !declares_access(def, name, known.access) {
        return Err(RunError::ExecutorError(format!(
            "plugin_tool_unavailable: {name}: the tool changed from what the version declares."
        )));
    }
    let Some(tool) = offered else {
        let plugin = name.split_once('.').map_or(name, |(plugin, _)| plugin);
        let switched_off = principal
            .modules_off
            .iter()
            .any(|o| o.module == plugin && project.is_none_or(|p| o.project == p));
        if switched_off {
            return Err(RunError::ExecutorError(format!(
                "plugin_tool_unavailable: {name}: the tool is not offered to this run (its plugin is switched off or hidden in the loop's project)."
            )));
        }
        return Err(RunError::Store(
            "the tool list of the run is incomplete; retrying".to_owned(),
        ));
    };
    let held = wrapt_authz::effective_classes(principal);
    let missing: Vec<DataClass> = tool
        .data_classes
        .iter()
        .copied()
        .filter(|c| !held.contains(*c))
        .collect();
    if !missing.is_empty() {
        return Err(RunError::ExecutorError(format!(
            "plugin_tool_class: {name}: the run no longer holds {} data.",
            names(&missing)
        )));
    }
    Ok(())
}

/// Whether the catalog's `access` for `name` is the one the definition declares.
fn declares_access(def: &LoopDefinition, name: &str, access: PluginToolAccess) -> bool {
    plugin_refs(def).into_iter().any(|(kind, n)| {
        n == name
            && matches!(
                (kind, access),
                (PluginRefKind::Read, PluginToolAccess::Read)
                    | (PluginRefKind::Write, PluginToolAccess::Write)
            )
    })
}

/// The listing of `GET /api/v1/loops/plugin-tools`: the catalog grouped by plugin, and the
/// classes a run of `caller`'s loop would hold (the caller's, without `secrets`).
pub(crate) fn listing(
    tools: &[CatalogTool],
    caller: &Principal,
) -> wrapt_loops_api::PluginToolListing {
    use wrapt_loops_api::{PluginToolGroup, PluginToolInfo, PluginToolListing};
    let held = wrapt_authz::effective_classes(caller);
    let held_classes = DataClass::ALL
        .iter()
        .copied()
        .filter(|c| held.contains(*c) && *c != DataClass::Secrets)
        .map(|c| c.as_str().to_owned())
        .collect();
    let mut groups: Vec<PluginToolGroup> = Vec::new();
    let mut sorted: Vec<&CatalogTool> = tools.iter().collect();
    sorted.sort_by(|a, b| (&a.plugin, &a.name).cmp(&(&b.plugin, &b.name)));
    for tool in sorted {
        let info = PluginToolInfo {
            name: tool.name.clone(),
            title: tool.title.clone(),
            description: tool.description.clone(),
            access: tool.access,
            scopes: tool.scopes.clone(),
            data_classes: tool
                .data_classes
                .iter()
                .map(|c| c.as_str().to_owned())
                .collect(),
        };
        match groups.last_mut() {
            Some(group) if group.plugin == tool.plugin => group.tools.push(info),
            _ => groups.push(PluginToolGroup {
                plugin: tool.plugin.clone(),
                name: tool.plugin_name.clone(),
                tools: vec![info],
            }),
        }
    }
    PluginToolListing {
        held_classes,
        groups,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(scopes: &[&str]) -> CatalogTool {
        CatalogTool {
            name: "acme-sync.lookup".to_owned(),
            plugin: "acme-sync".to_owned(),
            plugin_name: "Acme Sync".to_owned(),
            title: "lookup".to_owned(),
            description: String::new(),
            access: PluginToolAccess::Read,
            scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
            data_classes: Vec::new(),
        }
    }

    fn off(module: &str, project: Uuid) -> ModuleOff {
        ModuleOff {
            module: module.to_owned(),
            project,
        }
    }

    #[test]
    fn a_boards_scope_that_is_off_gives_a_reason() {
        // `boards` is a switchable module that is not in the default read list.
        let p = Uuid::now_v7();
        assert!(module_off_reason(&tool(&["boards:read"]), &[off("boards", p)], Some(p)).is_some());
        assert!(module_off_reason(&tool(&["crm:write"]), &[off("crm", p)], Some(p)).is_some());
    }

    #[test]
    fn the_plugin_or_a_company_module_scope_that_is_off_gives_a_reason() {
        let p = Uuid::now_v7();
        let other = Uuid::now_v7();
        assert!(module_off_reason(&tool(&[]), &[off("acme-sync", p)], Some(p)).is_some());
        assert!(module_off_reason(&tool(&["notes:read"]), &[off("notes", p)], Some(p)).is_some());
        // Another project, no project, nothing off, and non-module scopes are not reasons.
        assert!(module_off_reason(&tool(&[]), &[off("acme-sync", other)], Some(p)).is_none());
        assert!(module_off_reason(&tool(&[]), &[off("acme-sync", p)], None).is_none());
        assert!(module_off_reason(&tool(&["notes:read"]), &[], Some(p)).is_none());
        assert!(
            module_off_reason(
                &tool(&["plugins:write", "dc:crm.pii"]),
                &[off("plugins", p)],
                Some(p)
            )
            .is_none()
        );
    }
}
