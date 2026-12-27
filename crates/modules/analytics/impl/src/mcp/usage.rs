//! `product.account_usage` and `product.user_activity` (PRD-07 section 9, plan DT6 I1).
//!
//! Account usage is a breakdown by account name: events and active users per account, with no
//! person in the answer unless the caller asks for the email domains of the users and holds
//! `dc:analytics.pii`. A user's activity is the live feed of the last 24 hours filtered to one
//! product user id; it names a person, so the tool declares `dc:analytics.pii`.

use serde::Deserialize;
use serde_json::{Value, json};
use wrapt_analytics_api::{AdHocQuery, AdHocResult, QueryService};
use wrapt_core::ErrorCode;
use wrapt_mcp_api::{ToolCall, ToolError};

use super::{PII_HINT, shape};
use crate::service::Service;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct UsageArgs {
    namespace: Option<String>,
    /// An account name, as shown in `account.name`.
    account: Option<String>,
    /// One event or a list.
    event: Value,
    range: Value,
    limit: Option<u32>,
    #[serde(default)]
    include_users: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ActivityArgs {
    user_id: String,
    namespace: Option<String>,
    event: Option<String>,
    limit: Option<u32>,
}

fn invalid(message: &str) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
}

fn can_see_people(call: &ToolCall) -> bool {
    call.cx
        .principal()
        .data_classes
        .contains(wrapt_core::principal::DataClass::AnalyticsPii)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) async fn account_usage(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let args: UsageArgs =
        serde_json::from_value(call.args.clone()).map_err(|e| super::parse_error(&e))?;
    if args.include_users && !can_see_people(call) {
        return Err(ToolError::new(
            ErrorCode::Forbidden,
            "users per account need the analytics.pii data class",
        )
        .with_hint(PII_HINT));
    }
    let mut fields = vec!["account.name"];
    if args.include_users {
        fields.push("person.email_domain");
    }
    let event = args.event;
    let mut filters = vec![json!({"field": "account_id", "op": "is_set"})];
    if let Some(account) = &args.account {
        filters.push(json!({"field": "account.name", "op": "eq", "value": account}));
    }
    let query = |measure: Value| {
        json!({
            "kind": "breakdown", "fields": fields, "range": args.range,
            "namespace": args.namespace, "limit": args.limit, "filters": filters,
            "measure": {"id": "A", "event": event, "measure": measure},
        })
    };
    let mut rows: Vec<(std::collections::BTreeMap<String, String>, f64, u64)> = Vec::new();
    let mut meta = Value::Null;
    for (n, measure) in [
        json!({"type": "count"}),
        json!({"type": "unique", "unit": "user"}),
    ]
    .into_iter()
    .enumerate()
    {
        let parsed: AdHocQuery =
            serde_json::from_value(query(measure)).map_err(|e| super::parse_error(&e))?;
        let AdHocResult::Breakdown { rows: got, meta: m } =
            QueryService::query(service, &call.cx, parsed)
                .await
                .map_err(|e| shape::failure(&e))?
        else {
            return Err(shape::internal());
        };
        if n == 0 {
            meta = shape::result(&m)?;
            rows = got
                .into_iter()
                .map(|r| (r.values, r.value.unwrap_or(0.0), 0))
                .collect();
        } else {
            for row in got {
                if let Some(mine) = rows.iter_mut().find(|(values, ..)| *values == row.values) {
                    mine.2 = row.value.unwrap_or(0.0).max(0.0) as u64;
                }
            }
        }
    }
    let accounts: Vec<Value> = rows
        .into_iter()
        .map(|(values, events, users)| {
            let mut row = json!({
                "account": values.get("account.name").cloned().unwrap_or_default(),
                "events": events as u64,
                "active_users": users,
            });
            if let Some(domain) = values.get("person.email_domain") {
                row["email_domain"] = json!(domain);
            }
            row
        })
        .collect();
    Ok(json!({"accounts": accounts, "meta": meta}))
}

pub(super) async fn user_activity(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let args: ActivityArgs =
        serde_json::from_value(call.args.clone()).map_err(|e| super::parse_error(&e))?;
    if args.user_id.is_empty() || args.user_id.len() > 200 {
        return Err(invalid("user_id is 1 to 200 characters"));
    }
    if !can_see_people(call) {
        return Err(ToolError::new(
            ErrorCode::Forbidden,
            "a user's activity needs the analytics.pii data class",
        )
        .with_hint(PII_HINT));
    }
    let mut filters = vec![json!({"field": "user_id", "op": "eq", "value": args.user_id})];
    if let Some(event) = args.event {
        filters.push(json!({"field": "event", "op": "eq", "value": event}));
    }
    let query: AdHocQuery = serde_json::from_value(json!({
        "kind": "live", "filters": filters, "namespace": args.namespace, "limit": args.limit,
    }))
    .map_err(|e| super::parse_error(&e))?;
    let result = QueryService::query(service, &call.cx, query)
        .await
        .map_err(|e| shape::failure(&e))?;
    let mut out = shape::result(&result)?;
    out["window"] = json!("the last 24 hours");
    Ok(out)
}
