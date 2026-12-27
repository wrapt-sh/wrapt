//! The `product-write` tools (plan DT6 I1, PRD-07 section 9): `product.create_annotation` writes
//! directly under the grant's `product:write` scope, and `product.propose_event` files a C8
//! proposal of kind `product.event_definition` that a person approves (never applied by the
//! agent's own context).

use serde_json::{Value, json};
use uuid::Uuid;
use wrapt_analytics_api::{AnnotationService, NewAnnotation, NewEventDefinition};
use wrapt_core::{ErrorCode, HasErrorCode};
use wrapt_mcp_api::{ToolCall, ToolError};
use wrapt_shell_api::{GateOutcome, ProposalDraft};

use super::{LateProductTools, parse_error, shape};
use crate::proposals::EVENT_DEFINITION_KIND;
use crate::service::Service;

pub(super) async fn create_annotation(
    service: &Service,
    call: &ToolCall,
) -> Result<Value, ToolError> {
    // The key is part of every write tool's schema and keys the replay ledger: the same call
    // again returns the first annotation; the same key with other arguments is a conflict.
    let mut args = call.args.clone();
    let mut key = None;
    if let Value::Object(map) = &mut args {
        key = map
            .remove("idempotency_key")
            .and_then(|v| v.as_str().map(str::to_owned));
        map.remove("reason");
        map.remove("confidence");
    }
    let key = key
        .filter(|k| (1..=200).contains(&k.chars().count()))
        .ok_or_else(|| {
            ToolError::new(
                ErrorCode::ValidationFailed,
                "idempotency_key must contain 1 to 200 characters",
            )
        })?;
    let command: NewAnnotation = serde_json::from_value(args).map_err(|e| parse_error(&e))?;
    let made = match AnnotationService::create_idempotent(service, &call.cx, command, &key).await {
        Ok(made) => made,
        // `record_only`: the intent is acknowledged, nothing is written.
        Err(wrapt_analytics_api::AnalyticsError::Recorded) => {
            return Ok(json!({"status": "recorded"}));
        }
        Err(e) => return Err(annotation_error(&e)),
    };
    let mut out = shape::result(&made)?;
    if let Value::Object(map) = &mut out {
        map.remove("created_by");
        map.remove("source_entity_id");
        let id = map.remove("id");
        map.insert("annotation_id".to_owned(), id.unwrap_or(Value::Null));
    }
    Ok(out)
}

fn annotation_error(error: &wrapt_analytics_api::AnalyticsError) -> ToolError {
    match error {
        wrapt_analytics_api::AnalyticsError::AgentWriteUnavailable => ToolError::new(
            ErrorCode::Forbidden,
            "the grant needs the `product:write` scope to annotate",
        )
        .with_hint("requires the `product:write` scope"),
        wrapt_analytics_api::AnalyticsError::ReviewRequired => ToolError::new(
            ErrorCode::Forbidden,
            "annotations have no proposal kind: the grant's write policy must be `direct`",
        )
        .with_hint("review and direct_above refuse; ask a person to add the annotation"),
        other => shape::failure(other),
    }
}

pub(super) async fn propose_event(
    late: &LateProductTools,
    call: &ToolCall,
) -> Result<Value, ToolError> {
    let gate = late.gate.get().cloned().ok_or_else(shape::unavailable)?;
    let Value::Object(mut args) = call.args.clone() else {
        return Err(ToolError::new(
            ErrorCode::ValidationFailed,
            "the arguments must be an object",
        ));
    };
    let rationale = args
        .remove("reason")
        .and_then(|v| v.as_str().map(str::to_owned));
    let confidence = args.remove("confidence").and_then(|v| v.as_f64());
    let key = args
        .remove("idempotency_key")
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| Uuid::now_v7().to_string());
    if args.contains_key("status") {
        return Err(ToolError::new(
            ErrorCode::ValidationFailed,
            "a proposed event starts as a draft; status is not an argument",
        ));
    }
    // The payload is the typed definition, so a bad shape fails here with the field named.
    let definition: NewEventDefinition =
        serde_json::from_value(Value::Object(args)).map_err(|e| parse_error(&e))?;
    let payload = serde_json::to_value(&definition).map_err(|_| shape::internal())?;
    let draft = ProposalDraft {
        kind: EVENT_DEFINITION_KIND.to_owned(),
        target_ref: None,
        payload,
        rationale_md: rationale,
        sources: Vec::new(),
        confidence,
        source_ref: None,
        reviewers: Vec::new(),
        idempotency_key: key,
        test: false,
        acl: None,
        // Applied only under a person's approval: the registry refuses agent contexts.
        review_required: true,
        project: None,
    };
    let outcome = gate
        .gate(&call.cx, draft)
        .await
        .map_err(|e| ToolError::new(e.error_code(), e.to_string()))?;
    Ok(match outcome {
        GateOutcome::Proposed(key) | GateOutcome::Pending(key) => {
            json!({"status": "proposed", "proposal": key.to_string()})
        }
        GateOutcome::Recorded(key) => json!({"status": "recorded", "proposal": key.to_string()}),
        GateOutcome::Applied { key, .. } => {
            json!({"status": "applied", "proposal": key.to_string()})
        }
        GateOutcome::Denied => {
            return Err(ToolError::new(
                ErrorCode::Forbidden,
                "the grant's write policy refuses this proposal",
            ));
        }
    })
}
