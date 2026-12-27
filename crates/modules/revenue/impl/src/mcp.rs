//! Revenue-owned MCP tools (plan DT7c D18, ADR-0012): the read toolset `revenue` over the same
//! read methods as REST, and the write toolset `revenue-write` with `revenue.propose_change`.
//! Outputs carry names and keys (a customer's name, a company as `{key, name}`); Stripe ids are
//! secondary detail. A customer's email appears only for callers holding `dc:crm.pii`, as in REST.
//! `dc:revenue` is declared on every tool, so the gateway hides the tools from callers without it;
//! a call that reaches a handler anyway answers `data_class_required` with a hint.

use std::sync::{Arc, OnceLock};

use schemars::{Schema, json_schema};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use wrapt_core::principal::DataClass;
use wrapt_core::{Ctx, ErrorCode, HasErrorCode};
use wrapt_mcp_api::{Access, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_revenue_api::{
    CohortQuery, CustomerQuery, MovementQuery, ReadQuery, RevenueError, RevenueReads,
};
use wrapt_shell_api::{GateOutcome, ProposalAcl, ProposalDraft, ProposalService, ShellError};

use crate::access::{Need, authorize};
use crate::consumer::LateRevenue;
use crate::proposals::Change;
use crate::service::Service;

/// Complete JSON results stay within this many characters.
pub(crate) const BUDGET: usize = 24_000;
const DEFAULT_LIMIT: u32 = 20;
const MAX_LIMIT: u32 = 100;

/// The proposal service of the shell, bound by the shell adapter; until then a proposal answers
/// `service_unavailable`.
#[derive(Clone, Default)]
pub struct LateGate(Arc<OnceLock<Arc<dyn ProposalService>>>);

impl std::fmt::Debug for LateGate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateGate")
            .field("filled", &self.0.get().is_some())
            .finish()
    }
}

impl LateGate {
    /// An empty cell.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Installs the proposal service once; returns whether this call installed it.
    pub fn set(&self, gate: Arc<dyn ProposalService>) -> bool {
        self.0.set(gate).is_ok()
    }

    /// The proposal service, once installed.
    #[must_use]
    pub fn get(&self) -> Option<&Arc<dyn ProposalService>> {
        self.0.get()
    }
}

fn unavailable() -> ToolError {
    ToolError::new(
        ErrorCode::ServiceUnavailable,
        "Revenue is not available yet",
    )
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
        .with_hint("fix the arguments and call again")
}

/// The answer an agent can act on; the message names the rule, never personal data.
pub(crate) fn revenue_error(error: &RevenueError) -> ToolError {
    let code = error.error_code();
    let hint = match error {
        RevenueError::DataClassRequired => {
            "data_class_required: the caller needs the dc:revenue data class; ask an admin to grant it"
                .to_owned()
        }
        RevenueError::NotPublished => {
            "revenue_unavailable: no build has been published yet; try again after the first build"
                .to_owned()
        }
        RevenueError::CurrenciesDiffer => {
            "currencies_differ: pass source with one source key".to_owned()
        }
        RevenueError::Invalid(errors) => errors
            .iter()
            .map(|e| format!("{}: {}", e.pointer, e.message))
            .collect::<Vec<_>>()
            .join("; "),
        other => format!("{}: see the message", other.reason()),
    };
    ToolError::new(code, error.to_string()).with_hint(hint)
}

pub(crate) fn chars(value: &Value) -> usize {
    serde_json::to_string(value).map_or(usize::MAX, |s| s.chars().count())
}

fn longest_array(value: &mut Value) -> Option<&mut Vec<Value>> {
    match value {
        Value::Array(items) => {
            // Look inside first: a nested array may be the longer one.
            let inner = items
                .iter()
                .enumerate()
                .filter_map(|(i, v)| deepest_len(v).map(|n| (i, n)))
                .max_by_key(|(_, n)| *n);
            let own = items.len();
            match inner {
                Some((i, n)) if n > own => longest_array(&mut items[i]),
                _ => Some(items),
            }
        }
        Value::Object(map) => {
            let best = map
                .iter()
                .filter_map(|(k, v)| deepest_len(v).map(|n| (k.clone(), n)))
                .max_by_key(|(_, n)| *n)?;
            longest_array(map.get_mut(&best.0)?)
        }
        _ => None,
    }
}

fn deepest_len(value: &Value) -> Option<usize> {
    match value {
        Value::Array(items) => Some(
            items
                .iter()
                .filter_map(deepest_len)
                .max()
                .unwrap_or(0)
                .max(items.len()),
        ),
        Value::Object(map) => map.values().filter_map(deepest_len).max(),
        _ => None,
    }
}

/// Halves the longest list until the result fits the budget; `truncated` says it happened.
fn fit(mut value: Value) -> Result<Value, ToolError> {
    let mut cut = false;
    while chars(&value) > BUDGET {
        let Some(items) = longest_array(&mut value).filter(|a| a.len() > 1) else {
            return Err(ToolError::new(
                ErrorCode::PayloadTooLarge,
                "the result exceeds the 24,000-character budget",
            )
            .with_hint("narrow the period or the filters"));
        };
        let keep = items.len() / 2;
        items.truncate(keep);
        cut = true;
    }
    if cut && let Some(object) = value.as_object_mut() {
        object.insert("truncated".into(), Value::Bool(true));
    }
    Ok(value)
}

fn parse<T: serde::de::DeserializeOwned>(call: &ToolCall) -> Result<T, ToolError> {
    serde_json::from_value(call.args.clone())
        .map_err(|e| invalid(format!("the arguments do not match the input schema: {e}")))
}

fn limit_of(limit: Option<u32>) -> Result<u32, ToolError> {
    let n = limit.unwrap_or(DEFAULT_LIMIT);
    if (1..=MAX_LIMIT).contains(&n) {
        Ok(n)
    } else {
        Err(invalid("limit must be between 1 and 100"))
    }
}

fn json_of<T: serde::Serialize>(value: &T) -> Result<Value, ToolError> {
    serde_json::to_value(value).map_err(|_| ToolError::new(ErrorCode::Internal, "internal error"))
}

// ------------------------------------------------------------------------------- reads

#[derive(Deserialize)]
struct Movements {
    #[serde(flatten)]
    query: MovementQuery,
    order: Option<String>,
}

#[derive(Deserialize)]
struct GetCustomer {
    source: Option<String>,
    customer_id: Option<String>,
    company: Option<String>,
}

fn company_key_ok(key: &str) -> bool {
    key.strip_prefix("C-")
        .is_some_and(|n| !n.is_empty() && n.len() <= 12 && n.chars().all(|c| c.is_ascii_digit()))
}

async fn get_summary(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let q: ReadQuery = parse(&call)?;
    let summary = s
        .summary(&call.cx, &q)
        .await
        .map_err(|e| revenue_error(&e))?;
    Ok(ToolOutput::ok(fit(json_of(&summary)?)?))
}

async fn list_movements(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let args: Movements = parse(&call)?;
    let mut q = args.query;
    q.limit = Some(limit_of(q.limit)?);
    let list = match args.order.as_deref() {
        None | Some("recent") => s.activities(&call.cx, &q).await,
        Some("largest") => s.largest_movements(&call.cx, &q).await,
        Some(_) => return Err(invalid("order is recent or largest")),
    }
    .map_err(|e| revenue_error(&e))?;
    Ok(ToolOutput::ok(fit(json_of(&list)?)?))
}

async fn get_cohorts(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let q: CohortQuery = parse(&call)?;
    let matrix = s
        .cohorts(&call.cx, &q)
        .await
        .map_err(|e| revenue_error(&e))?;
    Ok(ToolOutput::ok(fit(json_of(&matrix)?)?))
}

async fn get_cashflow(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let q: ReadQuery = parse(&call)?;
    let report = s
        .cashflow(&call.cx, &q)
        .await
        .map_err(|e| revenue_error(&e))?;
    Ok(ToolOutput::ok(fit(json_of(&report)?)?))
}

async fn search_customers(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let mut q: CustomerQuery = parse(&call)?;
    let mut limit = limit_of(q.limit)?;
    let mut truncated = false;
    // A page is rebuilt with fewer rows, never cut, so `next_cursor` follows the last row shown.
    for _ in 0..6 {
        q.limit = Some(limit);
        let list = s
            .customers(&call.cx, &q)
            .await
            .map_err(|e| revenue_error(&e))?;
        let mut value = json_of(&list)?;
        let size = chars(&value);
        if size <= BUDGET {
            if truncated && let Some(object) = value.as_object_mut() {
                object.insert("truncated".into(), Value::Bool(true));
            }
            return Ok(ToolOutput::ok(value));
        }
        if limit <= 1 {
            break;
        }
        truncated = true;
        let scaled = u64::from(limit) * (BUDGET as u64) * 9 / 10 / (size as u64).max(1);
        limit = u32::try_from(scaled).unwrap_or(1).clamp(1, limit - 1);
    }
    Err(ToolError::new(
        ErrorCode::PayloadTooLarge,
        "a page exceeds the 24,000-character budget",
    ))
}

async fn get_customer(s: &Service, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let args: GetCustomer = parse(&call)?;
    match (args.customer_id, args.company) {
        (Some(_), Some(_)) | (None, None) => Err(invalid(
            "give either source with customer_id, or company (a key such as C-12)",
        )),
        (Some(id), None) => {
            let source = args
                .source
                .ok_or_else(|| invalid("source is required with customer_id"))?;
            let detail = s
                .customer(&call.cx, &source, &id)
                .await
                .map_err(|e| revenue_error(&e))?;
            Ok(ToolOutput::ok(fit(json!({"customers": [detail]}))?))
        }
        (None, Some(key)) => {
            if !company_key_ok(&key) {
                return Err(invalid("company is a CRM company key such as C-12"));
            }
            by_company(s, &call.cx, args.source, &key).await
        }
    }
}

/// Every customer (any status) linked to the company, with its page.
async fn by_company(
    s: &Service,
    cx: &Ctx,
    source: Option<String>,
    key: &str,
) -> Result<ToolOutput, ToolError> {
    const MAX_PAGES: usize = 25;
    const MAX_CUSTOMERS: usize = 10;
    let mut found: Vec<(String, String, Option<Value>)> = Vec::new();
    let mut name = None;
    let mut cursor = None;
    for _ in 0..MAX_PAGES {
        let page = s
            .customers(
                cx,
                &CustomerQuery {
                    source: source.clone(),
                    status: Some("all".into()),
                    limit: Some(200),
                    cursor: cursor.clone(),
                    ..CustomerQuery::default()
                },
            )
            .await
            .map_err(|e| revenue_error(&e))?;
        for row in &page.items {
            if let Some(company) = row.customer.company.as_ref().filter(|c| c.key == key) {
                name.get_or_insert_with(|| company.name.clone());
                found.push((
                    row.customer.source.clone(),
                    row.customer.customer_id.clone(),
                    None,
                ));
            }
        }
        cursor = page.next_cursor;
        if cursor.is_none() || found.len() >= MAX_CUSTOMERS {
            break;
        }
    }
    let more = found.len() > MAX_CUSTOMERS;
    found.truncate(MAX_CUSTOMERS);
    let mut customers = Vec::with_capacity(found.len());
    for (source, id, _) in found {
        let detail = s
            .customer(cx, &source, &id)
            .await
            .map_err(|e| revenue_error(&e))?;
        customers.push(json_of(&detail)?);
    }
    let mut out = json!({
        "company": {"key": key, "name": name},
        "customers": customers,
    });
    if more {
        out["truncated"] = Value::Bool(true);
    }
    Ok(ToolOutput::ok(fit(out)?))
}

// ------------------------------------------------------------------------------- propose

fn held(outcome: &GateOutcome) -> Result<Value, ToolError> {
    let (status, key, settling) = match outcome {
        GateOutcome::Applied { key, .. } => ("applied", key, false),
        GateOutcome::Proposed(key) => ("proposed", key, false),
        GateOutcome::Pending(key) => ("proposed", key, true),
        GateOutcome::Recorded(key) => ("recorded", key, false),
        GateOutcome::Denied => {
            return Err(ToolError::new(
                ErrorCode::Forbidden,
                "the grant does not allow this change",
            ));
        }
    };
    let mut value = json!({"status": status, "proposal": key});
    if status == "proposed" {
        value["review_url"] = json!(format!("/review/{key}"));
    }
    if settling {
        value["settling"] = Value::Bool(true);
    }
    Ok(value)
}

fn shell_error(error: &ShellError) -> ToolError {
    match error {
        ShellError::Invalid(message) => invalid(message.clone()),
        ShellError::IdempotencyKeyReused => ToolError::new(
            ErrorCode::IdempotencyKeyReused,
            "the idempotency_key was used with a different request",
        )
        .with_hint("use a fresh idempotency_key for a different change"),
        other => ToolError::new(other.error_code(), other.to_string()),
    }
}

async fn propose_change(
    s: &Service,
    gate: &LateGate,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let cx = &call.cx;
    authorize(cx.principal(), Need::Write).map_err(|e| revenue_error(&e))?;
    if !s.enabled(cx) {
        return Err(revenue_error(&RevenueError::Disabled));
    }
    let args = call.args.as_object().cloned().unwrap_or_default();
    let key = args
        .get("idempotency_key")
        .and_then(Value::as_str)
        .filter(|k| !k.is_empty())
        .ok_or_else(|| invalid("idempotency_key is required"))?
        .to_owned();
    let (kind, change) = Change::from_tool(&args).map_err(|e| revenue_error(&e))?;
    let payload = change.payload();
    let gate = gate.get().ok_or_else(unavailable)?;
    let draft = ProposalDraft {
        kind: kind.to_owned(),
        target_ref: None,
        payload,
        rationale_md: args
            .get("reason")
            .and_then(Value::as_str)
            .map(str::to_owned),
        sources: Vec::new(),
        confidence: args.get("confidence").and_then(Value::as_f64),
        source_ref: None,
        reviewers: Vec::new(),
        idempotency_key: key,
        test: false,
        acl: Some(ProposalAcl {
            visibility: wrapt_authz::Visibility::Org,
            acl_principals: Vec::new(),
            data_class: Some(DataClass::Revenue),
        }),
        // A person reviews every revenue change, whatever the grant says.
        review_required: true,
        project: None,
    };
    let outcome = gate.gate(cx, draft).await.map_err(|e| shell_error(&e))?;
    Ok(ToolOutput::ok(held(&outcome)?))
}

// ------------------------------------------------------------------------------- registry

#[derive(Clone, Copy)]
enum Tool {
    GetSummary,
    ListMovements,
    GetCohorts,
    GetCashflow,
    SearchCustomers,
    GetCustomer,
    ProposeChange,
}

impl Tool {
    const ALL: [Self; 7] = [
        Self::GetSummary,
        Self::ListMovements,
        Self::GetCohorts,
        Self::GetCashflow,
        Self::SearchCustomers,
        Self::GetCustomer,
        Self::ProposeChange,
    ];

    const fn name(self) -> &'static str {
        match self {
            Self::GetSummary => "revenue.get_summary",
            Self::ListMovements => "revenue.list_movements",
            Self::GetCohorts => "revenue.get_cohorts",
            Self::GetCashflow => "revenue.get_cashflow",
            Self::SearchCustomers => "revenue.search_customers",
            Self::GetCustomer => "revenue.get_customer",
            Self::ProposeChange => "revenue.propose_change",
        }
    }
}

async fn run(
    late: &LateRevenue,
    gate: &LateGate,
    tool: Tool,
    call: ToolCall,
) -> Result<ToolOutput, ToolError> {
    let deps = late.get().ok_or_else(unavailable)?;
    let s = crate::service(deps.clone());
    match tool {
        Tool::GetSummary => get_summary(&s, call).await,
        Tool::ListMovements => list_movements(&s, call).await,
        Tool::GetCohorts => get_cohorts(&s, call).await,
        Tool::GetCashflow => get_cashflow(&s, call).await,
        Tool::SearchCustomers => search_customers(&s, call).await,
        Tool::GetCustomer => get_customer(&s, call).await,
        Tool::ProposeChange => propose_change(&s, gate, call).await,
    }
}

type Definition = (&'static str, &'static str, fn() -> Schema, fn() -> Schema);

fn definition(tool: Tool) -> Definition {
    match tool {
        Tool::GetSummary => (
            "Revenue summary",
            "revenue, mrr, arr, summary, churn, retention, nrr, arpa, tiles, subscriptions, stripe. The headline figures for a period (MRR, ARR, net new MRR, gross MRR churn, net revenue retention, ARPA, seats) with their definitions, the MRR and movement series, the largest wins and the cash windows. Money is in minor units of the stated currency; rates are in basis points. Default: the current month of the only source. Needs the dc:revenue class. Complete JSON stays within 24,000 characters.",
            summary_input,
            object_output,
        ),
        Tool::ListMovements => (
            "List MRR movements",
            "movements, new, expansion, contraction, churn, reactivation, mrr changes, activity, largest. MRR movements in a period, newest first (order recent, with before and after) or the largest first (order largest). Filter by kind or by customer id. Customers are named; an override-driven movement says so. limit defaults to 20, maximum 100. Needs the dc:revenue class.",
            movements_input,
            object_output,
        ),
        Tool::GetCohorts => (
            "Revenue cohorts",
            "cohorts, retention, revenue retention, logo retention, signup month. The retention matrix by first-paying period, by revenue (default) or by customers (logo). Needs the dc:revenue class.",
            cohorts_input,
            object_output,
        ),
        Tool::GetCashflow => (
            "Cash flow",
            "cash flow, payments, refunds, fees, prepayments, net cash, windows. Cash received in fixed windows (gross, refunds, fees, net), a daily split and the prepayments table. Needs the dc:revenue class.",
            cashflow_input,
            object_output,
        ),
        Tool::SearchCustomers => (
            "Search revenue customers",
            "customers, search, find, plan, mrr, seats, status, mapped, unmapped, stripe. Lists paying customers (status active by default) by MRR with plan, seats, interval and the CRM company when mapped, filtered by name text, plan, status, MRR or seats range, or mapped. Emails need the dc:crm.pii class. limit defaults to 20, maximum 100; follow next_cursor with the same query. Needs the dc:revenue class.",
            search_input,
            list_output,
        ),
        Tool::GetCustomer => (
            "Get revenue customer",
            "customer, account, company, mrr history, subscriptions, invoices, payments, refunds, movements, link. One customer's page by source and customer id, or every customer of a CRM company by its key (C-12): MRR history, subscriptions with seats, movements, invoices, payments, refunds and the mapping. Needs the dc:revenue class.",
            customer_input,
            object_output,
        ),
        Tool::ProposeChange => (
            "Propose a revenue change",
            "propose, mapping, link customer, company, account, mrr override, correct mrr, evidence, review. Proposes one change for human review (PC-n), whatever the grant: kind mapping links a Stripe customer to an account (namespace:id) and/or a CRM company key, with evidence text; kind mrr_override sets a subscription's MRR (amount in minor units, currency, effective_from and optional effective_to) with a reason. Never applied directly. Needs revenue:write and the dc:revenue class. Reuse idempotency_key only with the identical request.",
            propose_input,
            propose_output,
        ),
    }
}

fn spec(late: &LateRevenue, gate: &LateGate, tool: Tool) -> ToolSpec {
    let (title, description, input, output) = definition(tool);
    let write = matches!(tool, Tool::ProposeChange);
    let (late, gate) = (late.clone(), gate.clone());
    ToolSpec {
        name: tool.name(),
        title,
        description,
        toolset: if write {
            Toolset::RevenueWrite
        } else {
            Toolset::Revenue
        },
        access: if write { Access::Write } else { Access::Read },
        scopes: if write {
            &["revenue:write", "dc:revenue"]
        } else {
            &["revenue:read", "dc:revenue"]
        },
        data_classes: &[],
        external_channel: false,
        untrusted_output: true,
        run_scoped: false,
        input,
        output,
        always_load: false,
        expensive: false,
        handler: Arc::new(move |call| {
            let (late, gate) = (late.clone(), gate.clone());
            Box::pin(async move { run(&late, &gate, tool, call).await })
        }),
    }
}

/// The Revenue toolsets (`revenue`, `revenue-write`) over the late-bound dependencies the
/// composition root fills; until then every call answers `service_unavailable`.
#[must_use]
#[allow(clippy::needless_pass_by_value)] // the same shape as the other modules' tool builders
pub fn mcp_tools(late: LateRevenue, gate: LateGate) -> Vec<ToolSpec> {
    Tool::ALL
        .into_iter()
        .map(|t| spec(&late, &gate, t))
        .collect()
}

// ------------------------------------------------------------------------------- schemas

const SOURCE: &str = "A source key such as `default`; default: the only source. all adds every source when they share a currency.";
const DATE: &str = "A date, YYYY-MM-DD, in the reporting timezone.";

fn summary_input() -> Schema {
    json_schema!({"type":"object","properties":{
        "source":{"type":["string","null"],"maxLength":100,"description":SOURCE},
        "from":{"type":["string","null"],"description":DATE},
        "to":{"type":["string","null"],"description":DATE},
        "granularity":{"enum":["day","week","month","quarter","year",null],"description":"The series bucket; default month."}
    },"additionalProperties":false})
}

fn movements_input() -> Schema {
    json_schema!({"type":"object","properties":{
        "source":{"type":["string","null"],"maxLength":100,"description":SOURCE},
        "from":{"type":["string","null"],"description":DATE},
        "to":{"type":["string","null"],"description":DATE},
        "kind":{"enum":["new","expansion","contraction","churn","reactivation",null],"description":"Only this kind."},
        "customer":{"type":["string","null"],"maxLength":200,"description":"Only this customer id."},
        "order":{"enum":["recent","largest",null],"description":"recent (default) or largest first."},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20}
    },"additionalProperties":false})
}

fn cohorts_input() -> Schema {
    json_schema!({"type":"object","properties":{
        "source":{"type":["string","null"],"maxLength":100,"description":SOURCE},
        "period":{"enum":["week","month","quarter","year",null],"description":"Cohort size; default month."},
        "mode":{"enum":["revenue","logo",null],"description":"revenue (default) or logo retention."}
    },"additionalProperties":false})
}

fn cashflow_input() -> Schema {
    json_schema!({"type":"object","properties":{
        "source":{"type":["string","null"],"maxLength":100,"description":SOURCE}
    },"additionalProperties":false})
}

fn search_input() -> Schema {
    json_schema!({"type":"object","properties":{
        "source":{"type":["string","null"],"maxLength":100,"description":SOURCE},
        "q":{"type":["string","null"],"maxLength":200,"description":"Free text matched against customer names."},
        "plan":{"type":["string","null"],"maxLength":200},
        "interval":{"enum":["month","quarter","year",null]},
        "status":{"enum":["active","paying","past_due","churned","all",null],"description":"Default active."},
        "mrr_min":{"type":["integer","null"],"minimum":0,"description":"Minor units."},
        "mrr_max":{"type":["integer","null"],"minimum":0,"description":"Minor units."},
        "seats_min":{"type":["integer","null"],"minimum":0},
        "seats_max":{"type":["integer","null"],"minimum":0},
        "mapped":{"type":["boolean","null"],"description":"Only customers with (true) or without (false) a CRM company."},
        "limit":{"type":["integer","null"],"minimum":1,"maximum":100,"default":20},
        "cursor":{"type":["string","null"],"minLength":1,"maxLength":16384,"description":"The preceding next_cursor, with the same query."}
    },"additionalProperties":false})
}

fn customer_input() -> Schema {
    json_schema!({"type":"object","properties":{
        "source":{"type":["string","null"],"maxLength":100,"description":"Required with customer_id; with company it limits the search to one source."},
        "customer_id":{"type":["string","null"],"maxLength":200,"description":"The Stripe customer id, from a search result."},
        "company":{"type":["string","null"],"maxLength":20,"description":"A CRM company key such as C-12: every customer linked to it."}
    },"additionalProperties":false})
}

fn propose_input() -> Schema {
    let mut properties = Map::new();
    let fields = json!({
        "kind":{"enum":["mapping","mrr_override"],"description":"mapping links a Stripe customer; mrr_override sets a subscription's MRR."},
        "source":{"type":["string","null"],"maxLength":100,"description":"The source key."},
        "customer_id":{"type":["string","null"],"maxLength":200,"description":"mapping: the Stripe customer id."},
        "account_ref":{"type":["string","null"],"maxLength":240,"description":"mapping: namespace:account_id."},
        "company_key":{"type":["string","null"],"maxLength":20,"description":"mapping: a CRM company key such as C-12."},
        "evidence":{"type":["string","null"],"maxLength":1900,"description":"mapping: why this link is right (required). mrr_override: optional source of the amount."},
        "subscription_id":{"type":["string","null"],"maxLength":200,"description":"mrr_override: the Stripe subscription id."},
        "mrr_cents":{"type":["integer","null"],"minimum":0,"description":"mrr_override: MRR in minor units."},
        "currency":{"type":["string","null"],"minLength":3,"maxLength":3,"description":"mrr_override: default the source's currency."},
        "effective_from":{"type":["string","null"],"format":"date-time","description":"mrr_override: RFC 3339."},
        "effective_to":{"type":["string","null"],"format":"date-time","description":"mrr_override: optional end, RFC 3339."},
        "idempotency_key":{"type":"string","minLength":1,"maxLength":200,"description":"Reuse only for the identical request; a replay returns the first result."},
        "reason":{"type":["string","null"],"maxLength":500,"description":"Why, shown to the reviewer. Required for mrr_override."},
        "confidence":{"type":["number","null"],"minimum":0,"maximum":1}
    });
    if let Value::Object(fields) = fields {
        properties = fields;
    }
    let mut schema = json_schema!({"type":"object","additionalProperties":false});
    schema.insert("properties".into(), Value::Object(properties));
    schema.insert("required".into(), json!(["kind", "idempotency_key"]));
    schema
}

fn object_output() -> Schema {
    json_schema!({"type":"object","properties":{"truncated":{"type":"boolean"}}})
}

fn list_output() -> Schema {
    json_schema!({"type":"object","properties":{
        "items":{"type":"array","items":{"type":"object"}},
        "next_cursor":{"type":["string","null"]},
        "truncated":{"type":"boolean"}
    },"required":["items"]})
}

fn propose_output() -> Schema {
    json_schema!({"type":"object","properties":{
        "status":{"enum":["applied","proposed","recorded"]},
        "proposal":{"type":"string"},"review_url":{"type":"string"},"settling":{"type":"boolean"}
    },"required":["status"]})
}
