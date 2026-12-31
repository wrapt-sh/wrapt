//! The tool registry (plan D10): validated at build time, compiled once, read-only afterwards.

use std::collections::{BTreeSet, HashMap};

use serde_json::{Map, Value};
use wrapt_core::principal::{DataClass, ModuleName, Scope, ScopeLevel};
use wrapt_mcp_api::{Access, ToolSpec, Toolset, wire_name};

/// The longest wire name (ADR-0012 item 3).
pub const MAX_WIRE_NAME_CHARS: usize = 48;
/// The longest description, in characters (ADR-0012 item 2).
pub const MAX_DESCRIPTION_CHARS: usize = 1_000;
/// The most tools in one toolset (ADR-0012 item 4, OR-28).
pub const MAX_TOOLS_PER_TOOLSET: usize = 8;
/// The prefixes of the core (platform) tools.
pub const CORE_PREFIXES: &[&str] = &["wrapt", "search", "activity", "links", "plugins"];

/// Why a set of tools was refused. Every variant names the tool or toolset.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RegistryError {
    /// The doc name is not `module.verb_noun`.
    #[error("tool `{tool}`: the name must match ^[a-z][a-z0-9]*\\.[a-z][a-z0-9_]*$")]
    BadName {
        /// The tool.
        tool: String,
    },
    /// The wire name is over 48 characters.
    #[error("tool `{tool}`: the wire name has {len} characters, at most 48 are allowed")]
    NameTooLong {
        /// The tool.
        tool: String,
        /// The length of the wire name.
        len: usize,
    },
    /// Two tools share a name.
    #[error("tool `{tool}` is registered twice")]
    Duplicate {
        /// The tool.
        tool: String,
    },
    /// The name's prefix is not the toolset's module (or a core prefix for `core`).
    #[error("tool `{tool}`: the prefix must be {expected}")]
    WrongPrefix {
        /// The tool.
        tool: String,
        /// What was expected.
        expected: String,
    },
    /// The title is empty.
    #[error("tool `{tool}`: the title is empty")]
    EmptyTitle {
        /// The tool.
        tool: String,
    },
    /// The description is empty.
    #[error("tool `{tool}`: the description is empty")]
    EmptyDescription {
        /// The tool.
        tool: String,
    },
    /// The description is over 1,000 characters.
    #[error("tool `{tool}`: the description has {chars} characters, at most 1000 are allowed")]
    DescriptionTooLong {
        /// The tool.
        tool: String,
        /// Its length in characters.
        chars: usize,
    },
    /// A toolset holds more than eight tools.
    #[error("toolset `{toolset}` holds {count} tools, at most 8 are allowed")]
    TooManyTools {
        /// The toolset id.
        toolset: &'static str,
        /// How many tools it holds.
        count: usize,
    },
    /// A read tool in a `<module>-write` toolset.
    #[error("tool `{tool}`: a read tool does not belong in the write toolset `{toolset}`")]
    ReadInWriteToolset {
        /// The tool.
        tool: String,
        /// The toolset id.
        toolset: &'static str,
    },
    /// A write or outbound tool in a toolset that holds reads only.
    #[error("tool `{tool}`: the toolset `{toolset}` holds read tools only")]
    WriteInReadToolset {
        /// The tool.
        tool: String,
        /// The toolset id.
        toolset: &'static str,
    },
    /// A scope string that does not parse.
    #[error("tool `{tool}`: invalid scope `{scope}`")]
    BadScope {
        /// The tool.
        tool: String,
        /// The scope string.
        scope: String,
    },
    /// A module tool without a scope of its module.
    #[error(
        "tool `{tool}`: it needs a `{module}:read`, `{module}:write` or `{module}:admin` scope"
    )]
    MissingModuleScope {
        /// The tool.
        tool: String,
        /// The module.
        module: &'static str,
    },
    /// A write tool without `<module>:write`.
    #[error("tool `{tool}`: a write tool needs the scope `{scope}`")]
    MissingWriteScope {
        /// The tool.
        tool: String,
        /// The scope it needs.
        scope: String,
    },
    /// A write tool whose input schema lacks the write arguments.
    #[error("tool `{tool}`: the input schema of a write tool {reason}")]
    BadWriteInput {
        /// The tool.
        tool: String,
        /// What is wrong.
        reason: &'static str,
    },
    /// An outbound tool without `external_channel`.
    #[error("tool `{tool}`: an outbound tool must set external_channel")]
    OutboundNotExternal {
        /// The tool.
        tool: String,
    },
    /// A schema that is not an object schema or does not compile.
    #[error("tool `{tool}`: the {which} schema is invalid: {reason}")]
    BadSchema {
        /// The tool.
        tool: String,
        /// `input` or `output`.
        which: &'static str,
        /// What is wrong.
        reason: String,
    },
}

/// A tool that passed validation, with what the gateway computed once.
pub struct RegisteredTool {
    spec: ToolSpec,
    wire: String,
    input: Map<String, Value>,
    output: Map<String, Value>,
    input_validator: jsonschema::Validator,
    output_validator: jsonschema::Validator,
    module_scopes: Vec<(ModuleName, ScopeLevel)>,
    classes: Vec<DataClass>,
    write_scope: Option<Scope>,
}

impl RegisteredTool {
    /// The spec as the module declared it.
    #[must_use]
    pub const fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    /// The wire name (`tasks_search`).
    #[must_use]
    pub fn wire_name(&self) -> &str {
        &self.wire
    }

    /// The input schema as JSON.
    #[must_use]
    pub const fn input_schema(&self) -> &Map<String, Value> {
        &self.input
    }

    /// The output schema as JSON.
    #[must_use]
    pub const fn output_schema(&self) -> &Map<String, Value> {
        &self.output
    }

    /// The compiled input validator.
    #[must_use]
    pub const fn input_validator(&self) -> &jsonschema::Validator {
        &self.input_validator
    }

    /// The compiled output validator (for tests and tooling; calls do not validate outputs).
    #[must_use]
    pub const fn output_validator(&self) -> &jsonschema::Validator {
        &self.output_validator
    }

    /// The module scopes the caller must hold to see the tool.
    #[must_use]
    pub fn module_scopes(&self) -> &[(ModuleName, ScopeLevel)] {
        &self.module_scopes
    }

    /// The data classes a call needs: `data_classes` plus the `dc:` scopes.
    #[must_use]
    pub fn required_classes(&self) -> &[DataClass] {
        &self.classes
    }

    /// For write and outbound tools, `<module>:write`: the scope their policy is keyed on.
    #[must_use]
    pub const fn write_scope(&self) -> Option<Scope> {
        self.write_scope
    }

    /// Whether a call changes something or goes outside.
    #[must_use]
    pub fn is_write(&self) -> bool {
        self.spec.access != Access::Read
    }
}

impl std::fmt::Debug for RegisteredTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisteredTool")
            .field("name", &self.spec.name)
            .finish_non_exhaustive()
    }
}

/// The pre-rename wire names of the two core tools and the tools they became (ADR-0113,
/// ADR-0124). They are accepted by `tools/call` and are never listed; removed in WR3.
const LEGACY_ALIASES: [(&str, &str); 4] = [
    ("workplace_whoami", "wrapt_whoami"), // legacy (ADR-0124): removed in WR3
    ("workplace_get", "wrapt_get"),       // legacy (ADR-0124): removed in WR3
    ("harness_whoami", "wrapt_whoami"),
    ("harness_get", "wrapt_get"),
];

/// The listing sorts the core `wrapt.*` tools where the old names sorted before the rename, so
/// `tools/list` keeps its order for clients (ADR-0113).
fn listing_key(name: &str) -> String {
    name.strip_prefix("wrapt.")
        .map_or_else(|| name.to_owned(), |rest| format!("harness.{rest}"))
}

fn legacy_alias(wire_name: &str) -> Option<&'static str> {
    LEGACY_ALIASES
        .iter()
        .find(|(old, _)| *old == wire_name)
        .map(|(_, new)| *new)
}

/// The validated tools, in listing order (toolset order, then name).
pub struct ToolRegistry {
    tools: Vec<RegisteredTool>,
    by_wire: HashMap<String, usize>,
    gate: std::sync::OnceLock<ToolGate>,
    /// Knows the tools of plugins this server does not have.
    not_installed: std::sync::OnceLock<NotInstalled>,
    /// Admits write calls and holds them (the move's admission barrier, OV4f D2 step 5).
    write_gate: std::sync::OnceLock<WriteGate>,
    /// Where proxied tools of service plugins come from (PL8 D6); added after the registry is
    /// built, because the plugins service exists only once the platform does.
    proxies: std::sync::RwLock<Vec<std::sync::Arc<dyn wrapt_mcp_api::ProxyToolSource>>>,
}

/// Decides per tool doc name (`meetings.list`) whether it is offered and callable (the plugin
/// runtime gate).
pub type ToolGate = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Says for a tool name nothing answers to (as the caller wrote it: `tasks_create` or
/// `tasks.create`) that it belongs to a plugin this server does not have, and what the caller is
/// told; `None` for every other name.
pub type NotInstalled = std::sync::Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// What an admitted write call holds until it finishes (dropped at the end of the call).
pub type WriteHold = Box<dyn std::any::Any + Send + Sync>;

/// Decides whether a write call is admitted (OV4f D2 step 5): `Ok` carries the hold the call keeps
/// for its whole run, `Err` carries the refusal text (the instance is moving). Read tools never
/// reach it.
pub type WriteGate = std::sync::Arc<dyn Fn() -> Result<WriteHold, String> + Send + Sync>;

impl std::fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ToolRegistry")
            .field("tools", &self.tools)
            .field("gated", &self.gate.get().is_some())
            .field("proxy_sources", &self.proxy_sources().len())
            .finish_non_exhaustive()
    }
}

impl ToolRegistry {
    /// Starts a registry.
    #[must_use]
    pub const fn builder() -> RegistryBuilder {
        RegistryBuilder { specs: Vec::new() }
    }

    /// Adds a source of proxied tools (PL8 D6). Its tools are listed and called next to the
    /// static ones, under the same visibility, data-class and admission rules; a static tool wins
    /// a name clash.
    pub fn add_proxy_source(&self, source: std::sync::Arc<dyn wrapt_mcp_api::ProxyToolSource>) {
        self.proxies
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(source);
    }

    pub(crate) fn proxy_sources(&self) -> Vec<std::sync::Arc<dyn wrapt_mcp_api::ProxyToolSource>> {
        self.proxies
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Installs the gate that hides and refuses tools (once; a second call is ignored).
    pub fn set_gate(&self, gate: ToolGate) {
        let _ = self.gate.set(gate);
    }

    /// Installs what knows the tools of plugins that are not installed (once; a second call is
    /// ignored). A call of one answers `not_found` with `module_code: "plugin_unavailable"`.
    pub fn set_not_installed(&self, not_installed: NotInstalled) {
        let _ = self.not_installed.set(not_installed);
    }

    /// Whether some of our plugins are not on this server ([`Self::set_not_installed`]).
    pub(crate) fn leaves_plugins_out(&self) -> bool {
        self.not_installed.get().is_some()
    }

    /// What a caller of `name`, which no tool answers to, is told when it belongs to a plugin that
    /// is not installed.
    pub(crate) fn not_installed(&self, name: &str) -> Option<String> {
        self.not_installed.get().and_then(|knows| knows(name))
    }

    /// Installs the write gate (once; a second call is ignored).
    pub fn set_write_gate(&self, gate: WriteGate) {
        let _ = self.write_gate.set(gate);
    }

    /// Admits one write call: `Ok(None)` without a gate, `Ok(Some(hold))` to keep until the call
    /// ends, or the refusal while the instance is moving.
    pub(crate) fn admit_write(&self) -> Result<Option<WriteHold>, wrapt_mcp_api::ToolError> {
        match self.write_gate.get() {
            None => Ok(None),
            Some(gate) => gate().map(Some).map_err(|reason| {
                wrapt_mcp_api::ToolError::new(wrapt_core::ErrorCode::ServiceUnavailable, reason)
                    .with_hint("Wrapt is moving; try again when the move has finished")
            }),
        }
    }

    /// Whether `tool` is offered and callable: false while the plugin that owns it is not enabled.
    #[must_use]
    pub fn is_enabled(&self, tool: &RegisteredTool) -> bool {
        self.gate.get().is_none_or(|gate| gate(tool.spec().name))
    }

    /// Every tool, in listing order.
    #[must_use]
    pub fn tools(&self) -> &[RegisteredTool] {
        &self.tools
    }

    /// How many tools.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tools.len()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tools.is_empty()
    }

    /// The tool with this wire name, whoever may see it.
    #[must_use]
    pub fn get(&self, wire_name: &str) -> Option<&RegisteredTool> {
        let wire_name = legacy_alias(wire_name).unwrap_or(wire_name);
        self.by_wire.get(wire_name).map(|i| &self.tools[*i])
    }
}

/// Collects specs; [`RegistryBuilder::build`] validates them.
#[derive(Debug)]
pub struct RegistryBuilder {
    specs: Vec<ToolSpec>,
}

impl RegistryBuilder {
    /// Adds tools.
    #[must_use]
    pub fn tools(mut self, tools: impl IntoIterator<Item = ToolSpec>) -> Self {
        self.specs.extend(tools);
        self
    }

    /// Adds one tool.
    #[must_use]
    pub fn tool(mut self, tool: ToolSpec) -> Self {
        self.specs.push(tool);
        self
    }

    /// Validates every tool and the set.
    ///
    /// # Errors
    /// The first [`RegistryError`] found, naming the tool or toolset.
    pub fn build(self) -> Result<ToolRegistry, RegistryError> {
        let mut seen = BTreeSet::new();
        let mut counts: HashMap<Toolset, usize> = HashMap::new();
        let mut tools = Vec::with_capacity(self.specs.len());
        for spec in self.specs {
            if !seen.insert(spec.name) {
                return Err(RegistryError::Duplicate {
                    tool: spec.name.to_owned(),
                });
            }
            *counts.entry(spec.toolset).or_default() += 1;
            tools.push(validate(spec)?);
        }
        let mut plugin: Vec<Toolset> = counts.keys().copied().filter(|t| t.is_plugin()).collect();
        plugin.sort();
        for toolset in Toolset::ALL.iter().chain(&plugin) {
            let count = counts.get(toolset).copied().unwrap_or(0);
            if count > MAX_TOOLS_PER_TOOLSET {
                return Err(RegistryError::TooManyTools {
                    toolset: toolset.id(),
                    count,
                });
            }
        }
        tools.sort_by_cached_key(|t| (t.spec.toolset, listing_key(t.spec.name)));
        let by_wire = tools
            .iter()
            .enumerate()
            .map(|(i, t)| (t.wire.clone(), i))
            .collect();
        Ok(ToolRegistry {
            tools,
            by_wire,
            gate: std::sync::OnceLock::new(),
            not_installed: std::sync::OnceLock::new(),
            write_gate: std::sync::OnceLock::new(),
            proxies: std::sync::RwLock::default(),
        })
    }
}

/// `^[a-z][a-z0-9-]*\.[a-z][a-z0-9_]*$`: the first segment is a module name or a plugin id, which
/// may carry hyphens (`acme-helpdesk.list`); the verb never does.
pub(crate) fn name_parts(name: &str) -> Option<(&str, &str)> {
    let (module, verb) = name.split_once('.')?;
    let head_ok = |s: &str, extra: char| {
        let mut chars = s.chars();
        chars.next().is_some_and(|c| c.is_ascii_lowercase())
            && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == extra)
    };
    (head_ok(module, '-') && head_ok(verb, '_')).then_some((module, verb))
}

fn validate(spec: ToolSpec) -> Result<RegisteredTool, RegistryError> {
    let tool = || spec.name.to_owned();
    let Some((prefix, _)) = name_parts(spec.name) else {
        return Err(RegistryError::BadName { tool: tool() });
    };
    let wire = wire_name(spec.name);
    if wire.len() > MAX_WIRE_NAME_CHARS {
        return Err(RegistryError::NameTooLong {
            tool: tool(),
            len: wire.len(),
        });
    }
    match spec.toolset.module() {
        Some(module) if module != prefix => {
            return Err(RegistryError::WrongPrefix {
                tool: tool(),
                expected: format!("`{module}`"),
            });
        }
        None if !CORE_PREFIXES.contains(&prefix) => {
            return Err(RegistryError::WrongPrefix {
                tool: tool(),
                expected: "one of `wrapt`, `search`, `activity`, `links`, `plugins`".to_owned(),
            });
        }
        _ => {}
    }
    if spec.title.trim().is_empty() {
        return Err(RegistryError::EmptyTitle { tool: tool() });
    }
    if spec.description.trim().is_empty() {
        return Err(RegistryError::EmptyDescription { tool: tool() });
    }
    let chars = spec.description.chars().count();
    if chars > MAX_DESCRIPTION_CHARS {
        return Err(RegistryError::DescriptionTooLong {
            tool: tool(),
            chars,
        });
    }

    let toolset = spec.toolset;
    let is_write = spec.access != Access::Read;
    if toolset.is_paired() {
        if toolset.is_write() && !is_write {
            return Err(RegistryError::ReadInWriteToolset {
                tool: tool(),
                toolset: toolset.id(),
            });
        }
        if !toolset.is_write() && is_write {
            return Err(RegistryError::WriteInReadToolset {
                tool: tool(),
                toolset: toolset.id(),
            });
        }
    } else if is_write && matches!(toolset, Toolset::Core | Toolset::Internet) {
        return Err(RegistryError::WriteInReadToolset {
            tool: tool(),
            toolset: toolset.id(),
        });
    }

    let mut module_scopes = Vec::new();
    let mut classes: BTreeSet<DataClass> = spec.data_classes.iter().copied().collect();
    let mut has_own_module = false;
    let mut write_scope = None;
    for raw in spec.scopes {
        let scope: Scope = raw.parse().map_err(|_| RegistryError::BadScope {
            tool: tool(),
            scope: (*raw).to_owned(),
        })?;
        match scope {
            Scope::DataClass(class) => {
                classes.insert(class);
            }
            Scope::Module { module, level } => {
                module_scopes.push((module, level));
                if Some(module.as_str()) == toolset.module() {
                    has_own_module = true;
                    if level == ScopeLevel::Write {
                        write_scope = Some(scope);
                    }
                }
            }
            // A tool names modules and data classes; narrowing to a project is the token's
            // (ADR-0112), never a tool's requirement.
            Scope::Project(_) => {
                return Err(RegistryError::BadScope {
                    tool: tool(),
                    scope: (*raw).to_owned(),
                });
            }
        }
    }
    if let Some(module) = toolset.module() {
        if is_write && write_scope.is_none() {
            return Err(RegistryError::MissingWriteScope {
                tool: tool(),
                scope: format!("{module}:write"),
            });
        }
        if !has_own_module {
            return Err(RegistryError::MissingModuleScope {
                tool: tool(),
                module,
            });
        }
    }
    if spec.access == Access::Outbound && !spec.external_channel {
        return Err(RegistryError::OutboundNotExternal { tool: tool() });
    }

    let (input, input_validator) = compile(spec.name, "input", &(spec.input)())?;
    let (output, output_validator) = compile(spec.name, "output", &(spec.output)())?;
    if is_write {
        check_write_input(spec.name, &input)?;
    }
    Ok(RegisteredTool {
        wire,
        input,
        output,
        input_validator,
        output_validator,
        module_scopes,
        classes: classes.into_iter().collect(),
        write_scope: if is_write { write_scope } else { None },
        spec,
    })
}

fn compile(
    tool: &str,
    which: &'static str,
    schema: &schemars::Schema,
) -> Result<(Map<String, Value>, jsonschema::Validator), RegistryError> {
    let bad = |reason: String| RegistryError::BadSchema {
        tool: tool.to_owned(),
        which,
        reason,
    };
    let Some(object) = schema.as_object() else {
        return Err(bad("it is not a schema object".to_owned()));
    };
    if object.get("type").and_then(Value::as_str) != Some("object") {
        return Err(bad("the root type must be \"object\"".to_owned()));
    }
    let validator = jsonschema::validator_for(schema.as_value())
        .map_err(|e| bad(format!("it does not compile: {e}")))?;
    Ok((object.clone(), validator))
}

fn has_type(property: &Value, wanted: &[&str]) -> bool {
    match property.get("type") {
        Some(Value::String(t)) => wanted.contains(&t.as_str()),
        Some(Value::Array(types)) => types
            .iter()
            .filter_map(Value::as_str)
            .any(|t| wanted.contains(&t)),
        _ => false,
    }
}

fn check_write_input(tool: &str, schema: &Map<String, Value>) -> Result<(), RegistryError> {
    let bad = |reason: &'static str| RegistryError::BadWriteInput {
        tool: tool.to_owned(),
        reason,
    };
    let properties = schema.get("properties").and_then(Value::as_object);
    let required: Vec<&str> = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|r| r.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let property = |name: &str| properties.and_then(|p| p.get(name));
    let key =
        property("idempotency_key").ok_or_else(|| bad("lacks the property `idempotency_key`"))?;
    if !has_type(key, &["string"]) {
        return Err(bad("must declare `idempotency_key` as a string"));
    }
    if !required.contains(&"idempotency_key") {
        return Err(bad("must require `idempotency_key`"));
    }
    let reason = property("reason").ok_or_else(|| bad("lacks the optional property `reason`"))?;
    if !has_type(reason, &["string"]) {
        return Err(bad("must declare `reason` as a string"));
    }
    let confidence =
        property("confidence").ok_or_else(|| bad("lacks the optional property `confidence`"))?;
    if !has_type(confidence, &["number", "integer"]) {
        return Err(bad("must declare `confidence` as a number"));
    }
    if required.contains(&"reason") || required.contains(&"confidence") {
        return Err(bad("must keep `reason` and `confidence` optional"));
    }
    Ok(())
}
