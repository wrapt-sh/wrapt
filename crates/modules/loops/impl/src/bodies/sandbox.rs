//! The `sandbox` executor class (AG7 D8): the run hands a Claude Code or Codex session to the
//! sandbox host and waits for its report.
//!
//! * `start_host`: `LoopRunHost::start` with the version's instructions, machine, skills and the
//!   exact access the host must enforce; **idempotent by run reference**, so a retried step gets
//!   the same session. The thread is recorded with the step. A transient host error is retried by
//!   the engine (1, 4, 15 minutes), any other fails the run `executor_error`.
//! * `await`: waits for the durable signal `loops.sandbox_finished`, at most until the run's
//!   deadline. The host, or the VM agent through `loops.report_run`, sends it.
//! * `collect`: records the outcome (summary, result, usage); a failed outcome fails the run.
//! * `stop_host`: the timeout path. It asks the host to stop, best effort; the durable
//!   `loops.stop_host` job that every ending with a thread enqueues is what guarantees cleanup.
//!
//! No worker grant is issued for these runs: the host issues the sandbox's own grant for the
//! scopes, toolsets, tools and policies in the request. The VM is a regular development machine
//! with internet access; no egress policy applies to it.

use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use wrapt_core::Ctx;
use wrapt_core::principal::PrincipalKind;
use wrapt_loops_api::{ErrorClass, HostError, LoopAgent, LoopRunRequest, SandboxOutcome};

use crate::engine::{BodyNext, RunBody, RunCx, RunError, grant};
use crate::loop_steps;

/// The workflow signal the host (or `report_run`) sends when the session ends.
pub const SANDBOX_FINISHED: &str = "loops.sandbox_finished";

const START: &str = "start_host";
const AWAIT: &str = "await";
const COLLECT: &str = "collect";
const STOP: &str = "stop_host";

/// The sandbox body. Register it with `Bodies::add`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SandboxBody;

impl SandboxBody {
    /// A new body.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// The module's own context for host calls: the host acts as the platform, not as an agent.
fn host_cx(cx: &RunCx<'_>) -> Ctx {
    Ctx::system("loops", cx.clock().clone())
}

fn host_error(error: &HostError) -> RunError {
    if error.transient() {
        RunError::transient(ErrorClass::ExecutorError, error.to_string())
    } else {
        RunError::ExecutorError(error.to_string())
    }
}

fn template_id(cx: &RunCx<'_>) -> Option<String> {
    cx.definition()
        .template
        .as_deref()
        .map(|t| t.split('@').next().unwrap_or(t).to_owned())
}

/// The coded preconditions of the `sandbox` templates (PRD-05 FR-14). A template whose trigger
/// names a precondition reads an integration's data ("new production issues since the last
/// run"); the connection arrives with the integrations wiring (SV3), until then the check cannot
/// be made. The integration comes from the template, not from its id (OS7d-1 T7).
fn template_precondition(id: &str) -> Result<bool, RunError> {
    match crate::templates::precondition_integration(id) {
        Some(provider) => Err(RunError::PreconditionError(format!(
            "the {} connection is not available",
            crate::integrations::display(&provider)
        ))),
        None => Ok(true),
    }
}

/// The classes the run may read: every restricted class the owner holds now (not `secrets`),
/// and none when the version declares `internet` (threads-ux-v2 D9), the rule worker grants use.
async fn data_classes(cx: &RunCx<'_>) -> Result<Vec<String>, RunError> {
    let principal = cx
        .deps
        .identity
        .principal_for(cx.owner(), PrincipalKind::Session)
        .await
        .map_err(RunError::store)?
        .ok_or_else(|| {
            RunError::PermissionRevoked("The owner is no longer an active member.".to_owned())
        })?;
    Ok(grant::run_classes(&principal, cx.definition())
        .into_iter()
        .map(|c| c.as_str().to_owned())
        .collect())
}

fn request(
    cx: &RunCx<'_>,
    deadline: wrapt_core::time::Timestamp,
    data_classes: Vec<String>,
) -> LoopRunRequest {
    let def = cx.definition();
    let scopes = grant::scopes(def).iter().map(ToString::to_string).collect();
    LoopRunRequest {
        run_ref: cx.run_ref().to_owned(),
        loop_key: cx.loop_key(),
        run_number: cx.run_number(),
        version: cx.version_number(),
        mode: cx.mode(),
        owner: cx.owner(),
        // The loop's project governs the thread (ADR-0112). A version stored before projects that
        // names `repos` directly keeps doing so: Threads refuses repos next to a project, and
        // such a loop belongs to the first project the thread lands in anyway.
        project: if def
            .machine
            .as_ref()
            .is_some_and(|m| m.get("repos").is_some())
        {
            None
        } else {
            cx.loop_row.project_id
        },
        agent: def.agent.unwrap_or(LoopAgent::Claude),
        model: def.model.clone(),
        effort: def.effort.clone(),
        instructions: def.instructions.clone(),
        inputs: Value::Object(def.inputs.clone()),
        machine: def.machine.clone().unwrap_or(Value::Null),
        skills: def.skills.clone(),
        scopes,
        toolsets: grant::toolsets_of(def, cx.allowed_tools()),
        data_classes,
        integrations: def.reads.integrations.clone(),
        allowed_tools: cx.allowed_tools().to_vec(),
        policies: grant::policies(cx.mode(), &cx.version.policies),
        trigger_kind: cx.trigger().kind,
        trigger_key: cx.trigger().key.clone(),
        last_successful_run_at: cx.last_successful_run_at(),
        deadline_at: deadline,
    }
}

fn remaining(cx: &RunCx<'_>) -> Duration {
    cx.deadline_at()
        .and_then(|d| Duration::try_from(d.as_jiff().duration_since(cx.now().as_jiff())).ok())
        .unwrap_or_default()
        .max(Duration::from_secs(1))
}

/// The failure a non-successful outcome ends the run with.
fn failure(outcome: &SandboxOutcome) -> RunError {
    let message = outcome
        .error_message
        .clone()
        .unwrap_or_else(|| "The session did not complete its work.".to_owned());
    match outcome.error_class {
        Some(ErrorClass::Timeout) => RunError::Timeout(message),
        Some(ErrorClass::LimitExceeded) => RunError::LimitExceeded(message),
        Some(ErrorClass::Refusal) => RunError::Refusal(message),
        Some(ErrorClass::PermissionRevoked) => RunError::PermissionRevoked(message),
        _ => RunError::ExecutorError(message),
    }
}

#[async_trait]
impl RunBody for SandboxBody {
    const ID: &'static str = "sandbox";
    const KIND: &'static str = "loops.execute.sandbox";
    const STEPS: &'static [&'static str] =
        loop_steps!["start_host", "await", "collect", "stop_host"];

    fn runs_after_deadline(&self, step: &str) -> bool {
        step == STOP
    }

    async fn precondition(&self, cx: &RunCx<'_>) -> Result<bool, RunError> {
        match template_id(cx) {
            Some(id) => template_precondition(&id),
            None => Ok(true),
        }
    }

    async fn step(&self, name: &str, cx: &mut RunCx<'_>) -> Result<BodyNext, RunError> {
        match name {
            START => {
                let deadline = cx.deadline_at().ok_or_else(|| {
                    RunError::ExecutorError("The run has no deadline.".to_owned())
                })?;
                let request = request(cx, deadline, data_classes(cx).await?);
                // Marked before the host is called: a start whose commit is lost still has a
                // session, and the run's end cleans it up by reference (AG6d D15).
                cx.log_committed_once("host.starting", json!({"run_ref": cx.run_ref()}))
                    .await?;
                // A stored version's `machine.project` is ignored (ADR-0112 "In N+2"): the
                // loop's own project governs. Say so once in the run log, whatever it names.
                if let Some(ignored) = cx
                    .definition()
                    .machine
                    .as_ref()
                    .and_then(|m| m.get("project"))
                {
                    cx.log_committed_once(
                        "machine.project_ignored",
                        json!({
                            "warning": "machine.project is ignored; the run uses the loop's own project",
                            "machine_project": ignored,
                        }),
                    )
                    .await?;
                }
                let host = match cx.deps.host.start(&host_cx(cx), request).await {
                    Ok(host) => host,
                    Err(error) => {
                        if !error.transient() {
                            // The host refused: no session exists, nothing to clean up.
                            cx.log_committed_once("host.start_refused", json!({}))
                                .await?;
                        }
                        return Err(host_error(&error));
                    }
                };
                cx.set_thread_ref(&host.thread_ref).await?;
                cx.log("host.started", json!({"thread": host.thread_ref}))
                    .await?;
                Ok(BodyNext::Goto(AWAIT))
            }
            AWAIT => Ok(BodyNext::Await {
                signal: SANDBOX_FINISHED,
                timeout: remaining(cx),
                then: COLLECT,
                on_timeout: STOP,
            }),
            COLLECT => {
                let Some(signal) = cx.signal() else {
                    return Err(RunError::ExecutorError(
                        "The session ended without a report.".to_owned(),
                    ));
                };
                let outcome: SandboxOutcome = serde_json::from_value(signal.payload.clone())
                    .map_err(|_| {
                        RunError::ExecutorError("The session's report is malformed.".to_owned())
                    })?;
                if let Some(usage) = outcome.usage.as_ref().filter(|u| u.is_object()) {
                    cx.set_usage(usage).await?;
                } else if let Some(thread) = cx.thread_ref().map(str::to_owned) {
                    // The VM agent reported first, without usage: ask the host (best effort).
                    match cx.deps.host.usage(&host_cx(cx), &thread).await {
                        Ok(Some(usage)) if usage.is_object() => cx.set_usage(&usage).await?,
                        Ok(_) => {}
                        Err(error) => tracing::warn!(%error, "sandbox host usage failed"),
                    }
                }
                if !outcome.succeeded {
                    return Err(failure(&outcome));
                }
                let summary = outcome
                    .summary
                    .as_deref()
                    .unwrap_or("The session finished.");
                cx.set_report(summary, outcome.result.as_ref()).await?;
                Ok(BodyNext::Done)
            }
            STOP => {
                if let Some(thread) = cx.thread_ref().map(str::to_owned)
                    && let Err(error) = cx.deps.host.stop(&host_cx(cx), &thread).await
                {
                    // The durable `loops.stop_host` job retries until the host confirms.
                    tracing::warn!(%error, "sandbox host stop failed; the cleanup job retries");
                }
                Err(RunError::Timeout(
                    "The session did not report before the run's wall clock.".to_owned(),
                ))
            }
            other => Err(RunError::ExecutorError(format!("unknown step {other}"))),
        }
    }
}
