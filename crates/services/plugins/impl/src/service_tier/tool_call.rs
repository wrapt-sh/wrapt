//! Write tools of a service plugin (PL8 A2): never forwarded directly.
//!
//! A call to a proxied tool whose approved access is `write` becomes a proposal of the kind
//! `plugins.service_tool_call` in the shell's review queue, filed as the caller (an agent's policy
//! or a person's token) with an idempotency key. The kind is owned and applied by the **core**
//! handler in this file; the plugin registers none. Nothing reaches the plugin until a person
//! approves; the approval forwards the call once:
//!
//! * the handler keeps one ledger row per `(proposal, operation)` (module author guide section 5,
//!   obligation 1): the recorded result comes back before anything else, so a duplicate approval
//!   or a re-run never forwards twice;
//! * the call is **claimed** in the ledger before it is sent and **settled** after; a call that
//!   was sent and whose outcome cannot be told (a timeout, a broken connection, a 5xx, a cut
//!   answer) is recorded `unknown`, the proposal fails with `outcome_unknown` and a person checks
//!   the plugin before asking again (the shell refuses `:retry` for it, ADR-0090). The call is
//!   sent with an idempotency key (the proposal's id), so a plugin may deduplicate;
//! * a certain failure (an HTTP 4xx, a JSON-RPC error, a plugin that is gone or unhealthy)
//!   records nothing as done and the proposal may be retried.

use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_authz::{Visibility, WriteDecision, agent_write_policy};
use wrapt_core::principal::{DataClass, ModuleName, Scope, ScopeLevel};
use wrapt_core::time::Clock;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode, Timestamp};
use wrapt_mcp_api::{ProxyCall, ProxyResult, ProxyTool, ToolError};
use wrapt_plugin_sdk::manifest::ToolAccess;
use wrapt_projects_api::{ProjectsError, resolve_project};
use wrapt_shell_api::{
    Applied, ApplyCall, ApplyError, ApplyHandler, Attempt, DiffDoc, DiffField, GateOutcome,
    Operation, PolicyFloor, ProposalAcl, ProposalClass, ProposalDraft, ProposalId, ProposalService,
    ProposalView, RevertCall, Reverted, SettleError, Settled, Validated,
};

use super::client::ApprovedService;
use super::repo as tier_repo;
use super::tools::{
    CallFailure, call_params, call_timeout, failure_of, outcome_text, required_of, schema_problems,
};
use crate::service::Plugins;

/// The proposal kind (`<module>.<name>`, the module being `plugins`).
pub const KIND: &str = "plugins.service_tool_call";
const OP: &str = "apply";
/// How long a claimed call counts as still on its way; after that it is `unknown`.
const IN_FLIGHT_SECS: i64 = 120;
/// The longest the arguments show in a review diff, in characters.
const DIFF_ARGS_CHARS: usize = 2000;

/// Reaches the plugins service once it exists (the shell's registry is built before it).
pub type LatePlugins = Arc<dyn Fn() -> Option<Plugins> + Send + Sync>;

/// What a proposal of this kind carries.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
struct Payload {
    plugin: String,
    tool: String,
    arguments: Value,
    #[serde(default)]
    project: Option<Uuid>,
}

fn unavailable(message: &str) -> ApplyError {
    ApplyError::Refused {
        code: ErrorCode::ServiceUnavailable,
        message: message.to_owned(),
    }
}

fn declined(reason: &str, message: &str) -> ApplyError {
    ApplyError::Declined {
        reason: reason.to_owned(),
        message: message.to_owned(),
    }
}

fn unknown(message: &str) -> ApplyError {
    ApplyError::Unknown(message.to_owned())
}

fn db_unknown(e: impl std::fmt::Display) -> ApplyError {
    tracing::error!(error = %e, "plugins service tool call: the ledger failed");
    ApplyError::Unknown("the ledger could not be written".to_owned())
}

fn projects_refusal(e: &ProjectsError) -> ApplyError {
    let (code, message) = match e {
        ProjectsError::NotFound | ProjectsError::ModuleDisabled => {
            (ErrorCode::NotFound, "the project was not found")
        }
        ProjectsError::Required => (
            ErrorCode::ValidationFailed,
            "project.required: name the project",
        ),
        ProjectsError::Invalid(_) => (ErrorCode::ValidationFailed, "the project is not valid"),
        ProjectsError::Archived => (ErrorCode::Conflict, "the project is archived"),
        ProjectsError::Forbidden | ProjectsError::AgentUnsupported => (
            ErrorCode::Forbidden,
            "the project is not open to the caller",
        ),
        _ => (
            ErrorCode::ServiceUnavailable,
            "the projects registry is unavailable",
        ),
    };
    ApplyError::Refused {
        code,
        message: message.to_owned(),
    }
}

fn payload_of(view: &ProposalView) -> Result<Payload, ApplyError> {
    serde_json::from_value(view.payload.clone()).map_err(|_| ApplyError::Refused {
        code: ErrorCode::ValidationFailed,
        message: "the proposal is not a plugin tool call".to_owned(),
    })
}

/// The idempotency key of a proposal: the caller's own `idempotency_key` argument when it gave
/// one, else a digest of the call, so the same call replays the same proposal.
fn idempotency_key(plugin: &str, tool: &str, args: &Value, who: Uuid) -> String {
    if let Some(key) = args
        .get("idempotency_key")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty() && k.len() <= 200)
    {
        return key.to_owned();
    }
    let digest = Sha256::digest(format!("{plugin}\n{tool}\n{who}\n{args}").as_bytes());
    let hex: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
    format!("plugin-call-{hex}")
}

impl Plugins {
    /// Hands the service the proposal gate of the shell (once). Without it a write tool answers
    /// `service_unavailable`.
    pub fn bind_proposals(&self, proposals: Arc<dyn ProposalService>) {
        let _ = self.proposals.set(proposals);
    }

    /// Files the proposal of a write tool call. Nothing is sent to the plugin.
    pub(crate) async fn propose_tool_call(
        &self,
        tool: &ProxyTool,
        call: ProxyCall,
    ) -> Result<ProxyResult, ToolError> {
        let Some(proposals) = self.proposals.get() else {
            return Err(ToolError::new(
                ErrorCode::ServiceUnavailable,
                "the review queue is unavailable",
            ));
        };
        // The plugin must still approve the tool as a write and be healthy: no point asking a
        // reviewer to approve a call that cannot be made.
        self.serving(&call.cx, tool, ToolAccess::Write).await?;
        let who = call.cx.principal().user_id.as_uuid();
        let key = idempotency_key(&tool.plugin, &tool.name, &call.args, who);
        let payload = Payload {
            plugin: tool.plugin.clone(),
            tool: tool.name.clone(),
            arguments: call.args.clone(),
            project: call.project,
        };
        let draft = ProposalDraft {
            kind: KIND.to_owned(),
            target_ref: None,
            payload: serde_json::to_value(&payload).unwrap_or(Value::Null),
            rationale_md: Some(format!(
                "Call the tool `{}` of the plugin `{}`.",
                tool.name, tool.plugin
            )),
            sources: Vec::new(),
            confidence: None,
            source_ref: None,
            reviewers: Vec::new(),
            idempotency_key: key,
            test: false,
            acl: Some(ProposalAcl {
                visibility: Visibility::Org,
                acl_principals: Vec::new(),
                data_class: None,
            }),
            // A person reviews every write of a plugin, whatever the grant's policy says.
            review_required: true,
            project: call.project.map(|p| p.to_string()),
        };
        let outcome = proposals
            .gate(&call.cx, draft)
            .await
            .map_err(|e| ToolError::new(e.error_code(), e.to_string()))?;
        let (status, key, settling) = match &outcome {
            GateOutcome::Applied { key, .. } => ("applied", key, false),
            GateOutcome::Proposed(key) => ("proposed", key, false),
            GateOutcome::Pending(key) => ("proposed", key, true),
            GateOutcome::Recorded(key) => ("recorded", key, false),
            GateOutcome::Denied => {
                return Err(ToolError::new(
                    ErrorCode::Forbidden,
                    "the grant does not allow this change",
                ));
            }
        };
        let mut value = json!({"status": status, "proposal": key});
        if status == "proposed" {
            value["review_url"] = json!(format!("/review/{key}"));
        }
        if settling {
            value["settling"] = Value::Bool(true);
        }
        Ok(ProxyResult::Proposed { value })
    }
}

/// The core handler of [`KIND`]. `plugins` reaches the service (late-bound), `clock` stamps the
/// ledger where there is no request (settlement).
#[must_use]
pub fn service_tool_handler(plugins: LatePlugins, clock: Arc<dyn Clock>) -> Arc<dyn ApplyHandler> {
    Arc::new(ServiceToolCallHandler { plugins, clock })
}

struct ServiceToolCallHandler {
    plugins: LatePlugins,
    clock: Arc<dyn Clock>,
}

impl ServiceToolCallHandler {
    fn service(&self) -> Result<Plugins, ApplyError> {
        (self.plugins)().ok_or_else(|| unavailable("the plugins service is not ready"))
    }

    /// The approved service and the plugin's own name of the tool, or why the call cannot be made
    /// now: the plugin or the tool is gone (certain), the plugin is unhealthy (certain), the
    /// arguments do not match the tool's schema, or `cx` is a scoped credential (a token, an
    /// agent) without the module scopes and data classes the approval grants the tool (the review
    /// API is no way round the gateway's checks). A person's session holds no scope list and
    /// passes the last check only; it still cannot approve what the schema or the tool refuses.
    async fn target(
        &self,
        plugins: &Plugins,
        cx: &Ctx,
        p: &Payload,
    ) -> Result<(ApprovedService, String, Vec<DataClass>), ApplyError> {
        let found = match plugins
            .serving_full(cx, &p.plugin, &p.tool, ToolAccess::Write)
            .await
        {
            Ok(found) => found,
            Err(e) if e.code == ErrorCode::NotFound => {
                return Err(declined(
                    "tool_not_approved",
                    "The plugin no longer offers this tool, or it is no longer approved to change things.",
                ));
            }
            Err(_) => {
                return Err(declined(
                    "plugin_unavailable",
                    "The plugin is not available or is unhealthy. Approve again when it is back.",
                ));
            }
        };
        let forbidden = |message: &str| ApplyError::Refused {
            code: ErrorCode::Forbidden,
            message: message.to_owned(),
        };
        let Some((modules, classes)) = required_of(&found.service.manifest) else {
            return Err(forbidden("the plugin's approved scopes cannot be checked"));
        };
        let problems = schema_problems(&found.schema, &p.arguments);
        if !problems.is_empty() {
            return Err(ApplyError::Refused {
                code: ErrorCode::ValidationFailed,
                message: format!(
                    "the arguments do not match the tool's input schema: {}",
                    problems.join(", ")
                ),
            });
        }
        let principal = cx.principal();
        if !principal.is_system()
            && let Some(scopes) = &principal.scopes
        {
            if !modules
                .iter()
                .all(|(module, level)| scopes.grants_module(*module, *level))
            {
                return Err(forbidden("the credential lacks a scope the tool requires"));
            }
            let denied = |module: ModuleName| {
                let level = ScopeLevel::Write;
                let scope = Scope::Module { module, level };
                agent_write_policy(principal, scope) == WriteDecision::Deny
            };
            if modules
                .iter()
                .any(|(module, level)| *level != ScopeLevel::Read && denied(*module))
            {
                return Err(forbidden(
                    "writes to a module the tool changes are denied by the grant's policy",
                ));
            }
            if classes.iter().any(|c| !principal.data_classes.contains(*c)) {
                return Err(forbidden(
                    "the credential lacks a data class the tool requires",
                ));
            }
        }
        Ok((found.service, found.remote, classes))
    }
}

fn parse_applied(value: Value) -> Result<Applied, ApplyError> {
    serde_json::from_value(value).map_err(db_unknown)
}

fn through_of(attempt: Attempt) -> i64 {
    i64::try_from(attempt.0).unwrap_or(i64::MAX)
}

fn age_secs(now: Timestamp, then: Option<Timestamp>) -> i64 {
    then.map_or(i64::MAX, |t| {
        now.as_jiff().as_second() - t.as_jiff().as_second()
    })
}

#[async_trait]
impl ApplyHandler for ServiceToolCallHandler {
    fn kind(&self) -> &'static str {
        KIND
    }

    fn class(&self) -> ProposalClass {
        // The one class that needs no target when filed. The shell binds an applied creation to
        // an entity of the graph; a call to a plugin makes none, so the proposal binds to itself
        // (its own graph entity, which already holds the ACL it was filed with).
        ProposalClass::EntityCreate
    }

    /// The project the payload names, resolved and authorized for `cx` as a write (the shell binds
    /// it as the proposal's project, refuses a draft naming another and declines on approval and
    /// before each attempt when it changed). A payload that names none leaves the choice to the
    /// shell, and nothing is forwarded.
    async fn destination_project(
        &self,
        cx: &Ctx,
        p: &ProposalView,
    ) -> Result<Option<Uuid>, ApplyError> {
        let payload = payload_of(p)?;
        let Some(project) = payload.project else {
            return Ok(None);
        };
        let plugins = self.service()?;
        let directory = plugins
            .projects
            .get()
            .ok_or_else(|| unavailable("the projects registry is not ready"))?
            .clone();
        let resolved = resolve_project(
            directory.as_ref(),
            cx.principal(),
            Some(&project.to_string()),
            &payload.plugin,
            true,
        )
        .await
        .map_err(|e| projects_refusal(&e))?;
        Ok(Some(resolved.project.id.as_uuid()))
    }

    async fn validate_approval(&self, cx: &Ctx, p: &ProposalView) -> Result<(), ApplyError> {
        let plugins = self.service()?;
        let payload = payload_of(p)?;
        self.target(&plugins, cx, &payload).await.map(|_| ())
    }

    async fn validate(
        &self,
        cx: &Ctx,
        p: &ProposalView,
        _edits: Option<&Value>,
    ) -> Result<Validated, ApplyError> {
        let plugins = self.service()?;
        let payload = payload_of(p)?;
        let (_, _, classes) = self.target(&plugins, cx, &payload).await?;
        Ok(Validated {
            version: None,
            fields: Vec::new(),
            // The arguments are as sensitive as the tool's data classes: the proposal carries
            // them, and its ACL is restricted to the first (readers need every class to see the
            // arguments, `render_diff`).
            field_classes: classes.clone(),
            current: Map::new(),
            // A person approves every write of a plugin, whatever the proposer's policy says.
            policy_floor: Some(PolicyFloor::Review),
            acl: Some(ProposalAcl {
                visibility: Visibility::Org,
                acl_principals: Vec::new(),
                data_class: classes.first().copied(),
            }),
        })
    }

    async fn apply(&self, cx: &Ctx, call: &ApplyCall<'_>) -> Result<Applied, ApplyError> {
        let plugins = self.service()?;
        let id = call.view.id.as_uuid();
        let through = through_of(call.attempt);
        let payload = payload_of(call.view)?;

        // Obligation 1: a recorded result comes back before any other check.
        {
            let mut tx = plugins.begin(cx).await.map_err(db_unknown)?;
            let row = tier_repo::ledger_lock(&mut tx, id, OP)
                .await
                .map_err(db_unknown)?;
            let _ = tx.rollback().await;
            if let Some(value) = row.result {
                return parse_applied(value);
            }
        }
        let (service, remote, classes) = self.target(&plugins, cx, &payload).await?;

        // The claim, committed before the plugin is called, under the ledger lock.
        let now = self.clock.now();
        let mut tx = plugins.begin(cx).await.map_err(db_unknown)?;
        let row = tier_repo::ledger_lock(&mut tx, id, OP)
            .await
            .map_err(db_unknown)?;
        if let Some(value) = row.result {
            let _ = tx.rollback().await;
            return parse_applied(value);
        }
        if through <= row.fenced_through {
            let _ = tx.rollback().await;
            return Err(ApplyError::Fenced);
        }
        match row.status.as_str() {
            "unknown" => {
                let _ = tx.rollback().await;
                return Err(unknown("the earlier call may have been made"));
            }
            "claimed" => {
                if age_secs(now, row.claimed_at) < IN_FLIGHT_SECS {
                    let _ = tx.rollback().await;
                    return Err(unknown("the call is still in flight"));
                }
                // Past the window with no answer recorded: it may have been made.
                tier_repo::ledger_settle(&mut tx, id, OP, "unknown", None)
                    .await
                    .map_err(db_unknown)?;
                tx.commit().await.map_err(db_unknown)?;
                return Err(unknown("the earlier call may have been made"));
            }
            _ => {}
        }
        let class_names: Vec<String> = classes.iter().map(|c| c.as_str().to_owned()).collect();
        tier_repo::ledger_claim(&mut tx, id, OP, &payload.plugin, &class_names, now)
            .await
            .map_err(db_unknown)?;
        tx.commit().await.map_err(db_unknown)?;

        // Send. The caller named in `_meta` is the accountable user of the proposal.
        let key = id.to_string();
        let body = call_params(
            &remote,
            &payload.arguments,
            call.view.created_by.as_uuid(),
            &cx.request_id().to_string(),
            payload.project,
            Some(&key),
        );
        let Ok(request) = super::tools::mcp_request(&service, "tools/call", &body) else {
            return Err(declined(
                "tool_not_approved",
                "The plugin declares no MCP endpoint any more.",
            ));
        };
        let request = request
            .header("Idempotency-Key", key)
            .timeout(call_timeout(cx))
            .max_response(super::tools::MAX_CALL_RESPONSE);
        let sent = plugins.call_approved(&service, &request).await;
        let outcome = match &sent {
            Ok(resp) => outcome_text(resp).map(|_| ()),
            Err(e) => Err(failure_of(*e)),
        };
        match outcome {
            Ok(()) => {
                let applied = Applied {
                    version: None,
                    created_ref: call.view.key.to_string().parse().ok(),
                    created_id: Some(id),
                    at: self.clock.now(),
                    inverse: json!({"plugin": payload.plugin, "tool": payload.tool}),
                };
                let value = serde_json::to_value(&applied).map_err(db_unknown)?;
                let mut tx = plugins.begin(cx).await.map_err(db_unknown)?;
                tier_repo::ledger_lock(&mut tx, id, OP)
                    .await
                    .map_err(db_unknown)?;
                tier_repo::ledger_settle(&mut tx, id, OP, "done", Some(&value))
                    .await
                    .map_err(db_unknown)?;
                tx.commit().await.map_err(db_unknown)?;
                Ok(applied)
            }
            Err(failure) => {
                let certain = matches!(failure, CallFailure::NotSent | CallFailure::Rejected);
                let status = if certain { "failed" } else { "unknown" };
                if let Ok(mut tx) = plugins.begin(cx).await {
                    let _ = tier_repo::ledger_lock(&mut tx, id, OP).await;
                    let _ = tier_repo::ledger_settle(&mut tx, id, OP, status, None).await;
                    let _ = tx.commit().await;
                }
                Err(if certain {
                    declined(
                        if failure == CallFailure::Rejected {
                            "plugin_rejected"
                        } else {
                            "plugin_unavailable"
                        },
                        "The plugin did not do it. Nothing was changed; approve again to retry.",
                    )
                } else {
                    unknown("the plugin may have made the call")
                })
            }
        }
    }

    async fn revert(&self, _cx: &Ctx, _call: &RevertCall<'_>) -> Result<Reverted, ApplyError> {
        // A call to a plugin cannot be undone from here.
        Err(ApplyError::Unsupported)
    }

    async fn settle(
        &self,
        proposal_id: ProposalId,
        op: Operation,
        through: Attempt,
    ) -> Result<Settled, SettleError> {
        if op != Operation::Apply {
            return Err(SettleError("a plugin tool call has no revert".into()));
        }
        let plugins = (self.plugins)()
            .ok_or_else(|| SettleError("the plugins service is not ready".into()))?;
        let system = Ctx::system("plugins.settle", self.clock.clone());
        let id = proposal_id.as_uuid();
        let through = through_of(through);
        fn failed(e: impl std::fmt::Display) -> SettleError {
            SettleError(e.to_string())
        }
        let mut tx = plugins
            .begin(&system)
            .await
            .map_err(|e| SettleError(e.to_string()))?;
        let row = tier_repo::ledger_lock(&mut tx, id, OP)
            .await
            .map_err(failed)?;
        if let Some(value) = row.result {
            let _ = tx.rollback().await;
            let applied = serde_json::from_value(value).map_err(|e| SettleError(e.to_string()))?;
            return Ok(Settled::Applied(applied));
        }
        match row.status.as_str() {
            "unknown" => {
                let _ = tx.rollback().await;
                Ok(Settled::Uncertain)
            }
            "claimed" => {
                let _ = tx.rollback().await;
                if age_secs(self.clock.now(), row.claimed_at) < IN_FLIGHT_SECS {
                    Err(SettleError("the call is still in flight".into()))
                } else {
                    Ok(Settled::Uncertain)
                }
            }
            // Never sent, or a certain failure: nothing was done and, with the fence raised,
            // nothing will be by an attempt that is still on its way.
            _ => {
                tier_repo::ledger_fence(&mut tx, id, OP, through)
                    .await
                    .map_err(failed)?;
                tx.commit().await.map_err(failed)?;
                Ok(Settled::NotApplied)
            }
        }
    }

    async fn render_diff(&self, cx: &Ctx, p: &ProposalView) -> Result<DiffDoc, ApplyError> {
        let payload = payload_of(p)?;
        let field = |label: &str, value: Value| DiffField {
            label: label.to_owned(),
            value,
            value_type: "text".to_owned(),
        };
        // By name, never by id: the plugin's display name and the tool's title.
        let mut plugin_name = payload.plugin.clone();
        let mut tool_title = payload
            .tool
            .split_once('.')
            .map_or(payload.tool.clone(), |(_, verb)| verb.to_owned());
        if let Ok(plugins) = self.service() {
            if let Ok(Some(service)) = plugins.approved_service(cx, &payload.plugin).await {
                plugin_name = service.manifest.plugin.name.clone();
            }
            if let Ok(mut tx) = plugins.begin(cx).await {
                if let Ok(Some(row)) =
                    tier_repo::tool(&mut tx, &payload.plugin, &payload.tool).await
                {
                    tool_title = row.title;
                }
                let _ = tx.rollback().await;
            }
        }
        // The arguments show only to a reader who holds every data class of the tool (the
        // approved manifest's); when the plugin cannot be read, nobody sees them.
        let readable = match self.service() {
            Ok(plugins) => match plugins.approved_service(cx, &payload.plugin).await {
                Ok(Some(service)) => required_of(&service.manifest).is_some_and(|(_, classes)| {
                    classes
                        .iter()
                        .all(|c| cx.principal().data_classes.contains(*c))
                }),
                _ => false,
            },
            Err(_) => false,
        };
        let args = if readable {
            let args = serde_json::to_string_pretty(&payload.arguments).unwrap_or_default();
            args.chars().take(DIFF_ARGS_CHARS).collect()
        } else {
            "Hidden: the arguments carry data you are not cleared to read.".to_owned()
        };
        Ok(DiffDoc::EntityCreate {
            entity_kind: "plugin tool call".to_owned(),
            fields: vec![
                field("Plugin", json!(plugin_name)),
                field("Tool", json!(tool_title)),
                field("Arguments", json!(args)),
                field(
                    "Effect",
                    json!(
                        "Calls the tool once, as the plugin is approved to. Nothing is sent before approval."
                    ),
                ),
            ],
        })
    }
}
