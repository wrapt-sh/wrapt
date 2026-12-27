//! REST handlers for `/api/v1/analytics/annotations` (plan DT6 D2, ADR-0004). The service
//! authorizes and mutates; these handlers extract, call it and shape the response.

use axum::extract::{Path, Query, State, rejection::QueryRejection};
use axum::http::header::LOCATION;
use axum::http::{HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, Annotation, AnnotationKind, AnnotationList, AnnotationService, ImpactQuery,
    ImpactResponse, ImpactService, ListAnnotations, NewAnnotation,
};
use wrapt_core::{ErrorCode, Problem, Timestamp};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ProjectParam, ResponseResources};

use crate::http::problem;
use crate::service::Service;

const ITEMS: &str = "/api/v1/analytics/annotations";

/// The query string of the list.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListParams {
    /// One namespace; annotations without a namespace match too.
    namespace: Option<String>,
    /// Only annotations at or after this time.
    from: Option<Timestamp>,
    /// Only annotations before this time.
    to: Option<Timestamp>,
    /// One kind.
    kind: Option<AnnotationKind>,
    /// One ref, exactly.
    #[serde(rename = "ref")]
    #[param(rename = "ref")]
    reference: Option<String>,
    /// `asc` (default) or `desc`; a cursor only works with the order that made it.
    #[param(inline)]
    order: Option<wrapt_analytics_api::AnnotationOrder>,
    /// The cursor of the next page.
    cursor: Option<String>,
    /// Page size, 1 to 200 (default 50).
    limit: Option<u32>,
    /// The project (slug or id); `all` lists every project the caller reaches. Ignored while
    /// project isolation is off.
    project: Option<String>,
}

fn id_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse::<Uuid>()
        .map_err(|_| problem(AnalyticsError::NotFound))
}

fn declared(mut response: Response, id: Uuid) -> Response {
    response
        .extensions_mut()
        .insert(ResponseResources(vec![id]));
    response
}

/// Lists the annotations in `(at, id)` order, ascending or (`order=desc`) newest first. Archived ones are left out.
#[utoipa::path(get,path="/analytics/annotations",operation_id="analytics_annotations_list",tag="analytics",
    params(ListParams),
    responses((status=200,description="A page of annotations",body=AnnotationList)))]
pub(crate) async fn list(
    State(s): State<Service>,
    cx: Ctx,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<axum::Json<AnnotationList>, ApiError> {
    let Query(q) = params.map_err(|e| {
        ApiError::new(
            Problem::new(ErrorCode::InvalidQuery)
                .detail(format!("Invalid query: {}", e.body_text())),
        )
    })?;
    let filters = ListAnnotations {
        namespace: q.namespace,
        from: q.from,
        to: q.to,
        kind: q.kind,
        reference: q.reference,
        order: q.order,
        cursor: q.cursor,
        limit: q.limit,
    };
    s.list_annotations_in(&cx, filters, q.project.as_deref())
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Makes a manual annotation.
#[utoipa::path(post,path="/analytics/annotations",operation_id="analytics_annotations_create",tag="analytics",
    params(("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key."),
        ("project"=Option<String>,Query,description="The project (slug or id); the caller's only project, or the first while isolation is off, when absent.")),
    request_body=NewAnnotation,
    responses((status=201,description="The annotation",body=Annotation,headers(("Location"=String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<NewAnnotation>,
) -> Result<Response, ApiError> {
    let made = s
        .create_annotation_in(&cx, body, project.as_deref(), None)
        .await
        .map_err(problem)?;
    let location = format!("{ITEMS}/{}", made.id);
    let id = made.id;
    let mut response = (StatusCode::CREATED, axum::Json(made)).into_response();
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(LOCATION, value);
    }
    Ok(declared(response, id))
}

/// Reads an annotation. A change whose source the caller may not see comes back restricted.
#[utoipa::path(get,path="/analytics/annotations/{id}",operation_id="analytics_annotations_get",tag="analytics",
    params(("id"=String,Path,description="The annotation's id.")),
    responses((status=200,description="The annotation",body=Annotation)))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<axum::Json<Annotation>, ApiError> {
    AnnotationService::get(&s, &cx, id_of(&id)?)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Archives a manual annotation (its creator or an administrator). An archived annotation leaves
/// charts and confounder lists. Archiving twice keeps the first time.
#[utoipa::path(post,path="/analytics/annotations/{id}:archive",operation_id="analytics_annotations_archive",tag="analytics",
    params(("id"=String,Path,description="The annotation's id."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The archived annotation",body=Annotation)))]
pub(crate) async fn archive(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    let done = AnnotationService::archive(&s, &cx, id)
        .await
        .map_err(problem)?;
    Ok(declared(axum::Json(done).into_response(), id))
}

/// A request body of the impact query, which has no field rules beyond its shape.
#[derive(serde::Deserialize, garde::Validate)]
#[serde(transparent)]
pub(crate) struct Body<T>(#[garde(skip)] T);

/// Pre/post readouts of changes (ADR-0069 §2): one annotation's readouts (`annotation_id`, with
/// `metric_keys` or the default metrics), or "what moved" (`metric_key` with a range): every
/// visible annotation in the range with that metric's readout, ranked. A read: no idempotency
/// key. At most 20 readouts are computed per call; the rest come back `pending`. Metrics the
/// caller may not read are left out of lists and answer `403` when asked for by key.
#[utoipa::path(post,path="/analytics/impact:query",operation_id="analytics_impact_query",tag="analytics",
    request_body=ImpactQuery,
    responses((status=200,description="The readouts",body=ImpactResponse)))]
pub(crate) async fn impact_query(
    State(s): State<Service>,
    cx: Ctx,
    Json(Body(body)): Json<Body<ImpactQuery>>,
) -> Result<axum::Json<ImpactResponse>, ApiError> {
    ImpactService::query(&s, &cx, body)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Adds the annotation routes to the module's router.
pub(crate) fn add_routes(api: ApiRouter<Service>) -> ApiRouter<Service> {
    api.routes(routes!(list, create))
        .routes(routes!(get))
        .routes(routes!(archive))
        .routes(routes!(impact_query))
}
