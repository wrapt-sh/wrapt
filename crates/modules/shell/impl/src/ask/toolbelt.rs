//! `AskToolbelt` (ADR-0129 decisions 2, 3 and 5): the gateway tools one Ask turn may use.
//!
//! * **The list** is what the invoker shows the turn's grant, kept only when the tool is
//!   `Access::Read`, not an outside channel, not a tool of somebody else's plugin, not one a run
//!   with its grant cannot make answer (`UNREACHABLE`), and every class it declares is within the
//!   run's classes. A call to any other name is refused before the gateway.
//! * **Every step is checked**: before each tool call and each provider request (`admit`), the
//!   agent's context is rebuilt from the live grant, the person's classes are compared with the
//!   classes the transcript has seen, and the ask's `cancel_requested` and `generation` are read.
//!   A failed check stops the turn and nothing more reaches the provider.
//! * **Sources** are taken from each call's arguments and structured result and kept when they
//!   name an entity (system check); a turn that would pass the ask's cap stops with `ask_limit`
//!   before the result reaches the model.
//! * **Untrusted text**: a tool marked `untrusted_output` reaches the model inside the
//!   `wrapt_mcp_api::untrusted` envelope (ADR-0057 control 9).

use std::collections::BTreeSet;
use std::sync::{Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_ai_api::{Halt, ToolDef, ToolOutcome, Toolbelt, valid_tool_name};
use wrapt_core::Ctx;
use wrapt_core::id::{GrantId, UserId};
use wrapt_core::principal::DataClass;
use wrapt_db::Tx;
use wrapt_mcp_api::{Access, ToolInfo};

use super::grant::{self, Lost};
use super::metrics::AskMetrics;
use super::{AskDeps, notice, sources, store};

/// Why the toolbelt stopped the turn.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HaltReason {
    /// The person asked to stop.
    Canceled,
    /// The grant failed (revoked, expired, frozen, the person inactive) or a class was lost.
    AccessChanged,
    /// The ask's generation moved or the ask is gone: an erasure, a shutdown.
    Fenced,
    /// The ask's sources would pass the cap.
    SourcesLimit,
    /// A check could not be made (a database failure).
    Unavailable,
}

impl HaltReason {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Canceled => "canceled",
            Self::AccessChanged => "access_changed",
            Self::Fenced => "fenced",
            Self::SourcesLimit => "sources_limit",
            Self::Unavailable => "unavailable",
        }
    }
}

/// Which turn the toolbelt serves.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TurnKey {
    pub ask: Uuid,
    pub seq: i64,
    pub generation: i64,
    pub user: UserId,
}

/// What the toolbelt starts from.
pub(crate) struct BeltInit {
    pub deps: AskDeps,
    /// The platform's context, with the turn's deadline.
    pub system: Ctx,
    pub turn: TurnKey,
    pub grant: GrantId,
    /// The run's classes (the grant's).
    pub classes: Vec<DataClass>,
    /// The classes the stored transcript has seen.
    pub seen: Vec<DataClass>,
    /// The ask's stored sources (context refs included).
    pub sources: Vec<String>,
}

#[derive(Debug, Default)]
struct BeltState {
    halt: Option<HaltReason>,
    seen: Vec<DataClass>,
    sources: BTreeSet<String>,
    calls: u32,
}

/// The toolbelt of one turn.
pub(crate) struct AskToolbelt {
    init: BeltInit,
    tools: Vec<ToolInfo>,
    state: Mutex<BeltState>,
}

/// Read tools Ask does not offer because a run with its grant cannot make them answer. Each would
/// only ever answer an error, so the model would spend calls on it (ADR-0129 decision 3).
const UNREACHABLE: &[(&str, &str)] = &[
    // These read an agent's *own* thread and refuse every other (ADR-0057 containment); an Ask run
    // has no thread.
    ("threads_get", "reads only the agent's own thread"),
    ("threads_get_context", "reads only the agent's own thread"),
    // Its by-email and by-company lookups authorize the person directory as module `analytics`,
    // and an Ask grant, scoped to one project, holds `web:read` but not `analytics:read`: the
    // lookup finds nobody.
    (
        "web_visitor_journey",
        "needs `analytics:read`, which a project-scoped Ask grant lacks",
    ),
];

/// Whether Ask may offer `tool` to a run holding `classes` (ADR-0129 decision 3).
pub fn offerable(tool: &ToolInfo, classes: &[DataClass]) -> bool {
    tool.access == Access::Read
        && !tool.external_channel
        && !tool.proxied
        && tool.data_classes.iter().all(|c| classes.contains(c))
        && !UNREACHABLE.iter().any(|(name, _)| *name == tool.wire_name)
        && valid_tool_name(&tool.wire_name)
}

fn failure(message: impl Into<String>) -> ToolOutcome {
    ToolOutcome {
        content: message.into(),
        is_error: true,
        data_classes: Vec::new(),
    }
}

/// A short label for a step, from the tool's own title and the refs it reads; never free text from
/// the arguments (a search query may name a person).
fn label(info: &ToolInfo, target: Option<&str>) -> String {
    let verb = info.name.rsplit('.').next().unwrap_or_default();
    if let Some(target) = target
        && (verb.starts_with("get") || verb.starts_with("read"))
    {
        return format!("Reading {target}");
    }
    if info.title.trim().is_empty() {
        info.name.clone()
    } else {
        info.title.trim().to_owned()
    }
}

impl AskToolbelt {
    /// Lists the tools the turn's grant sees now, filtered. `agent` is the context the run starts
    /// with.
    pub(crate) async fn new(init: BeltInit, agent: &Ctx) -> Self {
        let mut names = BTreeSet::new();
        let tools = init
            .deps
            .tools
            .tools(agent)
            .await
            .into_iter()
            .filter(|tool| offerable(tool, &init.classes))
            .filter(|tool| names.insert(tool.wire_name.clone()))
            .collect();
        let state = BeltState {
            seen: init.seen.clone(),
            ..BeltState::default()
        };
        Self {
            init,
            tools,
            state: Mutex::new(state),
        }
    }

    fn state(&self) -> MutexGuard<'_, BeltState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Why the toolbelt stopped the turn, if it did.
    pub(crate) fn halt_reason(&self) -> Option<HaltReason> {
        self.state().halt
    }

    /// The sources this turn added (names of entities, canonical).
    pub(crate) fn new_sources(&self) -> BTreeSet<String> {
        self.state().sources.clone()
    }

    /// Tool calls dispatched to the gateway.
    #[allow(dead_code)]
    pub(crate) fn calls(&self) -> u32 {
        self.state().calls
    }

    /// Stops the turn (the first reason wins).
    pub(crate) fn halt(&self, reason: HaltReason) -> HaltReason {
        let mut state = self.state();
        *state.halt.get_or_insert(reason)
    }

    /// The checks before a step: the ask's signal, the live grant and the classes `seen`.
    async fn check(&self, seen: &[DataClass]) -> Result<Ctx, HaltReason> {
        if let Some(reason) = self.halt_reason() {
            return Err(reason);
        }
        let deps = &self.init.deps;
        let key = self.init.turn;
        match store::signal(&deps.shell.db, &self.init.system, key.ask).await {
            Ok(None) => return Err(HaltReason::Fenced),
            Ok(Some((generation, _))) if generation != key.generation => {
                return Err(HaltReason::Fenced);
            }
            Ok(Some((_, true))) => return Err(HaltReason::Canceled),
            Ok(Some(_)) => {}
            Err(_) => return Err(HaltReason::Unavailable),
        }
        let agent = grant::agent_cx(deps, &self.init.system, self.init.grant)
            .await
            .map_err(|lost| match lost {
                Lost::Access => HaltReason::AccessChanged,
                Lost::Unavailable => HaltReason::Unavailable,
            })?;
        // `worker_context` narrows the principal when the person loses a class: compare.
        let held = &agent.principal().data_classes;
        if seen.iter().any(|c| !held.contains(*c)) {
            return Err(HaltReason::AccessChanged);
        }
        Ok(agent)
    }

    async fn checked(&self, seen: &[DataClass]) -> Result<Ctx, HaltReason> {
        match self.check(seen).await {
            Ok(agent) => Ok(agent),
            Err(reason) => Err(self.halt(reason)),
        }
    }

    /// The candidates of `value` that name an entity.
    async fn existing(&self, candidates: &BTreeSet<String>) -> Result<BTreeSet<String>, ()> {
        if candidates.is_empty() {
            return Ok(BTreeSet::new());
        }
        let deps = &self.init.deps;
        let mut tx = Tx::begin(&deps.shell.db, crate::SCHEMA, &self.init.system)
            .await
            .map_err(drop)?;
        let found = sources::existing(&deps.shell.graph, &mut tx, candidates)
            .await
            .map_err(drop);
        let _ = tx.rollback().await;
        found
    }

    /// Adds `found` to the turn's sources, unless the ask would pass its cap.
    fn add_sources(&self, found: &BTreeSet<String>) -> bool {
        let mut state = self.state();
        let prior: BTreeSet<&String> = self.init.sources.iter().collect();
        let fresh: Vec<String> = found
            .iter()
            .filter(|r| !prior.contains(r) && !state.sources.contains(*r))
            .cloned()
            .collect();
        let total = self.init.sources.len() + state.sources.len() + fresh.len();
        if total > self.init.deps.limits.max_sources {
            return false;
        }
        state.sources.extend(fresh);
        true
    }

    async fn start_step(&self, info: &ToolInfo, target: Option<&str>) -> Result<Option<i32>, ()> {
        let deps = &self.init.deps;
        let key = self.init.turn;
        let step = json!({
            "tool": info.name,
            "label": label(info, target),
            "state": "running",
            "started_at": self.init.system.now().to_string(),
            "finished_at": null,
        });
        let index = store::push_step(
            &deps.shell.db,
            &self.init.system,
            key.ask,
            key.seq,
            key.generation,
            &step,
        )
        .await
        .map_err(drop)?;
        notice::ask_updated(deps, key.user);
        Ok(index)
    }

    async fn end_step(&self, index: i32, ok: bool) -> bool {
        let deps = &self.init.deps;
        let key = self.init.turn;
        let done = store::finish_step(
            &deps.shell.db,
            &self.init.system,
            key.ask,
            key.seq,
            key.generation,
            index,
            if ok { "done" } else { "failed" },
            self.init.system.now(),
        )
        .await
        .unwrap_or(false);
        notice::ask_updated(deps, key.user);
        done
    }
}

/// The first ref an argument names, for a step label (`ref`, `key`, `id` or `subject` first).
fn target_of(candidates: &BTreeSet<String>, args: &Value) -> Option<String> {
    for name in ["ref", "key", "id", "subject"] {
        if let Some(Value::String(s)) = args.get(name)
            && candidates.contains(s.trim())
        {
            return Some(s.trim().to_owned());
        }
    }
    candidates.iter().next().cloned()
}

#[async_trait]
impl Toolbelt for AskToolbelt {
    fn tools(&self) -> Vec<ToolDef> {
        self.tools
            .iter()
            .map(|tool| ToolDef {
                name: tool.wire_name.clone(),
                description: tool.description.clone(),
                input_schema: tool.input_schema.clone(),
                data_classes: tool.data_classes.clone(),
            })
            .collect()
    }

    async fn admit(&self, seen: &[DataClass]) -> Result<(), Halt> {
        self.checked(seen).await.map(drop).map_err(|reason| Halt {
            reason: reason.as_str().to_owned(),
        })
    }

    async fn call(&self, _cx: &Ctx, name: &str, input: Value) -> ToolOutcome {
        if self.halt_reason().is_some() {
            return failure("The answer was stopped; no more tools can be used.");
        }
        if !self.tools.iter().any(|t| t.wire_name == name) {
            return failure(format!(
                "Unknown tool `{name}`: it is not available to Ask."
            ));
        }
        let seen = self.state().seen.clone();
        let Ok(agent) = self.checked(&seen).await else {
            return failure("The answer was stopped; no more tools can be used.");
        };
        // A plugin can stop being one of ours while the answer is written.
        let now = self.init.deps.tools.tools(&agent).await;
        let mut now = now.iter().filter(|t| t.wire_name == name);
        let Some(info) = now.find(|t| offerable(t, &self.init.classes)) else {
            return failure(format!("The tool `{name}` is no longer available to Ask."));
        };
        let graph = &self.init.deps.shell.graph;
        let from_args = sources::candidates(graph, &input);
        let target = target_of(&from_args, &input);
        let index = match self.start_step(info, target.as_deref()).await {
            Ok(Some(index)) => index,
            Ok(None) => {
                self.halt(HaltReason::Fenced);
                return failure("The answer was stopped; no more tools can be used.");
            }
            Err(()) => return failure("The tool could not be used right now; try again."),
        };
        self.state().calls += 1;
        AskMetrics::global().tool_call();
        let result = self.init.deps.tools.call(&agent, name, input).await;
        let (outcome, ok) = match result {
            Ok(out) => {
                let mut candidates = from_args;
                candidates.extend(sources::candidates(graph, &out.value));
                match self.existing(&candidates).await {
                    Ok(found) if !self.add_sources(&found) => {
                        self.halt(HaltReason::SourcesLimit);
                        (
                            failure("This answer read more entities than Ask allows."),
                            false,
                        )
                    }
                    Ok(_) => {
                        let content = if info.untrusted_output {
                            wrapt_mcp_api::untrusted::untrusted(&info.name, &out.value.to_string())
                                .to_string()
                        } else {
                            out.value.to_string()
                        };
                        let mut state = self.state();
                        for class in &info.data_classes {
                            if !state.seen.contains(class) {
                                state.seen.push(*class);
                            }
                        }
                        drop(state);
                        (
                            ToolOutcome {
                                content,
                                is_error: false,
                                data_classes: info.data_classes.clone(),
                            },
                            true,
                        )
                    }
                    // The result's sources cannot be recorded: it must not reach the model.
                    Err(()) => (
                        failure("The tool could not be used right now; try again."),
                        false,
                    ),
                }
            }
            Err(error) => {
                let mut text = format!("{}: {}", error.code, error.message);
                if let Some(hint) = &error.hint {
                    text.push_str(" Hint: ");
                    text.push_str(hint);
                }
                (failure(text), false)
            }
        };
        if !self.end_step(index, ok).await {
            self.halt(HaltReason::Fenced);
            return failure("The answer was stopped; no more tools can be used.");
        }
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wrapt_mcp_api::Toolset;

    fn info(name: &str, access: Access) -> ToolInfo {
        ToolInfo {
            name: name.to_owned(),
            wire_name: name.replace('.', "_"),
            title: "Search tasks".to_owned(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            access,
            toolset: Toolset::Tasks,
            data_classes: Vec::new(),
            untrusted_output: false,
            external_channel: false,
            proxied: false,
        }
    }

    #[test]
    fn only_first_party_read_tools_within_the_classes_are_offered() {
        let read = info("tasks.search", Access::Read);
        assert!(offerable(&read, &[]));
        assert!(!offerable(&info("tasks.create", Access::Write), &[]));
        assert!(!offerable(&info("crm.send", Access::Outbound), &[]));
        let mut outside = info("internet.fetch", Access::Read);
        outside.external_channel = true;
        assert!(!offerable(&outside, &[]));
        let mut plugin = info("acme-sync.run", Access::Read);
        plugin.proxied = true;
        assert!(!offerable(&plugin, &[]));
        let mut revenue = info("revenue.mrr", Access::Read);
        revenue.data_classes = vec![DataClass::Revenue];
        assert!(!offerable(&revenue, &[]));
        assert!(offerable(&revenue, &[DataClass::Revenue]));
        // An Ask run has no thread of its own to read.
        for (name, _) in UNREACHABLE {
            let mut tool = info("tasks.search", Access::Read);
            tool.wire_name = (*name).to_owned();
            assert!(!offerable(&tool, &[]), "{name}");
        }
    }

    #[test]
    fn a_step_label_names_the_ref_it_reads_and_never_the_arguments_text() {
        let get = info("wrapt.get", Access::Read);
        assert_eq!(label(&get, Some("D-31")), "Reading D-31");
        let search = info("tasks.search", Access::Read);
        assert_eq!(label(&search, Some("T-4")), "Search tasks");
        assert_eq!(label(&search, None), "Search tasks");
    }
}
