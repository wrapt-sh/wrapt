//! Service-backed Campaigns reads. Cursors always describe the rows actually returned.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use wrapt_authz::{effective_classes, is_system};
use wrapt_campaigns_api::{
    CampaignsReads, CampaignsService, Funnel, FunnelStageKey, Lead, LeadsQuery, ListCampaigns,
    Partner, PartnerQuery, PartnersService,
};
use wrapt_core::Ctx;
use wrapt_core::principal::DataClass;
use wrapt_mcp_api::{ToolCall, ToolError, ToolOutput};

use super::{LateCampaigns, args, shape};
use crate::service::Service;

fn parse<T: DeserializeOwned>(value: Value) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|_| shape::invalid("invalid Campaigns arguments"))
}

pub(super) fn service(late: &LateCampaigns) -> Result<Service, ToolError> {
    late.deps()
        .map(|deps| Service::new(deps.clone()))
        .ok_or_else(shape::unavailable)
}

fn holds(cx: &Ctx, class: DataClass) -> bool {
    is_system(cx.principal()) || effective_classes(cx.principal()).contains(class)
}

fn to_value<T: serde::Serialize>(value: &T) -> Result<Value, ToolError> {
    serde_json::to_value(value).map_err(|_| shape::internal())
}

pub(super) async fn list(late: &LateCampaigns, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let service = service(late)?;
    let input: args::List = parse(call.args)?;
    let mut limit = shape::limit(input.limit)?;
    loop {
        let page = service
            .list(
                &call.cx,
                ListCampaigns {
                    status: input.status.clone(),
                    mine: input.mine,
                    text: input.q.clone(),
                    limit: Some(limit),
                    cursor: input.cursor.clone(),
                    project: input.project.clone(),
                },
            )
            .await?;
        let count = page.items.len();
        let items: Vec<Value> = page
            .items
            .iter()
            .map(|c| {
                json!({
                    "key": c.key, "name": c.name, "slug": c.slug, "type": c.campaign_type,
                    "status": c.status, "owner": {"name": c.owner.name, "handle": c.owner.handle},
                    "start": c.start, "end": c.end, "visibility": c.visibility,
                    "channels": c.channels, "budget_planned": c.budget_planned,
                    "spend_total": c.spend_total,
                    "goal": c.goal.as_ref().map(|g| json!({
                        "metric_key": g.metric_key, "metric_name": g.metric_name,
                        "target": g.target, "due_date": g.due_date,
                    })),
                    "version": c.version, "updated_at": c.updated_at,
                })
            })
            .collect();
        let value = json!({
            "items": items,
            "next_cursor": page.next_cursor,
            "truncated": page.next_cursor.is_some(),
        });
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        if count <= 1 {
            return Err(shape::too_large());
        }
        // The same position with a smaller page: the cursor is exactly after the rows returned.
        limit = u32::try_from(count / 2).map_err(|_| shape::internal())?;
    }
}

pub(super) async fn get(late: &LateCampaigns, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let service = service(late)?;
    let input: args::Key = parse(call.args)?;
    let campaign = service.campaign(&call.cx, &input.key).await?;
    let windows = service.readouts(&call.cx, &input.key).await?;
    let headline = crate::reads::Reads::of(service)
        .headline(&call.cx, &input.key)
        .await?;
    let mut value = json!({
        "campaign": to_value(&campaign)?,
        "readout_windows": to_value(&windows)?,
        "headline": to_value(&headline)?,
    });
    if shape::chars(&value)? > shape::BUDGET {
        // The description is the only part that grows without bound.
        value["campaign"]["description"] = Value::Null;
        value["campaign"]["description_omitted"] = json!(true);
        if shape::chars(&value)? > shape::BUDGET {
            return Err(shape::too_large());
        }
    }
    Ok(ToolOutput::ok(value))
}

/// Pipeline and won amounts are revenue data: left out without `dc:revenue`.
fn hide_revenue(funnel: &mut Funnel) {
    for stage in &mut funnel.stages {
        if matches!(stage.key, FunnelStageKey::Pipeline | FunnelStageKey::Won) {
            stage.amount = None;
            stage.cost_per = None;
            stage.available = false;
            stage.unavailable_reason = Some("needs the dc:revenue data class".to_owned());
        }
    }
    funnel.pipeline_per_spend.ratio = None;
    funnel.pipeline_per_spend.currency = None;
    funnel.pipeline_per_spend.reason = Some("needs the dc:revenue data class".to_owned());
}

pub(super) async fn performance(
    late: &LateCampaigns,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let service = service(late)?;
    let input: args::Key = parse(call.args)?;
    // Access first: an unreadable campaign is not_found whatever the measurement answers.
    service.campaign(&call.cx, &input.key).await?;
    let measurement = CampaignsService::measurement(&service, &call.cx, &input.key).await?;
    let mut funnel = CampaignsService::funnel(&service, &call.cx, &input.key).await?;
    let revenue = holds(&call.cx, DataClass::Revenue);
    if !revenue {
        hide_revenue(&mut funnel);
    }
    let value = json!({
        "measurement": to_value(&measurement)?,
        "funnel": to_value(&funnel)?,
        "revenue_hidden": !revenue,
    });
    if shape::chars(&value)? > shape::BUDGET {
        return Err(shape::too_large());
    }
    Ok(ToolOutput::ok(value))
}

/// A lead as the agent reads it: identities only with `dc:crm.pii`, self-reported answers never.
fn lead_view(lead: &Lead, identify: bool) -> Value {
    let bases: Vec<Value> = lead
        .bases
        .iter()
        .map(|b| {
            let mut v = serde_json::to_value(b).unwrap_or(Value::Null);
            if b.basis == wrapt_campaigns_api::Basis::SelfReported {
                v["evidence"] = Value::Null;
                v["answer_redacted"] = json!(true);
            }
            v
        })
        .collect();
    json!({
        "person_key": identify.then_some(&lead.person_key),
        "person": if identify { to_value_or_null(&lead.person) } else { Value::Null },
        "company": lead.company,
        "bases": bases,
        "models": lead.models,
        "first_touch_at": lead.first_touch_at,
        "last_touch_at": lead.last_touch_at,
        "touch_count": lead.touch_count,
        "retracted": lead.retracted,
    })
}

fn to_value_or_null<T: serde::Serialize>(value: &T) -> Value {
    serde_json::to_value(value).unwrap_or(Value::Null)
}

pub(super) async fn leads(late: &LateCampaigns, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let service = service(late)?;
    let input: args::Leads = parse(call.args)?;
    let mut limit = shape::limit(input.limit)?;
    service.campaign(&call.cx, &input.key).await?;
    let identify = holds(&call.cx, DataClass::CrmPii);
    loop {
        let page = CampaignsService::leads(
            &service,
            &call.cx,
            &input.key,
            LeadsQuery {
                basis: input.basis,
                model: input.model,
                include_retracted: input.include_retracted,
                limit: Some(limit),
                cursor: input.cursor.clone(),
            },
        )
        .await?;
        let count = page.items.len();
        let items: Vec<Value> = page.items.iter().map(|l| lead_view(l, identify)).collect();
        let value = json!({
            "items": items,
            "next_cursor": page.next_cursor,
            "truncated": page.next_cursor.is_some(),
            "identities_hidden": if identify { 0 } else { count },
        });
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        if count <= 1 {
            return Err(shape::too_large());
        }
        limit = u32::try_from(count / 2).map_err(|_| shape::internal())?;
    }
}

pub(super) async fn spend(late: &LateCampaigns, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let service = service(late)?;
    let input: args::Spend = parse(call.args)?;
    let mut limit = shape::limit(input.limit)? as usize;
    let start = shape::offset_of(input.cursor.as_deref())?;
    let summary = service.spend(&call.cx, &input.key).await?;
    let total = summary.items.len();
    loop {
        let end = (start + limit).min(total);
        let rows = summary.items.get(start..end).unwrap_or_default();
        let next = (end < total).then(|| shape::cursor_at(end));
        let value = json!({
            "items": to_value(&rows)?,
            "total": summary.total,
            "budget_planned": summary.budget_planned,
            "burn": summary.burn,
            "other_currency_rows": summary.other_currency_rows,
            "next_cursor": next,
            "truncated": next.is_some(),
        });
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        if rows.len() <= 1 {
            return Err(shape::too_large());
        }
        limit = rows.len() / 2;
    }
}

/// A partner as the agent reads it: names and keys only with `dc:crm.pii`, free text masked and
/// bounded, never the person's address or the access note.
fn partner_view(p: &Partner, identify: bool) -> Value {
    let access = p.access.as_ref().map(|a| {
        json!({
            "kind": a.kind,
            "length_days": a.length_days,
            "workspace": crate::apply::redact(&a.workspace),
            "granted_at": a.granted_at,
            "expires_at": a.expires_at,
        })
    });
    let deliverables: Vec<Value> = p
        .deliverables
        .iter()
        .map(|d| {
            json!({
                "id": d.id, "kind": d.kind, "title": crate::apply::redact(&d.title),
                "due": d.due, "url": d.url, "published_on": d.published_on, "status": d.status,
            })
        })
        .collect();
    json!({
        "id": p.id,
        "version": p.version,
        "person_key": identify.then_some(&p.person.key),
        "person": if identify { json!({"key": p.person.key, "name": p.person.name}) } else { Value::Null },
        "company": p.company,
        "outlet": crate::apply::redact(&p.outlet),
        "outlet_url": p.outlet_url,
        "stage": p.stage,
        "stage_since": p.stage_since,
        "access": access,
        "deliverables": deliverables,
        "cost": p.cost,
        "link": p.link,
        "traffic": p.traffic,
        "leads": p.leads,
        "access_proposal": p.access_proposal.as_ref().map(|a| &a.proposal_key),
        "notes": crate::apply::redact(&p.notes),
        "feedback_count": p.feedback_count,
    })
}

pub(super) async fn partners(
    late: &LateCampaigns,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let service = service(late)?;
    let input: args::Partners = parse(call.args)?;
    let mut limit = shape::limit(input.limit)?;
    let after = input
        .cursor
        .as_deref()
        .map(|c| {
            c.parse::<uuid::Uuid>()
                .map_err(|_| shape::invalid("cursor is not one this tool returned"))
        })
        .transpose()?;
    // Access first: a campaign the caller cannot read is not_found with no partner data.
    service.campaign(&call.cx, &input.key).await?;
    let identify = holds(&call.cx, DataClass::CrmPii);
    loop {
        let page = PartnersService::list_partners(
            &service,
            &call.cx,
            &input.key,
            PartnerQuery {
                stage: input.stage,
                limit: Some(limit),
                after,
            },
        )
        .await?;
        let count = page.items.len();
        let items: Vec<Value> = page
            .items
            .iter()
            .map(|p| partner_view(p, identify))
            .collect();
        let next = page.next.map(|id| id.to_string());
        let value = json!({
            "items": items,
            "next_cursor": next,
            "truncated": next.is_some(),
            "identities_hidden": if identify { 0 } else { count },
        });
        if shape::chars(&value)? <= shape::BUDGET {
            return Ok(ToolOutput::ok(value));
        }
        if count <= 1 {
            return Err(shape::too_large());
        }
        limit = u32::try_from(count / 2).map_err(|_| shape::internal())?;
    }
}
