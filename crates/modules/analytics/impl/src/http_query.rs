//! Thin REST handlers for the query endpoints (ADR-0004 custom methods, plan DT4 D14):
//! `POST /analytics/metrics/{key}:query`, `POST /analytics:query`,
//! `POST /analytics/experiments/{key}:evaluate` and `GET /analytics/catalog/events`. The three
//! `POST`s are reads (`wrapt_http::is_read_class` knows `:query` and `:evaluate`), so they need
//! no idempotency key and pass read-only maintenance. The service authorizes and queries; these
//! handlers extract, call it and shape the response.

use axum::extract::{Path, Query, State, rejection::QueryRejection};
use utoipa_axum::routes;
use wrapt_analytics_api::{
    AdHocQuery, AdHocResult, CatalogEvent, EvaluateRequest, EvaluateResult, IngestHealth,
    MetricQueryRequest, MetricQueryResponse, QueryService,
};
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};

use crate::http::problem;
use crate::service::Service;

/// A request body of the query types, which carry no field rules of their own beyond what the
/// compiler validates (it answers with JSON pointers).
#[derive(serde::Deserialize, garde::Validate)]
#[serde(transparent)]
pub(crate) struct Body<T>(#[garde(skip)] T);

/// A metric's series: the certified version unless `version` pins another, with segments, a
/// comparison and `meta` (freshness, units, definition changes).
#[utoipa::path(post,path="/analytics/metrics/{key}:query",operation_id="analytics_metrics_query",tag="analytics",
    params(("key"=String,Path,description="The metric key, such as `MET-7`.")),
    request_body=MetricQueryRequest,
    responses((status=200,description="The series",body=MetricQueryResponse)))]
pub(crate) async fn query_metric(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(Body(body)): Json<Body<MetricQueryRequest>>,
) -> Result<axum::Json<MetricQueryResponse>, ApiError> {
    QueryService::query_metric(&s, &cx, &key, body)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// An ad hoc query: `trend`, `breakdown`, `funnel` or `retention` (the `kind` field).
#[utoipa::path(post,path="/analytics:query",operation_id="analytics_query",tag="analytics",
    request_body=AdHocQuery,
    responses((status=200,description="The result",body=AdHocResult)))]
pub(crate) async fn query(
    State(s): State<Service>,
    cx: Ctx,
    Json(Body(body)): Json<Body<AdHocQuery>>,
) -> Result<axum::Json<AdHocResult>, ApiError> {
    QueryService::query(&s, &cx, body)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Per-arm sufficient statistics of pinned metrics for an experiment, as the stats engine reads
/// them. `{key}` is the experiment's key in its exposure events.
#[utoipa::path(post,path="/analytics/experiments/{key}:evaluate",operation_id="analytics_experiments_evaluate",tag="analytics",
    params(("key"=String,Path,description="The experiment key, such as `AB-1`.")),
    request_body=EvaluateRequest,
    responses((status=200,description="The sums per metric and arm, and diagnostics",body=EvaluateResult)))]
pub(crate) async fn evaluate(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(Body(body)): Json<Body<EvaluateRequest>>,
) -> Result<axum::Json<EvaluateResult>, ApiError> {
    QueryService::evaluate(&s, &cx, &key, body)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// The query string of the event catalog.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct SeenParams {
    /// Only this namespace.
    namespace: Option<String>,
    /// Only this property (its slug).
    property: Option<String>,
}

/// The event catalog: registry definitions and events seen in the last seven days, with status,
/// owner, description, seven-day volume and first and last seen.
#[utoipa::path(get,path="/analytics/catalog/events",operation_id="analytics_catalog_events",tag="analytics",
    params(SeenParams),
    responses((status=200,description="The events, most frequent first",body=Vec<CatalogEvent>)))]
pub(crate) async fn seen_events(
    State(s): State<Service>,
    cx: Ctx,
    params: Result<Query<SeenParams>, QueryRejection>,
) -> Result<axum::Json<Vec<CatalogEvent>>, ApiError> {
    let Query(q) = params.map_err(|e| {
        ApiError::new(
            Problem::new(ErrorCode::InvalidQuery)
                .detail(format!("Invalid query: {}", e.body_text())),
        )
    })?;
    s.catalog_events(&cx, q.namespace.as_deref(), q.property.as_deref())
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// The query string of the ingestion health.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct HealthParams {
    /// The identity namespace.
    namespace: String,
    /// The window in hours, 1 to 168 (default 24).
    hours: Option<u32>,
}

/// The ingestion health of a namespace (PA-FR-55): events per second, rejected and dropped
/// messages by reason, registry violations, personal-data removals, late events, the duplicate
/// rate and the SDK versions. Administrators only.
#[utoipa::path(get,path="/analytics/health",operation_id="analytics_health",tag="analytics",
    params(HealthParams),
    responses((status=200,description="The ingestion health",body=IngestHealth)))]
pub(crate) async fn health(
    State(s): State<Service>,
    cx: Ctx,
    params: Result<Query<HealthParams>, QueryRejection>,
) -> Result<axum::Json<IngestHealth>, ApiError> {
    let Query(q) = params.map_err(|e| {
        ApiError::new(
            Problem::new(ErrorCode::InvalidQuery)
                .detail(format!("Invalid query: {}", e.body_text()))
                .field_error(wrapt_core::FieldError::new(
                    "/namespace",
                    "invalid_parameter",
                    "`namespace` is required",
                )),
        )
    })?;
    s.ingest_health(&cx, &q.namespace, q.hours)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Adds the query routes to the module's router.
pub(crate) fn add_routes(api: ApiRouter<Service>) -> ApiRouter<Service> {
    api.routes(routes!(health))
        .routes(routes!(query_metric))
        .routes(routes!(query))
        .routes(routes!(evaluate))
        .routes(routes!(seen_events))
}
