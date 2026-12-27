//! The Campaigns write tools (ADR-0106, plan `2026-11-02-campaigns-agents.md` group C).
//!
//! The partner tools (CM5b) follow the same rules: `upsert_partner` and `log_feedback` are direct,
//! `propose_access` is always a proposal and never grants access itself.
//!
//! Policy per tool (plan D8). **Direct** (within the grant's `campaigns:write`
//! policy): `add_task`, `create_link`, `link_lead`, `unlink_lead`, `record_readout` (an agent
//! draft), `create` (a draft without goal, budget or seed tasks) and `update` of descriptive
//! fields. **Review** (a C8 proposal, nothing applied, whatever the grant says): `update` of a
//! commitment field or goal, `launch`, `stop`, `record_spend`. There is no delete tool. Every call
//! needs an `idempotency_key` and runs through [`Service::guarded`].

use std::sync::Arc;

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use wrapt_campaigns_api::{
    AccessInput, CampaignImportAttendees, CampaignPatch, CampaignPlan, CampaignsError,
    CampaignsService, CreateCampaign, DraftReadout, FeedbackRoute, FeedbackToTask, LeadEvidence,
    LifecycleCommand, MoveStage, NewCampaignTask, NewFeedback, NewLead, NewPartner, NewSpend,
    NewTrackedLink, PartnerPatch, PartnerStage, PartnersService, RetractLead, SetGoal,
    StopCampaign, WindowKey, WriteOutcome,
};
use wrapt_core::{Ctx, ErrorCode, Version};
use wrapt_mcp_api::{Access, Outcome, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};

use super::{LateCampaigns, args, read, shape};
use crate::agent::{self, Caller, Class, Direct};
use crate::service::Service;
use crate::service::request::Request;

/// The flat arguments of `campaigns.link_lead`.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FlatLead {
    person_key: String,
    #[serde(default)]
    company_key: Option<String>,
    #[serde(default)]
    evidence_text: Option<String>,
    #[serde(default)]
    evidence_url: Option<String>,
    #[serde(default)]
    evidence_quote: Option<String>,
}

/// A plain text as an editor document: one paragraph per non-empty line.
fn doc(text: &str) -> Value {
    let content: Vec<Value> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|l| json!({"type": "paragraph", "content": [{"type": "text", "text": l}]}))
        .collect();
    json!({"type": "doc", "content": content})
}

/// The most items one `add_task` or `create_link` call may carry.
const MAX_ITEMS: usize = 20;

#[derive(Clone, Copy)]
enum Write {
    Create,
    Update,
    Launch,
    Stop,
    AddTask,
    CreateLink,
    RecordReadout,
    RecordSpend,
    LinkLead,
    UnlinkLead,
    UpsertPartner,
    LogFeedback,
    ProposeAccess,
    ImportAttendees,
}

type Definition = (
    &'static str,
    &'static str,
    &'static str,
    fn() -> schemars::Schema,
    Toolset,
);

impl Write {
    const ALL: [Self; 14] = [
        Self::Create,
        Self::Update,
        Self::Launch,
        Self::Stop,
        Self::AddTask,
        Self::CreateLink,
        Self::RecordReadout,
        Self::RecordSpend,
        Self::LinkLead,
        Self::UnlinkLead,
        Self::UpsertPartner,
        Self::LogFeedback,
        Self::ProposeAccess,
        Self::ImportAttendees,
    ];

    fn definition(self) -> Definition {
        match self {
            Self::Create => (
                "campaigns.create",
                "Create campaign draft",
                "create, new, draft, plan, campaign. Creates a draft campaign (name; optional type, dates, audience, channels, visibility, template_id, tracked links), written direct within your campaigns:write grant. A goal, planned budget or seed tasks are commitments: send them only inside a plan object (the campaign fields plus goal, budget_planned, tasks, links, messages, measurement_plan), which is review: one proposal is filed (status proposed, a PC- key) and nothing is created until a person approves. A goal as an agent needs product:read. idempotency_key is required; replays return the first result. At most 30 agent writes per minute per source. Returns key, state and version. No delete tool.",
                args::create_campaign,
                Toolset::CampaignsWrite,
            ),
            Self::Update => (
                "campaigns.update",
                "Update campaign",
                "update, edit, campaign, goal, budget, dates, owner. Changes a campaign; version is required. Descriptive fields (name, description, audience, channels, links) are direct within your grant. Commitments (type, owner, team, dates, planned budget, visibility, slug, not_trackable_reason, goal and its target) go to review: a proposal is filed (status proposed, a PC- key) and nothing changes until a person approves, even with a direct grant. A goal as an agent needs the product:read scope. idempotency_key is required; replays return the first result. At most 30 agent writes per minute per source.",
                args::update_campaign,
                Toolset::CampaignsWrite,
            ),
            Self::Launch => (
                "campaigns.launch",
                "Launch campaign",
                "launch, go live, start, campaign. Asks to move a planned campaign live; version is required. This is review: a campaigns.launch proposal with a launch checklist (owner, dates, goal, links, budget) is filed (status proposed, a PC- key) and the campaign is unchanged until a person approves, even with a direct grant. A goal as an agent needs the product:read scope. idempotency_key is required; replays return the first proposal. At most 30 agent writes per minute per source.",
                args::launch_campaign,
                Toolset::CampaignsWrite,
            ),
            Self::Stop => (
                "campaigns.stop",
                "Stop campaign",
                "stop, end early, halt, campaign. Asks to stop a live or paused campaign with a stop_reason (goal_met_early, not_performing, budget, out_of_capacity, strategy_change, other), an optional note and what to do with open tasks (keep or cancel); version is required. This is review: a proposal is filed (status proposed, a PC- key) and the campaign is unchanged until a person approves, even with a direct grant. idempotency_key is required; replays return the first proposal. Direct writes are descriptive edits, tasks and links; goal, target, budget are review too (product:read for goals).",
                args::stop_campaign,
                Toolset::CampaignsWrite,
            ),
            Self::AddTask => (
                "campaigns.add_task",
                "Add campaign tasks",
                "task, todo, add, campaign, work item. Creates up to 20 tasks for a campaign through Tasks, with the campaign as the source (title, optional type, assignee_id, due_date, mode create or suggest, description: plain text up to 4000 characters, addresses masked). Written direct within your campaigns:write grant; more than 20 is refused (forbidden). idempotency_key is required: a retry creates each task once and returns the first result. At most 30 agent writes per minute per source. Goal, target, budget, launch, stop and spend are review (product:read for goals).",
                args::add_tasks,
                Toolset::CampaignsWrite,
            ),
            Self::CreateLink => (
                "campaigns.create_link",
                "Create tracked links",
                "link, utm, tracked, url, campaign. Creates up to 20 tracked links for a campaign (destination_url, utm_source, utm_medium; optional utm_term, channel, placement, partner_ref, code). Written direct within your campaigns:write grant; more than 20 is refused (forbidden); all are created or none. idempotency_key is required: replays return the first result. At most 30 agent writes per minute per source. Goal, target, budget, launch, stop and spend are review; goals need product:read.",
                args::create_links,
                Toolset::CampaignsWrite,
            ),
            Self::RecordReadout => (
                "campaigns.record_readout",
                "Draft a readout",
                "readout, draft, results, window, report. Stores an agent draft of a readout text for a window (launch_30, launch_90, stop_30, stop_90). Written direct within your grant, and only a draft: it never takes the window; a person takes or edits it. idempotency_key is required; replays return the first result. At most 30 agent writes per minute per source. Goal, target, budget, launch, stop and spend are review (product:read for goals).",
                args::record_readout,
                Toolset::CampaignsWrite,
            ),
            Self::RecordSpend => (
                "campaigns.record_spend",
                "Record spend",
                "spend, cost, budget, entry, invoice, record. Records a manual spend entry (date, amount in minor units with a currency, channel, note, invoice_url). This is review: a proposal is filed (status proposed, a PC- key) and nothing is recorded until a person approves, even with a direct grant. The amount must be in the company currency; amounts are never converted. idempotency_key is required; replays return the first proposal. At most 30 agent writes per minute per source. Goals need product:read.",
                args::record_spend,
                Toolset::CampaignsWrite,
            ),
            Self::LinkLead => (
                "campaigns.link_lead",
                "Link a lead",
                "lead, link, person, company, attribute, evidence. Links a CRM person (P-n, optionally company C-n) to a campaign as a manual lead. Evidence (evidence_text, evidence_url or evidence_quote) is required. Written direct within your campaigns:write grant, reversible with campaigns.unlink_lead. idempotency_key is required; replays return the first result. At most 30 agent writes per minute per source. Goal, budget, launch, stop and spend are review (product:read for goals).",
                args::link_lead,
                Toolset::CampaignsPartners,
            ),
            Self::UnlinkLead => (
                "campaigns.unlink_lead",
                "Unlink a lead",
                "lead, unlink, retract, person, remove, reason. Retracts the manual link of a person to a campaign; a retract_reason is required and the link stays in history. Written direct within your campaigns:write grant. idempotency_key is required; replays return the first result. At most 30 agent writes per minute per source. Goal, budget, launch, stop and spend are review (product:read for goals).",
                args::unlink_lead,
                Toolset::CampaignsPartners,
            ),
            Self::UpsertPartner => (
                "campaigns.upsert_partner",
                "Create or update a partner",
                "partner, outreach, outlet, influencer, reviewer, stage, crm. Creates a campaign partner (no partner_id: person_key P-n, or new_person to find or create the CRM person, outlet; optional company_key, outlet_url, notes, stage) or patches one (partner_id and version: outlet, outlet_url, company_key, notes; optional stage move). Written direct within your campaigns:write grant. Moving into access_granted, or any access, is refused (agent_unsupported): use campaigns.propose_access, which is review. new_person needs CRM write, as the owner. idempotency_key is required; replays return the first result. At most 30 agent writes per minute. Goal, budget, launch, stop, spend are review; goals need product:read.",
                args::upsert_partner,
                Toolset::CampaignsPartners,
            ),
            Self::LogFeedback => (
                "campaigns.log_feedback",
                "Log partner feedback",
                "feedback, quote, partner, route, task, product. Two modes. Add: a quote (and source) a partner gave, written direct within your campaigns:write grant. Route: feedback_id with route task (a task through Tasks, optional title) or product (a page in the product feedback space in Notes); routing needs Tasks or Notes write, as the owner, and a second call returns the first task or page. idempotency_key is required; replays return the first result and never add a second item. At most 30 agent writes per minute. Granting access, goal, budget, launch, stop and spend are review; goals need product:read.",
                args::log_feedback,
                Toolset::CampaignsPartners,
            ),
            Self::ProposeAccess => (
                "campaigns.propose_access",
                "Propose partner access",
                "access, grant, trial, partner, propose, workspace. Proposes the access a partner should get (kind, length_days, workspace, note, granted_at, expires_at). This is always review, for every caller and grant: a campaigns.access_grant proposal is filed (status proposed, a PC- key) and nothing is recorded or sent until a person approves; Wrapt grants nothing itself. version is the partner's version you read; a stale one is refused, and a partner with an open proposal is a conflict. record_only grants answer recorded. idempotency_key is required. Partner records and feedback are direct writes; goals need product:read.",
                args::propose_access,
                Toolset::CampaignsPartners,
            ),
            Self::ImportAttendees => (
                "campaigns.import_attendees",
                "Import event attendees",
                "attendees, import, event, csv, webinar, leads, people. Links the CRM people found in an attendee CSV (header with email and optional name; key MC-12, source_label, optional url, dry_run) to the campaign as event_import leads, matched by exact email; nobody is created. At most 20 data rows per call for agents (agent_batch_too_large otherwise): split the file and use a new idempotency_key per call. Needs write access and the dc:crm.pii data class, and an open campaign. Written direct within your campaigns:write grant. The result is counts only (rows, linked, already_linked, retracted, suggested, invalid, erased), never people or emails: read who was linked with campaigns.leads (needs dc:crm.pii). dry_run reports and writes nothing. Goals need product:read; goal, budget, launch, stop and spend are review.",
                args::import_attendees,
                Toolset::CampaignsPartners,
            ),
        }
    }
}

/// The write tools over the module's late dependencies.
pub(super) fn specs(late: &LateCampaigns) -> Vec<ToolSpec> {
    Write::ALL
        .into_iter()
        .map(|kind| {
            let (name, title, description, input, toolset) = kind.definition();
            let late = late.clone();
            ToolSpec {
                name,
                title,
                description,
                toolset,
                access: Access::Write,
                scopes: &["campaigns:write"],
                data_classes: &[],
                external_channel: false,
                untrusted_output: false,
                run_scoped: false,
                input,
                output: super::output_schema,
                always_load: false,
                expensive: false,
                handler: Arc::new(move |call| {
                    let late = late.clone();
                    Box::pin(async move { run(&late, call, kind, name).await })
                }),
            }
        })
        .collect()
}

fn invalid(message: &str) -> ToolError {
    shape::invalid(message)
}

fn parse<T: DeserializeOwned>(value: Value, what: &str) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|e| {
        tracing::debug!(error = %e, "campaigns tool arguments did not parse");
        invalid(&format!("invalid {what}"))
    })
}

/// Splits a call's arguments into the request identity and the tool's own members.
fn prepare(
    cx: &Ctx,
    tool: &'static str,
    args: Value,
) -> Result<(Request, Map<String, Value>), ToolError> {
    let Value::Object(mut map) = args else {
        return Err(invalid("the arguments must be an object"));
    };
    let key = match map.remove("idempotency_key") {
        Some(Value::String(k)) if !k.trim().is_empty() && k.chars().count() <= 120 => k,
        _ => {
            return Err(ToolError::new(
                ErrorCode::ValidationFailed,
                "idempotency_key is required (1 to 120 characters)",
            )
            .with_hint("send a fresh key per intended write and reuse it only to retry"));
        }
    };
    let confidence = match map.remove("confidence") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_f64()
                .filter(|c| (0.0..=1.0).contains(c))
                .ok_or_else(|| invalid("confidence must be a number from 0 to 1"))?,
        ),
    };
    let reason = match map.remove("reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(r)) if !r.trim().is_empty() && r.chars().count() <= 2000 => Some(r),
        Some(_) => return Err(invalid("reason must be a text of 1 to 2000 characters")),
    };
    let request = Request::new(
        cx,
        tool,
        &key,
        &Value::Object(map.clone()),
        confidence,
        reason,
    )?;
    Ok((request, map))
}

fn take_key(map: &mut Map<String, Value>) -> Result<String, ToolError> {
    match map.remove("key") {
        Some(Value::String(k)) => Ok(k),
        _ => Err(invalid("key is required")),
    }
}

fn take_version(map: &mut Map<String, Value>) -> Result<Version, ToolError> {
    map.remove("version")
        .and_then(|v| v.as_i64())
        .and_then(|n| Version::try_from(n).ok())
        .ok_or_else(|| ToolError::new(ErrorCode::PreconditionRequired, "version is required"))
}

async fn run(
    late: &LateCampaigns,
    call: ToolCall,
    kind: Write,
    name: &'static str,
) -> Result<ToolOutput, ToolError> {
    let service = read::service(late)?;
    let cx = call.cx;
    let (request, map) = prepare(&cx, name, call.args)?;
    let value = service
        .guarded::<_, _, ToolError>(&cx, request.clone(), || dispatch(&service, &cx, kind, map))
        .await?;
    let outcome = match value["status"].as_str() {
        Some("proposed") => Outcome::Proposed,
        Some("recorded") => Outcome::Recorded,
        _ => Outcome::Applied,
    };
    Ok(ToolOutput::with_outcome(value, outcome))
}

/// What a `record_only` grant gets: nothing changes, the intent is answered.
fn recorded(target: &str) -> Value {
    json!({
        "status": "recorded",
        "target": target,
        "note": "your grant records intent only; nothing was changed",
    })
}

/// The proposal's answer: nothing changed until a person approves.
fn proposed(campaign: &str, proposal: &str, what: &str) -> Value {
    json!({
        "status": "proposed",
        "campaign": campaign,
        "proposal": proposal,
        "kind": what,
        "note": "held for review; nothing changed until a person approves",
    })
}

/// The token policy of a direct-class write: `Some` answers the call (`record_only`), an error
/// refuses it (`deny`, `review`).
fn direct(cx: &Ctx, target: &str) -> Result<Option<Value>, ToolError> {
    if !Caller::of(cx).is_agent() {
        return Ok(None);
    }
    Ok(match agent::direct_policy(cx)? {
        Direct::Apply => None,
        Direct::Record => Some(recorded(target)),
    })
}

fn ceiling(len: usize) -> Result<(), ToolError> {
    if len > MAX_ITEMS {
        return Err(ToolError::new(
            ErrorCode::Forbidden,
            format!("at most {MAX_ITEMS} items per call"),
        )
        .with_hint("split the batch into calls of 20 with new idempotency keys"));
    }
    Ok(())
}

fn outcome_value<T>(
    key: &str,
    what: &str,
    r: WriteOutcome<T>,
    applied: impl FnOnce(&T) -> Value,
) -> Value {
    match r {
        WriteOutcome::Applied(v) => applied(&v),
        WriteOutcome::Proposed(p) => proposed(key, &p.key, what),
    }
}

async fn dispatch(
    service: &Service,
    cx: &Ctx,
    kind: Write,
    mut map: Map<String, Value>,
) -> Result<Value, ToolError> {
    match kind {
        Write::Create => {
            if let Some(plan) = map.remove("plan") {
                if !map.is_empty() {
                    return Err(invalid(
                        "send either a plan object or the campaign fields, not both",
                    ));
                }
                let plan: CampaignPlan = parse(plan, "plan")?;
                let p = service.propose_plan_audited(cx, &plan).await?;
                return Ok(json!({
                    "status": "proposed",
                    "proposal": p.key,
                    "kind": "plan",
                    "note": "held for review; no campaign exists until a person approves",
                }));
            }
            let input: CreateCampaign = parse(Value::Object(map), "campaign")?;
            if agent::commitment_in_create(&input) {
                return Err(ToolError::from(CampaignsError::CommitmentInCreate).with_hint(
                    "create the draft without goal, budget or seed_tasks, or send a plan object to propose the whole campaign",
                ));
            }
            if let Some(v) = direct(cx, "campaign")? {
                return Ok(v);
            }
            let c = CampaignsService::create(service, cx, input).await?;
            Ok(agent::applied_value(&c))
        }
        Write::Update => {
            let key = take_key(&mut map)?;
            let version = take_version(&mut map)?;
            let goal: Option<SetGoal> = map.remove("goal").map(|g| parse(g, "goal")).transpose()?;
            let patch: CampaignPatch = parse(Value::Object(map), "campaign fields")?;
            if patch.is_empty() && goal.is_none() {
                return Err(invalid("nothing to update"));
            }
            if !patch.is_empty()
                && agent::classify_patch(&patch) == Class::Direct
                && let Some(v) = direct(cx, &key)?
            {
                return Ok(v);
            }
            // Fields and a goal together are one commitment proposal under one key: two requests
            // would conflict on the derived key, or leave a retry with half of the call done.
            if !patch.is_empty()
                && let Some(goal) = &goal
            {
                let proposal = service
                    .propose_commitment(cx, &key, Some(&patch), Some(goal), Some(version))
                    .await
                    .map_err(CampaignsError::from)?;
                return Ok(proposed(&key, &proposal.key, "update"));
            }
            if !patch.is_empty() {
                let r = CampaignsService::update(service, cx, &key, patch, Some(version)).await?;
                return Ok(outcome_value(&key, "update", r, agent::applied_value));
            }
            let goal = goal.ok_or_else(|| invalid("nothing to update"))?;
            let r = CampaignsService::set_goal(service, cx, &key, goal, Some(version)).await?;
            Ok(outcome_value(
                &key,
                "goal",
                r,
                |_| json!({"status": "applied", "campaign": key}),
            ))
        }
        Write::Launch => {
            let key = take_key(&mut map)?;
            let version = take_version(&mut map)?;
            if !map.is_empty() {
                return Err(invalid("unknown arguments"));
            }
            let r =
                CampaignsService::act(service, cx, &key, LifecycleCommand::Launch, Some(version))
                    .await?;
            Ok(outcome_value(&key, "launch", r, agent::applied_value))
        }
        Write::Stop => {
            let key = take_key(&mut map)?;
            let version = take_version(&mut map)?;
            if let Some(r) = map.remove("stop_reason") {
                map.insert("reason".to_owned(), r);
            }
            let stop: StopCampaign = parse(Value::Object(map), "stop request")?;
            let r = CampaignsService::act(
                service,
                cx,
                &key,
                LifecycleCommand::Stop(stop),
                Some(version),
            )
            .await?;
            Ok(outcome_value(&key, "stop", r, agent::applied_value))
        }
        Write::AddTask => {
            let key = take_key(&mut map)?;
            let tasks: Vec<NewCampaignTask> =
                parse(map.remove("tasks").unwrap_or(Value::Null), "tasks")?;
            if tasks.is_empty() {
                return Err(invalid("tasks must not be empty"));
            }
            ceiling(tasks.len())?;
            if let Some(v) = direct(cx, &key)? {
                return Ok(v);
            }
            let request = Request::current().ok_or_else(shape::internal)?;
            let created = service.add_tasks(cx, &key, tasks, &request).await?;
            Ok(json!({
                "status": "applied",
                "campaign": key,
                "tasks": created.iter().map(|t| &t.task_key).collect::<Vec<_>>(),
            }))
        }
        Write::CreateLink => {
            let key = take_key(&mut map)?;
            let links: Vec<NewTrackedLink> =
                parse(map.remove("links").unwrap_or(Value::Null), "links")?;
            if links.is_empty() {
                return Err(invalid("links must not be empty"));
            }
            ceiling(links.len())?;
            if let Some(v) = direct(cx, &key)? {
                return Ok(v);
            }
            let made = service.add_links(cx, &key, links).await?;
            Ok(agent::links_value(&key, &made))
        }
        Write::RecordReadout => {
            let key = take_key(&mut map)?;
            let window: WindowKey = parse(map.remove("window").unwrap_or(Value::Null), "window")?;
            let text = map
                .remove("text")
                .and_then(|t| t.as_str().map(str::to_owned))
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| invalid("text is required"))?;
            CampaignsService::campaign(service, cx, &key).await?;
            if let Some(v) = direct(cx, &key)? {
                return Ok(v);
            }
            let r = CampaignsService::draft_readout(
                service,
                cx,
                &key,
                DraftReadout {
                    window,
                    text: doc(&text),
                },
            )
            .await
            .map_err(ToolError::from);
            r?;
            Ok(json!({
                "status": "applied",
                "campaign": key,
                "window": window,
                "kind": "agent_draft",
            }))
        }
        Write::RecordSpend => {
            let key = take_key(&mut map)?;
            let entry: NewSpend = parse(Value::Object(map), "spend entry")?;
            if Caller::of(cx).is_agent() {
                let p = service.propose_spend_audited(cx, &key, &entry).await?;
                Ok(proposed(&key, &p.key, "spend"))
            } else {
                let e = CampaignsService::add_spend(service, cx, &key, entry).await?;
                Ok(json!({"status": "applied", "campaign": key, "entry": e.id}))
            }
        }
        Write::LinkLead => {
            let key = take_key(&mut map)?;
            let flat: FlatLead = parse(Value::Object(map), "lead link")?;
            let has = |v: &Option<String>| v.as_deref().is_some_and(|t| !t.trim().is_empty());
            if !(has(&flat.evidence_text) || has(&flat.evidence_url) || has(&flat.evidence_quote)) {
                return Err(invalid(
                    "evidence is required: evidence_text, evidence_url or evidence_quote",
                ));
            }
            let input = NewLead {
                person_key: flat.person_key,
                company_key: flat.company_key,
                evidence: LeadEvidence {
                    text: flat.evidence_text,
                    url: flat.evidence_url,
                    quote: flat.evidence_quote,
                },
                basis: None,
            };
            CampaignsService::campaign(service, cx, &key).await?;
            if let Some(v) = direct(cx, &key)? {
                return Ok(v);
            }
            let person = input.person_key.clone();
            let r = CampaignsService::add_lead(service, cx, &key, input)
                .await
                .map_err(ToolError::from);
            r?;
            Ok(json!({"status": "applied", "campaign": key, "person_key": person}))
        }
        Write::UnlinkLead => {
            let key = take_key(&mut map)?;
            let person = map
                .remove("person_key")
                .and_then(|p| p.as_str().map(str::to_owned))
                .ok_or_else(|| invalid("person_key is required"))?;
            let reason = map
                .remove("retract_reason")
                .and_then(|p| p.as_str().map(str::to_owned))
                .filter(|r| !r.trim().is_empty())
                .ok_or_else(|| invalid("retract_reason is required"))?;
            CampaignsService::campaign(service, cx, &key).await?;
            if let Some(v) = direct(cx, &key)? {
                return Ok(v);
            }
            let r = CampaignsService::retract_lead(
                service,
                cx,
                &key,
                RetractLead {
                    person_key: person.clone(),
                    basis: wrapt_campaigns_api::Basis::Manual,
                    reason,
                },
            )
            .await
            .map_err(ToolError::from);
            r?;
            Ok(json!({"status": "applied", "campaign": key, "person_key": person}))
        }
        Write::ImportAttendees => import_attendees(service, cx, map).await,
        Write::UpsertPartner => upsert_partner(service, cx, map).await,
        Write::LogFeedback => log_feedback(service, cx, map).await,
        Write::ProposeAccess => {
            let key = take_key(&mut map)?;
            let version = take_version(&mut map)?;
            let partner = take_uuid(&mut map, "partner_id")?
                .ok_or_else(|| invalid("partner_id is required"))?;
            let access: AccessInput = parse(map.remove("access").unwrap_or(Value::Null), "access")?;
            if !map.is_empty() {
                return Err(invalid("unknown arguments"));
            }
            // Authorization before anything else: an unreadable campaign is not_found.
            let campaign = CampaignsService::campaign(service, cx, &key).await?;
            let filed = service
                .propose_access_audited(cx, &campaign.key, partner, version, &access)
                .await?;
            Ok(json!({
                "status": if filed.recorded { "recorded" } else { "proposed" },
                "campaign": campaign.key,
                "partner_id": partner,
                "proposal": filed.proposal.key,
            }))
        }
    }
}

fn take_uuid(map: &mut Map<String, Value>, name: &str) -> Result<Option<uuid::Uuid>, ToolError> {
    match map.remove(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => s
            .parse()
            .map(Some)
            .map_err(|_| invalid(&format!("{name} must be a uuid"))),
        Some(_) => Err(invalid(&format!("{name} must be a uuid"))),
    }
}

/// Refuses every member outside `allowed`.
fn only(map: &Map<String, Value>, allowed: &[&str]) -> Result<(), ToolError> {
    if map.keys().all(|k| allowed.contains(&k.as_str())) {
        Ok(())
    } else {
        Err(invalid("unknown arguments"))
    }
}

fn no_access_grant() -> ToolError {
    ToolError::from(CampaignsError::AgentUnsupported)
        .with_hint("use campaigns.propose_access: granting access is always review")
}

async fn upsert_partner(
    service: &Service,
    cx: &Ctx,
    mut map: Map<String, Value>,
) -> Result<Value, ToolError> {
    let key = take_key(&mut map)?;
    // Authorization before disclosure: an unreadable campaign is not_found.
    let campaign = CampaignsService::campaign(service, cx, &key).await?;
    let id = take_uuid(&mut map, "partner_id")?;
    let Some(id) = id else {
        only(
            &map,
            &[
                "person_key",
                "new_person",
                "company_key",
                "outlet",
                "outlet_url",
                "notes",
                "stage",
            ],
        )?;
        let input: NewPartner = parse(Value::Object(map), "partner")?;
        if input.stage == Some(PartnerStage::AccessGranted) {
            return Err(no_access_grant());
        }
        if let Some(v) = direct(cx, &campaign.key)? {
            return Ok(v);
        }
        let p = PartnersService::create_partner(service, cx, &campaign.key, input).await?;
        return Ok(agent::partner_value(
            &p.campaign_key,
            p.id,
            p.stage,
            p.version,
        ));
    };
    let version = take_version(&mut map)?;
    let stage: Option<PartnerStage> = map.remove("stage").map(|s| parse(s, "stage")).transpose()?;
    let note = match map.remove("stage_note") {
        None | Some(Value::Null) => None,
        Some(Value::String(n)) => Some(n),
        Some(_) => return Err(invalid("stage_note must be a text")),
    };
    if stage == Some(PartnerStage::AccessGranted) {
        return Err(no_access_grant());
    }
    only(&map, &["company_key", "outlet", "outlet_url", "notes"])?;
    let fields = !map.is_empty();
    let patch: PartnerPatch = parse(Value::Object(map), "partner fields")?;
    if !fields && stage.is_none() {
        return Err(invalid("nothing to update"));
    }
    if let Some(v) = direct(cx, &campaign.key)? {
        return Ok(v);
    }
    let moved = stage.map(|stage| MoveStage { stage, note });
    let patch = fields.then_some(patch);
    let p = service
        .change_partner(cx, &campaign.key, id, patch, moved, Some(version))
        .await?;
    Ok(agent::partner_value(
        &p.campaign_key,
        p.id,
        p.stage,
        p.version,
    ))
}

async fn log_feedback(
    service: &Service,
    cx: &Ctx,
    mut map: Map<String, Value>,
) -> Result<Value, ToolError> {
    let key = take_key(&mut map)?;
    let campaign = CampaignsService::campaign(service, cx, &key).await?;
    let partner =
        take_uuid(&mut map, "partner_id")?.ok_or_else(|| invalid("partner_id is required"))?;
    let item = take_uuid(&mut map, "feedback_id")?;
    let route: Option<FeedbackRoute> =
        map.remove("route").map(|r| parse(r, "route")).transpose()?;
    let text = |map: &mut Map<String, Value>, name: &str| match map.remove(name) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s)),
        Some(_) => Err(invalid(&format!("{name} must be a text"))),
    };
    let quote = text(&mut map, "quote")?;
    let source = text(&mut map, "source")?;
    let title = text(&mut map, "title")?;
    if !map.is_empty() {
        return Err(invalid("unknown arguments"));
    }
    match (item, route, quote) {
        (None, None, Some(quote)) => {
            if title.is_some() {
                return Err(invalid("title belongs to routing an item to a task"));
            }
            if let Some(v) = direct(cx, &campaign.key)? {
                return Ok(v);
            }
            let f = PartnersService::add_feedback(
                service,
                cx,
                &campaign.key,
                partner,
                NewFeedback { quote, source },
            )
            .await?;
            Ok(feedback_answer(&campaign.key, partner, &f))
        }
        (Some(item), Some(route), None) => {
            if source.is_some() || (title.is_some() && route != FeedbackRoute::Task) {
                return Err(invalid("source and title do not apply to this route"));
            }
            if let Some(v) = direct(cx, &campaign.key)? {
                return Ok(v);
            }
            let f = match route {
                FeedbackRoute::Task => {
                    PartnersService::feedback_to_task(
                        service,
                        cx,
                        &campaign.key,
                        partner,
                        item,
                        FeedbackToTask { title },
                    )
                    .await?
                }
                FeedbackRoute::Product => {
                    PartnersService::feedback_to_product(service, cx, &campaign.key, partner, item)
                        .await?
                }
            };
            Ok(feedback_answer(&campaign.key, partner, &f))
        }
        _ => Err(invalid(
            "send a quote to add an item, or feedback_id with route (task or product) to route one",
        )),
    }
}

fn feedback_answer(
    campaign: &str,
    partner: uuid::Uuid,
    f: &wrapt_campaigns_api::PartnerFeedback,
) -> Value {
    agent::feedback_json(
        campaign,
        partner,
        f.id,
        f.task_key.as_deref(),
        f.product_note_key.as_deref(),
    )
}

/// The result of an attendee import as counts only (plan amendment A2): no person key, name or
/// email is stored in the durable request row or returned to the agent.
async fn import_attendees(
    service: &Service,
    cx: &Ctx,
    mut map: Map<String, Value>,
) -> Result<Value, ToolError> {
    let key = take_key(&mut map)?;
    let input: CampaignImportAttendees = parse(Value::Object(map), "attendee import")?;
    // Authorization before disclosure: an unreadable campaign is not_found.
    let campaign = CampaignsService::campaign(service, cx, &key).await?;
    if let Some(v) = direct(cx, &campaign.key)? {
        return Ok(v);
    }
    let dry_run = input.dry_run;
    let r = CampaignsService::import_attendees(service, cx, &campaign.key, input).await?;
    crate::service::partner_access::failpoint(crate::testkit::FailAt::AfterImport)?;
    Ok(crate::service::attendees::counts_result(
        &campaign.key,
        dry_run,
        r.rows,
        [
            r.linked.len(),
            r.already_linked.len(),
            r.retracted.len(),
            r.suggested.len(),
            r.invalid.len(),
        ],
        r.erased,
    ))
}
