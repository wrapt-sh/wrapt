//! The write tools. `ab.propose_experiment` and `ab.submit_review` go through the same service
//! calls as REST (an agent's draft is marked `ai_drafted` there; an agent's submission waits for
//! a person's approval there). `ab.propose_change` becomes a proposal (C8) of kind `ab.change`,
//! which the handler always holds for review. Every call replays through
//! `experiments.tool_request`: an identical retry returns the first result.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wrapt_ab_api::{
    AbService, CreateExperiment, DecideExperiment, ExperimentStatus, ExtendExperiment,
    FlagsService, NewFlagRule, ReplanExperiment, StopExperiment, UpdateExperiment,
};
use wrapt_core::{Actor, Ctx, ErrorCode, Version};
use wrapt_db::Tx;
use wrapt_mcp_api::{Outcome, ToolCall, ToolError, ToolOutput};
use wrapt_shell_api::{GateOutcome, ProposalDraft};

use super::{
    Tool, ab_error, invalid,
    read::{string, typed, without_nulls},
    unavailable,
};
use crate::{
    LateAb, SCHEMA,
    apply::CHANGE_KIND,
    service::{Service, is_agent},
};

fn expected(args: &Value) -> Option<Version> {
    args.get("expected_version")
        .and_then(Value::as_i64)
        .and_then(|n| Version::try_from(n).ok())
}

fn actor_key(cx: &Ctx) -> String {
    match cx.actor() {
        Actor::Agent { user_id, agent } => format!("{}:{user_id}", agent.reference),
        other => other.user_id().to_string(),
    }
}

fn output(value: Value) -> ToolOutput {
    let outcome = match value["status"].as_str() {
        Some("proposed") => Outcome::Proposed,
        Some("recorded") => Outcome::Recorded,
        _ => Outcome::Applied,
    };
    ToolOutput::with_outcome(value, outcome)
}

/// Runs `work` once per `(actor, idempotency_key)`: an identical retry returns the first result,
/// a different request under the same key is refused. The request's advisory lock is held for
/// the whole call, so two identical calls that overlap run one after the other.
async fn once<F, Fut>(
    s: &Service,
    cx: &Ctx,
    tool: &'static str,
    args: &Value,
    work: F,
) -> Result<Value, ToolError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = Result<Value, ToolError>>,
{
    let key = string(args, "idempotency_key")
        .filter(|k| (1..=200).contains(&k.chars().count()))
        .ok_or_else(|| invalid("idempotency_key must contain 1 to 200 characters"))?;
    let bytes = serde_json::to_vec(&(tool, args)).map_err(|_| invalid("invalid request"))?;
    let hash = format!("{:x}", Sha256::digest(bytes));
    let actor = actor_key(cx);
    let mut tx = Tx::begin(&s.deps.db, SCHEMA, cx)
        .await
        .map_err(|_| unavailable())?;
    // A plugin purge in progress: the request ledger is not written (PL7).
    if crate::fence::ensure_open(&mut tx).await.is_err() {
        let _ = tx.rollback().await;
        return Err(unavailable());
    }
    let stored: Result<Option<(String, String, Value)>, sqlx::Error> = async {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(format!("ab.request:{actor}:{key}"))
            .execute(&mut *tx)
            .await?;
        sqlx::query_as(
            "SELECT tool, request_hash, result FROM experiments.tool_request \
             WHERE actor_key = $1 AND idempotency_key = $2",
        )
        .bind(&actor)
        .bind(key)
        .fetch_optional(&mut *tx)
        .await
    }
    .await;
    match stored {
        Err(_) => {
            let _ = tx.rollback().await;
            Err(unavailable())
        }
        Ok(Some((t, h, value))) => {
            let _ = tx.rollback().await;
            if t == tool && h == hash {
                Ok(value)
            } else {
                Err(ToolError::new(
                    ErrorCode::IdempotencyKeyReused,
                    "the idempotency key was used for a different request",
                ))
            }
        }
        Ok(None) => match work().await {
            Err(e) => {
                let _ = tx.rollback().await;
                Err(e)
            }
            Ok(value) => {
                let recorded = sqlx::query(
                    "INSERT INTO experiments.tool_request (actor_key, idempotency_key, tool, request_hash, result, created_at) \
                     VALUES ($1, $2, $3, $4, $5, $6)",
                )
                .bind(&actor)
                .bind(key)
                .bind(tool)
                .bind(&hash)
                .bind(&value)
                .bind(cx.now())
                .execute(&mut *tx)
                .await;
                if recorded.is_err() || tx.commit().await.is_err() {
                    // The write happened; only its replay record was lost.
                    tracing::error!(tool, "ab tool replay record failed");
                }
                Ok(value)
            }
        },
    }
}

pub(super) async fn run(
    late: &LateAb,
    s: &Service,
    tool: Tool,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let cx = &call.cx;
    let args = &call.args;
    s.enabled(cx).map_err(ab_error)?;
    let value = match tool {
        Tool::ProposeExperiment => {
            once(s, cx, tool.name(), args, || propose_experiment(s, cx, args)).await?
        }
        Tool::SubmitReview => once(s, cx, tool.name(), args, || submit_review(s, cx, args)).await?,
        Tool::ProposeChange => {
            once(s, cx, tool.name(), args, || {
                propose_change(late, s, cx, args)
            })
            .await?
        }
        _ => return Err(ToolError::new(ErrorCode::Internal, "internal error")),
    };
    Ok(output(value))
}

fn applied(e: &wrapt_ab_api::Experiment) -> Value {
    json!({
        "status": "applied",
        "ref": e.key,
        "version": e.version,
        "experiment_status": e.status,
        "ai_drafted": e.ai_drafted,
        "url": e.url,
    })
}

/// Creates a draft, or updates one when `experiment` is given.
async fn propose_experiment(s: &Service, cx: &Ctx, args: &Value) -> Result<Value, ToolError> {
    const TOOL_KEYS: [&str; 4] = [
        "idempotency_key",
        "reason",
        "expected_version",
        "experiment",
    ];
    match string(args, "experiment") {
        None => {
            let input: CreateExperiment = typed(without_nulls(args, &TOOL_KEYS))?;
            let e = AbService::create(s, cx, input).await.map_err(ab_error)?;
            Ok(applied(&e))
        }
        Some(key) => {
            let version = expected(args);
            // Only the members the caller sent: an explicit null clears a clearable field.
            let mut patch = serde_json::Map::new();
            if let Some(object) = args.as_object() {
                for (k, v) in object {
                    if !TOOL_KEYS.contains(&k.as_str()) {
                        patch.insert(k.clone(), v.clone());
                    }
                }
            }
            let input: UpdateExperiment = typed(Value::Object(patch))?;
            // An agent edits drafts and experiments in review; a live one changes by proposal.
            if is_agent(cx) {
                let current = AbService::get(s, cx, key).await.map_err(ab_error)?;
                if !matches!(
                    current.status,
                    ExperimentStatus::Draft | ExperimentStatus::Review
                ) {
                    return Err(ToolError::new(
                        ErrorCode::Conflict,
                        format!(
                            "{key} is {}; a direct edit is only for a draft or one in review",
                            current.status.as_str()
                        ),
                    )
                    .with_hint("use ab.propose_change; a person approves the change"));
                }
            }
            let e = AbService::update(s, cx, key, input, version)
                .await
                .map_err(ab_error)?;
            Ok(applied(&e))
        }
    }
}

async fn submit_review(s: &Service, cx: &Ctx, args: &Value) -> Result<Value, ToolError> {
    let key = string(args, "experiment").ok_or_else(|| invalid("experiment is required"))?;
    let e = AbService::submit(s, cx, key, expected(args))
        .await
        .map_err(ab_error)?;
    let mut value = applied(&e);
    value["review_state"] = json!(e.review_state);
    Ok(value)
}

fn required<'a>(args: &'a Value, key: &str, op: &str) -> Result<&'a str, ToolError> {
    string(args, key).ok_or_else(|| invalid(format!("{key} is required for {op}")))
}

/// The proposal payload of one op, with its input checked as the service will read it.
struct Built {
    target: String,
    version: Version,
    input: Value,
}

async fn build(s: &Service, cx: &Ctx, args: &Value, op: &str) -> Result<Built, ToolError> {
    let reason = string(args, "reason");
    match op {
        "extend" | "replan" | "stop" | "decide" => {
            let key = required(args, "experiment", op)?;
            let e = AbService::get(s, cx, key).await.map_err(ab_error)?;
            let input = match op {
                "extend" => {
                    let input: ExtendExperiment = typed(json!({
                        "end_at": args.get("end_at").cloned().unwrap_or(Value::Null),
                        "reason": reason.ok_or_else(|| invalid("reason is required for extend"))?,
                    }))?;
                    serde_json::to_value(input)
                }
                "replan" => {
                    let input: ReplanExperiment = typed(json!({
                        "planned_units_per_arm": args.get("planned_units_per_arm").cloned().unwrap_or(Value::Null),
                        "reason": reason.ok_or_else(|| invalid("reason is required for replan"))?,
                    }))?;
                    serde_json::to_value(input)
                }
                "stop" => {
                    let input: StopExperiment = typed(json!({
                        "reason": required(args, "stop_reason", op)?,
                        "text": string(args, "text"),
                    }))?;
                    serde_json::to_value(input)
                }
                _ => {
                    let input: DecideExperiment = typed(json!({
                        "outcome": required(args, "outcome", op)?,
                        "variant_key": string(args, "variant_key"),
                        "rationale": reason.ok_or_else(|| invalid("reason is required for decide"))?,
                        "meeting_ref": string(args, "meeting_ref"),
                        "note_ref": string(args, "note_ref"),
                        "early_decision_reason": string(args, "early_decision_reason"),
                    }))?;
                    serde_json::to_value(input)
                }
            }
            .map_err(|_| invalid("invalid request"))?;
            Ok(Built {
                target: e.key,
                version: e.version,
                input,
            })
        }
        "flag_rules" | "flag_state" => {
            let key = required(args, "flag", op)?;
            let f = FlagsService::get_flag(s, cx, key).await.map_err(ab_error)?;
            let environment = required(args, "environment", op)?;
            let input = if op == "flag_rules" {
                let rules: Vec<NewFlagRule> = typed(
                    args.get("rules")
                        .filter(|r| !r.is_null())
                        .cloned()
                        .ok_or_else(|| invalid("rules is required for flag_rules"))?,
                )?;
                json!({"environment": environment, "rules": rules, "reason": reason})
            } else {
                let action = required(args, "action", op)?;
                if !["kill", "restore"].contains(&action) {
                    return Err(invalid("action is kill or restore"));
                }
                if action == "kill" && reason.is_none() {
                    return Err(invalid("reason is required to kill a flag"));
                }
                json!({
                    "action": action,
                    "environment": environment,
                    "value": args.get("value").filter(|v| !v.is_null()),
                    "reason": reason,
                })
            };
            Ok(Built {
                target: f.key,
                version: f.version,
                input,
            })
        }
        _ => Err(invalid(
            "op is extend, replan, stop, decide, flag_rules or flag_state",
        )),
    }
}

async fn propose_change(
    late: &LateAb,
    s: &Service,
    cx: &Ctx,
    args: &Value,
) -> Result<Value, ToolError> {
    let op = required(args, "op", "a change")?;
    let version = expected(args).ok_or_else(|| {
        ToolError::new(
            ErrorCode::PreconditionRequired,
            "send expected_version, the version you read",
        )
    })?;
    let built = build(s, cx, args, op).await?;
    if built.version != version {
        return Err(ab_error(wrapt_ab_api::AbError::VersionConflict {
            current: built.version,
        }));
    }
    let gate = late.gate().get().cloned().ok_or_else(unavailable)?;
    let draft = ProposalDraft {
        kind: CHANGE_KIND.to_owned(),
        target_ref: Some(
            built
                .target
                .parse()
                .map_err(|_| invalid("invalid target"))?,
        ),
        payload: json!({"op": op, "base_version": built.version, "input": built.input}),
        rationale_md: string(args, "reason").map(str::to_owned),
        sources: Vec::new(),
        confidence: args.get("confidence").and_then(Value::as_f64),
        source_ref: None,
        reviewers: Vec::new(),
        idempotency_key: string(args, "idempotency_key")
            .unwrap_or_default()
            .to_owned(),
        test: false,
        acl: None,
        review_required: false,
        project: None,
    };
    let held = |status: &str, key: &str, settling: bool| {
        let mut value = json!({"status": status, "proposal": key});
        if status == "proposed" {
            value["review_url"] = json!(format!("/review/{key}"));
        }
        if settling {
            value["settling"] = json!(true);
        }
        value
    };
    match gate.gate(cx, draft).await? {
        GateOutcome::Proposed(key) => Ok(held("proposed", &key.to_string(), false)),
        GateOutcome::Pending(key) => Ok(held("proposed", &key.to_string(), true)),
        GateOutcome::Recorded(key) => Ok(held("recorded", &key.to_string(), false)),
        GateOutcome::Applied { key, .. } => {
            Ok(json!({"status": "applied", "proposal": key.to_string()}))
        }
        GateOutcome::Denied => Err(ToolError::new(
            ErrorCode::Forbidden,
            "the grant's ab:write policy refuses this write",
        )),
    }
}
