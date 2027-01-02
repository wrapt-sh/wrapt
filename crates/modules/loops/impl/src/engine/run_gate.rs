//! Loops' [`RunToolGate`] (AG6d D13): the run-aware part of the MCP gateway for `sandbox` runs.
//!
//! A VM agent's MCP calls go through the gateway, not through the in-process toolbelt, so this
//! gate gives them what the toolbelt gives a worker's agent, by the same code (`Book`):
//!
//! * **access re-check (M5):** the owner's current access against the version's declaration,
//!   before every call; on loss the call is refused and the run ends `permission_revoked`;
//! * **limits (B1):** the cumulative tool-call counter and, for writes, the `tasks.create` and
//!   proposal counters `RunWriter` uses; the call that would pass a limit is refused and the run
//!   ends `limit_exceeded`;
//! * **run log and outputs (M4):** `tool.call` and `tool.result` events and a `loops.output`
//!   row per write, so `finish` derives `needs_review`;
//! * **test runs:** a write records a `test` output and is not dispatched.
//!
//! A run is ended the way the host ends it: a failed `loops.sandbox_finished` signal, so the
//! usual path (pause on `permission_revoked`, the durable `loops.stop_host` job) follows.

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_authz::{WriteDecision, agent_write_policy};
use wrapt_core::principal::{PolicyMode, PrincipalKind, Scope};
use wrapt_core::{Ctx, ErrorCode};
use wrapt_db::Tx;
use wrapt_loops_api::{ErrorClass, LoopClass, LoopDefinition, RunMode, RunStatus, SandboxOutcome};
use wrapt_mcp_api::{GateDecision, RunToolGate, ToolError, ToolInfo, ToolOutput, ToolSpec};

use super::RunError;
use super::store::{self, RunRow};
use super::{DEFAULT_PROPOSALS, DEFAULT_TASK_CREATES, DEFAULT_TOOL_CALLS, access, sandbox};
use crate::bodies::toolbelt::{Before, Book, Extra, REPORT_TOOL, effect_identity};
use crate::plugin_tools;
use crate::repo::{self, Which, parse_key};
use crate::service::Service;
use crate::{LoopsDeps, SCHEMA};

/// The gate the composition root registers with the MCP gateway.
pub struct LoopsRunGate {
    deps: LoopsDeps,
}

impl LoopsRunGate {
    /// A gate over the module's handles.
    #[must_use]
    pub fn new(deps: LoopsDeps) -> Self {
        Self { deps }
    }
}

impl std::fmt::Debug for LoopsRunGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoopsRunGate").finish_non_exhaustive()
    }
}

/// What the gate needs of a run.
struct Loaded {
    run: RunRow,
    definition: LoopDefinition,
    finishing: bool,
    /// The loop's project.
    project: Option<uuid::Uuid>,
}

fn refuse(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::Forbidden, message)
}

fn unavailable() -> ToolError {
    ToolError::new(
        ErrorCode::ServiceUnavailable,
        "the run's tools cannot be used right now",
    )
}

fn info_of(spec: &ToolSpec) -> ToolInfo {
    ToolInfo {
        name: spec.name.to_owned(),
        wire_name: spec.wire_name(),
        title: spec.title.to_owned(),
        description: spec.description.to_owned(),
        input_schema: Value::Null,
        access: spec.access,
        toolset: spec.toolset,
        data_classes: spec.data_classes.to_vec(),
        untrusted_output: spec.untrusted_output,
        external_channel: spec.external_channel,
        proxied: false,
    }
}

/// Whether the write would be held back as a proposal by the caller's policy for the tool's
/// module.
fn proposes(cx: &Ctx, tool: &ToolInfo) -> bool {
    let Some((module, _)) = tool.name.split_once('.') else {
        return false;
    };
    let Ok(scope) = format!("{module}:write").parse::<Scope>() else {
        return false;
    };
    matches!(
        agent_write_policy(cx.principal(), scope),
        WriteDecision::Gate(mode) if mode != PolicyMode::RecordOnly
    )
}

impl LoopsRunGate {
    fn system(&self) -> Ctx {
        Ctx::system("loops", self.deps.clock.clone())
    }

    async fn load(&self, run_ref: &str) -> Result<Loaded, ToolError> {
        let unknown = || refuse("The run is not known.");
        let (loop_key, run) = run_ref.split_once('/').ok_or_else(unknown)?;
        let number: i64 = run
            .strip_prefix("run-")
            .and_then(|n| n.parse().ok())
            .ok_or_else(unknown)?;
        let which = parse_key(loop_key).ok_or_else(unknown)?;
        if !matches!(which, Which::Number(_)) {
            return Err(unknown());
        }
        let system = self.system();
        let mut tx = Tx::begin(&self.deps.db, SCHEMA, &system)
            .await
            .map_err(|_| unavailable())?;
        let loop_row = repo::read(&mut tx, system.principal(), which)
            .await
            .map_err(|_| unknown())?;
        let run = store::run_by_number(&mut tx, loop_row.id, number)
            .await
            .map_err(|_| unavailable())?
            .ok_or_else(unknown)?;
        let version = repo::version_by_id(&mut tx, run.loop_version_id)
            .await
            .map_err(|_| unavailable())?;
        if version.class().ok() != Some(LoopClass::Sandbox) {
            return Err(refuse("The run is not a sandbox run."));
        }
        let triggers = repo::triggers_of(&mut tx, version.id)
            .await
            .map_err(|_| unavailable())?;
        let definition = version.definition(&triggers).map_err(|_| unavailable())?;
        let finishing: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM loops.run_event WHERE run_id = $1 AND kind = 'sandbox.finished')",
        )
        .bind(run.id)
        .fetch_one(&mut *tx)
        .await
        .map_err(|_| unavailable())?;
        tx.rollback().await.map_err(|_| unavailable())?;
        Ok(Loaded {
            run,
            definition,
            finishing,
            project: loop_row.project_id,
        })
    }

    /// Ends the run the way the host does: a failed outcome signals the waiting workflow. A run
    /// that already ended, or was already told, is left alone.
    async fn fail_run(&self, run_id: uuid::Uuid, class: ErrorClass, message: &str) {
        let system = self.system();
        let svc = Service::new(self.deps.clone());
        let outcome = SandboxOutcome {
            succeeded: false,
            summary: None,
            result: None,
            error_class: Some(class),
            error_message: Some(message.to_owned()),
            usage: None,
        };
        let result: Result<(), String> = async {
            let mut tx = Tx::begin(&self.deps.db, SCHEMA, &system)
                .await
                .map_err(|e| e.to_string())?;
            let Some(run) = store::run_by_id(&mut tx, run_id, true)
                .await
                .map_err(|e| e.to_string())?
            else {
                return Ok(());
            };
            sandbox::signal_in_tx(&svc, &mut tx, &run, system.now(), &outcome)
                .await
                .map_err(|e| e.to_string())?;
            tx.commit().await.map_err(|e| e.to_string())
        }
        .await;
        if let Err(error) = result {
            tracing::warn!(%error, "ending a sandbox run from the tool gate failed");
        }
    }

    async fn revoked(&self, run_id: uuid::Uuid, message: &str) -> ToolError {
        self.fail_run(run_id, ErrorClass::PermissionRevoked, message)
            .await;
        refuse(format!("The run lost its permission: {message}"))
    }

    /// The run, which must be running and not finishing.
    async fn running(&self, run_ref: &str) -> Result<Loaded, ToolError> {
        let loaded = self.load(run_ref).await?;
        if loaded.run.status() != RunStatus::Running || loaded.finishing {
            return Err(refuse("The run is not running."));
        }
        Ok(loaded)
    }

    /// The run's own owner: the user its grant acts for (the call's on-behalf-of identity), not
    /// the loop's current owner, which an admin can reassign while the run goes on. Their
    /// current access is checked against the declaration, as worker runs re-check it; on loss
    /// the run ends `permission_revoked`.
    async fn recheck_owner(&self, cx: &Ctx, loaded: &Loaded) -> Result<(), ToolError> {
        let owner = self
            .deps
            .identity
            .principal_for(cx.principal().user_id, PrincipalKind::Session)
            .await
            .map_err(|_| unavailable())?;
        let lost = match owner {
            None => Some("The owner is no longer an active member.".to_owned()),
            Some(principal) => access::gap(&principal, &loaded.definition),
        };
        match lost {
            Some(lost) => Err(self.revoked(loaded.run.id, &lost).await),
            None => Ok(()),
        }
    }

    fn book<'a>(&'a self, system: &'a Ctx, loaded: &Loaded) -> Book<'a> {
        Book {
            deps: &self.deps,
            system,
            run_id: loaded.run.id,
            mode: loaded.run.mode(),
            tool_call_limit: loaded
                .definition
                .limits
                .tool_calls
                .unwrap_or(DEFAULT_TOOL_CALLS),
        }
    }

    /// The bookkeeping before a dispatch, the same for a static and a proxied tool.
    async fn decide(
        &self,
        loaded: &Loaded,
        info: &ToolInfo,
        args: &Value,
        extra: impl FnOnce(bool) -> Extra,
    ) -> Result<GateDecision, ToolError> {
        let is_report = info.wire_name == REPORT_TOOL;
        let is_write = info.access != wrapt_mcp_api::Access::Read && !is_report;
        let key = effect_identity(loaded.run.id, &info.wire_name, args);
        let extra = if is_write && loaded.run.mode() == RunMode::Normal {
            extra(true)
        } else {
            Extra::default()
        };
        let system = self.system();
        let book = self.book(&system, loaded);
        match book
            .before(info, &key, args, is_write, extra)
            .await
            .map_err(|_| unavailable())?
        {
            Before::Dispatch => Ok(GateDecision::Dispatch),
            Before::Replay(done) => Ok(GateDecision::Answer(json!({
                "already_done": true,
                "state": done.state.as_str(),
                "target_ref": done.target_ref,
                "proposal_ref": done.proposal_ref,
            }))),
            Before::Test => Ok(GateDecision::Answer(json!({
                "recorded": true,
                "note": "Recorded (test run, not applied).",
            }))),
            Before::LimitReached(message) => {
                self.fail_run(loaded.run.id, ErrorClass::LimitExceeded, &message)
                    .await;
                Err(refuse(message))
            }
        }
    }

    /// [`decide`](Self::decide) for a tool of Wrapt or of one of its own plugins.
    async fn decide_own(
        &self,
        cx: &Ctx,
        loaded: &Loaded,
        tool: &ToolInfo,
        args: &Value,
    ) -> Result<GateDecision, ToolError> {
        let limits = &loaded.definition.limits;
        self.decide(loaded, tool, args, |_| Extra {
            task: (tool.name == "tasks.create")
                .then(|| limits.task_creates.unwrap_or(DEFAULT_TASK_CREATES)),
            proposal: proposes(cx, tool).then(|| limits.proposals.unwrap_or(DEFAULT_PROPOSALS)),
        })
        .await
    }

    /// The bookkeeping after a dispatch, the same for a static and a proxied tool.
    async fn settle(
        &self,
        run_ref: &str,
        info: &ToolInfo,
        args: &Value,
        outcome: &Result<ToolOutput, ToolError>,
    ) {
        let Ok(loaded) = self.load(run_ref).await else {
            return;
        };
        let is_report = info.wire_name == REPORT_TOOL;
        let is_write = info.access != wrapt_mcp_api::Access::Read && !is_report;
        let key = effect_identity(loaded.run.id, &info.wire_name, args);
        let system = self.system();
        let book = self.book(&system, &loaded);
        if book.after(info, &key, is_write, outcome).await.is_err() {
            tracing::warn!("loops sandbox run: the tool result could not be recorded");
        }
    }
}
#[async_trait]
impl RunToolGate for LoopsRunGate {
    async fn before_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        spec: &ToolSpec,
        args: &Value,
    ) -> Result<GateDecision, ToolError> {
        let loaded = self.running(run_ref).await?;
        self.recheck_owner(cx, &loaded).await?;
        self.decide_own(cx, &loaded, &info_of(spec), args).await
    }

    async fn after_call(
        &self,
        _cx: &Ctx,
        run_ref: &str,
        spec: &ToolSpec,
        args: &Value,
        outcome: &Result<ToolOutput, ToolError>,
    ) {
        self.settle(run_ref, &info_of(spec), args, outcome).await;
    }

    async fn check_proxied(
        &self,
        cx: &Ctx,
        run_ref: &str,
        wire_name: &str,
        tool: Option<&ToolInfo>,
    ) -> Result<(), ToolError> {
        let loaded = self.running(run_ref).await?;
        let Some(name) = plugin_tools::declared(&loaded.definition)
            .into_iter()
            .find(|n| n.replace('.', "_") == wire_name)
        else {
            // A tool of our own plugin is no such tool: like one of Wrapt, the run's grant says
            // whether the run has it.
            return match tool {
                Some(tool) if tool.proxied => Err(refuse("The tool is not declared by this loop.")),
                _ => Ok(()),
            };
        };
        let principal = cx.principal();
        // The owner's project membership first (a removed member must not run the loop's
        // plugin tools): the bound project must still be reachable.
        if let Some(project) = principal.agent.as_ref().and_then(|a| a.project)
            && !principal.projects.contains(project)
        {
            return Err(self
                .revoked(
                    loaded.run.id,
                    "The owner is no longer a member of the loop's project.",
                )
                .await);
        }
        let mut listed = None;
        match plugin_tools::ensure_one(
            self.deps.plugin_tools.as_ref(),
            &self.system(),
            &loaded.definition,
            name,
            tool,
            principal,
            loaded.project,
            &mut listed,
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(RunError::ExecutorError(message)) => {
                self.fail_run(loaded.run.id, ErrorClass::ExecutorError, &message)
                    .await;
                Err(refuse(message))
            }
            Err(_) => Err(unavailable()),
        }
    }

    async fn before_proxied_call(
        &self,
        cx: &Ctx,
        run_ref: &str,
        tool: &ToolInfo,
        args: &Value,
    ) -> Result<GateDecision, ToolError> {
        let loaded = self.running(run_ref).await?;
        self.recheck_owner(cx, &loaded).await?;
        if !tool.proxied {
            return self.decide_own(cx, &loaded, tool, args).await;
        }
        let limits = &loaded.definition.limits;
        // A plugin write is a proposal like any agent write: one shared counter.
        self.decide(&loaded, tool, args, |_| Extra {
            task: None,
            proposal: Some(limits.proposals.unwrap_or(DEFAULT_PROPOSALS)),
        })
        .await
    }

    async fn after_proxied_call(
        &self,
        _cx: &Ctx,
        run_ref: &str,
        tool: &ToolInfo,
        args: &Value,
        outcome: &Result<ToolOutput, ToolError>,
    ) {
        self.settle(run_ref, tool, args, outcome).await;
    }
}
