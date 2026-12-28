//! The admin REST API (plan D12, ADR-0004), mounted at `/api/v1/admin/privacy`, tag `privacy`.
//!
//! Handlers only parse and convert: every method of [`Privacy`] authorizes itself (admin, no
//! agents, step-up where the plan marks it) and audits its own writes. Errors are RFC 9457
//! problems with the platform's codes; the service's finer code is the `reason` member
//! (`not_overridable`, `export_not_ready`, `export_expired`). The export has no `410` code of its
//! own in ADR-0004's set, so it answers `410` with the `not_found` code and
//! `reason: export_expired`.
//!
//! The standard layer stack sets `Cache-Control: no-store` on every response; nothing here
//! overrides it, so request details, lists and exports are never cached.
//!
//! There is no `PUT` and no `DELETE`: a retention override changes through `PATCH` with a merge
//! patch (`days: null` clears it), and holds are released, never deleted (ADR-0004).

use axum::extract::{Path, RawQuery, State};
use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::page::{Cursor, Page};
use wrapt_core::time::Timestamp;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::{ApiError, ApiRouter, Ctx, IdempotencyKey, Json};
use wrapt_privacy_api::{
    EraseMode, ExportDownload, HoldView, Intake, Request, RequestDetail, RequestFilter,
    RequestSource, RequestStatus, RequestType, Ropa, RuleView, SubjectIdentifiers, SubjectKind,
    SweepView,
};

use crate::error::PrivacyAdminError;
use crate::service::Privacy;

/// The largest page a list returns.
const MAX_LIMIT: u32 = 200;

/// The admin API mounted at `/api/v1`.
#[must_use]
pub fn routes(privacy: Privacy) -> ApiRouter {
    let api = ApiRouter::<Privacy>::new()
        .routes(routes!(privacy_requests_list, privacy_requests_create))
        .routes(routes!(privacy_requests_get))
        .routes(routes!(privacy_requests_verify))
        .routes(routes!(privacy_requests_reject))
        .routes(routes!(privacy_requests_retry))
        .routes(routes!(privacy_requests_close))
        .routes(routes!(privacy_requests_export))
        .routes(routes!(privacy_registry))
        .routes(routes!(privacy_retention_list))
        .routes(routes!(privacy_retention_patch))
        .routes(routes!(privacy_holds_list, privacy_holds_place))
        .routes(routes!(privacy_holds_release))
        .routes(routes!(privacy_sweeps_list));
    ApiRouter::<Privacy>::new()
        .nest("/api/v1", api)
        .with_state(privacy)
}

/// A service error as a problem. Details never hold a value or an identifier.
fn problem(error: PrivacyAdminError) -> ApiError {
    match error {
        PrivacyAdminError::NotFound => ApiError::from_code(ErrorCode::NotFound),
        PrivacyAdminError::Forbidden => ApiError::from_code(ErrorCode::Forbidden),
        PrivacyAdminError::StepUpRequired => ApiError::from_code(ErrorCode::StepUpRequired),
        PrivacyAdminError::Invalid { pointer, message } => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail("1 field(s) are invalid.")
                .errors(vec![FieldError::new(pointer, "invalid", message)]),
        ),
        PrivacyAdminError::Conflict(message) => {
            ApiError::from_code(ErrorCode::Conflict).with_detail(message)
        }
        PrivacyAdminError::NotOverridable => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("Only rules the sweeper enforces take an override.")
            .with_extension("reason", "not_overridable"),
        PrivacyAdminError::ExportNotReady => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("The export is not assembled yet.")
            .with_extension("reason", "export_not_ready"),
        PrivacyAdminError::ExportExpired => {
            let mut p = Problem::new(ErrorCode::NotFound).detail("The export has expired.");
            p.status = 410;
            ApiError::new(p).with_extension("reason", "export_expired")
        }
        PrivacyAdminError::Unavailable => ApiError::from_code(ErrorCode::ServiceUnavailable),
        PrivacyAdminError::Internal => ApiError::from_code(ErrorCode::Internal),
    }
}

/// A path id; anything that is not a UUID is the same `404` as a missing request.
fn id_of(raw: &str) -> Result<Uuid, ApiError> {
    if raw.len() == 36
        && let Ok(id) = Uuid::parse_str(raw)
    {
        return Ok(id);
    }
    Err(problem(PrivacyAdminError::NotFound))
}

fn invalid_query(name: &str) -> ApiError {
    ApiError::from_code(ErrorCode::InvalidQuery).with_errors(vec![FieldError::new(
        format!("/{name}"),
        "invalid_parameter",
        "invalid parameter",
    )])
}

/// The query parameters named in `allowed`, each at most once.
fn query_args(
    raw: Option<&str>,
    allowed: &[&str],
) -> Result<std::collections::BTreeMap<String, String>, ApiError> {
    let mut out = std::collections::BTreeMap::new();
    for (key, value) in url::form_urlencoded::parse(raw.unwrap_or_default().as_bytes()) {
        if !allowed.contains(&key.as_ref())
            || out.insert(key.to_string(), value.to_string()).is_some()
        {
            return Err(invalid_query(&key));
        }
    }
    Ok(out)
}

fn limit_of(args: &std::collections::BTreeMap<String, String>) -> Result<u32, ApiError> {
    args.get("limit").map_or(Ok(50), |s| {
        s.parse::<u32>()
            .ok()
            .filter(|n| (1..=MAX_LIMIT).contains(n))
            .ok_or_else(|| invalid_query("limit"))
    })
}

/// Every retention rule.
#[derive(Debug, Serialize, ToSchema)]
struct RuleList {
    /// The rules, ordered by module.
    items: Vec<RuleView>,
}

/// Legal holds.
#[derive(Debug, Serialize, ToSchema)]
struct HoldList {
    /// The holds, newest first.
    items: Vec<HoldView>,
}

/// Sweep rows.
#[derive(Debug, Serialize, ToSchema)]
struct SweepList {
    /// The rows, newest first.
    items: Vec<SweepView>,
}

/// The identifiers an admin verified for a request. The subject's kind is the request's
/// `subject_kind`.
#[derive(Debug, Default, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
struct IdentifiersBody {
    /// Wrapt user ids.
    #[serde(default)]
    user_ids: Vec<Uuid>,
    /// Email addresses.
    #[serde(default)]
    emails: Vec<String>,
    /// Display names, matched literally in free text (at least three characters).
    #[serde(default)]
    names: Vec<String>,
    /// `@handles`.
    #[serde(default)]
    handles: Vec<String>,
    /// CRM person references (`P-n`).
    #[serde(default)]
    person_refs: Vec<String>,
    /// First-party visitor ids.
    #[serde(default)]
    visitor_ids: Vec<String>,
    /// Stripe customer ids.
    #[serde(default)]
    stripe_customer_ids: Vec<String>,
}

/// The body of `POST /admin/privacy/requests`.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct IntakeBody {
    /// What is asked.
    #[garde(skip)]
    request_type: RequestType,
    /// Staff, external person or visitor.
    #[garde(skip)]
    subject_kind: SubjectKind,
    /// The identifiers the admin has to match the subject by.
    #[garde(skip)]
    identifiers: IdentifiersBody,
    /// `delete` or `pseudonymize`; required for an erasure, refused otherwise.
    #[serde(default)]
    #[garde(skip)]
    erase_mode: Option<EraseMode>,
    /// `admin` (default) or `mailbox`.
    #[serde(default)]
    #[garde(skip)]
    source: Option<RequestSource>,
    /// When the request arrived; now when absent.
    #[serde(default)]
    #[garde(skip)]
    received_at: Option<Timestamp>,
    /// Free-text notes (at most 2000 characters).
    #[serde(default)]
    #[garde(skip)]
    notes: Option<String>,
}

impl From<IntakeBody> for Intake {
    fn from(body: IntakeBody) -> Self {
        let ids = body.identifiers;
        Self {
            request_type: body.request_type,
            subject_kind: body.subject_kind,
            identifiers: SubjectIdentifiers {
                kind: body.subject_kind,
                user_ids: ids.user_ids,
                emails: ids.emails,
                names: ids.names,
                handles: ids.handles,
                person_refs: ids.person_refs,
                visitor_ids: ids.visitor_ids,
                stripe_customer_ids: ids.stripe_customer_ids,
                user_ids_by_namespace: Default::default(),
                anonymous_ids_by_namespace: Default::default(),
            },
            erase_mode: body.erase_mode,
            source: body.source.unwrap_or(RequestSource::Admin),
            received_at: body.received_at,
            notes: body.notes,
        }
    }
}

/// The body of `:reject` and `:release`.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct ReasonBody {
    /// Why (1 to 2000 characters).
    #[garde(skip)]
    reason: String,
}

/// The body of `:close`.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct CloseBody {
    /// What was done and told to the subject (1 to 2000 characters).
    #[garde(skip)]
    outcome: String,
}

/// The body of `POST /admin/privacy/legal-holds`.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct PlaceHoldBody {
    /// The entity to hold: a key such as `T-12`.
    #[serde(rename = "ref")]
    #[garde(skip)]
    entity_ref: String,
    /// Why (1 to 2000 characters).
    #[garde(skip)]
    reason: String,
}

/// An RFC 7396 merge patch of a retention rule's override.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct RetentionPatch {
    /// The override in days (1 to 3650); `null` clears the override.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[garde(skip)]
    #[schema(required = true)]
    days: Option<Option<u32>>,
    /// Why the retention changes; required when `days` is set.
    #[serde(default)]
    #[garde(skip)]
    reason: Option<String>,
}

/// Requests, newest first.
#[utoipa::path(
    get,
    path = "/admin/privacy/requests",
    operation_id = "privacy_requests_list",
    tag = "privacy",
    params(
        ("status" = Option<String>, Query, description = "Only this status."),
        ("type" = Option<String>, Query, description = "Only this request type."),
        ("cursor" = Option<String>, Query, description = "From the previous page."),
        ("limit" = Option<u32>, Query, description = "1 to 200; 50 by default."),
    ),
    responses(
        (status = 200, description = "A page of requests", body = Page<Request>),
        (status = 400, description = "Invalid query", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_requests_list(
    State(privacy): State<Privacy>,
    cx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Json<Page<Request>>, ApiError> {
    let args = query_args(raw.as_deref(), &["status", "type", "cursor", "limit"])?;
    let limit = limit_of(&args)?;
    let filter = RequestFilter {
        status: args
            .get("status")
            .map(|s| RequestStatus::parse(s).ok_or_else(|| invalid_query("status")))
            .transpose()?,
        request_type: args
            .get("type")
            .map(|s| RequestType::parse(s).ok_or_else(|| invalid_query("type")))
            .transpose()?,
    };
    let cursor = args
        .get("cursor")
        .map(|c| Uuid::parse_str(c).map_err(|_| invalid_query("cursor")))
        .transpose()?;
    let page = privacy
        .list(&cx, filter, cursor, limit)
        .await
        .map_err(problem)?;
    Ok(Json(Page::new(
        page.items,
        page.next.map(|id| Cursor::new(id.to_string())),
    )))
}

/// Logs a request.
#[utoipa::path(
    post,
    path = "/admin/privacy/requests",
    operation_id = "privacy_requests_create",
    tag = "privacy",
    params(("Idempotency-Key" = Option<String>, Header, description = "Makes a retry safe.")),
    request_body = IntakeBody,
    responses(
        (status = 200, description = "The logged request", body = Request),
        (status = 400, description = "Malformed request", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_requests_create(
    State(privacy): State<Privacy>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(body): Json<IntakeBody>,
) -> Result<Json<Request>, ApiError> {
    privacy
        .intake(&cx, body.into())
        .await
        .map(Json)
        .map_err(problem)
}

/// One request: its subject's identifiers (until scrubbed), tasks with reports and days left.
#[utoipa::path(
    get,
    path = "/admin/privacy/requests/{id}",
    operation_id = "privacy_requests_get",
    tag = "privacy",
    params(("id" = Uuid, Path, description = "The request id.")),
    responses(
        (status = 200, description = "The request", body = RequestDetail),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_requests_get(
    State(privacy): State<Privacy>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<RequestDetail>, ApiError> {
    privacy
        .get(&cx, id_of(&id)?)
        .await
        .map(Json)
        .map_err(problem)
}

/// Verifies the subject's identity and starts the work. The answer is the request as `GET` shows
/// it, so the admin sees the identifiers that were resolved.
#[utoipa::path(
    post,
    path = "/admin/privacy/requests/{id}:verify",
    operation_id = "privacy_requests_verify",
    tag = "privacy",
    params(("id" = Uuid, Path, description = "The request id.")),
    responses(
        (status = 200, description = "The request, verified", body = RequestDetail),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The request cannot be verified now", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "The identifiers cannot be used", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_requests_verify(
    State(privacy): State<Privacy>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<RequestDetail>, ApiError> {
    let id = id_of(&id)?;
    privacy.verify(&cx, id).await.map_err(problem)?;
    privacy.get(&cx, id).await.map(Json).map_err(problem)
}

/// Rejects a request that cannot be verified.
#[utoipa::path(
    post,
    path = "/admin/privacy/requests/{id}:reject",
    operation_id = "privacy_requests_reject",
    tag = "privacy",
    params(("id" = Uuid, Path, description = "The request id.")),
    request_body = ReasonBody,
    responses(
        (status = 200, description = "The request, rejected", body = Request),
        (status = 400, description = "Malformed request", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The request cannot be rejected now", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_requests_reject(
    State(privacy): State<Privacy>,
    cx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<ReasonBody>,
) -> Result<Json<Request>, ApiError> {
    privacy
        .reject(&cx, id_of(&id)?, &body.reason)
        .await
        .map(Json)
        .map_err(problem)
}

/// Re-queues the failed handlers of a request.
#[utoipa::path(
    post,
    path = "/admin/privacy/requests/{id}:retry",
    operation_id = "privacy_requests_retry",
    tag = "privacy",
    params(("id" = Uuid, Path, description = "The request id.")),
    responses(
        (status = 200, description = "The request", body = Request),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Nothing to retry", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_requests_retry(
    State(privacy): State<Privacy>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<Request>, ApiError> {
    privacy
        .retry(&cx, id_of(&id)?)
        .await
        .map(Json)
        .map_err(problem)
}

/// Closes a completed request with the outcome told to the subject.
#[utoipa::path(
    post,
    path = "/admin/privacy/requests/{id}:close",
    operation_id = "privacy_requests_close",
    tag = "privacy",
    params(("id" = Uuid, Path, description = "The request id.")),
    request_body = CloseBody,
    responses(
        (status = 200, description = "The request, closed", body = Request),
        (status = 400, description = "Malformed request", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The request cannot be closed now", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_requests_close(
    State(privacy): State<Privacy>,
    cx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<CloseBody>,
) -> Result<Json<Request>, ApiError> {
    privacy
        .close(&cx, id_of(&id)?, &body.outcome)
        .await
        .map(Json)
        .map_err(problem)
}

/// The assembled access export as the calling admin may read it: rows the admin cannot read are
/// withheld and counted per module and requirement.
#[utoipa::path(
    get,
    path = "/admin/privacy/requests/{id}/export",
    operation_id = "privacy_requests_export",
    tag = "privacy",
    params(("id" = Uuid, Path, description = "The request id.")),
    responses(
        (status = 200, description = "The export", body = ExportDownload),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The export is not assembled yet", body = Problem, content_type = "application/problem+json"),
        (status = 410, description = "The export has expired", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_requests_export(
    State(privacy): State<Privacy>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<ExportDownload>, ApiError> {
    privacy
        .export(&cx, id_of(&id)?)
        .await
        .map(Json)
        .map_err(problem)
}

/// The Record of Processing Activities.
#[utoipa::path(
    get,
    path = "/admin/privacy/registry",
    operation_id = "privacy_registry",
    tag = "privacy",
    responses(
        (status = 200, description = "The registry as the RoPA", body = Ropa),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "The registry is not built yet", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_registry(State(privacy): State<Privacy>, cx: Ctx) -> Result<Json<Ropa>, ApiError> {
    privacy.ropa(&cx).await.map(Json).map_err(problem)
}

/// Every retention rule with its override and what applies now.
#[utoipa::path(
    get,
    path = "/admin/privacy/retention",
    operation_id = "privacy_retention_list",
    tag = "privacy",
    responses(
        (status = 200, description = "The rules", body = RuleList),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_retention_list(
    State(privacy): State<Privacy>,
    cx: Ctx,
) -> Result<Json<RuleList>, ApiError> {
    privacy
        .retention(&cx)
        .await
        .map(|items| Json(RuleList { items }))
        .map_err(problem)
}

/// Sets or clears the retention override of a sweeper rule (merge patch; `days: null` clears).
#[utoipa::path(
    patch,
    path = "/admin/privacy/retention/{rule}",
    operation_id = "privacy_retention_patch",
    tag = "privacy",
    params(
        ("rule" = String, Path, description = "The rule key, such as `shell.inbox_done`."),
        ("Idempotency-Key" = Option<String>, Header, description = "Makes a retry safe."),
    ),
    request_body(content(
        (RetentionPatch = "application/merge-patch+json"),
        (RetentionPatch = "application/json"),
    )),
    responses(
        (status = 200, description = "The rule", body = RuleView),
        (status = 400, description = "Malformed request", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown rule", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The sweeper does not enforce this rule (reason `not_overridable`)", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_retention_patch(
    State(privacy): State<Privacy>,
    cx: Ctx,
    Path(rule): Path<String>,
    _key: IdempotencyKey,
    Json(body): Json<RetentionPatch>,
) -> Result<Json<RuleView>, ApiError> {
    match body.days {
        None => Err(
            ApiError::from_code(ErrorCode::ValidationFailed).with_errors(vec![FieldError::new(
                "/days",
                "required",
                "days is required; null clears the override",
            )]),
        ),
        Some(None) => privacy
            .clear_override(&cx, &rule)
            .await
            .map(Json)
            .map_err(problem),
        Some(Some(days)) => privacy
            .set_override(&cx, &rule, days, body.reason.as_deref().unwrap_or_default())
            .await
            .map(Json)
            .map_err(problem),
    }
}

/// Legal holds, newest first.
#[utoipa::path(
    get,
    path = "/admin/privacy/legal-holds",
    operation_id = "privacy_legal_holds_list",
    tag = "privacy",
    responses(
        (status = 200, description = "The holds", body = HoldList),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_holds_list(
    State(privacy): State<Privacy>,
    cx: Ctx,
) -> Result<Json<HoldList>, ApiError> {
    privacy
        .holds(&cx)
        .await
        .map(|items| Json(HoldList { items }))
        .map_err(problem)
}

/// Places a legal hold on an entity.
#[utoipa::path(
    post,
    path = "/admin/privacy/legal-holds",
    operation_id = "privacy_legal_holds_place",
    tag = "privacy",
    params(("Idempotency-Key" = Option<String>, Header, description = "Makes a retry safe.")),
    request_body = PlaceHoldBody,
    responses(
        (status = 200, description = "The hold", body = HoldView),
        (status = 400, description = "Malformed request", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Unknown entity", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "The entity is held already", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_holds_place(
    State(privacy): State<Privacy>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(body): Json<PlaceHoldBody>,
) -> Result<Json<HoldView>, ApiError> {
    privacy
        .place_hold(&cx, &body.entity_ref, &body.reason)
        .await
        .map(Json)
        .map_err(problem)
}

/// Releases a legal hold.
#[utoipa::path(
    post,
    path = "/admin/privacy/legal-holds/{id}:release",
    operation_id = "privacy_legal_holds_release",
    tag = "privacy",
    params(("id" = Uuid, Path, description = "The hold id.")),
    request_body = ReasonBody,
    responses(
        (status = 200, description = "The hold, released", body = HoldView),
        (status = 400, description = "Malformed request", body = Problem, content_type = "application/problem+json"),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access or recent sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 404, description = "Not found", body = Problem, content_type = "application/problem+json"),
        (status = 409, description = "Released already", body = Problem, content_type = "application/problem+json"),
        (status = 422, description = "Invalid request", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_holds_release(
    State(privacy): State<Privacy>,
    cx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<ReasonBody>,
) -> Result<Json<HoldView>, ApiError> {
    privacy
        .release_hold(&cx, id_of(&id)?, &body.reason)
        .await
        .map(Json)
        .map_err(problem)
}

/// The latest retention sweeps, one row per handler.
#[utoipa::path(
    get,
    path = "/admin/privacy/sweeps",
    operation_id = "privacy_sweeps_list",
    tag = "privacy",
    responses(
        (status = 200, description = "The sweep rows", body = SweepList),
        (status = 401, description = "Sign-in required", body = Problem, content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem, content_type = "application/problem+json"),
        (status = 503, description = "Unavailable", body = Problem, content_type = "application/problem+json"),
    )
)]
async fn privacy_sweeps_list(
    State(privacy): State<Privacy>,
    cx: Ctx,
) -> Result<Json<SweepList>, ApiError> {
    privacy
        .sweeps(&cx, 100)
        .await
        .map(|items| Json(SweepList { items }))
        .map_err(problem)
}
