//! Authorized reads: the same service calls as REST, compacted and measured so a result never
//! exceeds the budget. People are shown by name.

use serde::de::DeserializeOwned;
use serde_json::{Map, Value, json};
use wrapt_ab_api::{
    AbService, Experiment, ExperimentSummary, Flag, FlagState, FlagsService, ListExperiments,
    ListFlags, ListView, PlanSample,
};
use wrapt_core::{ErrorCode, query::QueryRequest};
use wrapt_http::ListQuery;
use wrapt_mcp_api::{ToolCall, ToolError, ToolOutput};

use super::{BUDGET, Names, ab_error, chars, fit, invalid, query_error, shrink};
use crate::{fields, service::Service};

const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

pub(super) fn string<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn internal() -> ToolError {
    ToolError::new(ErrorCode::Internal, "internal error")
}

/// An object without its null members, as the DTOs' `default` fields expect.
pub(super) fn without_nulls(args: &Value, drop: &[&str]) -> Value {
    let mut map = Map::new();
    if let Some(object) = args.as_object() {
        for (k, v) in object {
            if !v.is_null() && !drop.contains(&k.as_str()) {
                map.insert(k.clone(), v.clone());
            }
        }
    }
    Value::Object(map)
}

pub(super) fn typed<T: DeserializeOwned>(value: Value) -> Result<T, ToolError> {
    serde_json::from_value(value).map_err(|e| invalid(format!("the arguments are invalid: {e}")))
}

fn quoted(text: &str) -> String {
    format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
}

/// The `q` DSL for the structured filters and the free text.
fn dsl(args: &Value) -> String {
    let mut parts = Vec::new();
    if let Some(statuses) = args.get("status").and_then(Value::as_array) {
        let list: Vec<&str> = statuses.iter().filter_map(Value::as_str).collect();
        if !list.is_empty() {
            parts.push(format!("status:{}", list.join(",")));
        }
    }
    for key in [
        "owner",
        "surface",
        "property",
        "metric",
        "decision",
        "origin_task",
    ] {
        if let Some(v) = string(args, key) {
            parts.push(format!("{key}:{}", quoted(v)));
        }
    }
    for key in ["has_alert", "needs_decision"] {
        if let Some(b) = args.get(key).and_then(Value::as_bool) {
            parts.push(format!("{key}:{b}"));
        }
    }
    if let Some(text) = string(args, "text") {
        parts.push(quoted(text));
    }
    parts.join(" ")
}

fn request(q: &str, limit: u32, cursor: Option<&str>) -> Result<QueryRequest, ToolError> {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if !q.is_empty() {
        query.append_pair("q", q);
    }
    query.append_pair("limit", &limit.to_string());
    if let Some(cursor) = cursor {
        query.append_pair("cursor", cursor);
    }
    ListQuery::parse(&query.finish())
        .and_then(|list| list.into_request(fields::experiments()))
        .map_err(|e| query_error(&e))
}

fn summary(row: &ExperimentSummary) -> Result<Value, ToolError> {
    let mut value = serde_json::to_value(row).map_err(|_| internal())?;
    if let Some(object) = value.as_object_mut() {
        object.remove("id");
        if let Some(owner) = object.get_mut("owner").and_then(Value::as_object_mut) {
            owner.remove("id");
        }
    }
    Ok(value)
}

pub(super) async fn search(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let args = &call.args;
    let mut limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIMIT, |n| u32::try_from(n).unwrap_or(MAX_LIMIT + 1));
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(invalid("limit must be between 1 and 100"));
    }
    let view = match string(args, "view") {
        Some(v) => {
            ListView::parse(v).ok_or_else(|| invalid("view is running, drafts, past or all"))?
        }
        None => ListView::All,
    };
    let q = dsl(args);
    let cursor = string(args, "cursor");
    loop {
        let query = request(&q, limit, cursor)?;
        let page = AbService::list(s, &call.cx, ListExperiments { view, query })
            .await
            .map_err(ab_error)?;
        let items = page
            .items
            .iter()
            .map(summary)
            .collect::<Result<Vec<_>, _>>()?;
        let next = serde_json::to_value(&page.next_cursor).unwrap_or(Value::Null);
        let body = json!({"items": items, "next_cursor": next, "truncated": !next.is_null()});
        if let Some(smaller) = shrink(limit, &body)? {
            limit = smaller;
            continue;
        }
        return Ok(ToolOutput::ok(body));
    }
}

async fn experiment_value(names: &mut Names<'_>, e: &Experiment) -> Result<Value, ToolError> {
    let mut value = serde_json::to_value(e).map_err(|_| internal())?;
    if let Some(object) = value.as_object_mut() {
        for key in ["id", "audience_id", "flag_id"] {
            object.remove(key);
        }
        if let Some(owner) = object.get_mut("owner").and_then(Value::as_object_mut) {
            owner.remove("id");
        }
        object.insert("approved_by".into(), names.person(e.approved_by).await?);
        if let Some(decision) = object.get_mut("decision").and_then(Value::as_object_mut) {
            if let Some(by) = decision
                .get_mut("decided_by")
                .and_then(Value::as_object_mut)
            {
                by.remove("id");
            }
            for key in ["decision_grade_snapshot_id", "latest_snapshot_id", "id"] {
                decision.remove(key);
            }
        }
    }
    Ok(value)
}

pub(super) async fn get_experiment(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let key = string(&call.args, "experiment").ok_or_else(|| invalid("experiment is required"))?;
    let e = AbService::get(s, &call.cx, key).await.map_err(ab_error)?;
    let mut names = Names::new(&s.deps.identity);
    let value = experiment_value(&mut names, &e).await?;
    Ok(ToolOutput::ok(fit(value)?))
}

pub(super) async fn get_results(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let key = string(&call.args, "experiment").ok_or_else(|| invalid("experiment is required"))?;
    let experiment = AbService::get(s, &call.cx, key).await.map_err(ab_error)?;
    let results = AbService::results(s, &call.cx, key)
        .await
        .map_err(ab_error)?;
    let mut value = serde_json::to_value(&results).map_err(|_| internal())?;
    if let Some(object) = value.as_object_mut() {
        object.insert("experiment".into(), json!(experiment.key));
        object.insert("status".into(), json!(experiment.status));
        object.insert("version".into(), json!(experiment.version));
        object.insert("phase".into(), json!(experiment.phase));
    }
    // The exposure series is the bulkiest part and the least useful to a reader of the numbers.
    if chars(&value) > BUDGET
        && let Some(series) = value.get_mut("series")
    {
        *series = json!([]);
        value["series_omitted"] = json!(true);
    }
    Ok(ToolOutput::ok(fit(value)?))
}

pub(super) async fn plan_sample(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let input: PlanSample = typed(without_nulls(&call.args, &[]))?;
    let plan = AbService::plan(s, &call.cx, input, None)
        .await
        .map_err(ab_error)?;
    let value = serde_json::to_value(plan).map_err(|_| internal())?;
    Ok(ToolOutput::ok(value))
}

async fn flag_value(
    names: &mut Names<'_>,
    flag: &Flag,
    environment: Option<&str>,
    brief: bool,
) -> Result<Value, ToolError> {
    let mut value = serde_json::to_value(flag).map_err(|_| internal())?;
    let owner = names.person(flag.owner_id).await?;
    if let Some(object) = value.as_object_mut() {
        object.remove("id");
        object.remove("owner_id");
        object.insert("owner".into(), owner);
        if brief {
            object.remove("environments");
        } else if let Some(Value::Array(environments)) = object.get_mut("environments") {
            if let Some(name) = environment {
                environments.retain(|e| e["environment"] == name);
            }
            for state in environments.iter_mut().filter_map(Value::as_object_mut) {
                let killed_by = flag
                    .environments
                    .iter()
                    .find(|e| state.get("environment") == Some(&json!(e.environment)))
                    .and_then(|e| e.killed_by);
                state.insert("killed_by".into(), names.person(killed_by).await?);
            }
        }
    }
    Ok(value)
}

pub(super) async fn get_flags(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let args = &call.args;
    let environment = string(args, "environment");
    let mut names = Names::new(&s.deps.identity);
    if let Some(key) = string(args, "flag") {
        let flag = FlagsService::get_flag(s, &call.cx, key)
            .await
            .map_err(ab_error)?;
        let value = flag_value(&mut names, &flag, environment, false).await?;
        return Ok(ToolOutput::ok(fit(value)?));
    }
    let state = match string(args, "state") {
        Some(v) => Some(FlagState::parse(v).ok_or_else(|| invalid("state is active or archived"))?),
        None => None,
    };
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_LIMIT, |n| u32::try_from(n).unwrap_or(MAX_LIMIT))
        .clamp(1, MAX_LIMIT);
    let limit = usize::try_from(limit).unwrap_or(20);
    let page = FlagsService::list_flags(
        s,
        &call.cx,
        ListFlags {
            state,
            q: string(args, "text").map(str::to_owned),
        },
    )
    .await
    .map_err(ab_error)?;
    let total = page.items.len();
    let mut items = Vec::new();
    for flag in page.items.iter().take(limit) {
        items.push(flag_value(&mut names, flag, environment, true).await?);
    }
    let body = json!({"items": items, "truncated": total > limit});
    Ok(ToolOutput::ok(fit(body)?))
}
