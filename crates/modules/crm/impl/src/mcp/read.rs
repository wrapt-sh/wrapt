//! Authorized CRM reads: the same service calls as REST, compacted and measured after JSON
//! escaping so a result never exceeds the budget.

use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use wrapt_core::{Ctx, ErrorCode, Timestamp, query::QueryRequest};
use wrapt_crm_api::{COMPANY, CrmService, DEAL, PersonRow, SignalQuery};
use wrapt_http::{ListQuery, query::QueryResult};
use wrapt_mcp_api::{ToolCall, ToolError, ToolOutput, untrusted};

use super::{
    BUDGET, Names,
    args::{GetCompany, Kind, Search, Timeline},
    chars, crm_error, failure, invalid, query_error, shrink,
};
use crate::{fields, repo, service::Service, signals::holds_revenue};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

fn parse<T: DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.args.clone())
        .map_err(|_| invalid("the arguments do not match the input schema"))
}

fn limit_of(limit: Option<u32>) -> Result<u32, ToolError> {
    let n = limit.unwrap_or(DEFAULT_LIMIT);
    if (1..=MAX_LIMIT).contains(&n) {
        Ok(n)
    } else {
        Err(invalid("limit must be between 1 and 100"))
    }
}

fn blank(text: Option<&String>) -> Option<&str> {
    text.map(|t| t.trim()).filter(|t| !t.is_empty())
}

/// The `q` DSL with the free text appended as one quoted token.
fn dsl(q: Option<&String>, text: Option<&String>) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(q) = blank(q) {
        parts.push(q.to_owned());
    }
    if let Some(text) = blank(text) {
        parts.push(format!(
            "\"{}\"",
            text.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

fn request(
    registry: &wrapt_http::query::FieldRegistry,
    q: Option<String>,
    limit: u32,
    cursor: Option<&String>,
) -> Result<QueryRequest, ToolError> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if let Some(q) = q {
        query.append_pair("q", &q);
    }
    query.append_pair("limit", &limit.to_string());
    if let Some(cursor) = cursor {
        query.append_pair("cursor", cursor);
    }
    ListQuery::parse(&query.finish())
        .and_then(|list| list.into_request(registry))
        .map_err(|e| query_error(&e))
}

fn flat<T>(result: QueryResult<T>) -> Result<wrapt_core::page::Page<T>, ToolError> {
    match result {
        QueryResult::Page(page) => Ok(page),
        QueryResult::Grouped(_) => Err(ToolError::new(ErrorCode::Internal, "internal error")),
    }
}

fn cursor_of<T>(page: &wrapt_core::page::Page<T>) -> Value {
    serde_json::to_value(&page.next_cursor).unwrap_or(Value::Null)
}

fn compact<T: Serialize>(row: &T, drop: &[&str]) -> Result<Value, ToolError> {
    let mut value = serde_json::to_value(row)
        .map_err(|_| ToolError::new(ErrorCode::Internal, "internal error"))?;
    if let Some(object) = value.as_object_mut() {
        for key in drop {
            object.remove(*key);
        }
    }
    Ok(value)
}

async fn company_row(
    names: &mut Names<'_>,
    row: &wrapt_crm_api::CompanyRow,
) -> Result<Value, ToolError> {
    let mut value = compact(row, &["id", "owner_id"])?;
    value["owner"] = names.owner(row.owner_id).await?;
    Ok(value)
}

async fn deal_row(
    names: &mut Names<'_>,
    card: &wrapt_crm_api::DealCard,
) -> Result<Value, ToolError> {
    let mut value = compact(card, &["id", "owner_id", "rank"])?;
    value["owner"] = names.owner(card.owner_id).await?;
    Ok(value)
}

fn person_row(row: &PersonRow) -> Result<Value, ToolError> {
    compact(row, &["id"])
}

fn envelope(items: &[Value], next_cursor: &Value) -> Value {
    let truncated = !next_cursor.is_null();
    json!({"items": items, "next_cursor": next_cursor, "truncated": truncated})
}

async fn list(s: &Service, cx: &Ctx, a: &Search, limit: u32) -> Result<Value, ToolError> {
    let q = dsl(a.q.as_ref(), a.text.as_ref());
    let mut names = Names::new(&s.deps.identity);
    match a.kind.unwrap_or(Kind::Company) {
        Kind::Company => {
            let req = request(fields::companies(), q, limit, a.cursor.as_ref())?;
            let page = flat(
                s.list_companies(cx, req, None)
                    .await
                    .map_err(|e| query_error(&e))?,
            )?;
            let mut items = Vec::with_capacity(page.items.len());
            for row in &page.items {
                items.push(company_row(&mut names, row).await?);
            }
            Ok(envelope(&items, &cursor_of(&page)))
        }
        Kind::Person => {
            let req = request(fields::people(), q, limit, a.cursor.as_ref())?;
            let page = flat(s.list_people(cx, req).await.map_err(|e| query_error(&e))?)?;
            let items = page
                .items
                .iter()
                .map(person_row)
                .collect::<Result<Vec<_>, _>>()?;
            Ok(envelope(&items, &cursor_of(&page)))
        }
        Kind::Deal => {
            let req = request(fields::deals(), q, limit, a.cursor.as_ref())?;
            let page = flat(s.list_deals(cx, req).await.map_err(|e| query_error(&e))?)?;
            let mut items = Vec::with_capacity(page.items.len());
            for card in &page.items {
                items.push(deal_row(&mut names, card).await?);
            }
            Ok(envelope(&items, &cursor_of(&page)))
        }
    }
}

async fn board(s: &Service, cx: &Ctx, a: &Search, limit: u32) -> Result<Value, ToolError> {
    let pipelines = CrmService::pipelines(s, cx).await.map_err(crm_error)?;
    let slug = pipelines
        .first()
        .map(|p| p.slug.clone())
        .ok_or_else(|| ToolError::new(ErrorCode::NotFound, "no pipeline"))?;
    let q = dsl(a.q.as_ref(), a.text.as_ref());
    let board = s
        .board_in(cx, &slug, q.as_deref(), Some(limit))
        .await
        .map_err(|e| query_error(&e))?;
    // The project's currency (the pipeline no longer stores one).
    let project = s.project(cx, false).await.map_err(crm_error)?;
    let currency = s.currencies().of(Some(project)).await.map_err(crm_error)?;
    let mut names = Names::new(&s.deps.identity);
    let mut stages = Vec::new();
    let mut more = false;
    for column in &board.stages {
        let mut cards = Vec::new();
        for card in &column.cards {
            cards.push(deal_row(&mut names, card).await?);
        }
        more |= column.next_cursor.is_some();
        stages.push(json!({
            "key": column.key, "name": column.name, "kind": column.kind, "count": column.count,
            "value_cents": column.value_cents,
            "total_cents": column.total_cents, "weighted_cents": column.weighted_cents,
            "one_time_cents": column.one_time_cents, "without_value": column.without_value,
            "cards": cards, "next_cursor": column.next_cursor,
        }));
    }
    Ok(json!({
        "items": [], "next_cursor": null, "truncated": more,
        "board": {
            "pipeline": board.pipeline.slug, "currency": currency,
            "pricing": board.pipeline.pricing, "stages": stages,
        },
    }))
}

async fn hints(s: &Service, cx: &Ctx) -> Result<Value, ToolError> {
    // Not through `pipelines`: its row-free check refuses a grant limited to named entities.
    let slug = s.first_pipeline_slug_for_hints(cx).await.map_err(failure)?;
    let hints = s.stage_hints_in(cx, &slug).await.map_err(failure)?;
    Ok(json!({"items": [], "next_cursor": null, "truncated": false, "stage_hints": hints}))
}

async fn resolution(s: &Service, cx: &Ctx, a: &Search) -> Result<Value, ToolError> {
    let email = blank(a.email.as_ref());
    let domain = blank(a.domain.as_ref());
    if email.is_some() && domain.is_some() {
        return Err(invalid("give either email or domain, not both"));
    }
    let found = CrmService::resolve(s, cx, email, domain)
        .await
        .map_err(crm_error)?;
    Ok(json!({
        "items": [], "next_cursor": null, "truncated": false,
        "resolution": {"company": found.company, "person": found.person, "rule": found.rule},
    }))
}

pub(super) async fn search(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let a: Search = parse(&call)?;
    let s = &s.in_project(a.project.clone());
    let cx = &call.cx;
    s.enabled(cx).map_err(crm_error)?;
    let limit = limit_of(a.limit)?;
    if blank(a.email.as_ref()).is_some() || blank(a.domain.as_ref()).is_some() {
        return Ok(ToolOutput::ok(resolution(s, cx, &a).await?));
    }
    let mut limit = limit;
    loop {
        let page = if a.view.as_deref() == Some("board") {
            board(s, cx, &a, limit).await?
        } else if a.view.as_deref() == Some("stage_hints") {
            hints(s, cx).await?
        } else {
            list(s, cx, &a, limit).await?
        };
        match shrink(limit, &page)? {
            None => return Ok(ToolOutput::ok(page)),
            Some(next) => limit = next,
        }
    }
}

/// A company key as given, or the company a domain resolves to.
pub(super) async fn company_key(s: &Service, cx: &Ctx, text: &str) -> Result<String, ToolError> {
    let text = text.trim();
    if repo::parse_key(COMPANY, text).is_some() {
        return Ok(text.to_owned());
    }
    if text.contains('@') || text.is_empty() {
        return Err(invalid("company is a key such as C-12 or a domain"));
    }
    let found = s
        .resolve_rest(cx, None, Some(text))
        .await
        .map_err(failure)?;
    found
        .company
        .map(|c| c.key)
        .ok_or_else(|| ToolError::new(ErrorCode::NotFound, "no company has that domain"))
}

/// The key of the deal named directly, or the open deal of the named company.
pub(super) async fn deal_key(
    s: &Service,
    cx: &Ctx,
    deal: Option<&String>,
    company: Option<&String>,
) -> Result<String, ToolError> {
    match (blank(deal), blank(company)) {
        (Some(deal), None) => {
            if repo::parse_key(DEAL, deal).is_none() {
                return Err(invalid("deal is a key such as D-40"));
            }
            Ok(deal.to_owned())
        }
        (None, Some(company)) => {
            let key = company_key(s, cx, company).await?;
            let company = s.get_company(cx, &key).await.map_err(failure)?;
            company
                .deal
                .map(|d| d.key)
                .ok_or_else(|| invalid("the company has no open deal; create one or name a deal"))
        }
        _ => Err(invalid("give exactly one of deal or company")),
    }
}

pub(super) async fn get_company(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let a: GetCompany = parse(&call)?;
    let s = &s.in_project(a.project.clone());
    let cx = &call.cx;
    s.enabled(cx).map_err(crm_error)?;
    let key = company_key(s, cx, &a.company).await?;
    let company = s.get_company(cx, &key).await.map_err(failure)?;
    let mut value = compact(&company, &["created_by", "updated_by", "owner_id"])?;
    value["owner"] = Names::new(&s.deps.identity).owner(company.owner_id).await?;
    // Open signals and revenue are per viewer: only what the caller may read (CC5 D9).
    let signals = s
        .list_signals(
            cx,
            SignalQuery {
                company: Some(key.clone()),
                limit: Some(5),
                ..SignalQuery::default()
            },
        )
        .await
        .map_err(failure)?;
    let mut open = Vec::with_capacity(signals.items.len());
    for signal in &signals.items {
        open.push(compact(
            signal,
            &["company", "acknowledged_at", "acknowledged_by"],
        )?);
    }
    value["open_signals"] = json!(open);
    if holds_revenue(cx.principal()) {
        let revenue = s.company_revenue_in(cx, &key).await.map_err(failure)?;
        value["revenue"] = serde_json::to_value(&revenue)
            .map_err(|_| ToolError::new(ErrorCode::Internal, "internal error"))?;
    }
    value["truncated"] = json!(false);
    if chars(&value) > BUDGET {
        value["truncated"] = json!(true);
        if let Some(object) = value.as_object_mut() {
            object.remove("fields");
        }
        for list in ["open_signals", "contacts", "deals"] {
            while chars(&value) > BUDGET {
                match value.get_mut(list).and_then(Value::as_array_mut) {
                    Some(items) if !items.is_empty() => {
                        items.pop();
                    }
                    _ => break,
                }
            }
        }
        if chars(&value) > BUDGET {
            return Err(super::too_large());
        }
    }
    Ok(ToolOutput::ok(value))
}

/// Meeting titles and summaries are externally authored: they travel as untrusted text.
fn wrap(item: &mut Value) {
    let kind = item["kind"].as_str().unwrap_or_default().to_owned();
    if !kind.starts_with("meeting.") {
        return;
    }
    let source = item["subject_ref"].as_str().unwrap_or("meeting").to_owned();
    for field in ["title", "summary"] {
        if let Some(text) = item["payload"][field].as_str().map(str::to_owned) {
            item["payload"][field] = untrusted::untrusted(&source, &text);
        }
    }
}

async fn timeline_page(
    s: &Service,
    cx: &Ctx,
    a: &Timeline,
    company: Option<&str>,
    since: Option<Timestamp>,
    limit: u32,
) -> Result<Value, ToolError> {
    let kinds = a.kinds.clone().unwrap_or_default();
    let page = match company {
        Some(key) => {
            s.company_timeline(cx, key, &kinds, a.cursor.as_deref(), Some(limit))
                .await
        }
        None => {
            s.timeline_since_in(cx, since, &kinds, a.cursor.as_deref(), Some(limit))
                .await
        }
    }
    .map_err(failure)?;
    let mut items = Vec::with_capacity(page.items.len());
    for item in &page.items {
        let mut value = serde_json::to_value(item)
            .map_err(|_| ToolError::new(ErrorCode::Internal, "internal error"))?;
        wrap(&mut value);
        items.push(value);
    }
    let truncated = page.next_cursor.is_some();
    Ok(json!({
        "items": items, "hidden_count": page.hidden_count,
        "next_cursor": page.next_cursor, "truncated": truncated,
    }))
}

/// Open deals whose next action is due before today.
async fn overdue(s: &Service, cx: &Ctx) -> Result<Vec<Value>, ToolError> {
    let req = request(
        fields::deals(),
        Some("next_action_due<today".to_owned()),
        20,
        None,
    )?;
    let page = flat(s.list_deals(cx, req).await.map_err(|e| query_error(&e))?)?;
    Ok(page
        .items
        .iter()
        .map(|c| {
            json!({
                "deal": c.deal, "company": c.company, "company_name": c.company_name,
                "stage": c.stage, "next_action": c.next_action,
            })
        })
        .collect())
}

pub(super) async fn timeline(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let a: Timeline = parse(&call)?;
    let cx = &call.cx;
    s.enabled(cx).map_err(crm_error)?;
    let mut limit = limit_of(a.limit)?;
    let since = blank(a.since.as_ref())
        .map(|t| {
            t.parse::<Timestamp>().map_err(|_| {
                invalid("since is an RFC 3339 instant, for example 2026-10-20T00:00:00Z")
            })
        })
        .transpose()?;
    let company = match blank(a.company.as_ref()) {
        Some(c) => Some(company_key(s, cx, c).await?),
        None => None,
    };
    let overdue = if company.is_none() && a.cursor.is_none() {
        Some(overdue(s, cx).await?)
    } else {
        None
    };
    loop {
        let mut page = timeline_page(s, cx, &a, company.as_deref(), since, limit).await?;
        if let Some(overdue) = &overdue {
            page["overdue_next_actions"] = json!(overdue);
        }
        match shrink(limit, &page)? {
            None => return Ok(ToolOutput::ok(page)),
            Some(next) => limit = next,
        }
    }
}
