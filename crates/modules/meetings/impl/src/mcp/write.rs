//! The Meetings write tools (CC3 plan D15, PRD-03 section 9): `meetings.set_recording` and
//! `meetings.add_draft`, in toolset `meetings-write` with scope `meetings:write`.
//!
//! * An agent (a thread or a loop) never changes a meeting's import or visibility itself, whatever
//!   its policy says (ADR-0009): `set_recording` is always a C8 proposal with
//!   `review_required`, and the handler applies it only after a person approved it.
//! * A person's own CLI token applies `set_recording` directly under the REST permissions.
//! * `add_draft` is always a proposal reviewed by the meeting owner.

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use wrapt_core::ErrorCode;
use wrapt_mcp_api::{Outcome, ToolCall, ToolError, ToolOutput};
use wrapt_shell_api::{GateOutcome, ProposalDraft};

use super::{Cells, args, shape};
use crate::access::is_agent;
use crate::apply::{ADD_DRAFT, BODY_MAX, SET_RECORDING, SHARE, TITLE_MAX};
use crate::recording::{self, Subject};

const REASON_MAX: usize = 2000;

fn parse<T: serde::de::DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.args.clone())
        .map_err(|_| shape::invalid("the arguments do not match the input schema"))
}

/// The replay identity of a request: the caller's key, else a hash of the request itself.
fn idempotency(kind: &str, given: &str, request: &Value) -> String {
    // The caller's key names the request; the request itself is hashed in, so a reused key with
    // another request is another proposal, never a silent replay of the first.
    let digest = Sha256::digest(format!("{kind}|{given}|{request}"));
    digest.iter().map(|b| format!("{b:02x}")).collect()
}

fn proposal_output(outcome: &GateOutcome) -> Result<ToolOutput, ToolError> {
    Ok(match outcome {
        GateOutcome::Applied { key, .. } => ToolOutput::with_outcome(
            json!({"status": "applied", "proposal": key}),
            Outcome::Applied,
        ),
        GateOutcome::Proposed(key) => ToolOutput::with_outcome(
            json!({"status": "proposed", "proposal": key, "review_url": format!("/review/{key}")}),
            Outcome::Proposed,
        ),
        GateOutcome::Pending(key) => ToolOutput::with_outcome(
            json!({"status": "proposed", "proposal": key,
                   "review_url": format!("/review/{key}"), "settling": true}),
            Outcome::Proposed,
        ),
        GateOutcome::Recorded(key) => ToolOutput::with_outcome(
            json!({"status": "recorded", "proposal": key}),
            Outcome::Recorded,
        ),
        GateOutcome::Denied => {
            return Err(ToolError::new(
                ErrorCode::Forbidden,
                "meeting writes are denied",
            ));
        }
    })
}

fn gate_unavailable() -> ToolError {
    ToolError::new(
        ErrorCode::ServiceUnavailable,
        "the Meetings proposal gate is not available yet",
    )
}

fn confidence_of(confidence: Option<f64>) -> Result<Option<f64>, ToolError> {
    match confidence {
        Some(c) if !(0.0..=1.0).contains(&c) => {
            Err(shape::invalid("confidence must be between 0 and 1"))
        }
        other => Ok(other),
    }
}

fn reason_of(reason: Option<&String>) -> Result<Option<String>, ToolError> {
    match reason.map(|r| r.trim()).filter(|r| !r.is_empty()) {
        Some(r) if r.chars().count() > REASON_MAX => {
            Err(shape::invalid("reason is longer than 2000 characters"))
        }
        other => Ok(other.map(str::to_owned)),
    }
}

pub(super) async fn set_recording(cells: &Cells, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: args::SetRecording = parse(&call)?;
    let cx = &call.cx;
    let deps = &cells.deps;
    let subject = Subject::parse(&input.target).ok_or_else(|| {
        shape::invalid("target must be a meeting key such as M-41 or a series id")
    })?;
    let reason = reason_of(input.reason.as_ref())?;
    let confidence = confidence_of(input.confidence)?;
    let act = input.action;

    if !is_agent(cx.principal()) {
        // A person's own token: the same permissions as REST, applied now.
        let done = recording::perform(deps, cx, &subject, act).await?;
        let target = match &subject {
            Subject::Meeting(key) => key.clone(),
            Subject::Series(id) => id.to_string(),
        };
        return Ok(ToolOutput::with_outcome(
            json!({"status": "applied", "target": target, "action": act.as_str(),
                   "before": done.before.as_str(), "after": done.after.as_str()}),
            Outcome::Applied,
        ));
    }

    // An agent: every action is a proposal a person decides.
    let gate = deps.proposals.get().ok_or_else(gate_unavailable)?;
    // What the person who decides may do is checked when they decide: an agent has no rights of
    // its own here.
    let state = recording::state_of(deps, cx, &subject).await?;
    if state.now == act {
        return Ok(ToolOutput::ok(
            json!({"status": "unchanged", "action": act.as_str()}),
        ));
    }
    let (target_ref, series) = match &subject {
        Subject::Meeting(key) => (key.clone(), None),
        Subject::Series(id) => (
            state
                .occurrence
                .clone()
                .ok_or_else(|| ToolError::new(ErrorCode::NotFound, "the series was not found"))?,
            Some(*id),
        ),
    };
    let payload = json!({
        "action": act.as_str(),
        "series": series,
        "changes": [{"field": "recording", "label": "Recording", "value_type": "enum",
                     "before": null, "after": act.as_str()}],
    });
    let idempotency_key = idempotency(
        SET_RECORDING,
        &input.idempotency_key,
        &json!({"target": input.target, "action": act.as_str()}),
    );
    let outcome = gate
        .gate(
            cx,
            ProposalDraft {
                kind: SET_RECORDING.into(),
                target_ref: Some(
                    target_ref
                        .parse()
                        .map_err(|_| shape::invalid("invalid meeting reference"))?,
                ),
                payload,
                rationale_md: reason,
                sources: vec![],
                confidence,
                source_ref: None,
                reviewers: vec![],
                idempotency_key,
                test: false,
                acl: None,
                // Review B2: skip purges content and import or private change who may read it.
                review_required: true,
                project: None,
            },
        )
        .await
        .map_err(ToolError::from)?;
    proposal_output(&outcome)
}

pub(super) async fn add_draft(cells: &Cells, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: args::AddDraft = parse(&call)?;
    let cx = &call.cx;
    let deps = &cells.deps;
    let title = input.title.trim().to_owned();
    if title.is_empty() || title.chars().count() > TITLE_MAX {
        return Err(shape::invalid("title must have 1 to 255 characters"));
    }
    if input.body_md.trim().is_empty() || input.body_md.chars().count() > BODY_MAX {
        return Err(shape::invalid("body_md must have 1 to 20,000 characters"));
    }
    let Some(Subject::Meeting(key)) = Subject::parse(&input.meeting) else {
        return Err(shape::invalid("meeting must be a meeting key such as M-41"));
    };
    let reason = reason_of(input.reason.as_ref())?;
    let confidence = confidence_of(input.confidence)?;
    let gate = deps.proposals.get().ok_or_else(gate_unavailable)?;
    // The meeting must be readable by the caller; its owner reviews the draft.
    let detail = crate::read::get(deps, cx, &key).await?;
    let reviewers: Vec<_> = detail
        .owner
        .as_ref()
        .and_then(|o| o.user_id)
        .into_iter()
        .collect();
    let payload = json!({
        "title": title,
        "body_md": input.body_md,
        "changes": [
            {"field": "title", "label": "Draft title", "value_type": "text",
             "before": null, "after": title},
            {"field": "body_md", "label": "Draft", "value_type": "text",
             "before": null, "after": input.body_md},
        ],
    });
    let idempotency_key = idempotency(
        ADD_DRAFT,
        &input.idempotency_key,
        &json!({"meeting": key, "title": title, "body_md": input.body_md}),
    );
    let outcome = gate
        .gate(
            cx,
            ProposalDraft {
                kind: ADD_DRAFT.into(),
                // A patch of the meeting: the proposal carries the meeting's own access rules and
                // class (no wider than the meeting), and nothing else can read it.
                target_ref: Some(
                    key.parse()
                        .map_err(|_| shape::invalid("invalid meeting reference"))?,
                ),
                payload,
                rationale_md: reason,
                sources: vec![],
                confidence,
                source_ref: None,
                reviewers,
                idempotency_key,
                test: false,
                acl: None,
                review_required: true,
                project: None,
            },
        )
        .await
        .map_err(ToolError::from)?;
    proposal_output(&outcome)
}

/// `meetings.share`: always a proposal, whoever asks (ADR-0112, PJ4S): sharing changes who may
/// read the meeting. A person decides it; applying it calls the same service method as the REST
/// route, with the deciding person's rights.
pub(super) async fn share(cells: &Cells, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: args::Share = parse(&call)?;
    let cx = &call.cx;
    let deps = &cells.deps;
    let project = input.target_project.trim().to_owned();
    if project.is_empty() || project.chars().count() > 120 {
        return Err(shape::invalid(
            "target_project must have 1 to 120 characters",
        ));
    }
    let Some(Subject::Meeting(key)) = Subject::parse(&input.meeting) else {
        return Err(shape::invalid("meeting must be a meeting key such as M-41"));
    };
    let reason = reason_of(input.reason.as_ref())?;
    let confidence = confidence_of(input.confidence)?;
    let gate = deps.proposals.get().ok_or_else(gate_unavailable)?;
    // The meeting must be readable by the caller; its owner reviews the share.
    let detail = crate::read::get(deps, cx, &key).await?;
    let reviewers: Vec<_> = detail
        .owner
        .as_ref()
        .and_then(|o| o.user_id)
        .into_iter()
        .collect();
    let payload = json!({
        "project": project,
        "changes": [
            {"field": "shared_with", "label": "Share with project", "value_type": "text",
             "before": null, "after": project},
        ],
    });
    let idempotency_key = idempotency(
        SHARE,
        &input.idempotency_key,
        &json!({"meeting": key, "project": project}),
    );
    let outcome = gate
        .gate(
            cx,
            ProposalDraft {
                kind: SHARE.into(),
                target_ref: Some(
                    key.parse()
                        .map_err(|_| shape::invalid("invalid meeting reference"))?,
                ),
                payload,
                rationale_md: reason,
                sources: vec![],
                confidence,
                source_ref: None,
                reviewers,
                idempotency_key,
                test: false,
                acl: None,
                project: None,
                review_required: true,
            },
        )
        .await
        .map_err(ToolError::from)?;
    proposal_output(&outcome)
}
