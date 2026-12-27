//! The `web` MCP toolset, read side (DT5b B9, PRD-06 §9, ADR-0012): seven tools over the same
//! service and authorization as the REST routes. Outputs carry slugs, names and keys, never raw
//! ids: user ids of goals are left out and live event ids are dropped (visitor and person ids
//! come only to callers with `dc:analytics.pii`, because C3 omits them otherwise). Page paths,
//! countries and referrers come from visitors, so every tool is marked as carrying externally
//! authored text.
//!
//! DT5c adds `web.company_visits`, `web.visitor_journey` (needs `dc:analytics.pii`) and
//! `web.attribution`. Every CRM company they return passes the CRM's visibility as the calling
//! principal: a company the caller cannot read is counted, never named, and is
//! `not_found` by key. `web.define_event` is not built here: see the DT5b changelog.

use std::sync::{Arc, OnceLock};

use schemars::{Schema, json_schema};
use serde_json::{Value, json};
use wrapt_analytics_api::NewEventDefinition;
use wrapt_analytics_api::PropertyKind;
use wrapt_analytics_api::{AttributionDimension, AttributionModel};
use wrapt_core::ErrorCode;
use wrapt_mcp_api::{Access, Outcome, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_shell_api::{GateOutcome, ProposalDraft, ProposalService};
use wrapt_web_api::{CreateGoal, WebError};

use crate::agent_attribution::AttributionRequest;
use crate::agent_goal::{DefineGoalError, DefineGoalOutcome};
use crate::agent_reports::FunnelStepInput;
use crate::companies::CompaniesQuery;
use crate::reports::OverviewRequest;
use crate::service::Service;
use crate::tool_request::GoalRequest;

/// The service the tools run on, filled by a job factory in every process role; tools answer
/// `service_unavailable` until then.
#[derive(Clone, Default)]
pub struct LateWebTools {
    service: Arc<OnceLock<Service>>,
    gate: Arc<OnceLock<Arc<dyn ProposalService>>>,
}

impl std::fmt::Debug for LateWebTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateWebTools")
            .field("filled", &self.service.get().is_some())
            .field("gate", &self.gate.get().is_some())
            .finish()
    }
}

impl LateWebTools {
    /// An empty cell.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Supplies the service. The first value wins.
    pub fn set(&self, service: Service) -> bool {
        self.service.set(service).is_ok()
    }

    /// Supplies the shell's proposal gate (`web.define_event`). The first value wins.
    pub fn set_gate(&self, gate: Arc<dyn ProposalService>) -> bool {
        self.gate.set(gate).is_ok()
    }
}

#[derive(Clone, Copy)]
enum Tool {
    Query,
    Realtime,
    Funnel,
    Describe,
    CompanyVisits,
    VisitorJourney,
    Attribution,
    DefineGoal,
    DefineEvent,
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
}

/// A web failure as a tool error: field problems list their pointers; the rest carry the code.
fn failure(error: &WebError) -> ToolError {
    match error {
        WebError::Validation(fields) | WebError::UnsupportedFilter(fields) => invalid(
            fields
                .iter()
                .map(|f| {
                    if f.pointer.is_empty() {
                        f.message.clone()
                    } else {
                        format!("{}: {}", f.pointer, f.message)
                    }
                })
                .collect::<Vec<_>>()
                .join("; "),
        ),
        WebError::Disabled => {
            ToolError::new(ErrorCode::ServiceUnavailable, "Web analytics is turned off")
        }
        WebError::AnalyticsUnavailable => ToolError::new(
            ErrorCode::ServiceUnavailable,
            "Analytics is not enabled (analytics_unavailable)",
        ),
        WebError::NotFound => ToolError::new(ErrorCode::NotFound, "not found"),
        WebError::PiiRequired => ToolError::new(
            ErrorCode::Forbidden,
            "this needs the analytics.pii data class",
        )
        .with_hint("requires the `dc:analytics.pii` data class"),
        WebError::Forbidden | WebError::AgentWriteUnavailable => {
            ToolError::new(ErrorCode::Forbidden, "the caller may not read this")
                .with_hint("requires the `web:read` scope")
        }
        WebError::Query(inner) => ToolError::from(inner.clone()),
        other => ToolError::new(
            wrapt_core::HasErrorCode::error_code(other),
            "internal error",
        ),
    }
}

fn text<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn property(args: &Value) -> Result<&str, ToolError> {
    text(args, "property")
        .filter(|p| !p.is_empty())
        .ok_or_else(|| invalid("property is required: the slug from web.describe kind=properties"))
}

fn request(args: &Value) -> Result<OverviewRequest, ToolError> {
    let filters = match args.get("filters") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(items)) => items
            .iter()
            .map(|i| {
                i.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| invalid("filters are strings like `country:eq:DE`"))
            })
            .collect::<Result<_, _>>()?,
        Some(_) => return Err(invalid("filters is a list of strings like `country:eq:DE`")),
    };
    Ok(OverviewRequest {
        range: text(args, "range").map(str::to_owned),
        from: text(args, "from").map(str::to_owned),
        to: text(args, "to").map(str::to_owned),
        compare: text(args, "compare").map(str::to_owned),
        filters,
    })
}

fn to_value(value: &impl serde::Serialize) -> Result<Value, ToolError> {
    serde_json::to_value(value).map_err(|_| ToolError::new(ErrorCode::Internal, "internal error"))
}

/// Removes the members a tool never shows: query ids.
fn strip(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("query_id");
            map.values_mut().for_each(strip);
        }
        Value::Array(items) => items.iter_mut().for_each(strip),
        _ => {}
    }
}

fn clean(mut value: Value) -> Value {
    strip(&mut value);
    value
}

async fn query(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let (cx, args) = (&call.cx, &call.args);
    let property = property(args)?;
    let req = request(args)?;
    let overview = service
        .overview(cx, property, req.clone())
        .await
        .map_err(|e| failure(&e))?;
    let mut out = to_value(&overview)?;
    if let Some(dimension) = text(args, "sessions_by") {
        let limit = args
            .get("limit")
            .and_then(Value::as_u64)
            .map(|l| u32::try_from(l).unwrap_or(u32::MAX));
        let (_, result) = service
            .sessions_breakdown(cx, property, &req, dimension, limit)
            .await
            .map_err(|e| failure(&e))?;
        let mut sessions = to_value(&result)?;
        if let Some(map) = sessions.as_object_mut() {
            map.remove("kind");
            map.insert("dimension".to_owned(), json!(dimension));
        }
        out["sessions"] = sessions;
    }
    Ok(clean(out))
}

async fn realtime(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let property = property(&call.args)?;
    let live = service
        .live(&call.cx, property, None)
        .await
        .map_err(|e| failure(&e))?;
    let mut out = to_value(&live)?;
    // Event ids are not for agents; visitor and person ids are present only with the class.
    if let Some(events) = out.get_mut("events").and_then(Value::as_array_mut) {
        for event in events {
            if let Some(map) = event.as_object_mut() {
                map.remove("uuid");
            }
        }
    }
    Ok(clean(out))
}

fn steps(args: &Value) -> Result<Vec<FunnelStepInput>, ToolError> {
    let items = args
        .get("steps")
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("steps is required: 2 to 10 of {event, path?, starts_with?}"))?;
    items
        .iter()
        .map(|item| {
            let event = text(item, "event")
                .filter(|e| !e.is_empty())
                .ok_or_else(|| invalid("every step needs an event name"))?;
            Ok(FunnelStepInput {
                event: event.to_owned(),
                path: text(item, "path").map(str::to_owned),
                starts_with: item
                    .get("starts_with")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
            })
        })
        .collect()
}

async fn funnel(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let property = property(&call.args)?;
    let req = request(&call.args)?;
    let window = text(&call.args, "window").unwrap_or("1d");
    let (_, result) = service
        .web_funnel(&call.cx, property, &req, window, &steps(&call.args)?)
        .await
        .map_err(|e| failure(&e))?;
    let mut out = to_value(&result)?;
    if let Some(map) = out.as_object_mut() {
        map.remove("kind");
        // A drop-off list is not offered here; ids stay behind `product.funnel`.
        map.remove("dropoff");
        map.insert("property".to_owned(), json!(property));
        map.insert("unit".to_owned(), json!("visitor"));
        map.insert("window".to_owned(), json!(window));
    }
    // C3 names the funnels `funnels`; the tool answers `results`.
    if let Some(map) = out.as_object_mut()
        && let Some(funnels) = map.remove("funnels")
    {
        map.insert("results".to_owned(), funnels);
    }
    Ok(clean(out))
}

async fn describe(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let (cx, args) = (&call.cx, &call.args);
    let kind = text(args, "kind").unwrap_or("");
    match kind {
        "properties" => {
            let list = service.web_properties(cx).await.map_err(|e| failure(&e))?;
            Ok(clean(to_value(&list)?))
        }
        "goals" => {
            let property = property(args)?;
            let goals = service
                .list_goals(cx, property, false)
                .await
                .map_err(|e| failure(&e))?;
            let tab = service
                .events_tab(cx, property)
                .await
                .map_err(|e| failure(&e))?;
            let items: Vec<Value> = goals
                .items
                .iter()
                .map(|g| {
                    let metrics = tab
                        .goals
                        .iter()
                        .find(|t| t.slug == g.slug)
                        .map(|t| to_value(&t.metrics))
                        .transpose()?
                        .unwrap_or_else(|| json!([]));
                    let sessions_7d = tab
                        .goals
                        .iter()
                        .find(|t| t.slug == g.slug)
                        .map_or(0, |t| t.sessions_7d);
                    Ok(json!({
                        "slug": g.slug, "name": g.name, "description": g.description,
                        "kind": g.kind, "definition": g.definition, "match": g.matches,
                        "version": g.version, "sessions_7d": sessions_7d, "metrics": metrics,
                    }))
                })
                .collect::<Result<_, ToolError>>()?;
            Ok(clean(json!({"property": property, "items": items})))
        }
        "events" => {
            let property = property(args)?;
            let tab = service
                .events_tab(cx, property)
                .await
                .map_err(|e| failure(&e))?;
            Ok(clean(
                json!({"property": property, "items": to_value(&tab.events)?}),
            ))
        }
        "virtual_events" => {
            let property = property(args)?;
            let list = service
                .list_virtual_events(cx, property, false)
                .await
                .map_err(|e| failure(&e))?;
            let items: Vec<Value> = list
                .items
                .iter()
                .map(|v| {
                    Ok(json!({
                        "slug": v.slug, "name": v.name, "description": v.description,
                        "event": v.event, "rules": to_value(&v.rules)?,
                        "match": to_value(&v.matches)?, "version": v.version,
                    }))
                })
                .collect::<Result<_, ToolError>>()?;
            Ok(clean(json!({"property": property, "items": items})))
        }
        _ => Err(invalid(
            "kind must be `properties`, `goals`, `events` or `virtual_events`",
        )),
    }
}

/// The C8 kind of a web event definition. The shell takes a proposal's module from its kind, so a
/// `web-write` grant files `web.event_definition`; the analytics registry applies it exactly as it
/// applies `product.event_definition`.
const EVENT_DEFINITION_KIND: &str = "web.event_definition";

/// `web.define_event`: files the registry's proposal in the property's identity namespace. The
/// definition is created only when a person approves it, in that person's name.
async fn define_event(
    late: &LateWebTools,
    service: &Service,
    call: &ToolCall,
) -> Result<ToolOutput, ToolError> {
    let gate = late.gate.get().cloned().ok_or_else(|| {
        ToolError::new(
            ErrorCode::ServiceUnavailable,
            "Web analytics is not available yet",
        )
    })?;
    let Value::Object(mut args) = call.args.clone() else {
        return Err(invalid("the arguments must be an object"));
    };
    let slug = args
        .remove("property")
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|p| !p.is_empty())
        .ok_or_else(|| {
            invalid("property is required: the slug from web.describe kind=properties")
        })?;
    let rationale = args
        .remove("reason")
        .and_then(|v| v.as_str().map(str::to_owned));
    let confidence = args.remove("confidence").and_then(|v| v.as_f64());
    let key = args
        .remove("idempotency_key")
        .and_then(|v| v.as_str().map(str::to_owned))
        .filter(|k| !k.is_empty())
        .ok_or_else(|| invalid("idempotency_key is required"))?;
    if args.contains_key("status") || args.contains_key("namespace") || args.contains_key("source")
    {
        return Err(invalid(
            "a web event starts as a draft in the property's namespace with source web; \
             status, namespace and source are not arguments",
        ));
    }
    let prop = service
        .property(&call.cx, &slug)
        .await
        .map_err(|e| failure(&e))?;
    args.insert("namespace".to_owned(), json!(prop.namespace));
    args.insert("source".to_owned(), json!("web"));
    let definition: NewEventDefinition =
        serde_json::from_value(Value::Object(args)).map_err(|e| invalid(e.to_string()))?;
    let payload = serde_json::to_value(&definition)
        .map_err(|_| ToolError::new(ErrorCode::Internal, "internal error"))?;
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
        // The registry refuses agent contexts: applied only under a person's approval.
        review_required: true,
        project: None,
    };
    let outcome = gate
        .gate(&call.cx, draft)
        .await
        .map_err(|e| ToolError::new(wrapt_core::HasErrorCode::error_code(&e), e.to_string()))?;
    let (status, proposal, outcome) = match outcome {
        GateOutcome::Proposed(k) | GateOutcome::Pending(k) => ("proposed", k, Outcome::Proposed),
        GateOutcome::Recorded(k) => ("recorded", k, Outcome::Recorded),
        GateOutcome::Applied { key, .. } => ("applied", key, Outcome::Applied),
        GateOutcome::Denied => {
            return Err(ToolError::new(
                ErrorCode::Forbidden,
                "the grant's write policy refuses this proposal",
            ));
        }
    };
    Ok(ToolOutput::with_outcome(
        json!({"status": status, "property": slug, "proposal": proposal.to_string()}),
        outcome,
    ))
}

const REVIEW_HINT: &str = "a person must change this goal in Web analytics → Events; goal \
    changes have no proposal kind yet";

fn goal_json(goal: &wrapt_web_api::Goal) -> Result<Value, ToolError> {
    crate::agent_goal::goal_json(goal).map_err(|e| failure(&e))
}

/// `web.define_goal`: see `agent_goal.rs` for the decision order.
async fn define_goal(service: &Service, call: &ToolCall) -> Result<ToolOutput, ToolError> {
    let property = property(&call.args)?;
    let mut body = call.args.clone();
    if let Some(map) = body.as_object_mut() {
        for field in ["property", "idempotency_key", "reason", "confidence"] {
            map.remove(field);
        }
    }
    let body: CreateGoal = serde_json::from_value(body).map_err(|e| invalid(e.to_string()))?;
    let request = GoalRequest::new(&call.cx, &call.args).map_err(|e| failure(&e))?;
    match service
        .define_goal_requested(&call.cx, property, body, &request)
        .await
    {
        Ok(DefineGoalOutcome::Applied(goal)) => Ok(ToolOutput::with_outcome(
            json!({"status": "applied", "property": property, "goal": goal_json(&goal)?}),
            Outcome::Applied,
        )),
        Ok(DefineGoalOutcome::Unchanged(goal)) => Ok(ToolOutput::with_outcome(
            json!({"status": "unchanged", "property": property, "goal": goal_json(&goal)?}),
            Outcome::Applied,
        )),
        Ok(DefineGoalOutcome::Recorded) => Ok(ToolOutput::with_outcome(
            json!({"status": "recorded"}),
            Outcome::Recorded,
        )),
        Ok(DefineGoalOutcome::Replayed(value)) => {
            let outcome = if value["status"] == "recorded" {
                Outcome::Recorded
            } else {
                Outcome::Applied
            };
            Ok(ToolOutput::with_outcome(value, outcome))
        }
        Err(DefineGoalError::KeyReused) => Err(ToolError::new(
            ErrorCode::IdempotencyKeyReused,
            "the idempotency key was used for a different request",
        )),
        Err(DefineGoalError::ReviewRequired { experiment }) => {
            let why = if experiment {
                "review_required: a metric of this goal is used by an experiment"
            } else {
                "review_required: goal writes by agents need a direct policy"
            };
            Err(ToolError::new(ErrorCode::Forbidden, why).with_hint(REVIEW_HINT))
        }
        Err(DefineGoalError::Denied) => Err(ToolError::new(
            ErrorCode::Forbidden,
            "goal writes are denied",
        )),
        Err(DefineGoalError::Web(WebError::Forbidden | WebError::AgentWriteUnavailable)) => Err(
            ToolError::new(ErrorCode::Forbidden, "the caller may not write goals")
                .with_hint("requires the `web:write` scope"),
        ),
        Err(DefineGoalError::Web(WebError::Conflict(rule))) => Err(ToolError::new(
            ErrorCode::Conflict,
            format!("the goal conflicts with an existing one: {rule}"),
        )),
        Err(DefineGoalError::Web(e)) => Err(failure(&e)),
    }
}

/// The property a company tool reads: the named one, else the only web property.
async fn company_property(service: &Service, call: &ToolCall) -> Result<String, ToolError> {
    if let Some(p) = text(&call.args, "property").filter(|p| !p.is_empty()) {
        return Ok(p.to_owned());
    }
    let list = service
        .web_properties(&call.cx)
        .await
        .map_err(|e| failure(&e))?;
    // Apps and servers are not websites: only web properties count for the default.
    let web: Vec<_> = list
        .items
        .iter()
        .filter(|p| p.kind == PropertyKind::Web)
        .collect();
    match web.as_slice() {
        [only] => Ok(only.slug.clone()),
        _ => Err(invalid(
            "property is required: the slug from web.describe kind=properties",
        )),
    }
}

/// The query string members of the company tools: text, or a number for `limit`.
fn companies_query(args: &Value) -> Result<CompaniesQuery, ToolError> {
    let limit = match args.get("limit") {
        None | Some(Value::Null) => None,
        Some(Value::Number(n)) => Some(n.to_string()),
        Some(_) => return Err(invalid("limit is a number from 1 to 500")),
    };
    Ok(CompaniesQuery {
        range: text(args, "range").map(str::to_owned),
        from: text(args, "from").map(str::to_owned),
        to: text(args, "to").map(str::to_owned),
        identified_by: text(args, "identified_by").map(str::to_owned),
        crm: text(args, "crm").map(str::to_owned),
        limit,
        company: text(args, "company").map(str::to_owned),
        long_ranges: true,
    })
}

/// Removes the raw ids of companies: agents see keys and names.
fn without_ids(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("id");
            map.values_mut().for_each(without_ids);
        }
        Value::Array(items) => items.iter_mut().for_each(without_ids),
        _ => {}
    }
}

/// `web.company_visits`: the Companies tab rows, filtered by the CRM as the calling principal.
async fn company_visits(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let query = companies_query(&call.args)?;
    let property = company_property(service, call).await?;
    let visits = service
        .companies(&call.cx, Some(&property), query)
        .await
        .map_err(|e| failure(&e))?;
    let mut out = to_value(&visits)?;
    if let Some(rows) = out.get_mut("rows").and_then(Value::as_array_mut) {
        for row in rows {
            let key = row["company"]["key"].clone();
            let name = if row["company"].is_null() {
                row["domain"].clone()
            } else {
                row["company"]["name"].clone()
            };
            if let Some(map) = row.as_object_mut() {
                map.insert("crm_ref".to_owned(), key);
                map.insert("name".to_owned(), name);
            }
        }
    }
    without_ids(&mut out);
    Ok(clean(out))
}

/// `web.visitor_journey`: one person (by email) or one company's people, with their sessions.
async fn visitor_journey(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let email = text(&call.args, "email").filter(|e| !e.is_empty());
    let company = text(&call.args, "company").filter(|c| !c.is_empty());
    let query = companies_query(&call.args)?;
    let property = company_property(service, call).await?;
    let mut out = match (email, company) {
        (Some(email), None) => {
            let view = service
                .visitor_by_email(&call.cx, &property, email, query)
                .await
                .map_err(|e| failure(&e))?;
            to_value(&view)?
        }
        (None, Some(company)) => {
            let journey = service
                .company_journey(&call.cx, &property, company, query, true)
                .await
                .map_err(|e| failure(&e))?;
            let detail = journey.detail;
            json!({
                "property": detail.property,
                "range": to_value(&detail.range)?,
                "company": to_value(&detail.row)?,
                "people": to_value(&detail.people)?,
                "sessions": to_value(&journey.sessions)?,
            })
        }
        _ => {
            return Err(invalid(
                "give either email or company, not both and not neither",
            ));
        }
    };
    without_ids(&mut out);
    Ok(clean(out))
}

fn model(args: &Value) -> Result<AttributionModel, ToolError> {
    match text(args, "model").unwrap_or("last_non_direct") {
        "first" => Ok(AttributionModel::First),
        "last" => Ok(AttributionModel::Last),
        "last_non_direct" => Ok(AttributionModel::LastNonDirect),
        _ => Err(invalid("model is `first`, `last` or `last_non_direct`")),
    }
}

fn dimension(args: &Value) -> Result<AttributionDimension, ToolError> {
    match text(args, "dimension").unwrap_or("channel") {
        "channel" => Ok(AttributionDimension::Channel),
        "source" => Ok(AttributionDimension::Source),
        "source_medium" => Ok(AttributionDimension::SourceMedium),
        "campaign" => Ok(AttributionDimension::Campaign),
        _ => Err(invalid(
            "dimension is `channel`, `source`, `source_medium` or `campaign`",
        )),
    }
}

/// `web.attribution`: conversions of a goal or an event by the converting person's touch.
async fn attribution(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let args = &call.args;
    let conversion = text(args, "conversion")
        .filter(|c| !c.is_empty())
        .ok_or_else(|| invalid("conversion is required: a goal slug or an event name"))?;
    let lookback_days = match args.get("lookback_days") {
        None | Some(Value::Null) => None,
        Some(v) => Some(
            v.as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| invalid("lookback_days is a number from 1 to 180"))?,
        ),
    };
    let ask = AttributionRequest {
        conversion: conversion.to_owned(),
        model: model(args)?,
        dimension: dimension(args)?,
        lookback_days,
    };
    let property = company_property(service, call).await?;
    let answer = service
        .attribution(&call.cx, &property, &request(args)?, &ask)
        .await
        .map_err(|e| failure(&e))?;
    let mut conversion = json!({"event": answer.event});
    if let Some(goal) = answer.goal {
        conversion["goal"] = json!(goal);
    }
    Ok(clean(json!({
        "property": property,
        "range": to_value(&answer.range)?,
        "conversion": conversion,
        "model": text(args, "model").unwrap_or("last_non_direct"),
        "dimension": text(args, "dimension").unwrap_or("channel"),
        "lookback_days": lookback_days.unwrap_or(90),
        "total": answer.total,
        "rows": to_value(&answer.rows)?,
    })))
}

async fn run(late: &LateWebTools, tool: Tool, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let service = late.service.get().ok_or_else(|| {
        ToolError::new(
            ErrorCode::ServiceUnavailable,
            "Web analytics is not available yet",
        )
    })?;
    if !call.args.is_object() {
        return Err(invalid("the arguments must be an object"));
    }
    if matches!(tool, Tool::DefineGoal) {
        return define_goal(service, &call).await;
    }
    if matches!(tool, Tool::DefineEvent) {
        return define_event(late, service, &call).await;
    }
    let value = match tool {
        Tool::DefineGoal | Tool::DefineEvent => unreachable!("handled above"),
        Tool::Query => query(service, &call).await?,
        Tool::Realtime => realtime(service, &call).await?,
        Tool::Funnel => funnel(service, &call).await?,
        Tool::Describe => describe(service, &call).await?,
        Tool::CompanyVisits => company_visits(service, &call).await?,
        Tool::VisitorJourney => visitor_journey(service, &call).await?,
        Tool::Attribution => attribution(service, &call).await?,
    };
    Ok(ToolOutput::ok(value))
}

fn object(properties: &Value, required: &[&str]) -> Schema {
    json_schema!({"type": "object", "properties": properties, "required": required})
}

fn any_object() -> Schema {
    json_schema!({"type": "object"})
}

fn range_properties() -> Value {
    json!({
        "property": {"type": "string"},
        "range": {"enum": ["7d", "30d", "90d"]},
        "from": {"type": "string", "format": "date"},
        "to": {"type": "string", "format": "date"},
        "compare": {"enum": ["previous", "none"]},
        "filters": {"type": "array", "items": {"type": "string"}},
    })
}

fn query_input() -> Schema {
    let mut properties = range_properties();
    properties["sessions_by"] = json!({"enum": [
        "channel", "page", "country", "referrer", "device", "browser", "os",
        "utm_source", "utm_medium", "utm_campaign", "goals", "consent_analytics"]});
    properties["limit"] = json!({"type": "integer", "minimum": 1, "maximum": 1000});
    object(&properties, &["property"])
}

fn realtime_input() -> Schema {
    object(&json!({"property": {"type": "string"}}), &["property"])
}

fn funnel_input() -> Schema {
    let mut properties = range_properties();
    properties["window"] = json!({"type": "string"});
    properties["steps"] = json!({"type": "array", "minItems": 2, "maxItems": 10, "items": {
        "type": "object",
        "properties": {"event": {"type": "string"}, "path": {"type": "string"},
                       "starts_with": {"type": "boolean"}},
        "required": ["event"]}});
    object(&properties, &["property", "steps"])
}

fn define_goal_input() -> Schema {
    object(
        &json!({
            "property": {"type": "string"},
            "slug": {"type": "string", "pattern": "^[a-z][a-z0-9_]{0,63}$"},
            "name": {"type": "string", "minLength": 1, "maxLength": 120},
            "description": {"type": "string", "maxLength": 500},
            "kind": {"enum": ["event", "path", "virtual_event"]},
            "definition": {"type": "object"},
            "idempotency_key": {"type": "string", "minLength": 1, "maxLength": 200},
            "reason": {"type": "string"},
            "confidence": {"type": "number", "minimum": 0, "maximum": 1},
        }),
        &[
            "property",
            "slug",
            "name",
            "kind",
            "definition",
            "idempotency_key",
        ],
    )
}

fn define_event_input() -> Schema {
    object(
        &json!({
            "property": {"type": "string"},
            "name": {"type": "string", "maxLength": 64},
            "description": {"type": "string"},
            "task": {"type": "string", "pattern": "^T-[0-9]+$"},
            "owner": {"type": "string"},
            "properties": {"type": "array", "maxItems": 100},
            "idempotency_key": {"type": "string", "minLength": 1, "maxLength": 200},
            "reason": {"type": "string"},
            "confidence": {"type": "number", "minimum": 0, "maximum": 1},
        }),
        &["property", "name", "idempotency_key"],
    )
}

fn describe_input() -> Schema {
    object(
        &json!({"kind": {"enum": ["properties", "goals", "events", "virtual_events"]},
                "property": {"type": "string"}}),
        &["kind"],
    )
}

fn company_visits_input() -> Schema {
    object(
        &json!({
            "property": {"type": "string"},
            "range": {"type": "string", "description": "7d, 30d, 90d or Nd up to 762d"},
            "from": {"type": "string", "format": "date"},
            "to": {"type": "string", "format": "date"},
            "identified_by": {"enum": ["identified", "account"]},
            "crm": {"enum": ["in", "out"]},
            "company": {"type": "string"},
            "limit": {"type": "integer", "minimum": 1, "maximum": 500},
        }),
        &[],
    )
}

fn visitor_journey_input() -> Schema {
    object(
        &json!({
            "property": {"type": "string"},
            "email": {"type": "string"},
            "company": {"type": "string"},
            "range": {"type": "string", "description": "7d, 30d, 90d or Nd up to 762d"},
            "from": {"type": "string", "format": "date"},
            "to": {"type": "string", "format": "date"},
        }),
        &[],
    )
}

fn attribution_input() -> Schema {
    let mut properties = range_properties();
    properties["conversion"] = json!({"type": "string"});
    properties["model"] = json!({"enum": ["first", "last", "last_non_direct"]});
    properties["dimension"] = json!({"enum": ["channel", "source", "source_medium", "campaign"]});
    properties["lookback_days"] = json!({"type": "integer", "minimum": 1, "maximum": 180});
    object(&properties, &["conversion"])
}

type Definition = (&'static str, &'static str, &'static str, fn() -> Schema);

fn spec(late: LateWebTools, tool: Tool) -> ToolSpec {
    let (name, title, description, input): Definition = match tool {
        Tool::Query => (
            "web.query",
            "Web analytics numbers",
            "web analytics, visitors, sessions, signups, pageviews, channels, top pages, countries, consent, overview. The Overview of a property by slug: tiles with the previous period, visitors per day, channels, pages, countries, consent mix. Arguments: property, range 7d|30d|90d or from and to (YYYY-MM-DD), compare previous|none, filters [\"country:eq:DE\"] (country, device_type, browser, os, referrer_domain, utm_*), and optionally sessions_by (channel, page, country, referrer, device, browser, os, utm_source, utm_medium, utm_campaign, goals, consent_analytics) for sessions, bounce and engagement by that dimension. Find properties with web.describe kind=properties.",
            query_input,
        ),
        Tool::Realtime => (
            "web.realtime",
            "On the site now",
            "web analytics, realtime, live, on the site now, top page, recent events. Distinct visitors in the last five minutes, the page most of them are on, and the newest events. Visitor and person ids appear only with dc:analytics.pii. Argument: property.",
            realtime_input,
        ),
        Tool::Funnel => (
            "web.funnel",
            "Web funnel",
            "web analytics, funnel, conversion, drop-off, steps. A funnel of visitors through 2-10 web event steps [{event, path?, starts_with?}] within a window (1m to 90d, default 1d) of the first step, entering in range/from/to (default 30d). A step is an event name such as $pageview or signup_completed, optionally on a page path (starts_with for a prefix). Returns counts per step with the share of the previous and of the first step.",
            funnel_input,
        ),
        Tool::Describe => (
            "web.describe",
            "Describe web analytics",
            "web analytics, describe, properties, goals, events, virtual events, registry. kind=properties: the properties with hosts, time zone and consent policy. kind=goals (property): goals with their definition, sessions in the last 7 days and their catalog metrics (MET- keys) with what uses them (metrics need product:read). kind=events (property): event names seen in the last 7 days with counts and the goals that count them. kind=virtual_events (property): the virtual events with their rules.",
            describe_input,
        ),
        Tool::CompanyVisits => (
            "web.company_visits",
            "Company visits",
            "web analytics, companies, company visits, accounts that visited, buying signal. Companies that visited a web property, most people first: CRM company (crm_ref C-n, name, stage) or unknown business domain, people, pageviews, sessions, top pages, last seen, how they were found (identified by email domain, or product account) and the buying signal. Companies the caller may not read in the CRM are not listed and only counted in hidden_count; without the crm:read scope no CRM company is listed. Arguments: property (optional with one web property), range 7d|30d|90d|Nd up to 762d or from and to, identified_by identified|account, crm in|out, company (C-n or domain), limit 1-500.",
            company_visits_input,
        ),
        Tool::VisitorJourney => (
            "web.visitor_journey",
            "Visitor journey",
            "web analytics, visitor journey, sessions of an identified person or company, touches. Needs the dc:analytics.pii data class. email: the person card (name, first and last non-direct touch, CRM person key) and their sessions with channel, source, pages, events and goals, the anonymous history merged; company (C-n or domain): the company's people and sessions. A company the caller may not read in the CRM is not_found, and in a person's sessions it is shown as company_hidden. Arguments: email or company, property (optional with one web property), range (default 90d for a person, 30d for a company).",
            visitor_journey_input,
        ),
        Tool::Attribution => (
            "web.attribution",
            "Attribution",
            "web analytics, attribution, conversions by channel, source, campaign, first touch, last touch. Conversions of a goal (its slug) or an event name, credited to the touch of the converting person: model first|last|last_non_direct (default), dimension channel (default)|source|source_medium|campaign, lookback_days 1-180 (default 90), range 7d|30d|90d or from and to. A conversion is a person's first matching event in the range; a person without a session in the window counts as (none). Arguments: conversion, property (optional with one web property), model, dimension, range, lookback_days.",
            attribution_input,
        ),
        Tool::DefineEvent => (
            "web.define_event",
            "Define a web event",
            "web analytics, event, define event, tracking plan, registry, schema, webinar_registered. Proposes an event definition for the tracking plan of a web property's namespace: property (slug), name (snake_case, two or more words), description, optional task (T-n), owner and properties [{name, value_type, required, allowed_values, pii_class, pii_rule, description}], reason (why), confidence 0-1. Always held for review as a PC- proposal; a person approves it and the event is created as a draft in their name (source web). idempotency_key is required: reuse it only with the identical request.",
            define_event_input,
        ),
        Tool::DefineGoal => (
            "web.define_goal",
            "Define a web goal",
            "web analytics, goal, conversion, define goal, create goal, update goal. Creates or updates (by slug) a goal of a web property: kind event with definition {event, filters?}, kind path with {pattern} (a path, `*` wildcards as the Events tab shows), or kind virtual_event with {virtual_event: slug}. A repeated identical call changes nothing. Goal metrics (MET- keys) are made by the platform afterwards, not by this tool. Refused with review_required when an experiment uses a metric of the goal or the agent's write policy is not direct: a person then changes it in Web analytics → Events.",
            define_goal_input,
        ),
    };
    let write = matches!(tool, Tool::DefineGoal | Tool::DefineEvent);
    ToolSpec {
        name,
        title,
        description,
        toolset: if write {
            Toolset::WebWrite
        } else {
            Toolset::Web
        },
        access: if write { Access::Write } else { Access::Read },
        scopes: if write { &["web:write"] } else { &["web:read"] },
        data_classes: &[],
        external_channel: false,
        untrusted_output: true,
        run_scoped: false,
        input,
        output: any_object,
        always_load: false,
        expensive: !matches!(tool, Tool::DefineGoal | Tool::DefineEvent),
        handler: Arc::new(move |call| {
            let late = late.clone();
            Box::pin(async move { run(&late, tool, call).await })
        }),
    }
}

/// The web read tools, built before the platform handles exist.
#[must_use]
#[allow(clippy::needless_pass_by_value)]
pub fn mcp_tools(late: LateWebTools) -> Vec<ToolSpec> {
    [
        Tool::Query,
        Tool::Realtime,
        Tool::Funnel,
        Tool::Describe,
        Tool::CompanyVisits,
        Tool::VisitorJourney,
        Tool::Attribution,
        Tool::DefineGoal,
        Tool::DefineEvent,
    ]
    .into_iter()
    .map(|tool| spec(late.clone(), tool))
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// DT5b review M6: every tool that runs analytics queries is `expensive`, so the MCP gateway
    /// charges the shared analytics bucket (ADR-0004) for it. The goal write runs no query.
    #[test]
    fn the_tools_that_query_are_expensive() {
        let flags: Vec<(&str, bool)> = mcp_tools(LateWebTools::new())
            .iter()
            .map(|t| (t.name, t.expensive))
            .collect();
        assert_eq!(
            flags,
            vec![
                ("web.query", true),
                ("web.realtime", true),
                ("web.funnel", true),
                ("web.describe", true),
                ("web.company_visits", true),
                ("web.visitor_journey", true),
                ("web.attribution", true),
                ("web.define_goal", false),
                ("web.define_event", false),
            ]
        );
    }
}
