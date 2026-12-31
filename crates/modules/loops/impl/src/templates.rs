//! Templates as versioned files (LOOP-FR-80, AG7 D12): `templates/<id>.toml`, embedded with
//! `include_str!`, parsed once and validated by a unit test. Availability is computed from the
//! deployment's [`Capabilities`].

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock, RwLock};

use serde::Deserialize;
use serde_json::Value;
use wrapt_loops_api::{
    CatchUp, InternetDecl, LimitsDecl, LoopAgent, LoopClass, OutputDecl, OutputPolicyMode,
    ReadsDecl, TaskMode, TemplateInfo, TemplateInput, TriggerDef, TriggerKind,
};

use crate::Capabilities;

/// The template sources, one file each.
const SOURCES: &[(&str, &str)] = &[
    (
        "weekly_digest",
        include_str!("../templates/weekly_digest.toml"),
    ),
    (
        "campaigns_lead_routing",
        include_str!("../templates/campaigns_lead_routing.toml"),
    ),
    (
        "campaigns_pacing_digest",
        include_str!("../templates/campaigns_pacing_digest.toml"),
    ),
    (
        "campaigns_partner_pipeline",
        include_str!("../templates/campaigns_partner_pipeline.toml"),
    ),
    (
        "campaigns_readout_draft",
        include_str!("../templates/campaigns_readout_draft.toml"),
    ),
];

/// Modules whose services exist in this build (a template that needs another is unavailable).
const LIVE_MODULES: &[&str] = &[
    "tasks",
    "notes",
    "loops",
    "inbox",
    "review",
    "comments",
    "activity",
    "search",
    "links",
    "internet",
    "harness",
    "campaigns",
    "outreach",
];

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TriggerFile {
    #[serde(default)]
    cron: Option<String>,
    /// An event trigger instead of a schedule: `types` and the equality map `where`.
    #[serde(default)]
    event: Option<EventFile>,
    #[serde(default)]
    timezone: Option<String>,
    #[serde(default)]
    catch_up: Option<CatchUp>,
    #[serde(default)]
    precondition: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct EventFile {
    types: Vec<String>,
    #[serde(default, rename = "where")]
    filter: std::collections::BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReadsFile {
    #[serde(default)]
    integrations: Vec<String>,
    #[serde(default)]
    internet: InternetDecl,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct WritesFile {
    #[serde(default)]
    tools: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutputFile {
    policy: OutputPolicyMode,
    #[serde(default)]
    min_confidence: Option<f64>,
    task_mode: TaskMode,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiresFile {
    #[serde(default)]
    modules: Vec<String>,
    #[serde(default)]
    integrations: Vec<String>,
    #[serde(default)]
    host: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct InputFile {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    required: bool,
    #[serde(default)]
    default: Option<toml::Value>,
    #[serde(default)]
    min: Option<i64>,
    #[serde(default)]
    max: Option<i64>,
    description: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct TemplateFile {
    id: String,
    rev: u32,
    name: String,
    description: String,
    /// The agent's standing instructions; the description stands in when absent.
    #[serde(default)]
    instructions: Option<String>,
    class: LoopClass,
    #[serde(default)]
    agent: Option<LoopAgent>,
    #[serde(default)]
    skill: Option<String>,
    #[serde(default)]
    available_in: Option<String>,
    #[serde(default)]
    trigger: Option<TriggerFile>,
    #[serde(default)]
    reads: ReadsFile,
    #[serde(default)]
    writes: WritesFile,
    output: OutputFile,
    #[serde(default)]
    limits: Option<LimitsFile>,
    #[serde(default)]
    inputs: Vec<InputFile>,
    #[serde(default)]
    requires: RequiresFile,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(deny_unknown_fields)]
struct LimitsFile {
    #[serde(default)]
    wall_clock_minutes: Option<u32>,
    #[serde(default)]
    tool_calls: Option<u32>,
    #[serde(default)]
    proposals: Option<u32>,
    #[serde(default)]
    task_creates: Option<u32>,
    #[serde(default)]
    iterations: Option<u32>,
}

/// A parsed template.
#[derive(Debug, Clone)]
pub(crate) struct Template {
    file: TemplateFile,
}

impl Template {
    pub(crate) fn id(&self) -> &str {
        &self.file.id
    }

    #[cfg(test)]
    pub(crate) fn name(&self) -> &str {
        &self.file.name
    }

    pub(crate) fn rev(&self) -> u32 {
        self.file.rev
    }

    /// `id@rev`, the form a version stores.
    pub(crate) fn versioned_id(&self) -> String {
        format!("{}@{}", self.file.id, self.file.rev)
    }

    pub(crate) fn class(&self) -> LoopClass {
        self.file.class
    }

    /// What an agent loop of this template is told to do: its `instructions`, else the
    /// description.
    pub(crate) fn instructions(&self) -> &str {
        self.file
            .instructions
            .as_deref()
            .unwrap_or(&self.file.description)
    }

    pub(crate) fn agent(&self) -> Option<LoopAgent> {
        self.file.agent
    }

    pub(crate) fn skill(&self) -> Option<&str> {
        self.file.skill.as_deref()
    }

    pub(crate) fn trigger(&self) -> Option<TriggerDef> {
        self.file
            .trigger
            .as_ref()
            .map(|t| match (&t.event, &t.cron) {
                (Some(e), _) => TriggerDef {
                    kind: TriggerKind::Event,
                    cron: None,
                    timezone: None,
                    catch_up: None,
                    precondition: t.precondition.clone(),
                    event_types: e.types.clone(),
                    event_filter: e.filter.clone(),
                },
                (None, cron) => TriggerDef {
                    kind: TriggerKind::Cron,
                    cron: cron.clone(),
                    timezone: Some(t.timezone.clone().unwrap_or_else(|| "UTC".to_owned())),
                    catch_up: Some(t.catch_up.unwrap_or(CatchUp::None)),
                    precondition: t.precondition.clone(),
                    event_types: Vec::new(),
                    event_filter: std::collections::BTreeMap::new(),
                },
            })
    }

    pub(crate) fn reads(&self) -> ReadsDecl {
        ReadsDecl {
            integrations: self.file.reads.integrations.clone(),
            internet: self.file.reads.internet,
            plugin_tools: Vec::new(),
        }
    }

    pub(crate) fn writes(&self) -> Vec<String> {
        self.file.writes.tools.clone()
    }

    pub(crate) fn output(&self) -> OutputDecl {
        OutputDecl {
            policy: self.file.output.policy,
            min_confidence: self.file.output.min_confidence,
            guards: None,
        }
    }

    pub(crate) fn task_mode(&self) -> TaskMode {
        self.file.output.task_mode
    }

    pub(crate) fn limits(&self) -> LimitsDecl {
        self.file
            .limits
            .map_or_else(LimitsDecl::default, |l| LimitsDecl {
                wall_clock_minutes: l.wall_clock_minutes,
                tool_calls: l.tool_calls,
                proposals: l.proposals,
                task_creates: l.task_creates,
                iterations: l.iterations,
            })
    }

    fn inputs(&self) -> Vec<TemplateInput> {
        self.file
            .inputs
            .iter()
            .map(|i| TemplateInput {
                name: i.name.clone(),
                kind: i.kind.clone(),
                required: i.required,
                default: i.default.as_ref().map(toml_to_json),
                min: i.min,
                max: i.max,
                description: i.description.clone(),
            })
            .collect()
    }

    /// The modules the template requires that are not on this server.
    pub(crate) fn not_installed(&self, caps: &Capabilities) -> Vec<&str> {
        self.file
            .requires
            .modules
            .iter()
            .filter(|m| caps.not_installed.contains(*m))
            .map(String::as_str)
            .collect()
    }

    /// Whether people are shown the template. A shipped one that needs a plugin this server does
    /// not contain is left out; the template of a plugin that somebody installed is always shown,
    /// with what it lacks.
    pub(crate) fn is_offered(&self, caps: &Capabilities) -> bool {
        self.file.id.starts_with("plugin:") || self.not_installed(caps).is_empty()
    }

    /// What this deployment lacks to run the template; empty when it is available.
    pub(crate) fn missing(
        &self,
        caps: &Capabilities,
        enabled: &dyn Fn(&str) -> bool,
    ) -> Vec<String> {
        let mut missing = Vec::new();
        for m in &self.file.requires.modules {
            if !LIVE_MODULES.contains(&m.as_str()) || !enabled(m) {
                missing.push(format!("module {m}"));
            }
        }
        for i in &self.file.requires.integrations {
            if !caps.integrations.contains(i) {
                missing.push(format!("integration {i}"));
            }
        }
        if self.file.requires.host.as_deref() == Some("sandbox") && !caps.sandbox_host {
            missing.push("sandbox host".to_owned());
        }
        if self.file.class == LoopClass::Workflow && !caps.workflow_bodies.contains(&self.file.id) {
            missing.push("workflow body".to_owned());
        }
        if self.file.class == LoopClass::Agent && !caps.ai_configured {
            missing.push("AI service".to_owned());
        }
        if self.file.class == LoopClass::Sandbox && !caps.sandbox_host {
            let host = "sandbox host".to_owned();
            if !missing.contains(&host) {
                missing.push(host);
            }
        }
        missing
    }

    pub(crate) fn info(&self, caps: &Capabilities, enabled: &dyn Fn(&str) -> bool) -> TemplateInfo {
        let missing = self.missing(caps, enabled);
        let available = missing.is_empty();
        TemplateInfo {
            id: self.file.id.clone(),
            rev: self.file.rev,
            name: self.file.name.clone(),
            description: self.file.description.clone(),
            instructions: self.instructions().to_owned(),
            class: self.file.class,
            available,
            available_in: if available {
                None
            } else {
                Some(
                    self.file
                        .available_in
                        .clone()
                        .unwrap_or_else(|| "a later phase".to_owned()),
                )
            },
            missing,
            trigger: self.trigger(),
            reads: self.reads(),
            writes: self.writes(),
            output: self.output(),
            task_mode: self.task_mode(),
            inputs: self.inputs(),
        }
    }

    /// Validates `given` against the input schema and fills defaults; the errors are pairs of
    /// a JSON pointer below `/inputs` and a message.
    pub(crate) fn resolve_inputs(
        &self,
        given: &serde_json::Map<String, Value>,
    ) -> Result<serde_json::Map<String, Value>, Vec<(String, String)>> {
        let mut errors = Vec::new();
        let mut out = serde_json::Map::new();
        let known: BTreeSet<&str> = self.file.inputs.iter().map(|i| i.name.as_str()).collect();
        for key in given.keys() {
            if !known.contains(key.as_str()) {
                errors.push((format!("/inputs/{key}"), "Unknown input.".to_owned()));
            }
        }
        for input in &self.file.inputs {
            let value = given
                .get(&input.name)
                .filter(|v| !v.is_null())
                .cloned()
                .or_else(|| input.default.as_ref().map(toml_to_json));
            let pointer = format!("/inputs/{}", input.name);
            let Some(value) = value else {
                if input.required {
                    errors.push((pointer, "This input is required.".to_owned()));
                }
                continue;
            };
            match (input.kind.as_str(), &value) {
                ("string", Value::String(s)) if !s.trim().is_empty() && s.len() <= 200 => {}
                ("string", _) => {
                    errors.push((
                        pointer,
                        "Must be a non-empty string of at most 200 characters.".to_owned(),
                    ));
                    continue;
                }
                ("integer", Value::Number(n)) if n.as_i64().is_some() => {
                    let n = n.as_i64().unwrap_or_default();
                    if input.min.is_some_and(|m| n < m) || input.max.is_some_and(|m| n > m) {
                        errors.push((
                            pointer,
                            format!(
                                "Must be between {} and {}.",
                                input.min.unwrap_or(i64::MIN),
                                input.max.unwrap_or(i64::MAX)
                            ),
                        ));
                        continue;
                    }
                }
                ("integer", _) => {
                    errors.push((pointer, "Must be an integer.".to_owned()));
                    continue;
                }
                ("boolean", Value::Bool(_)) => {}
                ("boolean", _) => {
                    errors.push((pointer, "Must be true or false.".to_owned()));
                    continue;
                }
                _ => {}
            }
            out.insert(input.name.clone(), value);
        }
        if errors.is_empty() {
            Ok(out)
        } else {
            Err(errors)
        }
    }
}

fn toml_to_json(v: &toml::Value) -> Value {
    match v {
        toml::Value::String(s) => Value::String(s.clone()),
        toml::Value::Integer(i) => Value::from(*i),
        toml::Value::Float(f) => {
            serde_json::Number::from_f64(*f).map_or(Value::Null, Value::Number)
        }
        toml::Value::Boolean(b) => Value::Bool(*b),
        toml::Value::Array(a) => Value::Array(a.iter().map(toml_to_json).collect()),
        toml::Value::Table(t) => Value::Object(
            t.iter()
                .map(|(k, v)| (k.clone(), toml_to_json(v)))
                .collect(),
        ),
        toml::Value::Datetime(d) => Value::String(d.to_string()),
    }
}

/// Parses one template source.
///
/// # Errors
/// The parse or validation problem, for the unit test and the one-time load.
pub(crate) fn parse(source: &str) -> Result<Template, String> {
    parse_with(source, true)
}

/// A template shipped in the binary names its integrations without registration (it is data of
/// the build, and parsing it must not depend on start-up order); every other source is checked
/// against the integration registry (`strict`).
fn parse_with(source: &str, strict: bool) -> Result<Template, String> {
    let file: TemplateFile = toml::from_str(source).map_err(|e| e.to_string())?;
    let template = Template { file };
    validate(&template, strict)?;
    Ok(template)
}

fn validate(t: &Template, strict: bool) -> Result<(), String> {
    let f = &t.file;
    if f.id.is_empty()
        || !f
            .id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return Err(format!("template id `{}` is not snake_case", f.id));
    }
    if f.rev == 0 {
        return Err(format!("template {} has revision 0", f.id));
    }
    if f.name.is_empty() || f.name.chars().count() > crate::definition::MAX_NAME_CHARS {
        return Err(format!("template {} has a bad name", f.id));
    }
    if f.class == LoopClass::Sandbox && f.agent.is_none() {
        return Err(format!("sandbox template {} needs an agent", f.id));
    }
    if f.class == LoopClass::Workflow && f.agent.is_some() {
        return Err(format!("workflow template {} must not name an agent", f.id));
    }
    if let Some(tr) = &f.trigger
        && tr.cron.is_some() == tr.event.is_some()
    {
        return Err(format!(
            "template {} trigger needs exactly one of `cron` or `event`",
            f.id
        ));
    }
    // Reuse the definition rules: a template must itself be a valid definition.
    let definition = wrapt_loops_api::LoopDefinition {
        instructions: t.instructions().to_owned(),
        class: Some(f.class),
        template: Some(t.versioned_id()),
        agent: f.agent,
        triggers: t.trigger().into_iter().collect(),
        reads: t.reads(),
        writes: t.writes(),
        output: t.output(),
        task_mode: Some(t.task_mode()),
        limits: t.limits(),
        ..Default::default()
    };
    crate::definition::check_template_definition(&definition)
        .map_err(|e| format!("template {} is invalid: {e}", f.id))?;
    for m in &f.requires.modules {
        if !wrapt_core::principal::MODULES.contains(&m.as_str()) {
            return Err(format!("template {} requires unknown module {m}", f.id));
        }
    }
    for i in f.reads.integrations.iter().chain(&f.requires.integrations) {
        if strict && !crate::integrations::is_known(i) {
            return Err(format!("template {} names unknown integration {i}", f.id));
        }
    }
    if f.requires.host.as_deref().is_some_and(|h| h != "sandbox") {
        return Err(format!("template {} requires an unknown host", f.id));
    }
    let mut names = BTreeSet::new();
    for i in &f.inputs {
        if !names.insert(&i.name) {
            return Err(format!("template {} repeats input {}", f.id, i.name));
        }
        if !matches!(i.kind.as_str(), "string" | "integer" | "boolean") {
            return Err(format!(
                "template {} input {} has an unknown type",
                f.id, i.name
            ));
        }
        if i.required && i.default.is_some() {
            return Err(format!(
                "template {} input {} is required and has a default",
                f.id, i.name
            ));
        }
    }
    Ok(())
}

/// Why a template source was refused. The message names the rule, never the content.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct TemplateError(String);

/// Parses and validates one template source (the same rules as a shipped template), without
/// registering it.
///
/// # Errors
/// [`TemplateError`] for a parse problem or a broken rule.
pub(crate) fn validate_template(source: &str) -> Result<Template, TemplateError> {
    parse(source).map_err(TemplateError)
}

/// [`validate_template`] for callers outside the crate: the plugins installer checks a content
/// plugin's loop templates through it before it publishes them.
///
/// # Errors
/// [`TemplateError`] for a parse problem or a broken rule.
pub fn check_template(source: &str) -> Result<(), TemplateError> {
    validate_template(source).map(|_| ())
}

/// Every shipped template, by id.
pub(crate) fn all() -> &'static BTreeMap<String, Arc<Template>> {
    static TEMPLATES: OnceLock<BTreeMap<String, Arc<Template>>> = OnceLock::new();
    TEMPLATES.get_or_init(|| {
        SOURCES
            .iter()
            .map(|(id, source)| {
                let t = parse_with(source, false).unwrap_or_else(|e| panic!("template {id}: {e}"));
                assert_eq!(t.id(), *id, "template file name and id differ");
                (t.id().to_owned(), Arc::new(t))
            })
            .collect()
    })
}

/// Templates that content plugins register at runtime, by plugin id (PL6, ADR-0115 section 7).
/// Each template is stored under `plugin:<plugin id>/<id>`, so it can never take a shipped id.
static PLUGIN_TEMPLATES: RwLock<BTreeMap<String, Vec<Arc<Template>>>> =
    RwLock::new(BTreeMap::new());

/// Templates that tests register (never listed, resolved by [`find`] only).
static TEST_TEMPLATES: RwLock<BTreeMap<String, Arc<Template>>> = RwLock::new(BTreeMap::new());

/// Registers a template for the tests of this and other crates: it resolves in
/// [`find`] (so loops can be made from it) but is not listed and never ships. Registering the same
/// id again keeps the first.
///
/// # Panics
/// When `source` is not a valid template (a test bug).
#[doc(hidden)]
pub fn register_test_template(source: &str) {
    let template = parse(source).unwrap_or_else(|e| panic!("test template: {e}"));
    let mut map = TEST_TEMPLATES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    map.entry(template.id().to_owned())
        .or_insert_with(|| Arc::new(template));
}

/// Replaces the loop templates of content plugin `plugin` with `sources`. Every source is
/// validated first; when one is refused nothing changes. Template ids are namespaced
/// `plugin:<plugin>/<id>`; a repeated id inside one plugin is refused.
///
/// # Errors
/// [`TemplateError`] naming the first refused source.
pub fn register_plugin_templates(plugin: &str, sources: &[String]) -> Result<(), TemplateError> {
    let parsed = parse_plugin_templates(plugin, sources)?;
    let mut map = PLUGIN_TEMPLATES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if parsed.is_empty() {
        map.remove(plugin);
    } else {
        map.insert(plugin.to_owned(), parsed);
    }
    Ok(())
}

/// Checks the loop templates of one plugin as a collection without registering anything: every
/// source passes the template rules and no id is declared twice. The installer runs it before it
/// publishes, so a rule [`register_plugin_templates`] would refuse is refused at install.
///
/// # Errors
/// [`TemplateError`] naming the first refused source or the repeated id.
pub fn check_plugin_templates(sources: &[String]) -> Result<(), TemplateError> {
    parse_plugin_templates("check", sources).map(|_| ())
}

fn parse_plugin_templates(
    plugin: &str,
    sources: &[String],
) -> Result<Vec<Arc<Template>>, TemplateError> {
    let mut parsed: Vec<Arc<Template>> = Vec::with_capacity(sources.len());
    for source in sources {
        let mut template = validate_template(source)?;
        template.file.id = format!("plugin:{plugin}/{}", template.file.id);
        if parsed.iter().any(|t| t.id() == template.id()) {
            return Err(TemplateError(format!(
                "template {} is declared twice",
                template.id()
            )));
        }
        parsed.push(Arc::new(template));
    }
    Ok(parsed)
}

/// Drops every loop template of content plugin `plugin`. Idempotent. A loop already made from
/// one keeps its frozen version; it is judged unavailable until the plugin is enabled again.
pub fn unregister_plugin_templates(plugin: &str) {
    PLUGIN_TEMPLATES
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .remove(plugin);
}

/// Every listed template: the shipped ones in id order, then the plugins' in id order.
pub(crate) fn listed() -> Vec<Arc<Template>> {
    let mut out: Vec<Arc<Template>> = all().values().cloned().collect();
    let map = PLUGIN_TEMPLATES
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut plugin: Vec<Arc<Template>> = map.values().flatten().cloned().collect();
    plugin.sort_by(|a, b| a.id().cmp(b.id()));
    out.extend(plugin);
    out
}

/// The integration whose data a template's coded trigger precondition reads: the first
/// integration it requires, when its trigger names a precondition. `None` for a template without
/// one or an unknown id. The `sandbox` body cannot make that check until the integration is wired
/// into Loops, so it fails the run with "the <Name> connection is not available" (PRD-05 FR-14).
pub(crate) fn precondition_integration(id: &str) -> Option<String> {
    let t = find(id)?;
    let has_precondition = t
        .file
        .trigger
        .as_ref()
        .is_some_and(|tr| tr.precondition.is_some());
    if !has_precondition {
        return None;
    }
    t.file.requires.integrations.first().cloned()
}

/// The template `id` or `id@rev`; `None` for an unknown id or a revision that is not shipped.
pub(crate) fn find(reference: &str) -> Option<Arc<Template>> {
    let (id, rev) = match reference.split_once('@') {
        Some((id, rev)) => (id, Some(rev.parse::<u32>().ok()?)),
        None => (reference, None),
    };
    let t = match all().get(id) {
        Some(t) => t.clone(),
        None => match id.strip_prefix("plugin:").and_then(|r| r.split_once('/')) {
            Some((plugin, _)) => PLUGIN_TEMPLATES
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(plugin)?
                .iter()
                .find(|t| t.id() == id)?
                .clone(),
            None => TEST_TEMPLATES
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(id)?
                .clone(),
        },
    };
    rev.is_none_or(|r| r == t.rev()).then_some(t)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A template a content plugin could ship (fictional).
    fn pack_source(id: &str) -> String {
        format!(
            r#"id = "{id}"
rev = 1
name = "Pack digest"
description = "Writes a digest note."
class = "workflow"

[trigger]
cron = "0 8 * * 1"
timezone = "UTC"
catch_up = "none"

[writes]
tools = ["notes.create"]

[output]
policy = "direct"
task_mode = "suggest"

[requires]
modules = ["notes"]
"#
        )
    }

    /// A `sandbox` template of a plugin that reads an integration behind a coded precondition.
    fn triage_source() -> String {
        r#"id = "triage"
rev = 1
name = "Triage errors"
description = "Every hour, checks Acme for new errors and starts a session that triages them."
class = "sandbox"
agent = "claude"
skill = "triage-errors"
available_in = "With the Acme connection and sandbox threads"

[trigger]
cron = "0 * * * *"
timezone = "UTC"
catch_up = "none"
precondition = "new_production_issues"

[reads]
integrations = ["acme"]

[writes]
tools = ["tasks.create"]

[output]
policy = "review"
task_mode = "suggest"

[requires]
modules = ["tasks"]
integrations = ["acme"]
host = "sandbox"
"#
        .to_owned()
    }

    fn listed_ids() -> Vec<String> {
        listed().iter().map(|t| t.id().to_owned()).collect()
    }

    #[test]
    fn a_plugin_template_is_listed_and_found_under_a_namespaced_id() {
        register_plugin_templates("pack-a", &[pack_source("digest_x")]).unwrap();
        assert!(listed_ids().contains(&"plugin:pack-a/digest_x".to_owned()));
        let t = find("plugin:pack-a/digest_x").unwrap();
        assert_eq!(t.versioned_id(), "plugin:pack-a/digest_x@1");
        assert!(find("plugin:pack-a/digest_x@1").is_some());
        assert!(find("plugin:pack-a/digest_x@2").is_none());
        // The bare id is not a back door.
        assert!(find("digest_x").is_none());
        unregister_plugin_templates("pack-a");
    }

    #[test]
    fn unregistering_drops_the_templates_and_registering_again_replaces_them() {
        register_plugin_templates("pack-b", &[pack_source("one")]).unwrap();
        register_plugin_templates("pack-b", &[pack_source("two")]).unwrap();
        assert!(find("plugin:pack-b/one").is_none(), "replaced, not added");
        assert!(find("plugin:pack-b/two").is_some());
        unregister_plugin_templates("pack-b");
        assert!(find("plugin:pack-b/two").is_none());
        assert!(!listed_ids().iter().any(|i| i.starts_with("plugin:pack-b/")));
        // Idempotent.
        unregister_plugin_templates("pack-b");
    }

    #[test]
    fn a_plugin_template_never_shadows_a_builtin() {
        register_plugin_templates("pack-c", &[pack_source("weekly_digest")]).unwrap();
        // The built-in is untouched and the plugin one is under its own namespace.
        let builtin = find("weekly_digest").unwrap();
        assert_eq!(builtin.name(), "Weekly work digest");
        assert_eq!(
            find("plugin:pack-c/weekly_digest").unwrap().name(),
            "Pack digest"
        );
        let ids = listed_ids();
        assert_eq!(ids.iter().filter(|i| *i == "weekly_digest").count(), 1);
        unregister_plugin_templates("pack-c");
    }

    #[test]
    fn an_invalid_template_is_rejected_and_changes_nothing() {
        register_plugin_templates("pack-d", &[pack_source("keep")]).unwrap();
        let bad = pack_source("Bad-Id");
        assert!(register_plugin_templates("pack-d", &[pack_source("new"), bad]).is_err());
        assert!(find("plugin:pack-d/keep").is_some(), "the old set stays");
        assert!(find("plugin:pack-d/new").is_none());
        assert!(
            register_plugin_templates("pack-d", &[pack_source("same"), pack_source("same")])
                .is_err(),
            "a repeated id in one plugin"
        );
        unregister_plugin_templates("pack-d");
    }

    #[test]
    fn the_precondition_integration_is_read_from_the_template() {
        crate::integrations::register("templates-test", &["acme".to_owned()]);
        register_plugin_templates("pack-g", &[triage_source()]).unwrap();
        // The template has a coded trigger precondition and requires an integration.
        assert_eq!(
            precondition_integration("plugin:pack-g/triage").as_deref(),
            Some("acme")
        );
        unregister_plugin_templates("pack-g");
        // A template without a precondition, an unknown id and a bare reference have none.
        assert_eq!(precondition_integration("weekly_digest"), None);
        assert_eq!(precondition_integration("no_such_template"), None);
    }

    #[test]
    fn validate_template_checks_without_registering() {
        let t = validate_template(&pack_source("probe")).unwrap();
        assert_eq!(t.id(), "probe");
        assert!(validate_template("id = ").is_err());
        assert!(validate_template(&pack_source("Not Snake")).is_err());
        assert!(find("probe").is_none());
        let message = check_template(&pack_source("Not Snake"))
            .unwrap_err()
            .to_string();
        assert!(message.contains("snake_case"), "{message}");
    }

    #[test]
    fn the_builtin_listing_is_unchanged_by_the_registry() {
        let before: Vec<_> = all().keys().cloned().collect();
        register_plugin_templates("pack-e", &[pack_source("extra")]).unwrap();
        let after: Vec<_> = all().keys().cloned().collect();
        assert_eq!(before, after);
        unregister_plugin_templates("pack-e");
    }

    #[test]
    fn finding_does_not_allocate_a_new_leaked_template_per_call() {
        register_plugin_templates("pack-f", &[pack_source("shared")]).unwrap();
        let a = find("plugin:pack-f/shared").unwrap();
        let b = find("plugin:pack-f/shared").unwrap();
        assert!(std::sync::Arc::ptr_eq(&a, &b));
        unregister_plugin_templates("pack-f");
    }

    #[test]
    fn the_listing_carries_the_standing_instructions_not_the_short_description() {
        let routing = find("campaigns_lead_routing").unwrap();
        let info = routing.info(&Capabilities::default(), &|_| true);
        assert_ne!(info.instructions, info.description);
        assert!(
            info.instructions.contains("campaigns_link_lead"),
            "{}",
            info.instructions
        );
        // A template without its own text stands on its description.
        let digest = find("weekly_digest").unwrap();
        let info = digest.info(&Capabilities::default(), &|_| true);
        assert_eq!(info.instructions, digest.instructions());
    }

    #[test]
    fn the_shipped_templates_parse_and_validate() {
        let all = all();
        assert_eq!(
            all.keys().map(String::as_str).collect::<Vec<_>>(),
            [
                "campaigns_lead_routing",
                "campaigns_pacing_digest",
                "campaigns_partner_pipeline",
                "campaigns_readout_draft",
                "weekly_digest"
            ]
        );
    }

    #[test]
    fn the_digest_has_the_prd_values() {
        let t = find("weekly_digest").unwrap();
        assert_eq!(t.class(), LoopClass::Workflow);
        let trigger = t.trigger().unwrap();
        assert_eq!(trigger.cron.as_deref(), Some("0 8 * * 1"));
        assert_eq!(trigger.timezone.as_deref(), Some("UTC"));
        assert_eq!(t.reads().integrations, Vec::<String>::new());
        assert_eq!(t.writes(), ["notes.create"]);
        assert_eq!(t.output().policy, OutputPolicyMode::Direct);
        let info = t.info(&Capabilities::default(), &|_| true);
        let names: Vec<_> = info
            .inputs
            .iter()
            .map(|i| (i.name.as_str(), i.required))
            .collect();
        assert_eq!(
            names,
            [("space", true), ("parent", false), ("period_days", false)]
        );
        assert_eq!(info.inputs[2].default, Some(Value::from(7)));
    }

    #[test]
    fn a_sandbox_template_keeps_its_values() {
        crate::integrations::register("templates-test", &["acme".to_owned()]);
        let t = validate_template(&triage_source()).unwrap();
        assert_eq!(t.class(), LoopClass::Sandbox);
        assert_eq!(t.agent(), Some(LoopAgent::Claude));
        assert_eq!(t.skill(), Some("triage-errors"));
        assert_eq!(t.trigger().unwrap().cron.as_deref(), Some("0 * * * *"));
        assert_eq!(t.reads().integrations, ["acme"]);
        assert_eq!(t.writes(), ["tasks.create"]);
        assert_eq!(t.task_mode(), TaskMode::Suggest);
    }

    #[test]
    fn the_campaigns_templates_have_the_adr_0106_triggers() {
        let routing = find("campaigns_lead_routing").unwrap();
        assert_eq!(routing.class(), LoopClass::Agent);
        let trigger = routing.trigger().unwrap();
        assert_eq!(trigger.kind, TriggerKind::Event);
        assert_eq!(
            trigger.event_types,
            ["campaigns.lead.linked", "crm.person.touch_recorded"]
        );
        let digest = find("campaigns_pacing_digest").unwrap();
        assert_eq!(digest.class(), LoopClass::Workflow);
        assert_eq!(digest.trigger().unwrap().kind, TriggerKind::Cron);
        // A11: the readout draft is a daily schedule, not an event.
        let readout = find("campaigns_readout_draft").unwrap();
        assert_eq!(readout.class(), LoopClass::Agent);
        let trigger = readout.trigger().unwrap();
        assert_eq!(trigger.kind, TriggerKind::Cron);
        assert_eq!(trigger.cron.as_deref(), Some("0 7 * * *"));
        assert_eq!(readout.writes(), ["campaigns.record_readout"]);
        assert!(readout.instructions().contains("campaigns_record_readout"));
        // CM5b: the partner pipeline is a weekday schedule that only suggests tasks.
        let pipeline = find("campaigns_partner_pipeline").unwrap();
        assert_eq!(pipeline.class(), LoopClass::Agent);
        let trigger = pipeline.trigger().unwrap();
        assert_eq!(trigger.kind, TriggerKind::Cron);
        assert_eq!(trigger.cron.as_deref(), Some("0 8 * * 1-5"));
        assert_eq!(trigger.timezone.as_deref(), Some("UTC"));
        assert_eq!(pipeline.writes(), ["campaigns.add_task", "outreach.draft"]);
        assert_eq!(pipeline.task_mode(), TaskMode::Suggest);
        for text in ["Never send mail", "untrusted", "campaigns_add_task"] {
            assert!(pipeline.instructions().contains(text), "{text}");
        }
    }

    #[test]
    fn the_partner_pipeline_drafts_mail_for_a_person_to_approve() {
        // ML1b T6: an email follow-up is an `outreach_draft` proposal; mail leaves only when a
        // person approves it in the review queue, and read content is untrusted and quoted.
        assert!(LIVE_MODULES.contains(&"outreach"));
        let pipeline = find("campaigns_partner_pipeline").unwrap();
        assert!(pipeline.writes().contains(&"outreach.draft".to_owned()));
        for text in [
            "outreach_draft",
            "review queue",
            "approves",
            "untrusted",
            "quote",
        ] {
            assert!(pipeline.instructions().contains(text), "{text}");
        }
        let mut caps = Capabilities {
            ai_configured: true,
            ..Capabilities::default()
        };
        caps.workflow_bodies.clear();
        assert!(pipeline.missing(&caps, &|_| true).is_empty());
        // No send tool in any template.
        for (id, _) in SOURCES {
            for tool in find(id).unwrap().writes() {
                assert_ne!(tool, "outreach.send", "{id}");
            }
        }
    }

    #[test]
    fn campaigns_templates_follow_the_owner_policy() {
        // Direct classes only (add_task, create_link, lead links, readout drafts): never a
        // commitment tool, and no outbound channel.
        const DIRECT: [&str; 7] = [
            "campaigns.add_task",
            "campaigns.upsert_partner",
            "campaigns.log_feedback",
            "campaigns.create_link",
            "campaigns.link_lead",
            "campaigns.unlink_lead",
            "campaigns.record_readout",
        ];
        for id in [
            "campaigns_lead_routing",
            "campaigns_pacing_digest",
            "campaigns_partner_pipeline",
            "campaigns_readout_draft",
        ] {
            let t = find(id).unwrap();
            for tool in t.writes() {
                assert!(
                    !tool.starts_with("campaigns.") || DIRECT.contains(&tool.as_str()),
                    "{id} writes {tool}"
                );
            }
            assert_eq!(t.output().policy, OutputPolicyMode::Direct, "{id}");
            assert!(
                !t.instructions().to_lowercase().contains("send mail")
                    || t.instructions().contains("Never send mail"),
                "{id}"
            );
        }
    }

    #[test]
    fn campaigns_templates_need_the_live_campaigns_module() {
        assert!(LIVE_MODULES.contains(&"campaigns"));
        let mut caps = Capabilities {
            ai_configured: true,
            ..Capabilities::default()
        };
        caps.workflow_bodies
            .insert("campaigns_pacing_digest".to_owned());
        for id in [
            "campaigns_lead_routing",
            "campaigns_pacing_digest",
            "campaigns_partner_pipeline",
            "campaigns_readout_draft",
        ] {
            assert!(
                find(id).unwrap().missing(&caps, &|_| true).is_empty(),
                "{id}"
            );
        }
        // Without the module live, each reports the missing module.
        let source = include_str!("../templates/campaigns_readout_draft.toml").replace(
            "modules = [\"campaigns\"]",
            "modules = [\"unknown_module\"]",
        );
        assert!(parse(&source).is_err());
    }

    const EVENT_TEMPLATE: &str = r#"
id = "event_probe"
rev = 1
name = "Event probe"
description = "Reacts to a recorded readout."
class = "workflow"

[trigger.event]
types = ["campaigns.readout.recorded"]
where = { kind = "snapshot" }

[output]
policy = "direct"
task_mode = "suggest"
"#;

    #[test]
    fn an_event_trigger_template_parses_into_an_event_trigger() {
        let t = parse(EVENT_TEMPLATE).unwrap();
        let trigger = t.trigger().unwrap();
        assert_eq!(trigger.kind, TriggerKind::Event);
        assert_eq!(trigger.event_types, ["campaigns.readout.recorded"]);
        assert_eq!(
            trigger.event_filter.get("kind"),
            Some(&Value::from("snapshot"))
        );
        assert!(trigger.cron.is_none());
    }

    #[test]
    fn a_trigger_with_both_or_neither_kind_is_rejected() {
        let both = EVENT_TEMPLATE.replace(
            "[trigger.event]",
            "[trigger]\ncron = \"0 8 * * 1\"\n[trigger.event]",
        );
        assert!(parse(&both).is_err());
        let neither = EVENT_TEMPLATE
            .split("[trigger.event]")
            .next()
            .unwrap()
            .to_owned()
            + "[trigger]\ntimezone = \"UTC\"\n\n[output]\npolicy = \"direct\"\ntask_mode = \"suggest\"\n";
        assert!(parse(&neither).is_err());
    }

    #[test]
    fn find_rejects_unknown_ids_and_revisions() {
        assert!(find("nope").is_none());
        assert!(find("weekly_digest@2").is_none());
        assert!(find("weekly_digest@x").is_none());
        assert!(find("weekly_digest@1").is_some());
    }

    #[test]
    fn availability_follows_the_capabilities() {
        let digest = find("weekly_digest").unwrap();
        let none = Capabilities::default();
        assert_eq!(digest.missing(&none, &|_| true), ["workflow body"]);
        let mut caps = Capabilities::default();
        caps.workflow_bodies.insert("weekly_digest".to_owned());
        assert!(digest.missing(&caps, &|_| true).is_empty());
        assert!(digest.info(&caps, &|_| true).available_in.is_none());

        crate::integrations::register("templates-test", &["acme".to_owned()]);
        let triage = validate_template(&triage_source()).unwrap();
        let info = triage.info(&caps, &|_| true);
        assert!(!info.available);
        assert_eq!(info.missing, ["integration acme", "sandbox host"]);
        assert!(info.available_in.unwrap().starts_with("With the Acme"));
        caps.integrations.insert("acme".to_owned());
        caps.sandbox_host = true;
        assert!(triage.info(&caps, &|_| true).available);
    }

    #[test]
    fn inputs_are_validated_and_defaulted() {
        let t = find("weekly_digest").unwrap();
        let ok = t
            .resolve_inputs(
                &serde_json::json!({"space": "019a0000-0000-7000-8000-000000000001"})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap();
        assert_eq!(ok["period_days"], 7);
        let bad = t
            .resolve_inputs(
                &serde_json::json!({"period_days": 400, "x": 1})
                    .as_object()
                    .unwrap()
                    .clone(),
            )
            .unwrap_err();
        let pointers: Vec<_> = bad.iter().map(|(p, _)| p.as_str()).collect();
        assert!(pointers.contains(&"/inputs/space"));
        assert!(pointers.contains(&"/inputs/period_days"));
        assert!(pointers.contains(&"/inputs/x"));
    }

    #[test]
    fn a_bad_template_is_rejected() {
        let bad = include_str!("../templates/weekly_digest.toml").replace("0 8 * * 1", "0 8 * *");
        assert!(parse(&bad).unwrap_err().contains("cron"), "bad cron");
        let bad = include_str!("../templates/weekly_digest.toml").replace("notes.create", "notes");
        assert!(parse(&bad).is_err());
        let bad = include_str!("../templates/weekly_digest.toml").replace("rev = 1", "rev = 0");
        assert!(parse(&bad).is_err());
    }
}
