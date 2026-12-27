//! REST handlers for `/api/v1/revenue` (ADR-0004). Group A: the status route only; the read and
//! admin API is group I.

use axum::extract::{FromRequest, Path, Query, Request, State};
use axum::http::header::{ACCEPT, CONTENT_DISPOSITION, CONTENT_TYPE};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::{ErrorCode, FieldError, Version};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, ProjectParam, Versioned, precondition,
};
use wrapt_revenue_api::{
    AcceptSuggestion, BackfillSource, BuildList, BuildSummary, CashflowReport, CatalogPage,
    CatalogPrice, CatalogProductList, CatalogQuery, CatalogState, ChurnReport, CohortMatrix,
    CohortQuery, ConfigQuery, CreateExclusion, CreateMrrOverride, CreatePriceOverride,
    CreateSegment, CreateSource, CustomerDetail, CustomerList, CustomerQuery, Exclusion,
    ExclusionList, ExclusionPatch, LinkCustomer, LinkResult, MeteredReport, Methodology,
    MethodologyChange, MovementList, MovementQuery, MovementSeries, MrrOverride, MrrOverrideList,
    MrrOverridePatch, MrrSeries, PauseSource, PriceOverride, PriceOverrideList, PriceOverridePatch,
    QueueBuild, ReadQuery, RecordMethodologyChange, ReplaySource, RevenueAdmin, RevenueCatalog,
    RevenueConfig, RevenueError, RevenueMapping, RevenueReads, RevenueService, RevenueStatus,
    RevenueSummary, SeatSettings, SeatSettingsPatch, Segment, SegmentList, SegmentPatch,
    SourceList, SourceSummary, UnmappedList,
};

use crate::service::Service;

/// A request body read by the Wrapt JSON extractor (ADR-0004): an unknown member is
/// `400 unknown_field` with the valid fields, a wrong type or bad JSON is `400 malformed_request`;
/// semantic validation stays in the service (`422`).
pub(crate) struct Body<T>(pub T);

/// Revenue's DTOs carry their rules in the service, so the shared extractor's `garde` pass is empty.
struct NoRules<T>(T);

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for NoRules<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self)
    }
}

impl<T> garde::Validate for NoRules<T> {
    type Context = ();

    fn validate_into(
        &self,
        _ctx: &Self::Context,
        _parent: &mut dyn FnMut() -> garde::Path,
        _report: &mut garde::Report,
    ) {
    }
}

impl<S: Send + Sync, T: serde::de::DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = ApiError;

    async fn from_request(req: Request, state: &S) -> Result<Self, Self::Rejection> {
        let Json(NoRules(value)) = Json::<NoRules<T>>::from_request(req, state).await?;
        Ok(Self(value))
    }
}

/// A service error as a problem: the nearest platform class, with the case in `reason`.
pub(crate) fn problem(error: RevenueError) -> ApiError {
    let reason = error.reason();
    let api = match error {
        RevenueError::Invalid(errors) => ApiError::new(
            wrapt_core::Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        RevenueError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The Revenue module is turned off."),
        RevenueError::NotPublished => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail(
                "Revenue figures are not configured yet: no build has been published \
                 (they need ClickHouse and a connected revenue source).",
            ),
        RevenueError::DataClassRequired => ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("Revenue figures need the dc:revenue data class."),
        other => ApiError::from(other),
    };
    api.with_extension("reason", reason)
}

/// Which project the source list and the status cover.
#[derive(Debug, Clone, Default, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct StatusQuery {
    /// The project (slug or id; ADR-0112) whose sources are listed; `all` covers every project
    /// the caller reaches. Ignored while project isolation is off.
    project: Option<String>,
}

/// Sources, the current and in-flight builds, and whether the checks pass.
#[utoipa::path(get,path="/revenue/status",operation_id="revenue_status_get",tag="revenue",
    params(StatusQuery),
    responses((status=200,description="Sources and build state",body=RevenueStatus)))]
pub(crate) async fn status(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<StatusQuery>,
) -> Result<Json<RevenueStatus>, ApiError> {
    s.status(&cx, q.project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// Connects a Stripe account through an existing integrations connection. The backfill starts
/// at once.
#[utoipa::path(post, path = "/revenue/sources", operation_id = "revenue_sources_create", tag = "revenue",
    params(("Idempotency-Key" = Option<String>, Header),
        ("project" = Option<String>, Query, description = "The project (slug or id); the body's `project`, the caller's only project, or the first while isolation is off, when absent.")),
    request_body = CreateSource,
    responses((status = 201, description = "The source", body = SourceSummary)))]
async fn create_source(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Body(mut body): Body<CreateSource>,
) -> Result<(StatusCode, Json<SourceSummary>), ApiError> {
    // The query parameter wins over the body's `project` (ADR-0112).
    body.project = project.0.or(body.project);
    s.create_source(&cx, body)
        .await
        .map(|summary| (StatusCode::CREATED, Json(summary)))
        .map_err(problem)
}

/// Pauses a source: its jobs stop calling Stripe.
#[utoipa::path(post, path = "/revenue/sources/{key}:pause", operation_id = "revenue_sources_pause", tag = "revenue",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    request_body = PauseSource,
    responses((status = 200, description = "The source", body = SourceSummary)))]
async fn pause_source(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(key): Path<String>,
    Body(body): Body<PauseSource>,
) -> Result<Json<SourceSummary>, ApiError> {
    s.pause_source_in_project(&cx, &key, project.as_deref(), body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Resumes a paused source.
#[utoipa::path(post, path = "/revenue/sources/{key}:resume", operation_id = "revenue_sources_resume", tag = "revenue",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    responses((status = 200, description = "The source", body = SourceSummary)))]
async fn resume_source(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(key): Path<String>,
) -> Result<Json<SourceSummary>, ApiError> {
    s.resume_source_in_project(&cx, &key, project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// Reads the source's Stripe event feed now ("pull now").
#[utoipa::path(post, path = "/revenue/sources/{key}:pull", operation_id = "revenue_sources_pull", tag = "revenue",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    responses((status = 200, description = "The source", body = SourceSummary)))]
async fn pull_source(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(key): Path<String>,
) -> Result<Json<SourceSummary>, ApiError> {
    s.pull_source_in_project(&cx, &key, project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// Re-runs the backfill of the source, every object kind or one.
#[utoipa::path(post, path = "/revenue/sources/{key}:backfill", operation_id = "revenue_sources_backfill", tag = "revenue",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    request_body = BackfillSource,
    responses((status = 200, description = "The source", body = SourceSummary)))]
async fn backfill_source(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(key): Path<String>,
    Body(body): Body<BackfillSource>,
) -> Result<Json<SourceSummary>, ApiError> {
    s.backfill_source_in_project(&cx, &key, project.as_deref(), body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Rebuilds the raw tables of a window from the archive (revenue admins).
#[utoipa::path(post, path = "/revenue/sources/{key}:replay", operation_id = "revenue_sources_replay", tag = "revenue",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    request_body = ReplaySource,
    responses((status = 200, description = "The source", body = SourceSummary)))]
async fn replay_source(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(key): Path<String>,
    Body(body): Body<ReplaySource>,
) -> Result<Json<SourceSummary>, ApiError> {
    s.replay_source_in_project(&cx, &key, project.as_deref(), body)
        .await
        .map(Json)
        .map_err(problem)
}

/// The query of `GET /revenue/builds`.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct BuildsQuery {
    /// At most this many builds (default 20, at most 100).
    limit: Option<u32>,
}

/// The newest builds first.
#[utoipa::path(get, path = "/revenue/builds", operation_id = "revenue_builds_list", tag = "revenue",
    params(BuildsQuery),
    responses((status = 200, description = "The builds, newest first", body = BuildList)))]
async fn list_builds(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<BuildsQuery>,
) -> Result<Json<BuildList>, ApiError> {
    s.list_builds(&cx, q.limit).await.map(Json).map_err(problem)
}

/// Queues a build and starts it. `409` while another build is in flight, `503` when no dbt
/// runner is configured.
#[utoipa::path(post, path = "/revenue/builds", operation_id = "revenue_builds_queue", tag = "revenue",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = QueueBuild,
    responses((status = 201, description = "The queued build", body = BuildSummary)))]
async fn queue_build(
    State(s): State<Service>,
    cx: Ctx,
    Body(body): Body<QueueBuild>,
) -> Result<(StatusCode, Json<BuildSummary>), ApiError> {
    s.queue_build(&cx, body)
        .await
        .map(|b| (StatusCode::CREATED, Json(b)))
        .map_err(problem)
}

/// The query of `GET /revenue/mapping/unmapped`.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct UnmappedQuery {
    /// At most this many customers (default 50, at most 200).
    limit: Option<u32>,
}

/// Customers without an account or a company, largest MRR first, with their open candidates
/// (`revenue:write`).
#[utoipa::path(get, path = "/revenue/mapping/unmapped", operation_id = "revenue_mapping_unmapped", tag = "revenue",
    params(UnmappedQuery),
    responses((status = 200, description = "The Unmapped queue", body = UnmappedList)))]
async fn unmapped(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<UnmappedQuery>,
) -> Result<Json<UnmappedList>, ApiError> {
    s.unmapped(&cx, q.limit).await.map(Json).map_err(problem)
}

/// Sets the manual account and/or company of a customer (people only; agents propose).
#[utoipa::path(post, path = "/revenue/customers/{source}/{customer_id}:link", operation_id = "revenue_customers_link", tag = "revenue",
    params(("source" = String, Path), ("customer_id" = String, Path), ("Idempotency-Key" = Option<String>, Header), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    request_body = LinkCustomer,
    responses((status = 200, description = "The customer's link", body = LinkResult)))]
async fn link_customer(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path((source, customer_id)): Path<(String, String)>,
    Body(body): Body<LinkCustomer>,
) -> Result<Json<LinkResult>, ApiError> {
    s.link_customer_in_project(&cx, &source, project.as_deref(), &customer_id, body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Removes the manual parts of a customer's link; the automatic methods derive it again.
#[utoipa::path(post, path = "/revenue/customers/{source}/{customer_id}:unlink", operation_id = "revenue_customers_unlink", tag = "revenue",
    params(("source" = String, Path), ("customer_id" = String, Path), ("Idempotency-Key" = Option<String>, Header), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    responses((status = 200, description = "The customer's link", body = LinkResult)))]
async fn unlink_customer(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path((source, customer_id)): Path<(String, String)>,
) -> Result<Json<LinkResult>, ApiError> {
    s.unlink_customer_in_project(&cx, &source, project.as_deref(), &customer_id)
        .await
        .map(Json)
        .map_err(problem)
}

/// Applies an open suggestion of the Unmapped queue as a manual link.
#[utoipa::path(post, path = "/revenue/customers/{source}/{customer_id}:acceptSuggestion", operation_id = "revenue_customers_accept_suggestion", tag = "revenue",
    params(("source" = String, Path), ("customer_id" = String, Path), ("Idempotency-Key" = Option<String>, Header), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    request_body = AcceptSuggestion,
    responses((status = 200, description = "The customer's link", body = LinkResult)))]
async fn accept_suggestion(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path((source, customer_id)): Path<(String, String)>,
    Body(body): Body<AcceptSuggestion>,
) -> Result<Json<LinkResult>, ApiError> {
    s.accept_suggestion_in_project(&cx, &source, project.as_deref(), &customer_id, body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Whether the caller asked for CSV (`Accept: text/csv`).
fn wants_csv(headers: &HeaderMap) -> bool {
    headers
        .get(ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.to_ascii_lowercase().contains("text/csv"))
}

/// The JSON of a read, or its CSV when asked; `csv` gives `None` for a `table` it does not know.
fn reply<T: serde::Serialize>(
    headers: &HeaderMap,
    value: T,
    name: &str,
    csv: impl FnOnce(&T) -> Option<String>,
) -> Result<Response, ApiError> {
    if !wants_csv(headers) {
        return Ok(Json(value).into_response());
    }
    let body = csv(&value).ok_or_else(|| {
        problem(RevenueError::Invalid(vec![FieldError::new(
            "/table",
            "unknown_table",
            "Unknown table for this report.",
        )]))
    })?;
    Ok((
        StatusCode::OK,
        [
            (CONTENT_TYPE, "text/csv; charset=utf-8".to_owned()),
            (
                CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}.csv\""),
            ),
        ],
        body,
    )
        .into_response())
}

/// The Overview: tiles with their definitions, MRR and movement series, top wins, cash and the
/// non-Stripe MRR share.
#[utoipa::path(get, path = "/revenue/summary", operation_id = "revenue_summary_get", tag = "revenue",
    params(ReadQuery),
    responses((status = 200, description = "The Overview", body = RevenueSummary)))]
async fn summary(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<ReadQuery>,
) -> Result<Json<RevenueSummary>, ApiError> {
    s.summary(&cx, &q).await.map(Json).map_err(problem)
}

/// MRR per bucket (the twelve months to `to` by default). `Accept: text/csv` for the CSV.
#[utoipa::path(get, path = "/revenue/mrr", operation_id = "revenue_mrr_get", tag = "revenue",
    params(ReadQuery),
    responses((status = 200, description = "The MRR series (or text/csv)", body = MrrSeries)))]
async fn mrr_series(
    State(s): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    Query(q): Query<ReadQuery>,
) -> Result<Response, ApiError> {
    let value = s.mrr_series(&cx, &q).await.map_err(problem)?;
    reply(&headers, value, "mrr", |v| Some(crate::csv::mrr_series(v)))
}

/// MRR movements per bucket by type with the net. `Accept: text/csv` for the CSV.
#[utoipa::path(get, path = "/revenue/movements", operation_id = "revenue_movements_get", tag = "revenue",
    params(ReadQuery),
    responses((status = 200, description = "The movement series (or text/csv)", body = MovementSeries)))]
async fn movement_series(
    State(s): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    Query(q): Query<ReadQuery>,
) -> Result<Response, ApiError> {
    let value = s.movement_series(&cx, &q).await.map_err(problem)?;
    reply(&headers, value, "movements", |v| {
        Some(crate::csv::movement_series(v))
    })
}

/// The largest movements of the period. `Accept: text/csv` for the CSV.
#[utoipa::path(get, path = "/revenue/movements/largest", operation_id = "revenue_movements_largest", tag = "revenue",
    params(MovementQuery),
    responses((status = 200, description = "The largest movements (or text/csv)", body = MovementList)))]
async fn largest_movements(
    State(s): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    Query(q): Query<MovementQuery>,
) -> Result<Response, ApiError> {
    let value = s.largest_movements(&cx, &q).await.map_err(problem)?;
    reply(&headers, value, "largest-movements", |v| {
        Some(crate::csv::movements(v))
    })
}

/// Every underlying movement of the period, newest first, with before and after. `Accept:
/// text/csv` for the CSV.
#[utoipa::path(get, path = "/revenue/movements/activities", operation_id = "revenue_movements_activities", tag = "revenue",
    params(MovementQuery),
    responses((status = 200, description = "The movements (or text/csv)", body = MovementList)))]
async fn activities(
    State(s): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    Query(q): Query<MovementQuery>,
) -> Result<Response, ApiError> {
    let value = s.activities(&cx, &q).await.map_err(problem)?;
    reply(&headers, value, "activities", |v| {
        Some(crate::csv::movements(v))
    })
}

/// Retention by first-payment cohort. `Accept: text/csv` for the CSV.
#[utoipa::path(get, path = "/revenue/cohorts", operation_id = "revenue_cohorts_get", tag = "revenue",
    params(CohortQuery),
    responses((status = 200, description = "The cohort matrix (or text/csv)", body = CohortMatrix)))]
async fn cohorts(
    State(s): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    Query(q): Query<CohortQuery>,
) -> Result<Response, ApiError> {
    let value = s.cohorts(&cx, &q).await.map_err(problem)?;
    reply(&headers, value, "cohorts", |v| Some(crate::csv::cohorts(v)))
}

/// Customers by MRR with the seats summary. Emails only with `dc:crm.pii`. `Accept: text/csv`
/// for the CSV.
#[utoipa::path(get, path = "/revenue/customers", operation_id = "revenue_customers_list", tag = "revenue",
    params(CustomerQuery),
    responses((status = 200, description = "A page of customers (or text/csv)", body = CustomerList)))]
async fn customers(
    State(s): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    Query(q): Query<CustomerQuery>,
) -> Result<Response, ApiError> {
    let value = s.customers(&cx, &q).await.map_err(problem)?;
    reply(&headers, value, "customers", |v| {
        Some(crate::csv::customers(v))
    })
}

/// One customer: MRR history, subscriptions and items, movements, invoices, payments, refunds
/// and the mapping with its method.
#[utoipa::path(get, path = "/revenue/customers/{source}/{customer_id}", operation_id = "revenue_customers_get", tag = "revenue",
    params(("source" = String, Path), ("customer_id" = String, Path), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    responses((status = 200, description = "The customer", body = CustomerDetail)))]
async fn customer(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path((source, customer_id)): Path<(String, String)>,
) -> Result<Json<CustomerDetail>, ApiError> {
    s.customer_in_project(&cx, &source, &customer_id, project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// Cash flow: five windows, the daily split and the prepayments. `Accept: text/csv` with
/// `table=series|prepayments|windows` for the CSV.
#[utoipa::path(get, path = "/revenue/cashflow", operation_id = "revenue_cashflow_get", tag = "revenue",
    params(ReadQuery),
    responses((status = 200, description = "Cash flow (or text/csv)", body = CashflowReport)))]
async fn cashflow(
    State(s): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    Query(q): Query<ReadQuery>,
) -> Result<Response, ApiError> {
    let value = s.cashflow(&cx, &q).await.map_err(problem)?;
    let table = q.table.clone().unwrap_or_else(|| "series".to_owned());
    reply(&headers, value, "cashflow", |v| {
        crate::csv::cashflow(v, &table)
    })
}

/// Churn: the series and the churned and reactivated lists. `Accept: text/csv` with
/// `table=series|churned|reactivated` for the CSV.
#[utoipa::path(get, path = "/revenue/churn", operation_id = "revenue_churn_get", tag = "revenue",
    params(ReadQuery),
    responses((status = 200, description = "Churn (or text/csv)", body = ChurnReport)))]
async fn churn(
    State(s): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    Query(q): Query<ReadQuery>,
) -> Result<Response, ApiError> {
    let value = s.churn(&cx, &q).await.map_err(problem)?;
    let table = q.table.clone().unwrap_or_else(|| "series".to_owned());
    reply(&headers, value, "churn", |v| crate::csv::churn(v, &table))
}

/// Metered revenue per day and plan, paid versus open. `Accept: text/csv` for the CSV.
#[utoipa::path(get, path = "/revenue/metered", operation_id = "revenue_metered_get", tag = "revenue",
    params(ReadQuery),
    responses((status = 200, description = "Metered revenue (or text/csv)", body = MeteredReport)))]
async fn metered(
    State(s): State<Service>,
    cx: Ctx,
    headers: HeaderMap,
    Query(q): Query<ReadQuery>,
) -> Result<Response, ApiError> {
    let value = s.metered(&cx, &q).await.map_err(problem)?;
    reply(&headers, value, "metered", |v| Some(crate::csv::metered(v)))
}

// ---- configuration: sources, seat settings, overrides, exclusions, segments, methodology ----

/// A body with its row version as the `ETag`.
fn tagged<T: serde::Serialize>(version: i64, body: T) -> Result<Versioned<T>, ApiError> {
    Version::try_from(version)
        .map(|v| Versioned::new(v, body))
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))
}

/// The version `If-Match` names, if it names one.
fn expected(if_match: &IfMatch) -> Result<Option<i64>, ApiError> {
    Ok(precondition(if_match, None)?.expected().map(Version::get))
}

/// The connected sources with their status fields (`revenue:admin`).
#[utoipa::path(get, path = "/revenue/sources", operation_id = "revenue_sources_list", tag = "revenue",
    params(StatusQuery),
    responses((status = 200, description = "The sources", body = SourceList)))]
async fn list_sources(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<StatusQuery>,
) -> Result<Json<SourceList>, ApiError> {
    s.list_sources(&cx, q.project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// The seat settings of a source. The `ETag` is the version.
#[utoipa::path(get, path = "/revenue/seat-settings/{source}", operation_id = "revenue_seat_settings_get", tag = "revenue",
    params(("source" = String, Path), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    responses((status = 200, description = "The seat settings", body = SeatSettings, headers(("ETag" = String)))))]
async fn get_seat_settings(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(source): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let value = s
        .seat_settings_in_project(&cx, &source, project.as_deref())
        .await
        .map_err(problem)?;
    Ok(tagged(value.version, value)?.respond(&if_none))
}

/// Changes the seat settings by JSON merge patch. `If-Match` is required (`428` without, `412`
/// when the settings changed since they were read).
#[utoipa::path(patch, path = "/revenue/seat-settings/{source}", operation_id = "revenue_seat_settings_patch", tag = "revenue",
    params(("source" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header), ("project" = Option<String>, Query, description = "The project (slug or id) of the source key. Absent: the sources the caller reaches decide (409 `source_key_ambiguous` when two share the key).")),
    request_body(content((SeatSettingsPatch = "application/merge-patch+json"), (SeatSettingsPatch = "application/json"))),
    responses((status = 200, description = "The new seat settings", body = SeatSettings, headers(("ETag" = String)))))]
async fn patch_seat_settings(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(source): Path<String>,
    if_match: IfMatch,
    Body(body): Body<SeatSettingsPatch>,
) -> Result<Response, ApiError> {
    let value = s
        .patch_seat_settings_in_project(
            &cx,
            &source,
            project.as_deref(),
            body,
            expected(&if_match)?,
        )
        .await
        .map_err(problem)?;
    Ok(tagged(value.version, value)?.into_response())
}

/// The price overrides, by source and price.
#[utoipa::path(get, path = "/revenue/price-overrides", operation_id = "revenue_price_overrides_list", tag = "revenue",
    params(ConfigQuery),
    responses((status = 200, description = "The price overrides", body = PriceOverrideList)))]
async fn list_price_overrides(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<ConfigQuery>,
) -> Result<Json<PriceOverrideList>, ApiError> {
    s.list_price_overrides(&cx, &q)
        .await
        .map(Json)
        .map_err(problem)
}

/// Creates a price override. `409 overlapping_override` when the price already has a live one.
#[utoipa::path(post, path = "/revenue/price-overrides", operation_id = "revenue_price_overrides_create", tag = "revenue",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = CreatePriceOverride,
    responses((status = 201, description = "The override", body = PriceOverride, headers(("ETag" = String), ("Location" = String)))))]
async fn create_price_override(
    State(s): State<Service>,
    cx: Ctx,
    Body(body): Body<CreatePriceOverride>,
) -> Result<Response, ApiError> {
    let value = s.create_price_override(&cx, body).await.map_err(problem)?;
    let location = format!("/api/v1/revenue/price-overrides/{}", value.id);
    Ok(tagged(value.version, value)?.created(location))
}

/// One price override.
#[utoipa::path(get, path = "/revenue/price-overrides/{id}", operation_id = "revenue_price_overrides_get", tag = "revenue",
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "The override", body = PriceOverride, headers(("ETag" = String)))))]
async fn get_price_override(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let value = s.price_override(&cx, id).await.map_err(problem)?;
    Ok(tagged(value.version, value)?.respond(&if_none))
}

/// Changes a price override by JSON merge patch (`null` clears a member).
#[utoipa::path(patch, path = "/revenue/price-overrides/{id}", operation_id = "revenue_price_overrides_patch", tag = "revenue",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body(content((PriceOverridePatch = "application/merge-patch+json"), (PriceOverridePatch = "application/json"))),
    responses((status = 200, description = "The override", body = PriceOverride, headers(("ETag" = String)))))]
async fn patch_price_override(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    Body(body): Body<PriceOverridePatch>,
) -> Result<Response, ApiError> {
    let value = s
        .patch_price_override(&cx, id, body, expected(&if_match)?)
        .await
        .map_err(problem)?;
    Ok(tagged(value.version, value)?.into_response())
}

/// Soft-deletes a price override.
#[utoipa::path(delete, path = "/revenue/price-overrides/{id}", operation_id = "revenue_price_overrides_delete", tag = "revenue",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
async fn delete_price_override(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
) -> Result<StatusCode, ApiError> {
    s.delete_price_override(&cx, id, expected(&if_match)?)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// The MRR overrides, by source, subscription and start.
#[utoipa::path(get, path = "/revenue/mrr-overrides", operation_id = "revenue_mrr_overrides_list", tag = "revenue",
    params(ConfigQuery),
    responses((status = 200, description = "The MRR overrides", body = MrrOverrideList)))]
async fn list_mrr_overrides(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<ConfigQuery>,
) -> Result<Json<MrrOverrideList>, ApiError> {
    s.list_mrr_overrides(&cx, &q)
        .await
        .map(Json)
        .map_err(problem)
}

/// Creates an MRR override (people only; agents propose). `409 overlapping_override` when a live
/// override of the subscription covers part of the range, `422` for a subscription Stripe never
/// reported for the source.
#[utoipa::path(post, path = "/revenue/mrr-overrides", operation_id = "revenue_mrr_overrides_create", tag = "revenue",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = CreateMrrOverride,
    responses((status = 201, description = "The override", body = MrrOverride, headers(("ETag" = String), ("Location" = String)))))]
async fn create_mrr_override(
    State(s): State<Service>,
    cx: Ctx,
    Body(body): Body<CreateMrrOverride>,
) -> Result<Response, ApiError> {
    let value = s.create_mrr_override(&cx, body).await.map_err(problem)?;
    let location = format!("/api/v1/revenue/mrr-overrides/{}", value.id);
    Ok(tagged(value.version, value)?.created(location))
}

/// One MRR override.
#[utoipa::path(get, path = "/revenue/mrr-overrides/{id}", operation_id = "revenue_mrr_overrides_get", tag = "revenue",
    params(("id" = Uuid, Path)),
    responses((status = 200, description = "The override", body = MrrOverride, headers(("ETag" = String)))))]
async fn get_mrr_override(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let value = s.mrr_override(&cx, id).await.map_err(problem)?;
    Ok(tagged(value.version, value)?.respond(&if_none))
}

/// Changes an MRR override by JSON merge patch (`null` opens the end or clears the evidence).
#[utoipa::path(patch, path = "/revenue/mrr-overrides/{id}", operation_id = "revenue_mrr_overrides_patch", tag = "revenue",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body(content((MrrOverridePatch = "application/merge-patch+json"), (MrrOverridePatch = "application/json"))),
    responses((status = 200, description = "The override", body = MrrOverride, headers(("ETag" = String)))))]
async fn patch_mrr_override(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    Body(body): Body<MrrOverridePatch>,
) -> Result<Response, ApiError> {
    let value = s
        .patch_mrr_override(&cx, id, body, expected(&if_match)?)
        .await
        .map_err(problem)?;
    Ok(tagged(value.version, value)?.into_response())
}

/// Soft-deletes an MRR override; the next build restores the computed MRR.
#[utoipa::path(delete, path = "/revenue/mrr-overrides/{id}", operation_id = "revenue_mrr_overrides_delete", tag = "revenue",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
async fn delete_mrr_override(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
) -> Result<StatusCode, ApiError> {
    s.delete_mrr_override(&cx, id, expected(&if_match)?)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// The exclusions, by source and pattern.
#[utoipa::path(get, path = "/revenue/exclusions", operation_id = "revenue_exclusions_list", tag = "revenue",
    params(ConfigQuery),
    responses((status = 200, description = "The exclusions", body = ExclusionList)))]
async fn list_exclusions(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<ConfigQuery>,
) -> Result<Json<ExclusionList>, ApiError> {
    s.list_exclusions(&cx, &q).await.map(Json).map_err(problem)
}

/// Creates an exclusion. `409 already_exists` for a live row with the same source and pattern.
#[utoipa::path(post, path = "/revenue/exclusions", operation_id = "revenue_exclusions_create", tag = "revenue",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = CreateExclusion,
    responses((status = 201, description = "The exclusion", body = Exclusion, headers(("ETag" = String), ("Location" = String)))))]
async fn create_exclusion(
    State(s): State<Service>,
    cx: Ctx,
    Body(body): Body<CreateExclusion>,
) -> Result<Response, ApiError> {
    let value = s.create_exclusion(&cx, body).await.map_err(problem)?;
    let location = format!("/api/v1/revenue/exclusions/{}", value.id);
    Ok(tagged(value.version, value)?.created(location))
}

/// Changes an exclusion by JSON merge patch.
#[utoipa::path(patch, path = "/revenue/exclusions/{id}", operation_id = "revenue_exclusions_patch", tag = "revenue",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body(content((ExclusionPatch = "application/merge-patch+json"), (ExclusionPatch = "application/json"))),
    responses((status = 200, description = "The exclusion", body = Exclusion, headers(("ETag" = String)))))]
async fn patch_exclusion(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    Body(body): Body<ExclusionPatch>,
) -> Result<Response, ApiError> {
    let value = s
        .patch_exclusion(&cx, id, body, expected(&if_match)?)
        .await
        .map_err(problem)?;
    Ok(tagged(value.version, value)?.into_response())
}

/// Soft-deletes an exclusion.
#[utoipa::path(delete, path = "/revenue/exclusions/{id}", operation_id = "revenue_exclusions_delete", tag = "revenue",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
async fn delete_exclusion(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
) -> Result<StatusCode, ApiError> {
    s.delete_exclusion(&cx, id, expected(&if_match)?)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// The saved segments. Pass one as `segment=<id>` to the customer and movement lists.
#[utoipa::path(get, path = "/revenue/segments", operation_id = "revenue_segments_list", tag = "revenue",
    responses((status = 200, description = "The segments", body = SegmentList)))]
async fn list_segments(State(s): State<Service>, cx: Ctx) -> Result<Json<SegmentList>, ApiError> {
    s.list_segments(&cx).await.map(Json).map_err(problem)
}

/// Saves a segment owned by the caller.
#[utoipa::path(post, path = "/revenue/segments", operation_id = "revenue_segments_create", tag = "revenue",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = CreateSegment,
    responses((status = 201, description = "The segment", body = Segment, headers(("ETag" = String), ("Location" = String)))))]
async fn create_segment(
    State(s): State<Service>,
    cx: Ctx,
    Body(body): Body<CreateSegment>,
) -> Result<Response, ApiError> {
    let value = s.create_segment(&cx, body).await.map_err(problem)?;
    let location = format!("/api/v1/revenue/segments/{}", value.id);
    Ok(tagged(value.version, value)?.created(location))
}

/// Changes a segment by JSON merge patch (its creator or an admin).
#[utoipa::path(patch, path = "/revenue/segments/{id}", operation_id = "revenue_segments_patch", tag = "revenue",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body(content((SegmentPatch = "application/merge-patch+json"), (SegmentPatch = "application/json"))),
    responses((status = 200, description = "The segment", body = Segment, headers(("ETag" = String)))))]
async fn patch_segment(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    Body(body): Body<SegmentPatch>,
) -> Result<Response, ApiError> {
    let value = s
        .patch_segment(&cx, id, body, expected(&if_match)?)
        .await
        .map_err(problem)?;
    Ok(tagged(value.version, value)?.into_response())
}

/// Deletes a segment (its creator or an admin).
#[utoipa::path(delete, path = "/revenue/segments/{id}", operation_id = "revenue_segments_delete", tag = "revenue",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
async fn delete_segment(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
) -> Result<StatusCode, ApiError> {
    s.delete_segment(&cx, id, expected(&if_match)?)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

/// The dbt variables the build computes with, the critical tests and the recorded changes,
/// newest first.
#[utoipa::path(get, path = "/revenue/methodology", operation_id = "revenue_methodology_get", tag = "revenue",
    responses((status = 200, description = "The methodology", body = Methodology)))]
async fn get_methodology(State(s): State<Service>, cx: Ctx) -> Result<Json<Methodology>, ApiError> {
    s.methodology(&cx).await.map(Json).map_err(problem)
}

/// Records a methodology change and raises `revenue.methodology.changed` (revenue admins).
#[utoipa::path(post, path = "/revenue/methodology/changes", operation_id = "revenue_methodology_changes_create", tag = "revenue",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = RecordMethodologyChange,
    responses((status = 201, description = "The change", body = MethodologyChange)))]
async fn record_methodology_change(
    State(s): State<Service>,
    cx: Ctx,
    Body(body): Body<RecordMethodologyChange>,
) -> Result<(StatusCode, Json<MethodologyChange>), ApiError> {
    s.record_methodology_change(&cx, body)
        .await
        .map(|c| (StatusCode::CREATED, Json(c)))
        .map_err(problem)
}

/// The module's routes, mounted once under the standard API prefix.
/// The query of `GET /revenue/catalog/prices/{price_id}`.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct CatalogPriceQuery {
    /// A source key; omitted: the only source.
    source: Option<String>,
    /// ISO currency (lower case); omitted: the price's own.
    currency: Option<String>,
}

/// The query of `GET /revenue/catalog/products`.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
struct CatalogProductsQuery {
    /// A source key; omitted: the only source.
    source: Option<String>,
    /// Text filter over the product name.
    q: Option<String>,
}

/// Whether Stripe prices can be read on this server, and the project's connected sources
/// (`revenue:read`, no data class).
#[utoipa::path(get, path = "/revenue/catalog", operation_id = "revenue_catalog_get", tag = "revenue",
    params(StatusQuery),
    responses((status = 200, description = "The state of the catalog", body = CatalogState)))]
async fn catalog_state(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<StatusQuery>,
) -> Result<Json<CatalogState>, ApiError> {
    s.catalog_state(&cx, q.project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// The Stripe prices of the project, ordered by price id, one page at a time (`revenue:read`,
/// no data class: list prices are not revenue figures).
#[utoipa::path(get, path = "/revenue/catalog/prices", operation_id = "revenue_catalog_prices_list", tag = "revenue",
    params(CatalogQuery),
    responses((status = 200, description = "A page of prices", body = CatalogPage)))]
async fn catalog_prices(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<CatalogQuery>,
) -> Result<Json<CatalogPage>, ApiError> {
    s.catalog_prices(&cx, &q).await.map(Json).map_err(problem)
}

/// One Stripe price in the asked currency (`revenue:read`, no data class).
#[utoipa::path(get, path = "/revenue/catalog/prices/{price_id}", operation_id = "revenue_catalog_price_get", tag = "revenue",
    params(("price_id" = String, Path), CatalogPriceQuery),
    responses((status = 200, description = "The price", body = CatalogPrice)))]
async fn catalog_price(
    State(s): State<Service>,
    cx: Ctx,
    Path(price_id): Path<String>,
    Query(q): Query<CatalogPriceQuery>,
) -> Result<Json<CatalogPrice>, ApiError> {
    s.catalog_price(&cx, q.source.as_deref(), &price_id, q.currency.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// The Stripe products of the project (`revenue:read`, no data class).
#[utoipa::path(get, path = "/revenue/catalog/products", operation_id = "revenue_catalog_products_list", tag = "revenue",
    params(CatalogProductsQuery),
    responses((status = 200, description = "The products", body = CatalogProductList)))]
async fn catalog_products(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<CatalogProductsQuery>,
) -> Result<Json<CatalogProductList>, ApiError> {
    s.catalog_products(&cx, q.source.as_deref(), q.q.as_deref())
        .await
        .map(|items| Json(CatalogProductList { items }))
        .map_err(problem)
}

pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .routes(routes!(status))
        .routes(routes!(catalog_state))
        .routes(routes!(catalog_prices))
        .routes(routes!(catalog_price))
        .routes(routes!(catalog_products))
        .routes(routes!(summary))
        .routes(routes!(mrr_series))
        .routes(routes!(movement_series))
        .routes(routes!(largest_movements))
        .routes(routes!(activities))
        .routes(routes!(cohorts))
        .routes(routes!(customers))
        .routes(routes!(customer))
        .routes(routes!(cashflow))
        .routes(routes!(churn))
        .routes(routes!(metered))
        .routes(routes!(list_sources, create_source))
        .routes(routes!(pause_source))
        .routes(routes!(resume_source))
        .routes(routes!(pull_source))
        .routes(routes!(backfill_source))
        .routes(routes!(replay_source))
        .routes(routes!(list_builds, queue_build))
        .routes(routes!(unmapped))
        .routes(routes!(link_customer))
        .routes(routes!(unlink_customer))
        .routes(routes!(accept_suggestion))
        .routes(routes!(get_seat_settings, patch_seat_settings))
        .routes(routes!(list_price_overrides, create_price_override))
        .routes(routes!(
            get_price_override,
            patch_price_override,
            delete_price_override
        ))
        .routes(routes!(list_mrr_overrides, create_mrr_override))
        .routes(routes!(
            get_mrr_override,
            patch_mrr_override,
            delete_mrr_override
        ))
        .routes(routes!(list_exclusions, create_exclusion))
        .routes(routes!(patch_exclusion, delete_exclusion))
        .routes(routes!(list_segments, create_segment))
        .routes(routes!(patch_segment, delete_segment))
        .routes(routes!(get_methodology))
        .routes(routes!(record_methodology_change));
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}

#[cfg(test)]
mod body_tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use axum::body::Body as HttpBody;

    async fn read(body: &str) -> Result<Body<SeatSettingsPatch>, ApiError> {
        let request = Request::builder()
            .method("PATCH")
            .header("content-type", "application/merge-patch+json")
            .body(HttpBody::from(body.to_owned()))
            .unwrap();
        Body::<SeatSettingsPatch>::from_request(request, &()).await
    }

    fn problem_json(error: &ApiError) -> String {
        serde_json::to_string(error.problem()).unwrap()
    }

    #[tokio::test]
    async fn a_body_is_read_by_the_wrapt_extractor() {
        let Body(patch) = read(r#"{"unlimited_free_threshold": 5}"#).await.unwrap();
        assert_eq!(patch.unlimited_free_threshold, Some(5));

        let unknown = read(r#"{"unlimited_free_treshold": 5}"#)
            .await
            .err()
            .unwrap();
        assert_eq!(unknown.status(), 400);
        let text = problem_json(&unknown);
        assert!(text.contains("unknown_field"), "{text}");
        assert!(text.contains("unlimited_free_threshold"), "{text}");

        let wrong = read(r#"{"unlimited_free_threshold": "many"}"#)
            .await
            .err()
            .unwrap();
        assert_eq!(wrong.status(), 400);
        let text = problem_json(&wrong);
        assert!(text.contains("malformed_request"), "{text}");
        assert!(text.contains("/unlimited_free_threshold"), "{text}");
    }
}
