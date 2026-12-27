//! The `product` MCP toolsets (DT4b B5, plan D12, D15, ADR-0012, ADR-0065): five read tools
//! over the same service and authorization as the REST routes. Inputs are the typed query model
//! of the api crate (D12); outputs carry names and keys, never raw ids (owners are shown as
//! handle and name, the ClickHouse `query_id` is dropped). Failures that come from a missing data
//! class answer with the ADR-0012 hint. Dimension values (countries, paths, campaigns) come from
//! visitors, so the tools are marked as carrying externally authored text.

mod describe;
mod impact;
mod shape;
mod usage;
mod write;

use std::sync::{Arc, OnceLock};

use schemars::{Schema, json_schema};
use serde_json::{Value, json};
use wrapt_analytics_api::{
    AdHocQuery, AnalyticsError, CatalogService, MetricQueryRequest, QueryService,
};
use wrapt_core::ErrorCode;
use wrapt_mcp_api::{Access, ToolCall, ToolError, ToolOutput, ToolSpec, Toolset};
use wrapt_shell_api::ProposalService;

use crate::service::Service;

/// The service the tools run on, filled by a job factory in every process role; tools answer
/// `service_unavailable` until then. The proposal gate (`product.propose_event`) and the C8
/// handler's service share the cell.
#[derive(Clone, Default)]
pub struct LateProductTools {
    service: Arc<OnceLock<Service>>,
    pub(crate) gate: Arc<OnceLock<Arc<dyn ProposalService>>>,
}

impl std::fmt::Debug for LateProductTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LateProductTools")
            .field("filled", &self.service.get().is_some())
            .field("gate", &self.gate.get().is_some())
            .finish()
    }
}

impl LateProductTools {
    /// An empty cell.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Supplies the service. The first value wins.
    pub fn set(&self, service: Service) -> bool {
        self.service.set(service).is_ok()
    }

    /// Supplies the shell's proposal gate. The first value wins.
    pub fn set_gate(&self, gate: Arc<dyn ProposalService>) -> bool {
        self.gate.set(gate).is_ok()
    }

    pub(crate) fn service(&self) -> Option<&Service> {
        self.service.get()
    }
}

#[derive(Clone, Copy)]
enum Tool {
    Query,
    QueryMetric,
    Funnel,
    Retention,
    Describe,
    Impact,
    AccountUsage,
    UserActivity,
    CreateAnnotation,
    ProposeEvent,
}

/// Fields whose values name people; using one needs `dc:analytics.pii`.
const PII_FIELDS: &[&str] = &["person.email_domain", "user_id"];

const PII_HINT: &str = "requires `dc:analytics.pii`; ask the thread owner";

fn parse_error(error: &serde_json::Error) -> ToolError {
    ToolError::new(
        ErrorCode::ValidationFailed,
        format!("the arguments do not match the input schema: {error}"),
    )
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorCode::ValidationFailed, message)
}

/// Whether `value` names a personal field as a filter field, breakdown, segment or field.
fn uses_pii_field(value: &Value) -> bool {
    match value {
        Value::Object(map) => map.iter().any(|(key, inner)| {
            let names = matches!(key.as_str(), "field" | "fields" | "breakdown" | "segments");
            (names && mentions(inner)) || uses_pii_field(inner)
        }),
        Value::Array(items) => items.iter().any(uses_pii_field),
        _ => false,
    }
}

fn mentions(value: &Value) -> bool {
    match value {
        Value::String(text) => PII_FIELDS.contains(&text.as_str()),
        Value::Array(items) => items.iter().any(mentions),
        _ => false,
    }
}

/// An ad hoc query of `kind` from the tool arguments.
fn ad_hoc(cx_pii: bool, kind: &str, args: &Value) -> Result<AdHocQuery, ToolError> {
    let Value::Object(map) = args else {
        return Err(invalid("the arguments must be an object"));
    };
    if let Some(given) = map.get("kind").and_then(Value::as_str)
        && given != kind
    {
        let tool = match given {
            "funnel" => "product.funnel",
            "retention" => "product.retention",
            _ => "product.query",
        };
        return Err(invalid(format!("kind `{given}` belongs to {tool}")));
    }
    // Drop-off lists are not gated here: the service returns account ids to any caller and, for
    // users and visitors without the class, the total and a note but no ids.
    if !cx_pii && uses_pii_field(args) {
        return Err(ToolError::new(
            ErrorCode::Forbidden,
            "personal fields need the analytics.pii data class",
        )
        .with_hint(PII_HINT));
    }
    let mut tagged = map.clone();
    tagged.insert("kind".to_owned(), json!(kind));
    serde_json::from_value(Value::Object(tagged)).map_err(|e| parse_error(&e))
}

async fn run(late: &LateProductTools, tool: Tool, call: ToolCall) -> Result<ToolOutput, ToolError> {
    let service = late.service().ok_or_else(shape::unavailable)?;
    let cx = &call.cx;
    let pii = cx
        .principal()
        .data_classes
        .contains(wrapt_core::principal::DataClass::AnalyticsPii);
    let value = match tool {
        Tool::Query => {
            let kind = call.args.get("kind").and_then(Value::as_str).unwrap_or("");
            if !matches!(kind, "trend" | "breakdown") {
                return Err(invalid("kind must be `trend` or `breakdown`"));
            }
            let query = ad_hoc(pii, kind, &call.args)?;
            let result = QueryService::query(service, cx, query)
                .await
                .map_err(|e| shape::failure(&e))?;
            shape::result(&result)?
        }
        Tool::Funnel | Tool::Retention => {
            let kind = if matches!(tool, Tool::Funnel) {
                "funnel"
            } else {
                "retention"
            };
            let query = ad_hoc(pii, kind, &call.args)?;
            let result = QueryService::query(service, cx, query)
                .await
                .map_err(|e| shape::failure(&e))?;
            shape::result(&result)?
        }
        Tool::QueryMetric => query_metric(service, &call).await?,
        Tool::Describe => describe::run(service, &call).await?,
        Tool::Impact => impact::run(service, &call).await?,
        Tool::AccountUsage => usage::account_usage(service, &call).await?,
        Tool::UserActivity => usage::user_activity(service, &call).await?,
        Tool::CreateAnnotation => write::create_annotation(service, &call).await?,
        Tool::ProposeEvent => write::propose_event(late, &call).await?,
    };
    Ok(ToolOutput::ok(value))
}

async fn query_metric(service: &Service, call: &ToolCall) -> Result<Value, ToolError> {
    let Value::Object(map) = &call.args else {
        return Err(invalid("the arguments must be an object"));
    };
    let key = map
        .get("key")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("key is required, such as MET-7"))?
        .to_owned();
    let mut rest = map.clone();
    rest.remove("key");
    let request: MetricQueryRequest =
        serde_json::from_value(Value::Object(rest)).map_err(|e| parse_error(&e))?;
    if !call
        .cx
        .principal()
        .data_classes
        .contains(wrapt_core::principal::DataClass::AnalyticsPii)
        && uses_pii_field(&json!({"segments": request.segments, "filters": request.filters}))
    {
        return Err(ToolError::new(
            ErrorCode::Forbidden,
            "personal fields need the analytics.pii data class",
        )
        .with_hint(PII_HINT));
    }
    let response = match QueryService::query_metric(service, &call.cx, &key, request).await {
        Ok(response) => response,
        Err(AnalyticsError::Forbidden) => {
            let hint = service.revenue_hint(&call.cx, &key).await;
            return Err(shape::forbidden(hint));
        }
        Err(other) => return Err(shape::failure(&other)),
    };
    let mut value = shape::result(&response)?;
    if let Ok(view) = CatalogService::get(service, &call.cx, &key).await {
        value["metric"] = json!({
            "key": view.key, "name": view.name, "namespace": view.namespace,
            "source": view.source, "status": view.status,
            "certified_version": view.certified_version,
        });
    }
    Ok(value)
}

fn object(properties: &Value, required: &[&str]) -> Schema {
    json_schema!({"type": "object", "properties": properties, "required": required})
}

fn any_object() -> Schema {
    json_schema!({"type": "object"})
}

fn query_input() -> Schema {
    object(
        &json!({"kind": {"enum": ["trend", "breakdown"]}}),
        &["kind"],
    )
}

fn metric_input() -> Schema {
    object(
        &json!({"key": {"type": "string", "pattern": "^MET-[0-9]+$"}, "range": {"type": "object"}}),
        &["key", "range"],
    )
}

fn funnel_input() -> Schema {
    object(
        &json!({"steps": {"type": "array"}, "window": {"type": "string"},
                "unit": {"enum": ["user", "account", "visitor"]},
                "order": {"enum": ["ordered", "strict", "any_order"]},
                "range": {"type": "object"}}),
        &["steps", "window", "unit", "order", "range"],
    )
}

fn retention_input() -> Schema {
    object(
        &json!({"return": {}, "period": {"enum": ["day", "week", "month"]},
                "periods": {"type": "integer", "minimum": 1, "maximum": 24},
                "mode": {"enum": ["bounded", "unbounded"]},
                "unit": {"enum": ["user", "account"]}, "range": {"type": "object"}}),
        &["return", "period", "periods", "mode", "unit", "range"],
    )
}

fn describe_input() -> Schema {
    object(
        &json!({"kind": {"enum": ["events", "metrics", "metric", "schema"]},
                "key": {"type": "string"}, "namespace": {"type": "string"},
                "property": {"type": "string"}, "q": {"type": "string"},
                "source": {"enum": ["product", "web", "revenue"]},
                "status": {"enum": ["draft", "certified", "deprecated"]},
                "tag": {"type": "string"}, "cursor": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100}}),
        &["kind"],
    )
}

fn impact_input() -> Schema {
    object(
        &json!({"annotation_id": {"type": "string"}, "metric_key": {"type": "string", "pattern": "^MET-[0-9]+$"},
                "metric_keys": {"type": "array", "items": {"type": "string"}, "maxItems": 20},
                "namespace": {"type": "string"},
                "from": {"type": "string", "format": "date-time"},
                "to": {"type": "string", "format": "date-time"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 50}}),
        &[],
    )
}

fn account_usage_input() -> Schema {
    object(
        &json!({"namespace": {"type": "string"}, "account": {"type": "string"},
                "event": {}, "range": {"type": "object"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 1000},
                "include_users": {"type": "boolean"}}),
        &["range", "event"],
    )
}

fn user_activity_input() -> Schema {
    object(
        &json!({"user_id": {"type": "string", "maxLength": 200}, "namespace": {"type": "string"},
                "event": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": 100}}),
        &["user_id"],
    )
}

fn annotation_input() -> Schema {
    object(
        &json!({"kind": {"type": "string"}, "label": {"type": "string", "maxLength": 200},
                "at": {"type": "string", "format": "date-time"},
                "ends_at": {"type": "string", "format": "date-time"},
                "namespace": {"type": "string"}, "ref": {"type": "string", "maxLength": 300},
                "scope": {"type": "object"}, "idempotency_key": {"type": "string"},
                "reason": {"type": "string"}, "confidence": {"type": "number", "minimum": 0, "maximum": 1}}),
        &["kind", "label", "at", "idempotency_key"],
    )
}

fn event_input() -> Schema {
    object(
        &json!({"namespace": {"type": "string"}, "name": {"type": "string", "maxLength": 64},
                "description": {"type": "string"},
                "source": {"enum": ["any", "web", "app", "server", "cli", "import"]},
                "task": {"type": "string", "pattern": "^T-[0-9]+$"},
                "owner": {"type": "string"},
                "properties": {"type": "array", "maxItems": 100},
                "reason": {"type": "string"}, "confidence": {"type": "number", "minimum": 0, "maximum": 1},
                "idempotency_key": {"type": "string"}}),
        &["namespace", "name", "idempotency_key"],
    )
}

type Definition = (&'static str, &'static str, &'static str, fn() -> Schema);

fn spec(late: LateProductTools, tool: Tool) -> ToolSpec {
    let (name, title, description, input): Definition = match tool {
        Tool::Query => (
            "product.query",
            "Query events (trend or breakdown)",
            "product analytics, trend, breakdown, events over time, explorer. Ad hoc query over product or web events. kind=trend: series [{id A-F, event (name or {any_of}), measure {type count|unique|sum|mean, unit, property}, filters}], grain hour|day|week|month, range {from,to} or {last:\"30d\"}, optional formula, breakdown (up to 2 fields), compare, namespace. kind=breakdown: measure (one series definition), fields (1-2), range, limit up to 1000. Filters are {field, op, value}. Rows and points carry names; personal fields need dc:analytics.pii. Funnels and retention have their own tools. Complete JSON fits 24,000 characters.",
            query_input,
        ),
        Tool::QueryMetric => (
            "product.query_metric",
            "Query a catalog metric",
            "metric, catalog, series, kpi, certified metric, product analytics. The series of one catalog metric by key (MET-7): the certified version unless version pins another. Arguments: key, range {from,to} or {last}, optional grain, segments (up to 2 fields), filters, compare, timezone, explain. Points give t, value, numerator, denominator, units and complete; meta gives version, freshness, direction, format and definition changes. Revenue metrics need dc:revenue. Find keys with product.describe kind=metrics.",
            metric_input,
        ),
        Tool::Funnel => (
            "product.funnel",
            "Funnel",
            "funnel, conversion, drop-off, steps, product analytics. A funnel of 2-10 steps [{event, filters}] within a window (1m to 90d) for unit user|account|visitor, order ordered|strict|any_order, entry range {from,to} or {last}, optional breakdown by a step-1 field, filters, namespace. Returns counts per step with conversion from the previous and from the first step. dropoff {step, limit} lists the units that stopped at a step: account ids are open, ids of users and visitors need dc:analytics.pii (without it the answer has the total and a note). Complete JSON fits 24,000 characters.",
            funnel_input,
        ),
        Tool::Retention => (
            "product.retention",
            "Retention",
            "retention, cohorts, return, churn, product analytics. Cohort by period retention: cohort event (default account_created), return event ({event}, {any_event:true} or {metric:\"MET-7\"}), period day|week|month, periods 1-24, mode bounded|unbounded, unit user|account, range, optional breakdown, filters, namespace. Returns one row per cohort with the cohort size and the returning units per offset. Complete JSON fits 24,000 characters.",
            retention_input,
        ),
        Tool::Describe => (
            "product.describe",
            "Describe product analytics",
            "describe, catalog, schema, events, metrics, dimensions, discover, product analytics. kind=events: event names seen in the last 7 days with counts (namespace, property filters). kind=metrics: the metric catalog (q, namespace, source, status, tag, limit, cursor). kind=metric: one metric by key with its definition, sentence, certification state and what uses it. kind=schema: the fields usable in filters and breakdowns. Owners are shown by handle and name.",
            describe_input,
        ),
        Tool::Impact => (
            "product.impact",
            "Impact of changes",
            "impact, annotations, changes, releases, launches, what moved, before and after, pre/post, readout, product analytics. Observational pre/post readouts (never causal) of shipped changes. annotation_id: one annotation's readouts (optional metric_keys, up to 20). from and to with metric_key: what moved for that metric across the annotations of the range. from and to alone: the annotations of the range with their default readouts. Readouts carry estimate, interval, status, confounders and flags; changes whose source you cannot see come back as restricted placeholders. Metrics you may not read are left out.",
            impact_input,
        ),
        Tool::AccountUsage => (
            "product.account_usage",
            "Usage of accounts",
            "account usage, workspace usage, customer usage, active users, events per account, churn, health, product analytics. Events and active users per account over a range {from,to} or {last}, by account name; account narrows to one name, event is one event name or a list, namespace picks the identity namespace. include_users adds the email domains of the active users and needs dc:analytics.pii. Complete JSON fits 24,000 characters.",
            account_usage_input,
        ),
        Tool::UserActivity => (
            "product.user_activity",
            "Activity of one user",
            "user activity, timeline, one user, what did this user do, product analytics. The events of one product user id over the last 24 hours, newest first (optional event, namespace, limit up to 100). Names a person: needs dc:analytics.pii.",
            user_activity_input,
        ),
        Tool::CreateAnnotation => (
            "product.create_annotation",
            "Annotate a change",
            "annotate, annotation, change, release, launch, campaign, experiment, flag, product analytics. Adds a change annotation to the product charts and impact readouts: kind, label (up to 200 characters), at, optional ends_at, namespace, ref (task, test, flag, PR or version) and scope. Applied directly under product:write and recorded in the name of the thread's owner; archiving stays with people.",
            annotation_input,
        ),
        Tool::ProposeEvent => (
            "product.propose_event",
            "Propose an event definition",
            "propose, event, definition, tracking plan, registry, schema, product analytics. Proposes a new event for a namespace's tracking plan: namespace, name (snake_case, two or more words), description, source, optional task (T-n), owner and properties [{name, value_type, required, allowed_values, pii_class, pii_rule, description}], reason (why), confidence 0-1. Always held for review as a PC- proposal; a person approves it and the event is created as a draft in their name. idempotency_key is required: reuse it only with the identical request.",
            event_input,
        ),
    };
    let (toolset, access, scopes): (Toolset, Access, &'static [&'static str]) = match tool {
        Tool::UserActivity => (
            Toolset::Product,
            Access::Read,
            &["product:read", "dc:analytics.pii"],
        ),
        Tool::CreateAnnotation | Tool::ProposeEvent => {
            (Toolset::ProductWrite, Access::Write, &["product:write"])
        }
        _ => (Toolset::Product, Access::Read, &["product:read"]),
    };
    ToolSpec {
        name,
        title,
        description,
        toolset,
        access,
        scopes,
        data_classes: &[],
        external_channel: false,
        untrusted_output: !matches!(tool, Tool::CreateAnnotation | Tool::ProposeEvent),
        run_scoped: false,
        input,
        output: any_object,
        always_load: false,
        expensive: !matches!(
            tool,
            Tool::Describe | Tool::CreateAnnotation | Tool::ProposeEvent
        ),
        handler: Arc::new(move |call| {
            let late = late.clone();
            Box::pin(async move { run(&late, tool, call).await })
        }),
    }
}

/// The product read tools, built before the platform handles exist.
#[must_use]
#[allow(clippy::needless_pass_by_value)]
pub fn mcp_tools(late: LateProductTools) -> Vec<ToolSpec> {
    [
        Tool::Query,
        Tool::QueryMetric,
        Tool::Funnel,
        Tool::Retention,
        Tool::Describe,
        Tool::Impact,
        Tool::AccountUsage,
        Tool::UserActivity,
        Tool::CreateAnnotation,
        Tool::ProposeEvent,
    ]
    .into_iter()
    .map(|tool| spec(late.clone(), tool))
    .collect()
}
