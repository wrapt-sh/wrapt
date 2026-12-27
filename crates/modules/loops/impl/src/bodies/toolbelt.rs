//! The agent class's toolbelt (AG7 D3, D9, D15): the gateway tools a run's agent may use, behind
//! `wrapt_ai_api::Toolbelt`.
//!
//! * **The list** is what the invoker shows the run's principal, filtered by the version's frozen
//!   `allowed_tools`: `toolset:<id>` admits the *read* tools of that toolset, `tool:<name>` admits
//!   exactly that tool. A write tool added later to an allowed toolset is neither listed nor
//!   callable.
//! * **Every call** refuses a name that is not on the list, charges the run's cumulative tool-call
//!   counter, builds the agent context from the live grant again (never cached), and
//!   records the call before it dispatches it: a `tool.call` run event under the stable effect
//!   identity `sha256(run id, wire name, canonical args)`. A write or outbound tool also leaves a
//!   `loops.output` row under that identity; a second call with the same identity returns the
//!   recorded result and dispatches nothing.
//! * **A test run** dispatches no write: the call is recorded as a `test` output with a bounded
//!   preview and answers "recorded (test run, not applied)" (FR-07).
//!
//! The toolbelt does its bookkeeping in transactions of its own, committed before and after each
//! dispatch, so a crash leaves the record of what was attempted (the step's own transaction would
//! roll it back). It never holds a connection across a dispatch.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use wrapt_ai_api::{ToolDef, ToolOutcome, Toolbelt};
use wrapt_core::Ctx;
use wrapt_core::id::GrantId;
use wrapt_db::Tx;
use wrapt_loops_api::{LoopDefinition, OutputKind, OutputState, RunMode};
use wrapt_mcp_api::{Access, Outcome, ToolInfo, ToolInvoker, tool_admitted};

use crate::engine::{
    Charge, Outcome as Recorded, RunError, Spec, Written, append_event, bounded_preview,
    charge_tool_call_in, insert_output, worker_agent_cx,
};
use crate::{LoopsDeps, SCHEMA};

/// The wire name of the run's own report tool; the service records its output itself.
pub(crate) const REPORT_TOOL: &str = "loops_report_run";

/// What the run needs to know about the toolbelt after the loop ended.
#[derive(Debug, Default)]
pub(crate) struct Tally {
    /// A write or outbound tool was dispatched in this attempt.
    pub(crate) dispatched_write: bool,
    /// `loops_report_run` was dispatched and accepted (a normal run).
    pub(crate) reported: bool,
    /// What a test run's agent passed to `loops_report_run`: the summary and the result.
    pub(crate) test_report: Option<(String, Option<Value>)>,
    /// Why the toolbelt stopped the run, when it did.
    pub(crate) halt: Option<RunError>,
}

/// Everything a toolbelt needs, copied out of the step so the loop can run while the step's
/// transaction stays closed.
pub(crate) struct BeltInit {
    pub(crate) deps: LoopsDeps,
    pub(crate) system: Ctx,
    pub(crate) grant: Option<GrantId>,
    pub(crate) definition: LoopDefinition,
    pub(crate) run_id: Uuid,
    pub(crate) mode: RunMode,
    pub(crate) allowed: Vec<String>,
    pub(crate) tool_call_limit: u32,
    pub(crate) invoker: Arc<dyn ToolInvoker>,
}

/// The toolbelt of one attempt of the `agent` step.
pub(crate) struct LoopToolbelt {
    init: BeltInit,
    tools: Vec<ToolInfo>,
    /// Fires when the toolbelt halts the run; the body drops the loop.
    pub(crate) stop: CancellationToken,
    tally: Mutex<Tally>,
}

/// Whether the frozen list admits `tool`.
pub(crate) fn admits(allowed: &[String], tool: &ToolInfo) -> bool {
    tool_admitted(allowed, &tool.name, tool.toolset, tool.access)
}

impl LoopToolbelt {
    /// Lists the tools the run's principal sees now, filtered by the frozen list.
    pub(crate) async fn new(init: BeltInit, agent: &Ctx) -> Self {
        let tools = init
            .invoker
            .tools(agent)
            .await
            .into_iter()
            .filter(|tool| admits(&init.allowed, tool))
            .collect();
        Self {
            init,
            tools,
            stop: CancellationToken::new(),
            tally: Mutex::new(Tally::default()),
        }
    }

    /// The tools the run's principal sees, after the frozen list's filter.
    pub(crate) fn offered(&self) -> &[ToolInfo] {
        &self.tools
    }

    fn book(&self) -> Book<'_> {
        Book {
            deps: &self.init.deps,
            system: &self.init.system,
            run_id: self.init.run_id,
            mode: self.init.mode,
            tool_call_limit: self.init.tool_call_limit,
        }
    }

    pub(crate) fn tally(&self) -> MutexGuard<'_, Tally> {
        self.tally.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Stops the run with `error` (the first reason wins) and fires the stop token.
    fn halt(&self, error: RunError) {
        let mut tally = self.tally();
        if tally.halt.is_none() {
            tally.halt = Some(error);
        }
        drop(tally);
        self.stop.cancel();
    }

    fn halted(&self) -> bool {
        self.tally().halt.is_some()
    }

    fn failure(message: impl Into<String>) -> ToolOutcome {
        ToolOutcome {
            content: message.into(),
            is_error: true,
            data_classes: Vec::new(),
        }
    }
}

/// The shared bookkeeping of a run's tool calls (D13): the toolbelt of the `agent` class and the
/// gateway gate of a `sandbox` run use the same code, in transactions of their own.
pub(crate) struct Book<'a> {
    pub(crate) deps: &'a LoopsDeps,
    pub(crate) system: &'a Ctx,
    pub(crate) run_id: Uuid,
    pub(crate) mode: RunMode,
    pub(crate) tool_call_limit: u32,
}

/// The extra counters a write is charged against, with their limits (the proposal and the
/// `tasks.create` limits of the version).
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Extra {
    pub(crate) proposal: Option<u32>,
    pub(crate) task: Option<u32>,
}

impl Book<'_> {
    async fn begin_tx(&self) -> Result<Tx, RunError> {
        Tx::begin(&self.deps.db, SCHEMA, self.system)
            .await
            .map_err(RunError::store)
    }

    /// The bookkeeping before a dispatch, in one transaction: the counter, the replay check, the
    /// `tool.call` event, the widened content classes and, for a test run, the recorded output.
    pub(crate) async fn before(
        &self,
        info: &ToolInfo,
        key: &str,
        args: &Value,
        is_write: bool,
        extra: Extra,
    ) -> Result<Before, RunError> {
        let run_id = self.run_id;
        let now = self.system.now();
        let mut tx = self.begin_tx().await?;
        if !charge_tool_call_in(&mut tx, run_id, self.tool_call_limit).await? {
            tx.rollback().await.map_err(RunError::store)?;
            return Ok(Before::LimitReached(format!(
                "The run reached its limit of {} tool calls.",
                self.tool_call_limit
            )));
        }
        let mut replay = None;
        if is_write
            && let Some(row) = sqlx::query(
                "SELECT id, kind, state, target_ref, proposal_ref, reason
                 FROM loops.output WHERE idempotency_key = $1",
            )
            .bind(key)
            .fetch_optional(&mut *tx)
            .await?
        {
            replay = Some(crate::engine::written_of(&row, true)?);
        }
        append_event(
            &mut tx,
            run_id,
            now,
            "tool.call",
            json!({
                "tool": info.name,
                "wire_name": info.wire_name,
                "access": access_name(info.access),
                "effect": key,
                "replayed": replay.is_some(),
                "args": bounded_preview(args.clone()),
            }),
        )
        .await?;
        if replay.is_none() {
            if is_write {
                sqlx::query("UPDATE loops.run SET writes = writes + 1 WHERE id = $1")
                    .bind(run_id)
                    .execute(&mut *tx)
                    .await?;
            }
            // The proposal and task limits of RunWriter, shared (D13): the call that would pass
            // one is refused and nothing of it is kept.
            if is_write && self.mode == RunMode::Normal {
                let p = i32::from(extra.proposal.is_some());
                let t = i32::from(extra.task.is_some());
                if p + t > 0 {
                    let charged: Option<Uuid> = sqlx::query_scalar(
                        "UPDATE loops.run
                         SET proposals = proposals + $2, task_creates = task_creates + $3
                         WHERE id = $1
                           AND ($2 = 0 OR proposals + $2 <= $4)
                           AND ($3 = 0 OR task_creates + $3 <= $5)
                         RETURNING id",
                    )
                    .bind(run_id)
                    .bind(p)
                    .bind(t)
                    .bind(i64::from(extra.proposal.unwrap_or(0)))
                    .bind(i64::from(extra.task.unwrap_or(0)))
                    .fetch_optional(&mut *tx)
                    .await?;
                    if charged.is_none() {
                        tx.rollback().await.map_err(RunError::store)?;
                        let what = if t > 0 && extra.task.is_some() {
                            format!("{} task suggestions", extra.task.unwrap_or(0))
                        } else {
                            format!("{} proposals", extra.proposal.unwrap_or(0))
                        };
                        return Ok(Before::LimitReached(format!(
                            "The run reached its limit of {what}."
                        )));
                    }
                }
            }
            // The run's content may now include what this tool returns (D15).
            let classes: Vec<String> = info
                .data_classes
                .iter()
                .map(|c| c.as_str().to_owned())
                .collect();
            if !classes.is_empty() {
                sqlx::query(
                    "UPDATE loops.run
                     SET content_classes = ARRAY(
                         SELECT DISTINCT c FROM unnest(content_classes || $2::text[]) AS c
                         ORDER BY c)
                     WHERE id = $1",
                )
                .bind(run_id)
                .bind(&classes)
                .execute(&mut *tx)
                .await?;
            }
        }
        if let Some(done) = replay {
            tx.commit().await.map_err(RunError::store)?;
            return Ok(Before::Replay(done));
        }
        if is_write && self.mode == RunMode::Test {
            let spec = output_spec(info, key);
            let outcome = Recorded {
                state: OutputState::Test,
                target_ref: None,
                proposal_ref: None,
                reason: None,
            };
            let preview = bounded_preview(json!({
                "op": "tool",
                "tool": info.name,
                "args": args,
            }));
            insert_output(&mut tx, run_id, now, &spec, &outcome, Some(preview)).await?;
            tx.commit().await.map_err(RunError::store)?;
            return Ok(Before::Test);
        }
        if is_write {
            // The write is about to run: until `after` records it, the run cannot end clean.
            sqlx::query(
                "UPDATE loops.run SET writes_in_flight = writes_in_flight + 1 WHERE id = $1",
            )
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await.map_err(RunError::store)?;
        Ok(Before::Dispatch)
    }

    /// The bookkeeping after a dispatch: the `tool.result` event and, for a write, the output.
    pub(crate) async fn after(
        &self,
        info: &ToolInfo,
        key: &str,
        is_write: bool,
        result: &Result<wrapt_mcp_api::ToolOutput, wrapt_mcp_api::ToolError>,
    ) -> Result<(), RunError> {
        let run_id = self.run_id;
        let now = self.system.now();
        let mut tx = self.begin_tx().await?;
        let (payload, recorded) = match result {
            Ok(out) => {
                let recorded = match out.outcome {
                    Outcome::Ok | Outcome::Applied => Recorded {
                        state: OutputState::Applied,
                        target_ref: find_string(&out.value, &["target_ref", "key", "ref"], None),
                        proposal_ref: None,
                        reason: None,
                    },
                    Outcome::Proposed => Recorded {
                        state: OutputState::Pending,
                        target_ref: find_string(&out.value, &["target_ref"], None),
                        proposal_ref: find_string(&out.value, &[], Some("PC-")),
                        reason: None,
                    },
                    Outcome::Recorded => Recorded {
                        state: OutputState::Recorded,
                        target_ref: find_string(&out.value, &["target_ref"], None),
                        proposal_ref: find_string(&out.value, &[], Some("PC-")),
                        reason: None,
                    },
                };
                (
                    json!({
                        "tool": info.name,
                        "effect": key,
                        "outcome": out.outcome.as_str(),
                        "value": bounded_preview(out.value.clone()),
                    }),
                    Some(recorded),
                )
            }
            Err(error) => (
                json!({
                    "tool": info.name,
                    "effect": key,
                    "error": error.code.to_string(),
                    "message": error.message.chars().take(300).collect::<String>(),
                }),
                // A failure that may pass is not recorded, so the same call can be made again.
                (!error.retryable()).then(|| {
                    Recorded::failed(&format!("the tool refused the call: {}", error.code))
                }),
            ),
        };
        append_event(&mut tx, run_id, now, "tool.result", payload).await?;
        if is_write && let Some(recorded) = recorded {
            let spec = output_spec(info, key);
            insert_output(&mut tx, run_id, now, &spec, &recorded, None).await?;
        }
        if is_write {
            sqlx::query(
                "UPDATE loops.run SET writes_in_flight = greatest(writes_in_flight - 1, 0)
                 WHERE id = $1",
            )
            .bind(run_id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await.map_err(RunError::store)?;
        Ok(())
    }
}

/// What [`Book::before`] decided.
pub(crate) enum Before {
    /// Dispatch the call.
    Dispatch,
    /// The same effect was recorded earlier; answer with it.
    Replay(Written),
    /// A test run: the call was recorded, not dispatched.
    Test,
    /// The run used all of a limit; the message names it.
    LimitReached(String),
}

pub(crate) fn access_name(access: Access) -> &'static str {
    match access {
        Access::Read => "read",
        Access::Write => "write",
        Access::Outbound => "outbound",
    }
}

pub(crate) fn output_spec(info: &ToolInfo, key: &str) -> Spec {
    let create = info.name.rsplit('.').next().is_some_and(|verb| {
        ["create", "add", "suggest", "propose", "new"]
            .iter()
            .any(|v| verb.starts_with(v))
    });
    Spec {
        kind: match info.access {
            Access::Outbound => OutputKind::OutboundAction,
            _ if create => OutputKind::EntityCreate,
            _ => OutputKind::EntityPatch,
        },
        tool: info.name.clone(),
        key: key.to_owned(),
        target: None,
        confidence: None,
        charge: Charge::Nothing,
    }
}

/// The stable identity of one effect: `sha256(run id, wire name, canonical JSON of the
/// arguments)`, lowercase hex. Equal calls of one run share it; it is the write's idempotency
/// key and the output row's key.
#[must_use]
pub(crate) fn effect_identity(run_id: Uuid, wire_name: &str, args: &Value) -> String {
    let mut hasher = Sha256::new();
    let mut part = |bytes: &[u8]| {
        hasher.update((bytes.len() as u64).to_be_bytes());
        hasher.update(bytes);
    };
    part(run_id.as_bytes());
    part(wire_name.as_bytes());
    part(crate::definition::canonical(args).as_bytes());
    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut out, byte| {
            use std::fmt::Write;
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// The first string in `value` (two levels deep) found under one of `names`, or, with a
/// `prefix`, starting with `prefix` followed by digits.
fn find_string(value: &Value, names: &[&str], prefix: Option<&str>) -> Option<String> {
    fn walk(value: &Value, names: &[&str], prefix: Option<&str>, depth: u8) -> Option<String> {
        match value {
            Value::String(s) => prefix
                .filter(|p| {
                    s.strip_prefix(*p).is_some_and(|rest| {
                        !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit())
                    })
                })
                .map(|_| s.clone()),
            Value::Object(map) if depth < 3 => {
                for name in names {
                    if let Some(Value::String(s)) = map.get(*name) {
                        return Some(s.clone());
                    }
                }
                map.values().find_map(|v| walk(v, names, prefix, depth + 1))
            }
            Value::Array(items) if depth < 3 => {
                items.iter().find_map(|v| walk(v, names, prefix, depth + 1))
            }
            _ => None,
        }
    }
    walk(value, names, prefix, 0)
}

#[async_trait]
impl Toolbelt for LoopToolbelt {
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

    async fn call(&self, _cx: &Ctx, name: &str, input: Value) -> ToolOutcome {
        if self.halted() {
            return Self::failure("The run was stopped; no more tools can be used.");
        }
        // Only a tool on the list, before anything is charged or dispatched.
        let Some(info) = self.tools.iter().find(|t| t.wire_name == name) else {
            return Self::failure(format!(
                "Unknown tool `{name}`: it is not available to this run."
            ));
        };
        // The context is built from the live grant for every call (D3).
        let agent = match worker_agent_cx(
            &self.init.deps,
            &self.init.system,
            self.init.grant,
            &self.init.definition,
        )
        .await
        {
            Ok(agent) => agent,
            Err(error @ RunError::PermissionRevoked(_)) => {
                let message = error.message();
                self.halt(error);
                return Self::failure(format!("The run lost its permission: {message}"));
            }
            Err(_) => return Self::failure("The tool could not be used right now; try again."),
        };
        let is_report = name == REPORT_TOOL;
        let is_write = info.access != Access::Read && !is_report;
        let key = effect_identity(self.init.run_id, name, &input);
        let book = self.book();
        match book
            .before(info, &key, &input, is_write, Extra::default())
            .await
        {
            Ok(Before::Dispatch) => {}
            Ok(Before::Replay(done)) => {
                return ToolOutcome {
                    content: format!(
                        "Already done earlier in this run (state {}{}); not repeated.",
                        done.state.as_str(),
                        done.target_ref
                            .as_deref()
                            .map(|t| format!(", {t}"))
                            .unwrap_or_default()
                    ),
                    is_error: false,
                    data_classes: Vec::new(),
                };
            }
            Ok(Before::Test) => {
                return ToolOutcome {
                    content: "Recorded (test run, not applied).".to_owned(),
                    is_error: false,
                    data_classes: Vec::new(),
                };
            }
            Ok(Before::LimitReached(message)) => {
                self.halt(RunError::LimitExceeded(message));
                return Self::failure("The run reached its limit of tool calls.");
            }
            Err(_) => return Self::failure("The tool could not be used right now; try again."),
        }
        if is_report && self.init.mode == RunMode::Test {
            // The body records the report as a test output; the service is not called.
            let summary = input
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            self.tally().test_report = Some((summary, input.get("result").cloned()));
            return ToolOutcome {
                content: "Recorded (test run, not applied).".to_owned(),
                is_error: false,
                data_classes: Vec::new(),
            };
        }
        if is_write {
            self.tally().dispatched_write = true;
        }
        let result = self.init.invoker.call(&agent, name, input).await;
        if is_report && result.is_ok() {
            self.tally().reported = true;
        }
        if book.after(info, &key, is_write, &result).await.is_err() {
            tracing::warn!("loops agent run: the tool result could not be recorded");
        }
        match result {
            Ok(out) => ToolOutcome {
                content: out.value.to_string(),
                is_error: false,
                data_classes: info.data_classes.clone(),
            },
            Err(error) => {
                let mut text = format!("{}: {}", error.code, error.message);
                if let Some(hint) = &error.hint {
                    text.push_str(" Hint: ");
                    text.push_str(hint);
                }
                Self::failure(text)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use wrapt_mcp_api::Toolset;

    use super::*;

    fn info(name: &str, toolset: Toolset, access: Access) -> ToolInfo {
        ToolInfo {
            name: name.to_owned(),
            wire_name: name.replace('.', "_"),
            title: String::new(),
            description: String::new(),
            input_schema: json!({"type": "object"}),
            access,
            toolset,
            data_classes: Vec::new(),
            untrusted_output: false,
            external_channel: false,
            proxied: false,
        }
    }

    #[test]
    fn a_proxied_tool_is_admitted_by_the_frozen_list_like_any_tool() {
        wrapt_core::agent::register_plugin_toolset("acme-sync.read").unwrap();
        let toolset = Toolset::parse("acme-sync.read").unwrap();
        let run = info("acme-sync.run", toolset, Access::Read);
        assert!(!admits(&["toolset:tasks".to_owned()], &run));
        assert!(admits(&["toolset:acme-sync.read".to_owned()], &run));
        assert!(admits(&["tool:acme-sync.run".to_owned()], &run));
        assert!(!admits(&["tool:acme-sync.other".to_owned()], &run));
    }

    #[test]
    fn a_toolset_admits_only_its_read_tools_and_a_tool_entry_only_itself() {
        let allowed = vec![
            "toolset:tasks".to_owned(),
            "tool:notes.create".to_owned(),
            "toolset:core".to_owned(),
        ];
        assert!(admits(
            &allowed,
            &info("tasks.search", Toolset::Tasks, Access::Read)
        ));
        // A write tool of an allowed toolset is not admitted.
        assert!(!admits(
            &allowed,
            &info("tasks.create", Toolset::Tasks, Access::Write)
        ));
        assert!(!admits(
            &allowed,
            &info("tasks.create", Toolset::TasksWrite, Access::Write)
        ));
        assert!(admits(
            &allowed,
            &info("notes.create", Toolset::NotesWrite, Access::Write)
        ));
        assert!(!admits(
            &allowed,
            &info("notes.update", Toolset::NotesWrite, Access::Write)
        ));
        assert!(!admits(
            &allowed,
            &info("internet.fetch", Toolset::Internet, Access::Read)
        ));
        assert!(admits(
            &allowed,
            &info("wrapt.whoami", Toolset::Core, Access::Read)
        ));
    }

    #[test]
    fn the_effect_identity_follows_run_tool_and_canonical_arguments() {
        let run = Uuid::from_u128(7);
        let a = effect_identity(run, "tasks_create", &json!({"a": 1, "b": [1, 2]}));
        assert_eq!(a.len(), 64);
        // Member order does not matter.
        assert_eq!(
            a,
            effect_identity(run, "tasks_create", &json!({"b": [1, 2], "a": 1}))
        );
        assert_ne!(
            a,
            effect_identity(run, "tasks_create", &json!({"a": 2, "b": [1, 2]}))
        );
        assert_ne!(
            a,
            effect_identity(run, "tasks_update", &json!({"a": 1, "b": [1, 2]}))
        );
        assert_ne!(
            a,
            effect_identity(
                Uuid::from_u128(8),
                "tasks_create",
                &json!({"a": 1, "b": [1, 2]})
            )
        );
    }

    #[test]
    fn a_proposal_key_and_a_target_are_found_in_a_tool_value() {
        let v = json!({"result": {"proposal": {"key": "PC-14"}}, "key": "T-5"});
        assert_eq!(find_string(&v, &[], Some("PC-")).as_deref(), Some("PC-14"));
        assert_eq!(
            find_string(&v, &["target_ref", "key"], None).as_deref(),
            Some("T-5")
        );
        assert_eq!(find_string(&json!({"x": "PC-"}), &[], Some("PC-")), None);
    }
}
