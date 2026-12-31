//! Admin audit list, detail, exports and the event catalogue (PH1 D2–D7).

use std::collections::{BTreeMap, BTreeSet};

use axum::Extension;
use axum::extract::{Path, RawQuery, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::actor::ActorKind;
use wrapt_core::page::{Cursor, Limit, Page, TOTAL_CAP};
use wrapt_core::{ErrorCode, FieldError, Problem, Timestamp};
use wrapt_db::{Db, Tx};
use wrapt_events::audit_read::{
    self, ActionFilter, AuditCursor, AuditQuery, AuditReadError, AuditRecord,
};
use wrapt_events::causation;
use wrapt_events::{AUDIT_SCHEMA, AuditCategory, AuditDraft, AuditOutcome, Emitter, Events};
use wrapt_http::{ApiError, Ctx, Json};

use super::csv;

pub(super) fn routes(db: Db, events: Events) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<StateData>::new()
        .routes(routes!(admin_audit_list))
        .routes(routes!(admin_audit_get))
        .routes(routes!(admin_audit_export))
        .routes(routes!(admin_event_types_list));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(StateData { db, events })
}

/// An internal export row cap, injectable by in-process callers for boundary tests.
/// The HTTP request cannot set it; the handler also clamps it to the production cap.
#[derive(Debug, Clone, Copy)]
pub struct AuditExportLimit(pub u32);

#[derive(Clone)]
pub(super) struct StateData {
    pub db: Db,
    pub events: Events,
}

#[derive(Debug, Serialize, ToSchema)]
struct AuditEntry {
    id: Uuid,
    occurred_at: Timestamp,
    category: String,
    action: String,
    outcome: String,
    actor: Value,
    #[schema(required = true)]
    actor_user_id: Option<Uuid>,
    #[schema(required = true)]
    agent_ref: Option<String>,
    #[schema(required = true)]
    subject_ref: Option<String>,
    #[schema(required = true)]
    subject_id: Option<Uuid>,
    #[schema(required = true)]
    request_id: Option<Uuid>,
    #[schema(required = true)]
    correlation_id: Option<Uuid>,
    #[schema(required = true)]
    event_id: Option<Uuid>,
    details: Value,
}

impl From<AuditRecord> for AuditEntry {
    fn from(row: AuditRecord) -> Self {
        Self {
            id: row.id,
            occurred_at: row.occurred_at,
            category: row.category,
            action: row.action,
            outcome: row.outcome,
            actor: row.actor,
            actor_user_id: row.actor_user_id,
            agent_ref: row.agent_ref,
            subject_ref: row.subject_ref,
            subject_id: row.subject_id,
            request_id: row.request_id,
            correlation_id: row.correlation_id,
            event_id: row.event_id,
            details: row.details,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
struct DetailEntry {
    #[serde(flatten)]
    entry: AuditEntry,
    #[schema(required = true)]
    ip: Option<String>,
    #[schema(required = true)]
    user_agent: Option<String>,
}

#[derive(Debug, Serialize, ToSchema)]
struct EventSubject {
    #[serde(rename = "ref")]
    reference: String,
    id: Uuid,
    #[schema(required = true)]
    version: Option<i64>,
}

#[derive(Debug, Serialize, ToSchema)]
struct EventDetail {
    id: Uuid,
    #[serde(rename = "type")]
    event_type: String,
    schema_version: i16,
    occurred_at: Timestamp,
    actor: Value,
    subject: EventSubject,
    /// Null when the snapshot does not grant content access.
    payload: Value,
    /// Null when absent or when the snapshot does not grant content access.
    facets: Value,
    payload_hidden: bool,
    #[schema(required = true)]
    causation_id: Option<Uuid>,
    correlation_id: Uuid,
}

impl EventDetail {
    fn visible(cx: &Ctx, row: causation::AuditEvent) -> Self {
        // The same judgment as wrapt-realtime's acl.rs, including every class of the set;
        // unknown data classes fail closed. Keep the subject's actual module for scoped principals.
        let permitted =
            super::snapshot_content_visible(cx.principal(), &row.acl, row.subject_id, &row.module);
        Self {
            id: row.id,
            event_type: row.event_type,
            schema_version: row.schema_version,
            occurred_at: row.occurred_at,
            actor: row.actor,
            subject: EventSubject {
                reference: row.subject_ref,
                id: row.subject_id,
                version: row.subject_version,
            },
            payload: if permitted { row.payload } else { Value::Null },
            facets: if permitted {
                row.facets.unwrap_or(Value::Null)
            } else {
                Value::Null
            },
            payload_hidden: !permitted,
            causation_id: row.causation_id,
            correlation_id: row.correlation_id,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
struct EventSummary {
    id: Uuid,
    #[serde(rename = "type")]
    event_type: String,
    occurred_at: Timestamp,
    subject_ref: String,
    actor: Value,
    #[schema(required = true)]
    audit_entry_id: Option<Uuid>,
}

impl From<causation::EventSummary> for EventSummary {
    fn from(row: causation::EventSummary) -> Self {
        Self {
            id: row.id,
            event_type: row.event_type,
            occurred_at: row.occurred_at,
            subject_ref: row.subject_ref,
            actor: row.actor,
            audit_entry_id: row.audit_entry_id,
        }
    }
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum EventState {
    Available,
    Expired,
    None,
}

#[derive(Debug, Serialize, ToSchema)]
struct AuditDetail {
    entry: DetailEntry,
    #[schema(required = true)]
    event: Option<EventDetail>,
    event_state: EventState,
    causes: Vec<EventSummary>,
    effects: Vec<EventSummary>,
    related: Vec<AuditEntry>,
}

#[derive(Debug, Deserialize, Serialize)]
struct BoundCursor {
    position: AuditCursor,
    filter_hash: String,
}

struct Parsed {
    query: AuditQuery,
    after: Option<AuditCursor>,
    limit: Limit,
    hash: String,
    names: Vec<String>,
}

fn invalid(name: &str, message: &str) -> ApiError {
    ApiError::from_code(ErrorCode::InvalidQuery).with_errors(vec![FieldError::new(
        format!("/{name}"),
        "invalid_query",
        message,
    )])
}

fn parse(pairs: Vec<(String, String)>, pagination: bool) -> Result<Parsed, ApiError> {
    let mut values = BTreeMap::new();
    let mut categories = Vec::new();
    for (name, value) in pairs {
        if name == "category" {
            categories.extend(value.split(',').map(str::to_owned));
        } else {
            if ![
                "actor_user_id",
                "actor_type",
                "agent_ref",
                "subject_ref",
                "action",
                "outcome",
                "from",
                "to",
            ]
            .contains(&name.as_str())
                && !(pagination && ["limit", "cursor"].contains(&name.as_str()))
            {
                return Err(invalid(&name, "Unknown parameter"));
            }
            if values.insert(name.clone(), value).is_some() {
                return Err(invalid(&name, "Given more than once"));
            }
        }
    }
    let mut names: Vec<_> = values
        .keys()
        .filter(|n| !["limit", "cursor"].contains(&n.as_str()))
        .cloned()
        .collect();
    let category_set: BTreeSet<_> = categories.into_iter().collect();
    let mut query = AuditQuery::default();
    for category in &category_set {
        query.categories.push(match category.as_str() {
            "security" => AuditCategory::Security,
            "domain_write" => AuditCategory::DomainWrite,
            "sensitive_read" => AuditCategory::SensitiveRead,
            "agent_call" => AuditCategory::AgentCall,
            _ => {
                return Err(invalid(
                    "category",
                    "Expected security, domain_write, sensitive_read or agent_call",
                ));
            }
        });
    }
    if !category_set.is_empty() {
        names.push("category".into());
    }
    if let Some(text) = values.get("actor_user_id") {
        query.actor_user_id = Some(
            text.parse()
                .map_err(|_| invalid("actor_user_id", "Expected a UUID"))?,
        );
    }
    if let Some(text) = values.get("actor_type") {
        query.actor_type = Some(match text.as_str() {
            "user" => ActorKind::User,
            "agent" => ActorKind::Agent,
            "integration" => ActorKind::Integration,
            "system" => ActorKind::System,
            _ => {
                return Err(invalid(
                    "actor_type",
                    "Expected user, agent, integration or system",
                ));
            }
        });
    }
    for name in ["agent_ref", "subject_ref", "action"] {
        if values.get(name).is_some_and(String::is_empty) {
            return Err(invalid(name, "Must not be empty"));
        }
    }
    query.agent_ref = values.get("agent_ref").cloned();
    query.subject_ref = values.get("subject_ref").cloned();
    if let Some(text) = values.get("action") {
        query.action = Some(if let Some(prefix) = text.strip_suffix(".*") {
            if prefix.is_empty() || prefix.contains('*') {
                return Err(invalid(
                    "action",
                    "Use an exact action or a trailing .* prefix",
                ));
            }
            ActionFilter::Prefix(format!("{prefix}."))
        } else {
            if text.contains('*') {
                return Err(invalid(
                    "action",
                    "Use an exact action or a trailing .* prefix",
                ));
            }
            ActionFilter::Exact(text.clone())
        });
    }
    if let Some(text) = values.get("outcome") {
        query.outcome = Some(match text.as_str() {
            "success" => AuditOutcome::Success,
            "denied" => AuditOutcome::Denied,
            "failed" => AuditOutcome::Failed,
            _ => return Err(invalid("outcome", "Expected success, denied or failed")),
        });
    }
    let time = |name: &str| {
        values
            .get(name)
            .map(|v| {
                v.parse::<Timestamp>()
                    .map_err(|_| invalid(name, "Expected an RFC 3339 instant"))
            })
            .transpose()
    };
    query.from = time("from")?;
    query.to = time("to")?;
    if query
        .from
        .zip(query.to)
        .is_some_and(|(from, to)| from >= to)
    {
        return Err(invalid("to", "Must be later than from"));
    }
    let limit = values
        .get("limit")
        .map(|v| {
            v.parse::<u32>()
                .map_err(|_| invalid("limit", "Expected a whole number"))
        })
        .transpose()?
        .map(Limit::new)
        .transpose()
        .map_err(|_| invalid("limit", "Must be between 1 and 200"))?
        .unwrap_or_default();
    // Canonical values, independent of category order/repetition, UUID spelling, timestamp
    // offset or pagination size. The cursor is bound to predicates, not their wire spelling.
    let normal = json!({ "category": if category_set.len() == 4 { BTreeSet::new() } else {category_set},
        "actor_user_id": query.actor_user_id, "actor_type": query.actor_type.map(ActorKind::as_str),
        "agent_ref":query.agent_ref,"subject_ref":query.subject_ref,"action":values.get("action"),
        "outcome":query.outcome.map(AuditOutcome::as_str),"from":query.from,"to":query.to });
    let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(normal.to_string().as_bytes()));
    let after = values
        .get("cursor")
        .map(|value| {
            let bytes = URL_SAFE_NO_PAD
                .decode(value)
                .map_err(|_| invalid("cursor", "Not a cursor this server issued"))?;
            let bound: BoundCursor = serde_json::from_slice(&bytes)
                .map_err(|_| invalid("cursor", "Not a cursor this server issued"))?;
            if bound.filter_hash != hash {
                return Err(ApiError::from_code(ErrorCode::CursorMismatch));
            }
            Ok(bound.position)
        })
        .transpose()?;
    names.sort_unstable();
    Ok(Parsed {
        query,
        after,
        limit,
        hash,
        names,
    })
}

#[utoipa::path(get, path = "/admin/audit", operation_id = "admin_audit_list", tag = "admin",
    params(
        ("category" = Option<Vec<String>>, Query, description = "Repeated categories or a comma list: security, domain_write, sensitive_read, agent_call"),
        ("actor_user_id" = Option<Uuid>, Query), ("actor_type" = Option<String>, Query),
        ("agent_ref" = Option<String>, Query), ("subject_ref" = Option<String>, Query),
        ("action" = Option<String>, Query, description = "Exact action or prefix.*"),
        ("outcome" = Option<String>, Query), ("from" = Option<Timestamp>, Query), ("to" = Option<Timestamp>, Query),
        ("cursor" = Option<String>, Query), ("limit" = Option<u32>, Query, minimum = 1, maximum = 200)
    ), responses((status = 200, description = "Audit entries, newest first", body = Page<AuditEntry>),
        (status = 400, description = "Invalid query or cursor mismatch", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json")))]
async fn admin_audit_list(
    State(state): State<StateData>,
    cx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Json<Page<AuditEntry>>, ApiError> {
    require_admin(cx.principal())?;
    let parsed = parse(
        url::form_urlencoded::parse(raw.as_deref().unwrap_or_default().as_bytes())
            .into_owned()
            .collect(),
        true,
    )?;
    let size = usize::from(parsed.limit.get());
    let mut rows = audit_read::list(
        &state.db,
        &cx,
        &parsed.query,
        parsed.after,
        u32::from(parsed.limit.get()) + 1,
    )
    .await?;
    let more = rows.len() > size;
    rows.truncate(size);
    let cursor = if more {
        rows.last()
            .map(|row| {
                serde_json::to_vec(&BoundCursor {
                    position: row.into(),
                    filter_hash: parsed.hash,
                })
            })
            .transpose()
            .map_err(|_| ApiError::from_code(ErrorCode::Internal))?
            .map(|bytes| Cursor::new(URL_SAFE_NO_PAD.encode(bytes)))
    } else {
        None
    };
    Ok(Json(Page::new(
        rows.into_iter().map(Into::into).collect(),
        cursor,
    )))
}

#[utoipa::path(get, path = "/admin/audit/{id}", operation_id = "admin_audit_get", tag = "admin",
    params(("id" = Uuid, Path)), responses((status = 200, description = "Audit detail and retained event chain", body = AuditDetail),
        (status = 400, description = "Invalid audit id", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown audit entry", body = Problem, content_type = "application/problem+json")))]
async fn admin_audit_get(
    State(state): State<StateData>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<AuditDetail>, ApiError> {
    require_admin(cx.principal())?;
    let id = id.parse().map_err(|_| invalid("id", "Expected a UUID"))?;
    let row = audit_read::get(&state.db, &cx, id)
        .await?
        .ok_or_else(|| ApiError::from_code(ErrorCode::NotFound))?;
    let related = match row.entry.correlation_id {
        Some(correlation) => audit_read::related(&state.db, &cx, correlation, id, 50).await?,
        None => Vec::new(),
    };
    let (event, event_state, causes, effects) = if let Some(event_id) = row.entry.event_id {
        let chain = causation::chain(&state.db, &cx, event_id).await?;
        let state = if chain.event.is_some() {
            EventState::Available
        } else {
            EventState::Expired
        };
        (
            chain.event.map(|event| EventDetail::visible(&cx, event)),
            state,
            chain.causes,
            chain.effects,
        )
    } else {
        (None, EventState::None, Vec::new(), Vec::new())
    };
    Ok(Json(AuditDetail {
        entry: DetailEntry {
            entry: row.entry.into(),
            ip: row.ip,
            user_agent: row.user_agent,
        },
        event,
        event_state,
        causes: causes.into_iter().map(Into::into).collect(),
        effects: effects.into_iter().map(Into::into).collect(),
        related: related.into_iter().map(Into::into).collect(),
    }))
}

#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum ExportFormat {
    Csv,
    Jsonl,
}

#[derive(ToSchema)]
#[allow(dead_code)] // OpenAPI request schema; parsing below preserves invalid_query parameter errors.
struct AuditExportRequest {
    format: ExportFormat,
    category: Option<Vec<String>>,
    actor_user_id: Option<Uuid>,
    actor_type: Option<String>,
    agent_ref: Option<String>,
    subject_ref: Option<String>,
    action: Option<String>,
    outcome: Option<String>,
    from: Option<Timestamp>,
    to: Option<Timestamp>,
}

// Keep filter validation in `parse` so list and export report the same parameter errors.
#[derive(Deserialize, garde::Validate)]
#[serde(transparent)]
struct ExportBody(#[garde(skip)] Value);

const EXPORT_COLUMNS: [&str; 13] = [
    "occurred_at",
    "category",
    "action",
    "outcome",
    "actor_type",
    "actor_user_id",
    "agent_ref",
    "subject_ref",
    "subject_id",
    "event_id",
    "correlation_id",
    "request_id",
    "details",
];

fn export_body(rows: &[AuditRecord], format: ExportFormat) -> Result<String, ApiError> {
    let mut output = String::new();
    if matches!(format, ExportFormat::Csv) {
        csv::record(&mut output, &EXPORT_COLUMNS.map(str::to_owned));
    }
    for row in rows {
        let values = [
            json!(row.occurred_at),
            json!(row.category),
            json!(row.action),
            json!(row.outcome),
            row.actor["type"].clone(),
            json!(row.actor_user_id),
            json!(row.agent_ref),
            json!(row.subject_ref),
            json!(row.subject_id),
            json!(row.event_id),
            json!(row.correlation_id),
            json!(row.request_id),
            row.details.clone(),
        ];
        match format {
            ExportFormat::Csv => csv::record(
                &mut output,
                &values
                    .iter()
                    .enumerate()
                    .map(|(i, value)| {
                        if i == 12 {
                            csv::details(value)
                        } else {
                            match value {
                                Value::String(s) => s.clone(),
                                Value::Null => String::new(),
                                other => other.to_string(),
                            }
                        }
                    })
                    .collect::<Vec<_>>(),
            ),
            ExportFormat::Jsonl => {
                let object: serde_json::Map<_, _> = EXPORT_COLUMNS
                    .into_iter()
                    .map(str::to_owned)
                    .zip(values)
                    .collect();
                output.push_str(
                    &serde_json::to_string(&object)
                        .map_err(|_| ApiError::from_code(ErrorCode::Internal))?,
                );
                output.push('\n');
            }
        }
    }
    Ok(output)
}

fn too_many(cx: &Ctx, limit: u32) -> Response {
    // FieldError has fixed pointer/code/message members. Preserve that standard contract and
    // add D5's field and limit members locally, without changing the shared Problem type.
    let mut problem = json!(
        Problem::new(ErrorCode::ValidationFailed)
            .request_id(cx.request_id())
            .instance("/api/v1/admin/audit:export")
            .field_error(FieldError::new(
                "/filters",
                "too_many_rows",
                "Narrow the filters before exporting"
            ))
    );
    problem["errors"][0]["field"] = json!("filters");
    problem["errors"][0]["limit"] = json!(limit);
    (
        StatusCode::UNPROCESSABLE_ENTITY,
        [(header::CONTENT_TYPE, "application/problem+json")],
        axum::Json(problem),
    )
        .into_response()
}

#[utoipa::path(post, path = "/admin/audit:export", operation_id = "admin_audit_export", tag = "admin",
    request_body = AuditExportRequest, responses(
        (status = 200, description = "Complete audit export", content((String = "text/csv"), (String = "application/x-ndjson")),
            headers(("Content-Disposition" = String, description = "Attachment filename"),("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Invalid filters or format", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access and a recent browser sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "More than 10,000 rows match; errors contains too_many_rows with field filters and limit", body = Problem, content_type = "application/problem+json")))]
async fn admin_audit_export(
    State(state): State<StateData>,
    cx: Ctx,
    cap: Option<Extension<AuditExportLimit>>,
    Json(ExportBody(body)): Json<ExportBody>,
) -> Result<Response, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let object = body
        .as_object()
        .ok_or_else(|| invalid("filters", "Expected an object"))?;
    let format = match object.get("format").and_then(Value::as_str) {
        Some("csv") => ExportFormat::Csv,
        Some("jsonl") => ExportFormat::Jsonl,
        _ => return Err(invalid("format", "Expected csv or jsonl")),
    };
    let mut pairs = Vec::new();
    for (name, value) in object {
        if name == "format" {
            continue;
        }
        if name == "category" {
            let categories = value
                .as_array()
                .ok_or_else(|| invalid(name, "Expected an array of categories"))?;
            for category in categories {
                pairs.push((
                    name.clone(),
                    category
                        .as_str()
                        .ok_or_else(|| invalid(name, "Expected category text"))?
                        .to_owned(),
                ));
            }
        } else {
            pairs.push((
                name.clone(),
                value
                    .as_str()
                    .ok_or_else(|| invalid(name, "Expected text"))?
                    .to_owned(),
            ));
        }
    }
    let parsed = parse(pairs, false)?;
    let total_cap =
        u32::try_from(TOTAL_CAP).map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
    let cap = cap.map_or(total_cap, |Extension(limit)| limit.0.min(total_cap));
    let rows = match audit_read::export_rows(&state.db, &cx, &parsed.query, cap).await {
        Ok(rows) => rows,
        Err(AuditReadError::TooManyRows { limit }) => return Ok(too_many(&cx, limit)),
        Err(error) => return Err(ApiError::from(error)),
    };
    let body = export_body(&rows, format)?;
    let mut tx = Tx::begin(&state.db, AUDIT_SCHEMA, &cx).await?;
    let mut draft = AuditDraft::new(
        AuditCategory::Security,
        "audit.exported",
        AuditOutcome::Success,
    )
    .details(json!({"format":format,"rows":rows.len(),"filters":parsed.names}));
    draft.request_id = Some(cx.request_id());
    wrapt_events::audit::record(&mut tx, draft).await?;
    tx.commit().await?;
    let (content, extension) = match format {
        ExportFormat::Csv => ("text/csv; charset=utf-8", "csv"),
        ExportFormat::Jsonl => ("application/x-ndjson", "jsonl"),
    };
    let date = cx.now().to_string();
    let disposition = HeaderValue::from_str(&format!(
        "attachment; filename=\"wrapt-audit-{}.{extension}\"",
        &date[..10]
    ))
    .map_err(|_| ApiError::from_code(ErrorCode::Internal))?;
    let mut response = body.into_response();
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content));
    response
        .headers_mut()
        .insert(header::CONTENT_DISPOSITION, disposition);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

#[derive(Debug, Serialize, ToSchema)]
struct EventVersion {
    version: u16,
    #[schema(value_type = std::collections::BTreeMap<String, Value>, additional_properties = true)]
    schema: Value,
}

#[derive(Debug, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum EventEmitter {
    Module,
    Platform,
}

#[derive(Debug, Serialize, ToSchema)]
struct EventType {
    #[serde(rename = "type")]
    event_type: String,
    module: &'static str,
    emitter: EventEmitter,
    newest_version: u16,
    versions: Vec<EventVersion>,
    activity: bool,
    webhook_public: bool,
}

#[derive(Debug, Serialize, ToSchema)]
struct EventTypes {
    items: Vec<EventType>,
}

#[utoipa::path(get, path="/admin/events/types", operation_id="admin_event_types_list", tag="admin",
    responses((status=200,description="Registered event types sorted by type",body=EventTypes),
        (status=401,description="No valid credentials",body=Problem,content_type="application/problem+json"),
        (status=403,description="Administrator access required",body=Problem,content_type="application/problem+json")))]
async fn admin_event_types_list(
    State(state): State<StateData>,
    cx: Ctx,
) -> Result<Json<EventTypes>, ApiError> {
    require_admin(cx.principal())?;
    let mut types = state.events.catalog();
    types.sort_unstable_by(|a, b| a.event_type.cmp(&b.event_type));
    Ok(Json(EventTypes {
        items: types
            .into_iter()
            .map(|item| EventType {
                event_type: item.event_type.into_owned(),
                module: item.module,
                emitter: match item.emitter {
                    Emitter::Module => EventEmitter::Module,
                    Emitter::Platform => EventEmitter::Platform,
                },
                newest_version: item.newest_version,
                versions: item
                    .versions
                    .into_iter()
                    .map(|v| EventVersion {
                        version: v.version,
                        schema: v.schema.to_value(),
                    })
                    .collect(),
                activity: item.activity,
                webhook_public: item.webhook_public,
            })
            .collect(),
    }))
}
