//! Thin REST handlers for `/api/v1/analytics/catalog` (ADR-0004, ADR-0065, plan DT4 D14). The
//! service authorizes and mutates; these handlers extract, call it and shape the response.

use axum::extract::{Path, Query, State, rejection::QueryRejection};
use axum::response::Response;
use serde_json::Value;
use utoipa_axum::routes;
use wrapt_analytics_api::{
    AnalyticsError, CatalogService, CreateMetric, DimensionList, ListMetrics, MetricList,
    MetricSource, MetricStatus, MetricUsages, MetricVersionView, MetricView, NewMetricVersion,
    UpdateMetric,
};
use wrapt_core::{ErrorCode, FieldError, Problem, Version, VersionConflict};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, Versioned, precondition};

use crate::http::problem;
use crate::service::Service;

const METRICS: &str = "/api/v1/analytics/catalog/metrics";

/// The fields a patch may name; every other metric field defines a version.
const PATCH_FIELDS: [&str; 6] = [
    "name",
    "description",
    "format",
    "owner",
    "tags",
    "precompute_segments",
];

/// The fields of a definition that make a new version (plan D3).
const COMPUTATION_FIELDS: [&str; 17] = [
    "slug",
    "namespace",
    "source",
    "type",
    "unit",
    "event",
    "property",
    "fact",
    "numerator",
    "denominator",
    "population",
    "outcome",
    "window",
    "filters",
    "grain",
    "direction",
    "experiment",
];

/// A merge-patch body read as it was sent, so a computation field can be answered with a
/// pointer and a hint rather than as an unknown field.
#[derive(serde::Deserialize, garde::Validate)]
#[serde(transparent)]
pub(crate) struct RawPatch(#[garde(skip)] Value);

/// A stale `If-Match` is `412` with the metric as it is now.
async fn failure(
    s: &Service,
    cx: &Ctx,
    key: &str,
    expected: Version,
    error: AnalyticsError,
) -> ApiError {
    let AnalyticsError::VersionConflict { current } = error else {
        return problem(error);
    };
    let conflict = ApiError::from(VersionConflict {
        expected,
        actual: current,
    })
    .with_extension("reason", "version_conflict");
    match CatalogService::get(s, cx, key).await {
        Ok(metric) => match serde_json::to_value(&metric) {
            Ok(json) => conflict.with_current(metric.id, json),
            Err(_) => conflict,
        },
        Err(_) => conflict,
    }
}

/// The version the caller names, or the current one for callers that did not send `If-Match`.
async fn expected_version(
    s: &Service,
    cx: &Ctx,
    key: &str,
    if_match: &IfMatch,
) -> Result<Version, ApiError> {
    let pre = precondition(if_match, None)?;
    match pre.expected() {
        Some(version) => Ok(version),
        None => CatalogService::get(s, cx, key)
            .await
            .map(|m| m.version)
            .map_err(problem),
    }
}

fn metric_response(metric: MetricView) -> Response {
    let version = metric.version;
    Versioned::new(version, metric).respond(&IfNoneMatch::default())
}

/// The query string of the catalog list.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListParams {
    /// Text search over key, slug, name and description.
    q: Option<String>,
    /// One namespace.
    namespace: Option<String>,
    /// One source.
    source: Option<MetricSource>,
    /// One status.
    status: Option<MetricStatus>,
    /// One tag.
    tag: Option<String>,
    /// The cursor of the next page.
    cursor: Option<String>,
    /// Page size, 1 to 100 (default 50).
    limit: Option<u32>,
}

/// Lists the metrics the caller may read.
#[utoipa::path(get,path="/analytics/catalog/metrics",operation_id="analytics_metrics_list",tag="analytics",
    params(ListParams),
    responses((status=200,description="A page of metrics",body=MetricList)))]
pub(crate) async fn list(
    State(s): State<Service>,
    cx: Ctx,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<axum::Json<MetricList>, ApiError> {
    let Query(q) = params.map_err(|e| {
        ApiError::new(
            Problem::new(ErrorCode::InvalidQuery)
                .detail(format!("Invalid query: {}", e.body_text())),
        )
    })?;
    let filters = ListMetrics {
        q: q.q,
        namespace: q.namespace,
        source: q.source,
        status: q.status,
        tag: q.tag,
        cursor: q.cursor,
        limit: q.limit,
    };
    CatalogService::list(&s, &cx, filters)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Creates a metric at version 1, as a draft. Send a `spec` or its `yaml`.
#[utoipa::path(post,path="/analytics/catalog/metrics",operation_id="analytics_metrics_create",tag="analytics",
    params(("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key.")),
    request_body=CreateMetric,
    responses((status=201,description="The metric",body=MetricView,headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    Json(body): Json<CreateMetric>,
) -> Result<Response, ApiError> {
    let metric = CatalogService::create(&s, &cx, body)
        .await
        .map_err(problem)?;
    let location = format!("{METRICS}/{}", metric.key);
    let version = metric.version;
    Ok(Versioned::new(version, metric).created(location))
}

/// Reads a metric: its definition, YAML, sentence and certification state. The `ETag` is its
/// row version.
#[utoipa::path(get,path="/analytics/catalog/metrics/{key}",operation_id="analytics_metrics_get",tag="analytics",
    params(("key"=String,Path,description="The metric key, such as `MET-7`."),("If-None-Match"=Option<String>,Header,description="A version tag; the answer is 304 when it is current.")),
    responses((status=200,description="The metric",body=MetricView,headers(("ETag"=String))),
        (status=304,description="Not modified",headers(("ETag"=String)))))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let metric = CatalogService::get(&s, &cx, &key).await.map_err(problem)?;
    let version = metric.version;
    Ok(Versioned::new(version, metric).respond(&if_none))
}

/// Changes display fields (`name`, `description`, `format`, `owner`, `tags`) and
/// `precompute_segments` as a JSON merge patch. A computation field is refused: make a new
/// version instead.
#[utoipa::path(patch,path="/analytics/catalog/metrics/{key}",operation_id="analytics_metrics_update",tag="analytics",
    params(("key"=String,Path,description="The metric key."),("If-Match"=Option<String>,Header,description="The version read, such as `\"3\"`."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((UpdateMetric="application/merge-patch+json"),(UpdateMetric="application/json"))),
    responses((status=200,description="The updated metric",body=MetricView,headers(("ETag"=String)))))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(RawPatch(raw)): Json<RawPatch>,
) -> Result<Response, ApiError> {
    let patch = read_patch(&key, raw)?;
    let expected = expected_version(&s, &cx, &key, &if_match).await?;
    match CatalogService::update(&s, &cx, &key, patch, expected).await {
        Ok(metric) => Ok(metric_response(metric)),
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// Turns a patch body into [`UpdateMetric`]; a computation field is a `422` with a pointer and
/// the hint to use the versions route.
fn read_patch(key: &str, raw: Value) -> Result<UpdateMetric, ApiError> {
    let Value::Object(map) = &raw else {
        return Err(problem(AnalyticsError::Invalid(vec![FieldError::new(
            "",
            "invalid_body",
            "send a JSON object",
        )])));
    };
    let mut errors = Vec::new();
    for name in map.keys() {
        if PATCH_FIELDS.contains(&name.as_str()) {
            continue;
        }
        let pointer = format!("/{}", name.replace('~', "~0").replace('/', "~1"));
        if COMPUTATION_FIELDS.contains(&name.as_str()) {
            errors.push(FieldError::new(
                pointer,
                "computation_field",
                format!(
                    "`{name}` defines the metric's computation; POST a new version to \
                     /analytics/catalog/metrics/{key}/versions instead"
                ),
            ));
        } else {
            errors.push(FieldError::new(
                pointer,
                "unknown_field",
                format!("`{name}` is not a field of a metric patch"),
            ));
        }
    }
    if !errors.is_empty() {
        return Err(problem(AnalyticsError::Invalid(errors)));
    }
    serde_json::from_value(raw).map_err(|e| {
        problem(AnalyticsError::Invalid(vec![FieldError::new(
            "",
            "invalid_body",
            e.to_string(),
        )]))
    })
}

/// Every stored version of a metric, oldest first.
#[utoipa::path(get,path="/analytics/catalog/metrics/{key}/versions",operation_id="analytics_metrics_versions_list",tag="analytics",
    params(("key"=String,Path,description="The metric key.")),
    responses((status=200,description="The versions",body=Vec<MetricVersionView>)))]
pub(crate) async fn versions(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<axum::Json<Vec<MetricVersionView>>, ApiError> {
    s.versions(&cx, &key).await.map(axum::Json).map_err(problem)
}

/// Adds a version with a changed computation; the same computation is `422 no_computation_change`.
#[utoipa::path(post,path="/analytics/catalog/metrics/{key}/versions",operation_id="analytics_metrics_versions_create",tag="analytics",
    params(("key"=String,Path,description="The metric key."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    request_body=NewMetricVersion,
    responses((status=201,description="The metric at its new version",body=MetricView,headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create_version(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<NewMetricVersion>,
) -> Result<Response, ApiError> {
    let expected = expected_version(&s, &cx, &key, &if_match).await?;
    match s.new_version(&cx, &key, body, expected).await {
        Ok(metric) => {
            let location = format!("{METRICS}/{key}/versions/{}", metric.current_version);
            let version = metric.version;
            Ok(Versioned::new(version, metric).created(location))
        }
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// One stored version, exactly as it was made.
#[utoipa::path(get,path="/analytics/catalog/metrics/{key}/versions/{n}",operation_id="analytics_metrics_versions_get",tag="analytics",
    params(("key"=String,Path,description="The metric key."),("n"=u32,Path,description="The version number.")),
    responses((status=200,description="The version",body=MetricVersionView)))]
pub(crate) async fn version(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, n)): Path<(String, String)>,
) -> Result<axum::Json<MetricVersionView>, ApiError> {
    let n = n
        .parse::<u32>()
        .map_err(|_| problem(AnalyticsError::NotFound))?;
    s.version(&cx, &key, n)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Records the caller's approval of the current version. The metric is certified when its owner
/// and a different certifier of its namespace have both approved.
#[utoipa::path(post,path="/analytics/catalog/metrics/{key}:certify",operation_id="analytics_metrics_certify",tag="analytics",
    params(("key"=String,Path,description="The metric key."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The metric",body=MetricView,headers(("ETag"=String)))))]
pub(crate) async fn certify(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = expected_version(&s, &cx, &key, &if_match).await?;
    match s.certify(&cx, &key, expected).await {
        Ok(metric) => Ok(metric_response(metric)),
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// Deprecates a metric (its owner or an administrator). Queries still answer.
#[utoipa::path(post,path="/analytics/catalog/metrics/{key}:deprecate",operation_id="analytics_metrics_deprecate",tag="analytics",
    params(("key"=String,Path,description="The metric key."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The metric",body=MetricView,headers(("ETag"=String)))))]
pub(crate) async fn deprecate(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = expected_version(&s, &cx, &key, &if_match).await?;
    match s.deprecate(&cx, &key, expected).await {
        Ok(metric) => Ok(metric_response(metric)),
        Err(e) => Err(failure(&s, &cx, &key, expected, e).await),
    }
}

/// What links to a metric: experiments, dashboards, tiles, alerts, loops and any other entity
/// the caller may see, by key and title.
#[utoipa::path(get,path="/analytics/catalog/metrics/{key}/usages",operation_id="analytics_metrics_usages",tag="analytics",
    params(("key"=String,Path,description="The metric key.")),
    responses((status=200,description="The linking entities",body=MetricUsages)))]
pub(crate) async fn usages(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<axum::Json<MetricUsages>, ApiError> {
    s.usages(&cx, &key).await.map(axum::Json).map_err(problem)
}

/// The fields a filter or breakdown may use.
#[utoipa::path(get,path="/analytics/catalog/dimensions",operation_id="analytics_dimensions_list",tag="analytics",
    responses((status=200,description="The dimension catalog",body=DimensionList)))]
pub(crate) async fn dimensions(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<axum::Json<DimensionList>, ApiError> {
    s.dimensions(&cx).map(axum::Json).map_err(problem)
}

/// Adds the catalog routes to the module's router.
pub(crate) fn add_routes(api: ApiRouter<Service>) -> ApiRouter<Service> {
    api.routes(routes!(list, create))
        .routes(routes!(get, update))
        .routes(routes!(versions, create_version))
        .routes(routes!(version))
        .routes(routes!(usages))
        .routes(routes!(certify))
        .routes(routes!(deprecate))
        .routes(routes!(dimensions))
}
