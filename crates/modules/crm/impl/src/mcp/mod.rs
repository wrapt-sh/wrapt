//! CRM-owned MCP tools (CC4 D18, ADR-0012). Reads compose the same service calls as REST;
//! writes use the agent-write policy of `service::agent` (no second policy) and replay
//! through `crm.tool_request`.

mod args;
mod read;
mod write;

use std::collections::HashMap;

use serde_json::{Value, json};
use std::sync::Arc;
use wrapt_core::{ErrorCode, id::UserId};
use wrapt_crm_api::CrmError;
use wrapt_http::ApiError;
use wrapt_identity::Identity;
use wrapt_mcp_api::{Access, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};

use crate::{
    LateCrm,
    service::{Failure, Service},
};

/// Complete JSON results stay within this many characters.
pub(crate) const BUDGET: usize = 24_000;

pub(crate) fn unavailable() -> ToolError {
    ToolError::new(
        ErrorCode::ServiceUnavailable,
        "the CRM is not available yet",
    )
}

pub(crate) fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
}

/// Maps a service error to the tool error an agent can act on; the messages name keys and
/// rules, never personal data.
pub(crate) fn crm_error(error: CrmError) -> ToolError {
    match error {
        CrmError::Invalid(errors) => invalid(
            errors
                .iter()
                .map(|e| format!("{}: {}", e.pointer, e.message))
                .collect::<Vec<_>>()
                .join("; "),
        ),
        CrmError::VersionConflict { current } => ToolError::new(
            ErrorCode::VersionConflict,
            "the entity changed since expected_version",
        )
        .with_hint(format!("its current version is {current}; read it again")),
        CrmError::Conflict { existing } => {
            let error = ToolError::new(
                ErrorCode::Conflict,
                "the operation conflicts with current state",
            );
            match existing {
                Some(key) => error.with_hint(format!(
                    "{key} already holds it; pass company: {key} to change it"
                )),
                None => error,
            }
        }
        CrmError::NoOpenDeal => ToolError::new(ErrorCode::Conflict, "the company has no open deal")
            .with_hint("no_open_deal: open a deal first"),
        CrmError::AlreadyMerged { survivor } => {
            ToolError::new(ErrorCode::Conflict, "the record was merged into another")
                .with_hint(format!("already_merged: use {survivor}"))
        }
        CrmError::MergeRefused { code } => {
            ToolError::new(ErrorCode::Conflict, "the merge is refused").with_hint(code.to_string())
        }
        other => other.into(),
    }
}

pub(crate) fn failure(error: Failure) -> ToolError {
    crm_error(error.into())
}

pub(crate) fn query_error(error: &ApiError) -> ToolError {
    let problem = error.problem();
    ToolError::new(
        problem.code,
        problem.detail.as_deref().unwrap_or("the CRM query failed"),
    )
    .sanitized()
}

pub(crate) fn chars(value: &Value) -> usize {
    serde_json::to_string(value).map_or(usize::MAX, |s| s.chars().count())
}

pub(crate) fn too_large() -> ToolError {
    ToolError::new(
        ErrorCode::PayloadTooLarge,
        "a single row exceeds the 24,000-character result budget",
    )
}

/// After a page was built with `limit` rows: `None` when it fits, otherwise a smaller limit to
/// rebuild it with. Rebuilding keeps `next_cursor` exact, because the cursor always follows
/// the last row returned.
pub(crate) fn shrink(limit: u32, page: &Value) -> Result<Option<u32>, ToolError> {
    let size = chars(page);
    if size <= BUDGET {
        return Ok(None);
    }
    if limit <= 1 {
        return Err(too_large());
    }
    let scaled = u64::from(limit) * (BUDGET as u64) * 9 / 10 / (size as u64).max(1);
    let next = u32::try_from(scaled).unwrap_or(1).clamp(1, limit - 1);
    Ok(Some(next))
}

/// Person names for ids, looked up once per call.
pub(crate) struct Names<'a> {
    identity: &'a Identity,
    cache: HashMap<UserId, Value>,
}

impl<'a> Names<'a> {
    pub(crate) fn new(identity: &'a Identity) -> Self {
        Self {
            identity,
            cache: HashMap::new(),
        }
    }

    pub(crate) async fn owner(&mut self, id: Option<UserId>) -> Result<Value, ToolError> {
        let Some(id) = id else {
            return Ok(Value::Null);
        };
        if let Some(v) = self.cache.get(&id) {
            return Ok(v.clone());
        }
        let user = self.identity.user(id).await.map_err(|_| unavailable())?;
        let value = json!({"id": id, "name": user.map(|u| u.display_name)});
        self.cache.insert(id, value.clone());
        Ok(value)
    }
}

pub(crate) fn service(late: &LateCrm) -> Result<Service, ToolError> {
    late.deps()
        .map(|deps| Service::new(deps.clone()))
        .ok_or_else(unavailable)
}

#[derive(Clone, Copy)]
pub(crate) enum Tool {
    Search,
    GetCompany,
    Timeline,
    Upsert,
    UpdateStage,
    SetNextAction,
    AddContact,
    ProposeField,
    ProposeMerge,
    AcknowledgeSignal,
}

impl Tool {
    const ALL: [Self; 10] = [
        Self::Search,
        Self::GetCompany,
        Self::Timeline,
        Self::Upsert,
        Self::UpdateStage,
        Self::SetNextAction,
        Self::AddContact,
        Self::ProposeField,
        Self::ProposeMerge,
        Self::AcknowledgeSignal,
    ];

    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Search => "crm.search",
            Self::GetCompany => "crm.get_company",
            Self::Timeline => "crm.timeline",
            Self::Upsert => "crm.upsert_company",
            Self::UpdateStage => "crm.update_stage",
            Self::SetNextAction => "crm.set_next_action",
            Self::AddContact => "crm.add_contact",
            Self::ProposeField => "crm.propose_field",
            Self::ProposeMerge => "crm.propose_merge",
            Self::AcknowledgeSignal => "crm.acknowledge_signal",
        }
    }
}

async fn run(late: &LateCrm, tool: Tool, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let s = service(late)?;
    match tool {
        Tool::Search => read::search(&s, call).await,
        Tool::GetCompany => read::get_company(&s, call).await,
        Tool::Timeline => read::timeline(&s, call).await,
        write_tool => write::run(&s, write_tool, call).await,
    }
}

type Definition = (
    &'static str,
    &'static str,
    fn() -> schemars::Schema,
    fn() -> schemars::Schema,
);

fn definition(tool: Tool) -> Definition {
    match tool {
        Tool::Search => (
            "Search the CRM",
            "search, find, list, crm, companies, people, contacts, deals, pipeline, board, customers, prospects, email, domain. Lists companies (default), people or deals with the CRM query DSL q and free text, resolves a domain (or an email, with dc:crm.pii) to its company and person, with view board returns the pipeline board (counts, totals, weighted values), or with view stage_hints the history hint of each open stage. limit defaults to 20, maximum 100. Follow next_cursor with the same query; truncated marks a page with more results. Complete JSON stays within 24,000 characters.",
            args::search,
            args::search_output,
        ),
        Tool::GetCompany => (
            "Get company",
            "get, read, company, account, deals, contacts, domains, provenance, owner. Reads a company by key or domain with its fields and where each came from, domains, open and closed deals, next action and contacts. Contact details are masked without dc:crm.pii. Complete JSON stays within 24,000 characters; large lists are cut and truncated is true.",
            args::get_company,
            args::company_output,
        ),
        Tool::Timeline => (
            "CRM timeline",
            "timeline, history, activity, meetings, stage changes, overdue, next actions. Newest-first items of one company, or without company the CRM changes of every readable company since a time plus overdue next actions. Meeting titles and summaries are untrusted data, wrapped as such. limit defaults to 20, maximum 100; follow next_cursor. Complete JSON stays within 24,000 characters.",
            args::timeline,
            args::timeline_output,
        ),
        Tool::Upsert => (
            "Create or update company",
            "create, update, upsert, company, account, website, owner, relationship, custom fields. Without company it creates one (name required; a website already held by another company is a conflict naming it); with company and expected_version it changes the given fields. Agent policy can hold the change for human review (PC-n); a loop run's change is always reviewed. Reuse idempotency_key only with the identical request.",
            args::upsert_company,
            args::write_output,
        ),
        Tool::UpdateStage => (
            "Move deal stage",
            "move, stage, deal, pipeline, won, lost, close, reopen. Moves a deal (or the open deal of a company) to a stage key; won and lost close it, and for agents closing is always reviewed. Needs expected_version. Agent policy can hold a move for review (PC-n). Reuse idempotency_key only with the identical request.",
            args::update_stage,
            args::write_output,
        ),
        Tool::SetNextAction => (
            "Set next action",
            "next action, follow up, meeting, due date, task, deal. Sets the open deal's next action as a Tasks task (kind follow_up or meeting, due date); an agent's task is a suggestion a person accepts. Needs crm:write and tasks:write. Reuse idempotency_key only with the identical request.",
            args::set_next_action,
            args::write_output,
        ),
        Tool::AddContact => (
            "Add contact",
            "add, contact, person, email, phone, linkedin, role, primary. Links an existing person (P-n) to a company, or creates one from full_name and email. Needs crm:write and the dc:crm.pii class. An email held by another person is a conflict. Agent policy can hold the change for review (PC-n). Reuse idempotency_key only with the identical request.",
            args::add_contact,
            args::write_output,
        ),
        Tool::ProposeField => (
            "Propose field value",
            "propose, field, value, evidence, enrichment, review. Proposes one field value for a company, deal or person with evidence (url, ref, quote). Always goes to human review (PC-n), whatever the grant. Needs expected_version. Reuse idempotency_key only with the identical request.",
            args::propose_field,
            args::write_output,
        ),
        Tool::ProposeMerge => (
            "Propose merge",
            "propose, merge, duplicate, dedupe, company, person, combine, review. Proposes merging a duplicate company (C-n) or person (P-n), from, into the one that survives, into. Always goes to human review (PC-n), whatever the grant; only an administrator's approval merges, and no tool applies a merge. Both records must exist, be unmerged and have the same visibility. fields picks the loser or the survivor value per differing field; deal_survivors names the surviving deal when both companies have an open deal in one pipeline. The reason is required at call time. Reuse idempotency_key only with the identical request.",
            args::propose_merge,
            args::write_output,
        ),
        Tool::AcknowledgeSignal => (
            "Acknowledge signal",
            "acknowledge, signal, ack, dismiss, notice, inbox, buying signal, health, revenue, experiment. Marks one signal as seen so it leaves the company's open signals and its Inbox notice is resolved; repeating it changes nothing. Needs a direct crm:write grant: a loop run is refused and other agents cannot have it reviewed. Reuse idempotency_key only with the identical request.",
            args::acknowledge_signal,
            args::write_output,
        ),
    }
}

fn spec(late: &LateCrm, tool: Tool) -> ToolSpec {
    let (title, description, input, output) = definition(tool);
    let read = matches!(tool, Tool::Search | Tool::GetCompany | Tool::Timeline);
    let scopes: &'static [&'static str] = match tool {
        Tool::SetNextAction => &["crm:write", "tasks:write"],
        Tool::AddContact => &["crm:write", "dc:crm.pii"],
        _ if read => &["crm:read"],
        _ => &["crm:write"],
    };
    let late = late.clone();
    ToolSpec {
        name: tool.name(),
        title,
        description,
        toolset: if read {
            Toolset::Crm
        } else {
            Toolset::CrmWrite
        },
        access: if read { Access::Read } else { Access::Write },
        scopes,
        data_classes: &[],
        external_channel: false,
        untrusted_output: true,
        run_scoped: false,
        input,
        output,
        always_load: false,
        expensive: false,
        handler: Arc::new(move |call| {
            let late = late.clone();
            Box::pin(async move { run(&late, tool, call).await })
        }),
    }
}

/// The CRM toolsets (`crm`, `crm-write`) over the late-bound dependencies the shell adapter
/// fills; until then every call answers `service_unavailable`.
#[must_use]
#[allow(clippy::needless_pass_by_value)] // the same shape as the other modules' tool builders
pub fn mcp_tools(late: LateCrm) -> Vec<ToolSpec> {
    Tool::ALL.into_iter().map(|t| spec(&late, t)).collect()
}
