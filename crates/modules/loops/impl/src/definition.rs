//! The rules for a version's definition (LOOP-FR-02, LOOP-FR-05, LOOP-FR-50 to 52, AG7 D7, D9,
//! D12, D14): validation with JSON pointers, template binding, defaults, the frozen
//! `allowed_tools` list, the `policies` document and the effective-access digest.
//!
//! Everything here is pure; the service supplies the caller's rights and the clock.

use std::collections::BTreeSet;

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wrapt_core::FieldError;
use wrapt_core::principal::{DataClass, MODULES};
use wrapt_core::time::Timestamp;
use wrapt_loops_api::{
    CatchUp, ConcurrencyDecl, ConcurrencyMode, EffectiveAccess, LimitsDecl, LoopAgent, LoopClass,
    LoopDefinition, LoopsError, MAX_INSTRUCTIONS, MAX_PARALLEL, MAX_SANDBOX_MINUTES,
    OutputPolicyMode, ReadsDecl, TaskMode, TriggerDef, TriggerKind,
};

use crate::templates;

/// The longest name, in characters.
pub(crate) const MAX_NAME_CHARS: usize = 200;
/// The most triggers on one version.
const MAX_TRIGGERS: usize = 5;
/// The most alert recipients on one version.
const MAX_RECIPIENTS: usize = 20;
/// The longest serialized inputs, machine and guards documents, in bytes.
const MAX_JSON_BYTES: usize = 16 * 1024;

/// The efforts a version can ask for.
const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh"];

/// What the caller may do beyond the common rules.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Rights {
    /// Whether `task_mode = create` may be written (an admin, or a loop that already has it).
    pub allow_task_create: bool,
    /// Whether an `event` trigger may be written (an admin only): the trigger matches the
    /// payload and starts a run before any tool authorizes the subject, so who may set one is
    /// the mitigation of ADR-0106's known limitation.
    pub allow_event_trigger: bool,
}

/// A fully resolved definition with what is derived from it.
#[derive(Debug, Clone)]
pub(crate) struct Resolved {
    /// The complete definition: every default filled, template-bound members from the template.
    pub definition: LoopDefinition,
    /// The class.
    pub class: LoopClass,
    /// The template as `id@rev`.
    pub template: Option<String>,
    /// `toolset:<id>` and `tool:<name>` entries, sorted.
    pub allowed_tools: Vec<String>,
    /// The ADR-0012 `policies` document.
    pub policies: Value,
    /// The loop's data class: always `None` (a run holds its owner's classes, D9).
    pub data_class: Option<DataClass>,
}

fn err(pointer: impl Into<String>, code: &str, message: impl Into<String>) -> FieldError {
    FieldError::new(pointer, code, message)
}

/// The limits a class gets when the version says nothing (LOOP-FR-52).
fn default_limits(class: LoopClass) -> LimitsDecl {
    LimitsDecl {
        wall_clock_minutes: Some(match class {
            LoopClass::Workflow => 10,
            LoopClass::Agent => 30,
            LoopClass::Sandbox => 60,
        }),
        tool_calls: Some(200),
        proposals: Some(200),
        task_creates: Some(20),
        iterations: Some(40),
    }
}

fn max_wall_clock(class: LoopClass) -> u32 {
    match class {
        LoopClass::Sandbox => MAX_SANDBOX_MINUTES,
        LoopClass::Workflow | LoopClass::Agent => 60,
    }
}

fn check_range(
    errors: &mut Vec<FieldError>,
    pointer: &str,
    value: Option<u32>,
    min: u32,
    max: u32,
) -> Option<u32> {
    match value {
        Some(v) if !(min..=max).contains(&v) => {
            errors.push(err(
                pointer,
                "out_of_range",
                format!("Must be between {min} and {max}."),
            ));
            None
        }
        other => other,
    }
}

/// The tool part of a name: `[a-z][a-z0-9_]*`, at most 40 characters.
fn verb_is_valid(verb: &str) -> bool {
    !verb.is_empty()
        && verb.len() <= 40
        && verb.starts_with(|c: char| c.is_ascii_lowercase())
        && verb
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// A write tool name: `<module>.verb_noun` for a known module, or `<plugin id>.<tool>` for a
/// service plugin (PL8-4).
fn tool_is_valid(name: &str) -> bool {
    let Some((module, verb)) = name.split_once('.') else {
        return false;
    };
    if MODULES.contains(&module) {
        // `directory` is parsed but never stored in a scope list by this release (DR5a)
        return module != "sandbox" && module != "directory" && verb_is_valid(verb);
    }
    plugin_ref_is_valid(name)
}

/// Whether `name` (a `writes` entry) names a tool of a service plugin: its module is not a
/// built-in module (PL8-4 D1).
#[must_use]
pub fn is_plugin_ref(name: &str) -> bool {
    name.split_once('.')
        .is_some_and(|(module, _)| !MODULES.contains(&module))
}

/// The shape of `<plugin id>.<tool>`: the id is `[a-z0-9-]+` (at most 40 characters and not a
/// built-in module), the tool the manifest's normalized form.
fn plugin_ref_is_valid(name: &str) -> bool {
    let Some((id, verb)) = name.split_once('.') else {
        return false;
    };
    !id.is_empty()
        && id.len() <= 40
        && !MODULES.contains(&id)
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && verb_is_valid(verb)
}

/// The most plugin tool references (reads and writes) one version may name.
pub const MAX_PLUGIN_TOOLS: usize = 20;

/// Every plugin tool the definition names: its reads and its plugin writes, with where each is.
pub(crate) fn plugin_refs(def: &LoopDefinition) -> Vec<(PluginRefKind, &str)> {
    let reads = def
        .reads
        .plugin_tools
        .iter()
        .map(|t| (PluginRefKind::Read, t.as_str()));
    let writes = def
        .writes
        .iter()
        .filter(|w| is_plugin_ref(w))
        .map(|w| (PluginRefKind::Write, w.as_str()));
    reads.chain(writes).collect()
}

/// Where a plugin tool reference sits in a definition.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PluginRefKind {
    /// `reads.plugin_tools`.
    Read,
    /// `writes`.
    Write,
}

/// The event types and the equality filter of an `event` trigger (CM5 A).
fn validate_event(
    errors: &mut Vec<FieldError>,
    p: &dyn Fn(&str) -> String,
    t: &TriggerDef,
    rights: Rights,
) {
    use crate::event_trigger::{
        FORBIDDEN_PREFIX, MAX_EVENT_TYPES, MAX_FILTER_ENTRIES, valid_path, valid_type, valid_value,
    };
    if !rights.allow_event_trigger {
        errors.push(err(
            p("kind"),
            "admin_only",
            "Only an admin can start a loop on platform events.",
        ));
    }
    if t.event_types.is_empty() || t.event_types.len() > MAX_EVENT_TYPES {
        errors.push(err(
            p("event_types"),
            "invalid",
            format!("An event trigger lists 1 to {MAX_EVENT_TYPES} event types."),
        ));
    }
    for (n, ty) in t.event_types.iter().enumerate() {
        if !valid_type(ty) {
            errors.push(err(
                p(&format!("event_types/{n}")),
                "invalid",
                "An event type looks like `module.entity.verb`.",
            ));
        } else if ty.starts_with(FORBIDDEN_PREFIX) {
            errors.push(err(
                p(&format!("event_types/{n}")),
                "not_allowed",
                "A loop cannot start on the runs of loops.",
            ));
        }
    }
    if t.event_filter.len() > MAX_FILTER_ENTRIES {
        errors.push(err(
            p("event_filter"),
            "too_many",
            format!("At most {MAX_FILTER_ENTRIES} filter entries."),
        ));
    }
    for (path, value) in &t.event_filter {
        if !valid_path(path) {
            errors.push(err(
                p(&format!("event_filter/{path}")),
                "invalid",
                "A filter path is dotted payload keys, at most five.",
            ));
        } else if !valid_value(value) {
            errors.push(err(
                p(&format!("event_filter/{path}")),
                "invalid",
                "A filter value is a short string, a number or a boolean.",
            ));
        }
    }
}

fn validate_trigger(
    errors: &mut Vec<FieldError>,
    base: &str,
    i: usize,
    t: &TriggerDef,
    has_template: bool,
    rights: Rights,
    now: Timestamp,
) -> TriggerDef {
    let p = |field: &str| format!("{base}/triggers/{i}/{field}");
    let mut out = t.clone();
    match t.kind {
        TriggerKind::Cron => {
            let timezone = t.timezone.clone().unwrap_or_else(|| "UTC".to_owned());
            match &t.cron {
                None => errors.push(err(
                    p("cron"),
                    "required",
                    "A cron trigger needs a pattern.",
                )),
                Some(cron) => {
                    if let Err(e) = wrapt_jobs::next_fires(cron, &timezone, now, 1) {
                        // Say whether the pattern or the zone is wrong, by probing UTC.
                        let pointer = if wrapt_jobs::next_fires(cron, "UTC", now, 1).is_ok() {
                            p("timezone")
                        } else {
                            p("cron")
                        };
                        errors.push(err(
                            pointer,
                            "invalid",
                            format!("Not a valid 5-field cron pattern with an IANA zone: {e}"),
                        ));
                    }
                }
            }
            out.timezone = Some(timezone);
            out.catch_up = Some(t.catch_up.unwrap_or(CatchUp::None));
        }
        TriggerKind::Event => {
            if t.cron.is_some() || t.timezone.is_some() || t.catch_up.is_some() {
                errors.push(err(
                    p("cron"),
                    "not_allowed",
                    "An event trigger has no schedule.",
                ));
            }
            out.catch_up = None;
            validate_event(errors, &p, t, rights);
        }
        TriggerKind::Manual => {
            if t.cron.is_some() || t.timezone.is_some() || t.catch_up.is_some() {
                errors.push(err(
                    p("cron"),
                    "not_allowed",
                    "A manual trigger has no schedule.",
                ));
            }
            out.catch_up = None;
        }
    }
    if t.kind != TriggerKind::Event && (!t.event_types.is_empty() || !t.event_filter.is_empty()) {
        errors.push(err(
            p("event_types"),
            "not_allowed",
            "Only an event trigger has event types and a filter.",
        ));
    }
    if t.precondition.is_some() && !has_template {
        errors.push(err(
            p("precondition"),
            "not_allowed",
            "Preconditions are coded in templates.",
        ));
    }
    if let Some(name) = &t.precondition
        && (name.is_empty()
            || name.len() > 60
            || !name
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'))
    {
        errors.push(err(
            p("precondition"),
            "invalid",
            "Not a precondition name.",
        ));
    }
    out
}

/// Validates and normalizes everything except template binding; `def.class` must be set.
#[allow(clippy::too_many_lines)]
/// The machine of a new `sandbox` definition (threads-ux-v2 D9): `size`, `project`, `branch` and
/// `image_channel`. Repos are named by the project; versions stored before projects keep their
/// `repos` and still run, but a new version cannot.
fn validate_machine(
    machine: &serde_json::Map<String, Value>,
    base: &str,
    errors: &mut Vec<FieldError>,
) {
    for key in machine.keys() {
        match key.as_str() {
            "size" | "project" | "branch" | "image_channel" => {}
            "repos" => errors.push(err(
                format!("{base}/machine/repos"),
                "not_allowed",
                "Name a project instead of repos.",
            )),
            _ => errors.push(err(
                format!("{base}/machine/{key}"),
                "unknown_key",
                "Not a machine setting.",
            )),
        }
    }
    // A platform project's id or slug or, in release N and N+1, the id or name of a Threads
    // project that was merged into the first project (ADR-0112): never refused for being a legacy
    // value. The run resolves it, through the Threads lookup, when it starts; the stored version
    // is not rewritten.
    if let Some(project) = machine.get("project")
        && !project
            .as_str()
            .is_some_and(|p| !p.trim().is_empty() && p.chars().count() <= 200)
    {
        errors.push(err(
            format!("{base}/machine/project"),
            "invalid",
            "The project is a slug, an id or a name.",
        ));
    }
    if machine.get("branch").is_some_and(|b| !b.is_string()) {
        errors.push(err(
            format!("{base}/machine/branch"),
            "invalid",
            "The branch is a name.",
        ));
    }
}

fn validate_core(
    mut def: LoopDefinition,
    base: &str,
    rights: Rights,
    now: Timestamp,
) -> Result<LoopDefinition, Vec<FieldError>> {
    let mut errors = Vec::new();
    let class = def.class.unwrap_or(LoopClass::Sandbox);
    let has_template = def.template.is_some();

    if def.instructions.chars().count() > MAX_INSTRUCTIONS {
        errors.push(err(
            format!("{base}/instructions"),
            "too_long",
            format!("Instructions are at most {MAX_INSTRUCTIONS} characters."),
        ));
    }

    // Agent, model and effort.
    match (class, def.agent) {
        (LoopClass::Workflow, Some(_)) => errors.push(err(
            format!("{base}/agent"),
            "not_allowed",
            "A workflow loop runs no agent.",
        )),
        (LoopClass::Agent | LoopClass::Sandbox, None) => def.agent = Some(LoopAgent::Claude),
        _ => {}
    }
    for (field, value) in [("model", &def.model), ("effort", &def.effort)] {
        if let Some(v) = value
            && (v.is_empty() || v.len() > 100)
        {
            errors.push(err(
                format!("{base}/{field}"),
                "invalid",
                "Must be 1 to 100 characters.",
            ));
        }
    }
    if let Some(e) = &def.effort
        && !EFFORTS.contains(&e.as_str())
    {
        errors.push(err(
            format!("{base}/effort"),
            "invalid",
            "Must be low, medium, high or xhigh.",
        ));
    }

    // Triggers.
    if def.triggers.len() > MAX_TRIGGERS {
        errors.push(err(
            format!("{base}/triggers"),
            "too_many",
            format!("At most {MAX_TRIGGERS} triggers."),
        ));
    }
    def.triggers = def
        .triggers
        .iter()
        .enumerate()
        .map(|(i, t)| validate_trigger(&mut errors, base, i, t, has_template, rights, now))
        .collect();

    // Reads.
    let mut reads = def.reads.clone();
    for (i, m) in reads.integrations.iter().enumerate() {
        if !crate::integrations::is_known(m) {
            errors.push(err(
                format!("{base}/reads/integrations/{i}"),
                "unknown_integration",
                format!("Not an integration ({}).", crate::integrations::listing()),
            ));
        }
    }
    reads.integrations = sorted_unique(reads.integrations);
    for (i, t) in reads.plugin_tools.iter().enumerate() {
        if !plugin_ref_is_valid(t) {
            errors.push(err(
                format!("{base}/reads/plugin_tools/{i}"),
                "invalid_tool",
                "Plugin tools are named <plugin id>.<tool>.",
            ));
        }
    }
    reads.plugin_tools = sorted_unique(reads.plugin_tools);
    def.reads = reads;

    // Writes.
    for (i, w) in def.writes.iter().enumerate() {
        if !tool_is_valid(w) {
            errors.push(err(
                format!("{base}/writes/{i}"),
                "invalid_tool",
                "Write tools are named <module>.verb_noun for a known module.",
            ));
        }
    }
    def.writes = sorted_unique(std::mem::take(&mut def.writes));
    let plugin_refs = plugin_refs(&def);
    if plugin_refs.len() > MAX_PLUGIN_TOOLS {
        errors.push(err(
            format!("{base}/reads/plugin_tools"),
            "too_many",
            format!("At most {MAX_PLUGIN_TOOLS} plugin tools."),
        ));
    }
    if class == LoopClass::Workflow
        && let Some((kind, name)) = plugin_refs.first()
    {
        let pointer = match kind {
            PluginRefKind::Read => format!("{base}/reads/plugin_tools"),
            PluginRefKind::Write => format!(
                "{base}/writes/{}",
                def.writes.iter().position(|w| w == name).unwrap_or(0)
            ),
        };
        errors.push(err(
            pointer,
            "plugin_tools_need_agent_class",
            "Only agent and sandbox loops use plugin tools.",
        ));
    }

    // Output policy.
    match (def.output.policy, def.output.min_confidence) {
        (OutputPolicyMode::DirectAbove, Some(c)) if c > 0.0 && c <= 1.0 => {}
        (OutputPolicyMode::DirectAbove, _) => errors.push(err(
            format!("{base}/output/min_confidence"),
            "invalid",
            "direct_above needs a confidence above 0 and at most 1.",
        )),
        (_, Some(_)) => errors.push(err(
            format!("{base}/output/min_confidence"),
            "not_allowed",
            "Only direct_above takes a confidence.",
        )),
        _ => {}
    }
    if let Some(g) = &def.output.guards
        && (!g.is_object() || g.to_string().len() > MAX_JSON_BYTES)
    {
        errors.push(err(
            format!("{base}/output/guards"),
            "invalid",
            "Guards are a small JSON object.",
        ));
    }

    // Task mode.
    let task_mode = def.task_mode.unwrap_or(TaskMode::Suggest);
    if task_mode == TaskMode::Create && !rights.allow_task_create {
        errors.push(err(
            format!("{base}/task_mode"),
            "admin_only",
            "Only an admin can let a loop create tasks directly; use suggest.",
        ));
    }
    def.task_mode = Some(task_mode);

    // Outbound.
    if !def.outbound.is_empty() {
        errors.push(err(
            format!("{base}/outbound"),
            "not_available",
            "Outbound channels are not available yet.",
        ));
    }

    // Limits.
    let defaults = default_limits(class);
    let l = def.limits;
    let wall = check_range(
        &mut errors,
        &format!("{base}/limits/wall_clock_minutes"),
        l.wall_clock_minutes,
        1,
        max_wall_clock(class),
    );
    let tool_calls = check_range(
        &mut errors,
        &format!("{base}/limits/tool_calls"),
        l.tool_calls,
        1,
        1000,
    );
    let proposals = check_range(
        &mut errors,
        &format!("{base}/limits/proposals"),
        l.proposals,
        1,
        1000,
    );
    let task_creates = check_range(
        &mut errors,
        &format!("{base}/limits/task_creates"),
        l.task_creates,
        0,
        100,
    );
    let iterations = check_range(
        &mut errors,
        &format!("{base}/limits/iterations"),
        l.iterations,
        1,
        200,
    );
    def.limits = LimitsDecl {
        wall_clock_minutes: wall.or(defaults.wall_clock_minutes),
        tool_calls: tool_calls.or(defaults.tool_calls),
        proposals: proposals.or(defaults.proposals),
        task_creates: task_creates.or(defaults.task_creates),
        iterations: iterations.or(defaults.iterations),
    };

    // Concurrency.
    // Events are not dropped while a run is busy: they queue (LOOP-FR-16, at most 50 waiting).
    let on_events = def.triggers.iter().any(|t| t.kind == TriggerKind::Event);
    let concurrency = def.concurrency.unwrap_or(ConcurrencyDecl {
        mode: if on_events {
            ConcurrencyMode::Queue
        } else {
            ConcurrencyMode::SkipIfRunning
        },
        parallel: None,
    });
    match (concurrency.mode, concurrency.parallel) {
        (ConcurrencyMode::Parallel, Some(n)) if (2..=MAX_PARALLEL).contains(&n) => {}
        (ConcurrencyMode::Parallel, _) => errors.push(err(
            format!("{base}/concurrency/parallel"),
            "out_of_range",
            format!("parallel needs a number from 2 to {MAX_PARALLEL}."),
        )),
        (_, Some(_)) => errors.push(err(
            format!("{base}/concurrency/parallel"),
            "not_allowed",
            "Only parallel takes a number.",
        )),
        _ => {}
    }
    def.concurrency = Some(concurrency);

    // Alerts, machine, skills, inputs.
    if def.alert_recipients.len() > MAX_RECIPIENTS {
        errors.push(err(
            format!("{base}/alert_recipients"),
            "too_many",
            format!("At most {MAX_RECIPIENTS} recipients."),
        ));
    }
    def.alert_recipients = {
        let mut seen = BTreeSet::new();
        def.alert_recipients
            .iter()
            .filter(|u| seen.insert(u.as_uuid()))
            .copied()
            .collect()
    };
    if class != LoopClass::Sandbox {
        if def.machine.is_some() {
            errors.push(err(
                format!("{base}/machine"),
                "not_allowed",
                "Only sandbox loops have a machine.",
            ));
        }
        if !def.skills.is_empty() {
            errors.push(err(
                format!("{base}/skills"),
                "not_allowed",
                "Only sandbox loops install skills.",
            ));
        }
    }
    if let Some(m) = &def.machine
        && (!m.is_object() || m.to_string().len() > MAX_JSON_BYTES)
    {
        errors.push(err(
            format!("{base}/machine"),
            "invalid",
            "The machine is a small JSON object.",
        ));
    }
    if let Some(m) = def.machine.as_ref().and_then(Value::as_object) {
        validate_machine(m, base, &mut errors);
    }
    if def.skills.len() > 20 {
        errors.push(err(
            format!("{base}/skills"),
            "too_many",
            "At most 20 skills.",
        ));
    }
    for (i, s) in def.skills.iter().enumerate() {
        if s.is_empty()
            || s.len() > 100
            || !s
                .chars()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        {
            errors.push(err(
                format!("{base}/skills/{i}"),
                "invalid",
                "Not a skill name.",
            ));
        }
    }
    if Value::Object(def.inputs.clone()).to_string().len() > MAX_JSON_BYTES {
        errors.push(err(
            format!("{base}/inputs"),
            "too_long",
            "Inputs are at most 16 KB.",
        ));
    }

    if errors.is_empty() {
        Ok(def)
    } else {
        Err(errors)
    }
}

fn sorted_unique(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

/// Validates a definition that is already bound (a template file, as one).
pub(crate) fn check_template_definition(def: &LoopDefinition) -> Result<(), String> {
    let now: Timestamp = "2026-01-01T00:00:00Z"
        .parse()
        .map_err(|_| "clock".to_owned())?;
    // The integrations of a template are checked by the template rules (shipped templates name
    // theirs without registration), so the definition rules see none.
    let mut def = def.clone();
    def.reads.integrations.clear();
    validate_core(
        def,
        "",
        Rights {
            allow_task_create: true,
            allow_event_trigger: true,
        },
        now,
    )
    .map(|_| ())
    .map_err(|e| {
        e.iter()
            .map(|f| format!("{}: {}", f.pointer, f.message))
            .collect::<Vec<_>>()
            .join("; ")
    })
}

/// Resolves `def`: binds its template, fills defaults, validates and derives. `base` is the JSON
/// pointer of the definition in the request (`/definition`).
///
/// # Errors
/// [`LoopsError::InvalidDefinition`] with every problem found.
pub(crate) fn resolve(
    mut def: LoopDefinition,
    base: &str,
    rights: Rights,
    now: Timestamp,
) -> Result<Resolved, LoopsError> {
    let mut errors = Vec::new();
    let mut template_id = None;

    if let Some(reference) = def.template.clone() {
        if let Some(t) = templates::find(&reference) {
            template_id = Some(t.versioned_id());
            if def.class.is_some_and(|c| c != t.class()) {
                errors.push(err(
                    format!("{base}/class"),
                    "template_bound",
                    "The class comes from the template.",
                ));
            }
            def.class = Some(t.class());
            def.agent = t.agent();
            def.reads = t.reads();
            def.writes = t.writes();
            def.output = t.output();
            def.task_mode = Some(t.task_mode());
            def.outbound = Vec::new();
            if def.instructions.trim().is_empty() {
                def.instructions = t.instructions().to_owned();
            }
            if def.triggers.is_empty() {
                def.triggers = t.trigger().into_iter().collect();
            }
            // The template's limits are the base; the version may tighten or change them.
            let tl = t.limits();
            def.limits = LimitsDecl {
                wall_clock_minutes: def.limits.wall_clock_minutes.or(tl.wall_clock_minutes),
                tool_calls: def.limits.tool_calls.or(tl.tool_calls),
                proposals: def.limits.proposals.or(tl.proposals),
                task_creates: def.limits.task_creates.or(tl.task_creates),
                iterations: def.limits.iterations.or(tl.iterations),
            };
            if let Some(skill) = t.skill() {
                def.skills = vec![skill.to_owned()];
            }
            match t.resolve_inputs(&def.inputs) {
                Ok(inputs) => def.inputs = inputs,
                Err(problems) => {
                    for (pointer, message) in problems {
                        errors.push(err(format!("{base}{pointer}"), "invalid", message));
                    }
                }
            }
        } else {
            errors.push(err(
                format!("{base}/template"),
                "unknown_template",
                "Unknown template or revision.",
            ));
        }
    }

    let class = def.class.unwrap_or(LoopClass::Sandbox);
    def.class = Some(class);
    if class == LoopClass::Workflow && def.template.is_none() {
        errors.push(err(
            format!("{base}/template"),
            "required",
            "A workflow loop is a coded template; choose one.",
        ));
    }
    def.template = template_id.clone();

    let def = match validate_core(def, base, rights, now) {
        Ok(d) => d,
        Err(mut more) => {
            errors.append(&mut more);
            return Err(LoopsError::InvalidDefinition(errors));
        }
    };
    if !errors.is_empty() {
        return Err(LoopsError::InvalidDefinition(errors));
    }

    let allowed_tools = allowed_tools(&def);
    let policies = policies(&def);
    Ok(Resolved {
        class,
        template: template_id,
        data_class: None,
        allowed_tools,
        policies,
        definition: def,
    })
}

/// The company modules a loop reads (D9): every module with a read toolset that holds company
/// data. A run reads all of them as far as its owner can.
pub const COMPANY_MODULES: &[&str] = &[
    "tasks",
    "notes",
    "meetings",
    "threads",
    "web",
    "product",
    "ab",
    "revenue",
    "crm",
    "campaigns",
];

/// The tool list frozen with a version (AG7 D9): the core read tools, the read toolset of every
/// company module, each declared write tool, the declared `internet` tools and
/// `loops.report_run`. The migration `reads_everything` mirrors this rule in SQL.
#[must_use]
pub fn allowed_tools(def: &LoopDefinition) -> Vec<String> {
    let mut tools = BTreeSet::new();
    tools.insert("toolset:core".to_owned());
    for m in COMPANY_MODULES {
        if wrapt_core::principal::TOOLSET_IDS.contains(m) {
            tools.insert(format!("toolset:{m}"));
        }
    }
    for w in &def.writes {
        tools.insert(format!("tool:{w}"));
        // A run that drafts mail reads its own drafts, to skip a follow-up already waiting.
        if w == "outreach.draft" {
            tools.insert("tool:outreach.drafts".to_owned());
        }
    }
    for t in &def.reads.plugin_tools {
        tools.insert(format!("tool:{t}"));
    }
    if def.reads.internet.search {
        tools.insert("tool:internet.search".to_owned());
    }
    if def.reads.internet.fetch {
        tools.insert("tool:internet.fetch".to_owned());
    }
    tools.insert("tool:loops.report_run".to_owned());
    tools.into_iter().collect()
}

/// The modules the `writes` tools write: each tool's own module, and the module a tool writes
/// through as the caller: `campaigns.add_task` creates its task in Tasks, `upsert_partner` creates
/// a CRM person for `new_person`, `log_feedback` routes to a task (Tasks) or product notes
/// (Notes). All of it stays within the loop owner's own permissions.
pub(crate) fn written_modules(writes: &[String]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for w in writes {
        if is_plugin_ref(w) {
            // A plugin write is filed as a proposal in the plugins module (PL8-4 D4).
            out.insert(wrapt_plugins_api::MODULE.to_owned());
            continue;
        }
        if let Some((m, _)) = w.split_once('.') {
            out.insert(m.to_owned());
        }
        match w.as_str() {
            "campaigns.add_task" => {
                out.insert("tasks".to_owned());
            }
            "campaigns.upsert_partner" => {
                out.insert("crm".to_owned());
            }
            "campaigns.log_feedback" => {
                out.insert("tasks".to_owned());
                out.insert("notes".to_owned());
            }
            _ => {}
        }
    }
    out
}

/// The policies document a version of `def` freezes, for tests that issue the run's grant.
#[doc(hidden)]
#[must_use]
pub fn frozen_policies(def: &LoopDefinition) -> Value {
    policies(def)
}

/// The write policies (ADR-0012 form): one entry per declared write scope, the rest denied.
fn policies(def: &LoopDefinition) -> Value {
    let mut out = serde_json::Map::new();
    let scopes = written_modules(&def.writes);
    for m in scopes {
        let mut entry = serde_json::Map::new();
        // Mail is never direct (ADR-0110 §4): an `outreach.draft` is a proposal a person approves,
        // whatever the loop's output policy says.
        // A plugin write is held for review whatever the output policy (ADR-0115 A2, D4).
        let mode = if m == "outreach" || m == wrapt_plugins_api::MODULE {
            OutputPolicyMode::Review
        } else {
            def.output.policy
        };
        entry.insert("mode".to_owned(), json!(mode.as_str()));
        if let Some(c) = def.output.min_confidence
            && mode == OutputPolicyMode::DirectAbove
        {
            entry.insert("min_confidence".to_owned(), json!(c));
        }
        if let Some(g) = &def.output.guards {
            entry.insert("guards".to_owned(), g.clone());
        }
        out.insert(format!("{m}:write"), Value::Object(entry));
    }
    out.insert("*".to_owned(), json!({"mode": "deny"}));
    Value::Object(out)
}

/// The JSON text of `value` with object keys in sorted order, so that equal documents have equal
/// digests whatever their member order.
pub(crate) fn canonical(value: &Value) -> String {
    match value {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| {
                    format!(
                        "{}:{}",
                        Value::String(k.clone()),
                        canonical(&map[k.as_str()])
                    )
                })
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(canonical).collect();
            format!("[{}]", parts.join(","))
        }
        other => other.to_string(),
    }
}

/// The effective access of a resolved version and its digest (LOOP-FR-06).
pub(crate) fn effective_access(version: u32, r: &Resolved) -> EffectiveAccess {
    let d = &r.definition;
    let reads: ReadsDecl = d.reads.clone();
    let task_mode = d.task_mode.unwrap_or(TaskMode::Suggest);
    let document = json!({
        "reads": reads,
        "writes": d.writes,
        "allowed_tools": r.allowed_tools,
        "policies": r.policies,
        "task_mode": task_mode,
        "outbound": d.outbound,
    });
    let digest = format!("{:x}", Sha256::digest(canonical(&document).as_bytes()));
    EffectiveAccess {
        version,
        class: r.class,
        template: r.template.clone(),
        reads,
        classes: Vec::new(),
        writes: d.writes.clone(),
        allowed_tools: r.allowed_tools.clone(),
        policies: r.policies.clone(),
        task_mode,
        outbound: d.outbound.clone(),
        digest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PINNED_DIGEST: &str = "401c98dc67ae7864bd1398e3e60f6a439a96f2089ea698c8bfa5b3dc43f20a22";

    fn now() -> Timestamp {
        "2026-10-25T12:00:00Z".parse().unwrap()
    }

    fn rights() -> Rights {
        Rights {
            allow_task_create: false,
            allow_event_trigger: true,
        }
    }

    fn sandbox() -> LoopDefinition {
        LoopDefinition {
            instructions: "Do the thing.".to_owned(),
            ..Default::default()
        }
    }

    fn pointers(e: LoopsError) -> Vec<String> {
        match e {
            LoopsError::InvalidDefinition(f) => f.into_iter().map(|f| f.pointer).collect(),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_write_tool_never_names_the_directory_module() {
        // DR5a: a loop's grant stores a `<module>:write` scope; this release never stores a
        // `directory:*` scope (the release before it cannot read one).
        assert!(tool_is_valid("tasks.create_task"));
        assert!(!tool_is_valid("directory.create_person"));
        assert!(!tool_is_valid("sandbox.anything"));
        assert!(!is_plugin_ref("directory.create_person"));
    }

    #[test]
    fn defaults_per_class() {
        let r = resolve(sandbox(), "/definition", rights(), now()).unwrap();
        assert_eq!(r.class, LoopClass::Sandbox);
        assert_eq!(r.definition.agent, Some(LoopAgent::Claude));
        assert_eq!(r.definition.limits.wall_clock_minutes, Some(60));
        assert_eq!(r.definition.limits.tool_calls, Some(200));
        assert_eq!(r.definition.limits.task_creates, Some(20));
        assert_eq!(r.definition.limits.iterations, Some(40));
        assert_eq!(
            r.definition.concurrency.unwrap().mode,
            ConcurrencyMode::SkipIfRunning
        );
        assert_eq!(r.definition.task_mode, Some(TaskMode::Suggest));
        let w = resolve(
            LoopDefinition {
                template: Some("weekly_digest".into()),
                inputs: json!({"space": "S"}).as_object().unwrap().clone(),
                ..Default::default()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap();
        assert_eq!(w.definition.limits.wall_clock_minutes, Some(10));
        assert_eq!(w.template.as_deref(), Some("weekly_digest@1"));
        assert_eq!(w.definition.triggers.len(), 1);
    }

    #[test]
    fn a_workflow_needs_a_template() {
        let e = resolve(
            LoopDefinition {
                class: Some(LoopClass::Workflow),
                ..sandbox()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap_err();
        assert_eq!(pointers(e), ["/definition/template"]);
    }

    #[test]
    fn template_bound_members_come_from_the_file() {
        let r = resolve(
            LoopDefinition {
                template: Some("weekly_digest".into()),
                writes: vec!["tasks.create".into()],
                inputs: json!({"space": "S"}).as_object().unwrap().clone(),
                ..Default::default()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap();
        assert_eq!(r.definition.reads, ReadsDecl::default());
        assert_eq!(r.definition.writes, ["notes.create"]);
        assert_eq!(r.definition.output.policy, OutputPolicyMode::Direct);
        let bad = resolve(
            LoopDefinition {
                template: Some("weekly_digest".into()),
                class: Some(LoopClass::Agent),
                ..Default::default()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap_err();
        let p = pointers(bad);
        assert!(p.contains(&"/definition/class".to_owned()), "{p:?}");
        assert!(p.contains(&"/definition/inputs/space".to_owned()), "{p:?}");
    }

    fn event_def(t: TriggerDef) -> LoopDefinition {
        LoopDefinition {
            triggers: vec![t],
            ..sandbox()
        }
    }

    fn event(types: &[&str], filter: &[(&str, Value)]) -> TriggerDef {
        TriggerDef {
            kind: TriggerKind::Event,
            cron: None,
            timezone: None,
            catch_up: None,
            precondition: None,
            event_types: types.iter().map(|t| (*t).to_owned()).collect(),
            event_filter: filter
                .iter()
                .map(|(k, v)| ((*k).to_owned(), v.clone()))
                .collect(),
        }
    }

    #[test]
    fn an_event_trigger_validates_and_makes_the_loop_queue() {
        let r = resolve(
            event_def(event(
                &["campaigns.readout.recorded"],
                &[("kind", json!("snapshot")), ("window.n", json!(2))],
            )),
            "/definition",
            rights(),
            now(),
        )
        .unwrap();
        assert_eq!(r.definition.triggers[0].kind, TriggerKind::Event);
        assert_eq!(r.definition.triggers[0].catch_up, None);
        assert_eq!(
            r.definition.concurrency.unwrap().mode,
            ConcurrencyMode::Queue
        );
    }

    #[test]
    fn an_explicit_concurrency_wins_over_the_event_default() {
        let mut d = event_def(event(&["campaigns.readout.recorded"], &[]));
        d.concurrency = Some(ConcurrencyDecl {
            mode: ConcurrencyMode::SkipIfRunning,
            parallel: None,
        });
        let r = resolve(d, "/definition", rights(), now()).unwrap();
        assert_eq!(
            r.definition.concurrency.unwrap().mode,
            ConcurrencyMode::SkipIfRunning
        );
    }

    #[test]
    fn a_bad_event_trigger_reports_pointers() {
        let eleven: Vec<String> = (0..11).map(|n| format!("a.b.c{n}")).collect();
        let refs: Vec<&str> = eleven.iter().map(String::as_str).collect();
        for (def, pointer) in [
            (event(&[], &[]), "/definition/triggers/0/event_types"),
            (event(&refs, &[]), "/definition/triggers/0/event_types"),
            (
                event(&["nonsense"], &[]),
                "/definition/triggers/0/event_types/0",
            ),
            (
                event(&["loops.run.succeeded"], &[]),
                "/definition/triggers/0/event_types/0",
            ),
            (
                event(&["a.b.c"], &[("a..b", json!(1))]),
                "/definition/triggers/0/event_filter/a..b",
            ),
            (
                event(&["a.b.c"], &[("a", json!({"x": 1}))]),
                "/definition/triggers/0/event_filter/a",
            ),
            (
                event(&["a.b.c"], &[("a", Value::Null)]),
                "/definition/triggers/0/event_filter/a",
            ),
        ] {
            let e = resolve(event_def(def), "/definition", rights(), now()).unwrap_err();
            assert_eq!(pointers(e), [pointer]);
        }
    }

    #[test]
    fn an_event_trigger_has_no_cron_and_a_cron_trigger_has_no_events() {
        let mut with_cron = event(&["a.b.c"], &[]);
        with_cron.cron = Some("0 8 * * 1".into());
        let e = resolve(event_def(with_cron), "/definition", rights(), now()).unwrap_err();
        assert_eq!(pointers(e), ["/definition/triggers/0/cron"]);

        let mut cron_with_events = event(&["a.b.c"], &[]);
        cron_with_events.kind = TriggerKind::Cron;
        cron_with_events.cron = Some("0 8 * * 1".into());
        let e = resolve(event_def(cron_with_events), "/definition", rights(), now()).unwrap_err();
        assert_eq!(pointers(e), ["/definition/triggers/0/event_types"]);
    }

    #[test]
    fn the_rules_report_json_pointers() {
        let e = resolve(
            LoopDefinition {
                instructions: "x".repeat(20_001),
                agent: Some(LoopAgent::Codex),
                class: Some(LoopClass::Agent),
                triggers: vec![
                    TriggerDef {
                        kind: TriggerKind::Cron,
                        cron: Some("* * * *".into()),
                        timezone: None,
                        catch_up: None,
                        precondition: None,
                        event_types: Vec::new(),
                        event_filter: Default::default(),
                    },
                    TriggerDef {
                        kind: TriggerKind::Cron,
                        cron: Some("0 8 * * 1".into()),
                        timezone: Some("Mars/Base".into()),
                        catch_up: None,
                        precondition: None,
                        event_types: Vec::new(),
                        event_filter: Default::default(),
                    },
                ],
                reads: ReadsDecl {
                    integrations: vec!["slack".into()],
                    ..Default::default()
                },
                writes: vec!["tasks".into(), "Nope.create".into()],
                task_mode: Some(TaskMode::Create),
                outbound: vec![json!({})],
                limits: LimitsDecl {
                    wall_clock_minutes: Some(500),
                    ..Default::default()
                },
                concurrency: Some(ConcurrencyDecl {
                    mode: ConcurrencyMode::Parallel,
                    parallel: Some(6),
                }),
                output: wrapt_loops_api::OutputDecl {
                    policy: OutputPolicyMode::DirectAbove,
                    min_confidence: None,
                    guards: None,
                },
                ..Default::default()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap_err();
        let p = pointers(e);
        for want in [
            "/definition/instructions",
            "/definition/triggers/0/cron",
            "/definition/triggers/1/timezone",
            "/definition/reads/integrations/0",
            "/definition/writes/0",
            "/definition/writes/1",
            "/definition/task_mode",
            "/definition/outbound",
            "/definition/limits/wall_clock_minutes",
            "/definition/concurrency/parallel",
            "/definition/output/min_confidence",
        ] {
            assert!(p.contains(&want.to_owned()), "{want} missing in {p:?}");
        }
    }

    #[test]
    fn a_loop_that_drafts_mail_may_read_its_drafts() {
        let r = resolve(
            LoopDefinition {
                writes: vec!["outreach.draft".into()],
                ..sandbox()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap();
        assert!(r.allowed_tools.contains(&"tool:outreach.draft".to_owned()));
        assert!(
            r.allowed_tools.contains(&"tool:outreach.drafts".to_owned()),
            "{:?}",
            r.allowed_tools
        );
        // A loop that does not draft mail gets no mail tool.
        let r = resolve(sandbox(), "/definition", rights(), now()).unwrap();
        assert!(!r.allowed_tools.iter().any(|t| t.contains("outreach")));
    }

    #[test]
    fn allowed_tools_and_policies_follow_the_declaration() {
        let r = resolve(
            LoopDefinition {
                reads: ReadsDecl {
                    internet: wrapt_loops_api::InternetDecl {
                        search: true,
                        fetch: false,
                    },
                    ..Default::default()
                },
                writes: vec!["tasks.create".into(), "notes.create".into()],
                output: wrapt_loops_api::OutputDecl {
                    policy: OutputPolicyMode::DirectAbove,
                    min_confidence: Some(0.8),
                    guards: Some(json!({"max_items_per_run": 3})),
                },
                ..sandbox()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap();
        assert_eq!(
            r.allowed_tools,
            [
                "tool:internet.search",
                "tool:loops.report_run",
                "tool:notes.create",
                "tool:tasks.create",
                "toolset:ab",
                "toolset:campaigns",
                "toolset:core",
                "toolset:crm",
                "toolset:meetings",
                "toolset:notes",
                "toolset:product",
                "toolset:revenue",
                "toolset:tasks",
                "toolset:threads",
                "toolset:web",
            ]
        );
        assert_eq!(
            r.policies,
            json!({
                "notes:write": {"mode": "direct_above", "min_confidence": 0.8, "guards": {"max_items_per_run": 3}},
                "tasks:write": {"mode": "direct_above", "min_confidence": 0.8, "guards": {"max_items_per_run": 3}},
                "*": {"mode": "deny"}
            })
        );
        // ADR-0009 accepts what we generate.
        let parsed: wrapt_core::principal::WritePolicies =
            serde_json::from_value(r.policies.clone()).unwrap();
        assert_eq!(parsed.len(), 3);
    }

    #[test]
    fn the_digest_is_stable_and_follows_access() {
        let a = resolve(sandbox(), "/definition", rights(), now()).unwrap();
        let b = resolve(
            LoopDefinition {
                instructions: "Other words.".into(),
                ..sandbox()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap();
        let c = resolve(
            LoopDefinition {
                reads: ReadsDecl {
                    integrations: vec!["github".into()],
                    ..Default::default()
                },
                ..sandbox()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap();
        let (da, db, dc) = (
            effective_access(1, &a).digest,
            effective_access(2, &b).digest,
            effective_access(1, &c).digest,
        );
        assert_eq!(da, db, "instructions are not access");
        assert_ne!(da, dc);
        assert_eq!(da.len(), 64);
    }

    #[test]
    fn canonical_json_sorts_keys() {
        assert_eq!(
            canonical(&json!({"b": [1, {"d": 1, "c": 2}], "a": null})),
            r#"{"a":null,"b":[1,{"c":2,"d":1}]}"#
        );
    }

    fn agent() -> LoopDefinition {
        LoopDefinition {
            class: Some(LoopClass::Agent),
            ..sandbox()
        }
    }

    #[test]
    fn plugin_tools_parse_and_round_trip() {
        let def: LoopDefinition = serde_json::from_value(json!({
            "class": "agent",
            "instructions": "x",
            "reads": {"plugin_tools": ["acme-sync.lookup"]},
            "writes": ["acme-sync.push"],
        }))
        .unwrap();
        assert_eq!(def.reads.plugin_tools, ["acme-sync.lookup"]);
        let r = resolve(def, "/definition", rights(), now()).unwrap();
        let back: LoopDefinition =
            serde_json::from_value(serde_json::to_value(&r.definition).unwrap()).unwrap();
        assert_eq!(back, r.definition);
        assert_eq!(back.reads.plugin_tools, ["acme-sync.lookup"]);
        assert_eq!(back.writes, ["acme-sync.push"]);
        // The stored form reads back too, leniently.
        let stored: wrapt_loops_api::StoredReads =
            serde_json::from_value(serde_json::to_value(&back.reads).unwrap()).unwrap();
        assert_eq!(ReadsDecl::from(stored), back.reads);
    }

    #[test]
    fn the_digest_of_a_definition_without_plugin_tools_is_unchanged() {
        let r = resolve(sandbox(), "/definition", rights(), now()).unwrap();
        let access = effective_access(1, &r);
        assert_eq!(
            serde_json::to_value(&access.reads).unwrap(),
            json!({"integrations": [], "internet": {"search": false, "fetch": false}})
        );
        assert_eq!(access.digest, PINNED_DIGEST);
    }

    #[test]
    fn plugin_tool_names_are_checked_in_shape() {
        for bad in [
            "acme",
            "Acme.x",
            "acme sync.x",
            "acme.X",
            "acme.",
            ".x",
            "tasks.x",
            "a_b.c",
        ] {
            let e = resolve(
                LoopDefinition {
                    reads: ReadsDecl {
                        plugin_tools: vec![bad.to_owned()],
                        ..ReadsDecl::default()
                    },
                    ..agent()
                },
                "/definition",
                rights(),
                now(),
            )
            .unwrap_err();
            assert_eq!(pointers(e), ["/definition/reads/plugin_tools/0"], "{bad}");
        }
        let e = resolve(
            LoopDefinition {
                writes: vec!["acme sync.push".to_owned()],
                ..agent()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap_err();
        assert_eq!(pointers(e), ["/definition/writes/0"]);
    }

    #[test]
    fn plugin_tools_are_sorted_deduplicated_and_capped() {
        let r = resolve(
            LoopDefinition {
                reads: ReadsDecl {
                    plugin_tools: vec!["b-p.x".into(), "a-p.x".into(), "b-p.x".into()],
                    ..ReadsDecl::default()
                },
                ..agent()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap();
        assert_eq!(r.definition.reads.plugin_tools, ["a-p.x", "b-p.x"]);
        // 21 references across reads and writes.
        let e = resolve(
            LoopDefinition {
                reads: ReadsDecl {
                    plugin_tools: (0..11).map(|n| format!("p.r{n}")).collect(),
                    ..ReadsDecl::default()
                },
                writes: (0..10).map(|n| format!("p.w{n}")).collect(),
                ..agent()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap_err();
        assert_eq!(pointers(e), ["/definition/reads/plugin_tools"]);
    }

    #[test]
    fn plugin_tools_are_refused_for_the_workflow_class() {
        let workflow = || LoopDefinition {
            class: Some(LoopClass::Workflow),
            ..sandbox()
        };
        let e = resolve(
            LoopDefinition {
                reads: ReadsDecl {
                    plugin_tools: vec!["acme-sync.lookup".into()],
                    ..ReadsDecl::default()
                },
                ..workflow()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap_err();
        let LoopsError::InvalidDefinition(f) = e else {
            panic!()
        };
        let refused: Vec<_> = f
            .iter()
            .filter(|f| f.code == "plugin_tools_need_agent_class")
            .collect();
        assert_eq!(refused.len(), 1, "{f:?}");
        assert_eq!(
            refused[0].message,
            "Only agent and sandbox loops use plugin tools."
        );
        let e = resolve(
            LoopDefinition {
                writes: vec!["acme-sync.push".into()],
                ..workflow()
            },
            "/definition",
            rights(),
            now(),
        )
        .unwrap_err();
        let LoopsError::InvalidDefinition(f) = e else {
            panic!()
        };
        assert!(
            f.iter().any(|f| f.pointer == "/definition/writes/0"
                && f.code == "plugin_tools_need_agent_class")
        );
    }

    #[test]
    fn plugin_tools_are_allowed_for_agent_and_sandbox() {
        for class in [LoopClass::Sandbox, LoopClass::Agent] {
            let r = resolve(
                LoopDefinition {
                    class: Some(class),
                    reads: ReadsDecl {
                        plugin_tools: vec!["acme-sync.lookup".into()],
                        ..ReadsDecl::default()
                    },
                    ..sandbox()
                },
                "/definition",
                rights(),
                now(),
            );
            if let Err(LoopsError::InvalidDefinition(f)) = &r {
                assert!(
                    f.iter().all(|f| f.code != "plugin_tools_need_agent_class"),
                    "{class:?}: {f:?}"
                );
            }
        }
    }
}
