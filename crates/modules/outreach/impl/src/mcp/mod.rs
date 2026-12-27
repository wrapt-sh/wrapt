//! Outreach MCP tools (ADR-0110 section 4): `outreach.draft` (`outreach-write`, always
//! review-gated) and `outreach.drafts` (`outreach`, the caller's own drafts only). No tool can
//! send: a send is a person's click, and an approved `outreach.send` proposal is sent by the
//! approver's own Gmail.

use std::sync::Arc;

use schemars::Schema;
use serde::Deserialize;
use serde_json::{Value, json};
use wrapt_core::ErrorCode;
use wrapt_core::id::UserId;
use wrapt_mcp_api::{Access, Outcome, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_outreach_api::{
    CreateDraft, DraftStatus, ListDrafts, OutreachDraft, OutreachError, OutreachService, SourceRef,
};

use crate::LateOutreach;
use crate::service::Service;

const DRAFT_DESCRIPTION: &str = "draft, email, mail, outreach, write, compose, follow up. Writes an email draft for a person to review: nothing is sent. Files one outreach.send proposal (status proposed, a PC- key) that the person approves in Review, edits if they want, and only then does it go out from their own Gmail. You cannot send. to (1 to 20 addresses with cc), subject (1 to 200 characters), body_md (Markdown, up to 100 KiB). source_ref {kind, ref} says what the mail came from (crm_person P-12, crm_company C-4, campaign_partner uuid, proposal PC-3, meeting M-9, loop_run L-3/run-4) and must be readable by the person; subject_refs are CRM keys. on_behalf_of defaults to the person you answer to; naming anyone else is forbidden. idempotency_key is required; the same key with the same mail returns the first draft, with other content it is refused. Returns draft (MD- key), proposal (PC- key) and status.";

const DRAFTS_DESCRIPTION: &str = "drafts, email, mail, outreach, list, status. The email drafts you filed with outreach.draft: key (MD-12), status (pending_submit, proposed, sent, rejected, expired), recipients, subject, the proposal (PC- key) and the source. status filters; limit defaults to 20, maximum 100; follow next_cursor with the same filter. Bodies are not returned. Reading is direct. Drafts are never sent by agents: a person approves the proposal.";

/// The arguments of `outreach.drafts`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Drafts {
    #[serde(default)]
    status: Option<DraftStatus>,
    #[serde(default)]
    limit: Option<u32>,
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    project: Option<String>,
}

/// The Outreach tools over the module's late dependencies.
#[must_use]
#[allow(clippy::needless_pass_by_value)]
pub fn mcp_tools(late: LateOutreach) -> Vec<ToolSpec> {
    let draft_late = late.clone();
    vec![
        ToolSpec {
            name: "outreach.draft",
            title: "Draft an email",
            description: DRAFT_DESCRIPTION,
            toolset: Toolset::OutreachWrite,
            access: Access::Write,
            scopes: &["outreach:write"],
            data_classes: &[],
            external_channel: false,
            untrusted_output: false,
            run_scoped: false,
            input: draft_input,
            output: output_schema,
            always_load: false,
            expensive: false,
            handler: Arc::new(move |call| {
                let late = draft_late.clone();
                Box::pin(async move { draft(&late, call).await })
            }),
        },
        ToolSpec {
            name: "outreach.drafts",
            title: "My email drafts",
            description: DRAFTS_DESCRIPTION,
            toolset: Toolset::Outreach,
            access: Access::Read,
            scopes: &["outreach:read"],
            data_classes: &[],
            external_channel: false,
            untrusted_output: false,
            run_scoped: false,
            input: drafts_input,
            output: output_schema,
            always_load: false,
            expensive: false,
            handler: Arc::new(move |call| {
                let late = late.clone();
                Box::pin(async move { drafts(&late, call).await })
            }),
        },
    ]
}

fn output_schema() -> Schema {
    schemars::json_schema!({"type": "object"})
}

fn draft_input() -> Schema {
    schemars::json_schema!({
        "type": "object",
        "additionalProperties": false,
        "required": ["to", "subject", "body_md", "idempotency_key"],
        "properties": {
            "to": {"type": "array", "minItems": 1, "maxItems": 20, "items": {"type": "string", "maxLength": 254}},
            "cc": {"type": "array", "maxItems": 19, "items": {"type": "string", "maxLength": 254}},
            "subject": {"type": "string", "minLength": 1, "maxLength": 200},
            "body_md": {"type": "string", "minLength": 1, "maxLength": 102_400},
            "source_ref": {
                "type": "object",
                "additionalProperties": false,
                "required": ["kind", "ref"],
                "properties": {
                    "kind": {"enum": ["crm_person", "crm_company", "campaign_partner", "proposal", "meeting", "loop_run"]},
                    "ref": {"type": "string", "maxLength": 64}
                }
            },
            "subject_refs": {"type": "array", "maxItems": 20, "items": {"type": "string", "maxLength": 32}},
            "on_behalf_of": {"type": "string", "format": "uuid"},
            "idempotency_key": {"type": "string", "minLength": 1, "maxLength": 120},
            "project": {"type": "string", "maxLength": 64, "description": "Project slug or id; needed only when the mail has no source and you reach several projects."},
            "reason": {"type": "string", "minLength": 1, "maxLength": 2000},
            "confidence": {"type": "number", "minimum": 0, "maximum": 1}
        }
    })
}

fn drafts_input() -> Schema {
    schemars::json_schema!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "status": {"enum": ["pending_submit", "proposed", "sent", "rejected", "expired"]},
            "project": {"type": "string", "maxLength": 64, "description": "Project slug or id; needed when you reach several projects (all lists every one)."},
            "limit": {"type": "integer", "minimum": 1, "maximum": 100},
            "cursor": {"type": "string"}
        }
    })
}

fn service(late: &LateOutreach) -> Result<Service, ToolError> {
    late.deps().cloned().map(Service::new).ok_or_else(|| {
        ToolError::new(
            ErrorCode::ServiceUnavailable,
            "Outreach is not available yet",
        )
    })
}

/// A service failure as a tool error. A field problem names its pointer and code, never content.
fn failure(error: OutreachError) -> ToolError {
    match error {
        OutreachError::Invalid(problems) => {
            let list: Vec<String> = problems
                .iter()
                .map(|p| format!("{} ({})", p.pointer, p.code))
                .collect();
            ToolError::new(
                ErrorCode::ValidationFailed,
                format!("invalid: {}", list.join(", ")),
            )
            .with_hint("fix the listed fields and send the same idempotency_key again, or a new one if the content changed")
        }
        OutreachError::IdempotencyKeyReused => ToolError::new(
            ErrorCode::IdempotencyKeyReused,
            "idempotency_key was used for a different draft",
        )
        .with_hint("send a fresh idempotency_key for a different mail; reuse a key only to retry the same one"),
        OutreachError::Disabled => {
            ToolError::new(ErrorCode::ServiceUnavailable, "Mail is turned off")
        }
        other => ToolError::from(other),
    }
}

fn parse<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|e| {
        tracing::debug!(error = %e, "outreach tool arguments did not parse");
        ToolError::new(ErrorCode::ValidationFailed, "invalid Outreach arguments")
    })
}

/// The arguments of `outreach.draft` as the service takes them.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DraftArgs {
    to: Vec<String>,
    #[serde(default)]
    cc: Vec<String>,
    subject: String,
    body_md: String,
    #[serde(default)]
    source_ref: Option<SourceRef>,
    #[serde(default)]
    subject_refs: Vec<String>,
    #[serde(default)]
    on_behalf_of: Option<UserId>,
    idempotency_key: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    confidence: Option<f64>,
    #[serde(default)]
    project: Option<String>,
}

async fn draft(late: &LateOutreach, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let service = service(late)?;
    let args: DraftArgs = parse(call.args)?;
    let filed = service
        .in_project(args.project)
        .create_draft(
            &call.cx,
            CreateDraft {
                to: args.to,
                cc: args.cc,
                subject: args.subject,
                body_md: args.body_md,
                source_ref: args.source_ref,
                subject_refs: args.subject_refs,
                on_behalf_of: args.on_behalf_of,
                idempotency_key: args.idempotency_key,
                reason: args.reason,
                confidence: args.confidence,
            },
        )
        .await
        .map_err(failure)?;
    Ok(ToolOutput::with_outcome(
        json!({
            "draft": filed.draft,
            "proposal": filed.proposal,
            "status": filed.status,
            "note": "held for review; nothing is sent until the person approves the proposal",
        }),
        Outcome::Proposed,
    ))
}

fn item(d: &OutreachDraft) -> Value {
    json!({
        "draft": d.key,
        "status": d.status,
        "to": d.to,
        "cc": d.cc,
        "subject": d.subject,
        "proposal": d.proposal,
        "source_ref": d.source_ref,
        "created_at": d.created_at,
    })
}

async fn drafts(late: &LateOutreach, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let service = service(late)?;
    let args: Drafts = parse(call.args)?;
    let limit = args.limit.unwrap_or(20);
    if !(1..=100).contains(&limit) {
        return Err(ToolError::new(
            ErrorCode::ValidationFailed,
            "limit must be 1 to 100",
        ));
    }
    let page = service
        .in_project(args.project)
        .list_drafts(
            &call.cx,
            ListDrafts {
                status: args.status,
                limit: Some(limit),
                cursor: args.cursor,
            },
        )
        .await
        .map_err(failure)?;
    let items: Vec<Value> = page.items.iter().map(item).collect();
    Ok(ToolOutput::ok(json!({
        "items": items,
        "next_cursor": page.next_cursor,
    })))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn the_two_tools_and_their_toolsets() {
        let tools = mcp_tools(LateOutreach::new());
        let names: Vec<_> = tools.iter().map(|t| t.name).collect();
        assert_eq!(names, ["outreach.draft", "outreach.drafts"]);
        assert_eq!(tools[0].toolset, Toolset::OutreachWrite);
        assert_eq!(tools[0].access, Access::Write);
        assert_eq!(tools[0].scopes, &["outreach:write"]);
        assert_eq!(tools[1].toolset, Toolset::Outreach);
        assert_eq!(tools[1].access, Access::Read);
        for t in &tools {
            assert!(t.description.chars().count() <= 1000, "{}", t.name);
            assert!(!t.external_channel);
        }
    }

    #[test]
    fn a_reused_key_is_the_idempotency_key_reused_code() {
        let error = failure(OutreachError::IdempotencyKeyReused);
        assert_eq!(error.code, ErrorCode::IdempotencyKeyReused);
    }

    #[tokio::test]
    async fn unfilled_tools_fail_closed() {
        for tool in mcp_tools(LateOutreach::new()) {
            let cx = wrapt_core::Ctx::system(
                "mcp.outreach.test",
                Arc::new(wrapt_core::time::SystemClock),
            );
            let args = json!({"to": ["a@x.example"], "subject": "s", "body_md": "b", "idempotency_key": "k"});
            let error = (tool.handler)(ToolCall { cx, args }).await.unwrap_err();
            assert_eq!(error.code, ErrorCode::ServiceUnavailable, "{}", tool.name);
        }
    }
}
