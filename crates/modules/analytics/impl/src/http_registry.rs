//! Thin REST handlers for the event registry under `/api/v1/analytics/catalog/events`
//! (ADR-0004, PRD-07 PA-FR-07 to PA-FR-13, plan DT6 I2). The service authorizes and mutates;
//! these handlers extract, call it and shape the response. The registry list is
//! `GET /analytics/catalog/events` in `http_query`.

use axum::extract::Path;
use axum::response::Response;
use utoipa_axum::routes;
use wrapt_analytics_api::{
    AnalyticsError, DeprecateEvent, EventDefinitionView, EventPropertyDef, NewEventDefinition,
    RegistryService, SetStrict, TrackingPlan, TrackingPlanVersion, UpdateEventDefinition,
};
use wrapt_core::{FieldError, Version, VersionConflict};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, Versioned, precondition};

use crate::http::problem;
use crate::service::Service;

const EVENTS: &str = "/api/v1/analytics/catalog/events";

/// A stale `If-Match` is `412` with the definition as it is now.
async fn failure(
    s: &Service,
    cx: &Ctx,
    namespace: &str,
    name: &str,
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
    match RegistryService::get_definition(s, cx, namespace, name).await {
        Ok(view) => match serde_json::to_value(&view) {
            Ok(json) => conflict.with_current(view.id, json),
            Err(_) => conflict,
        },
        Err(_) => conflict,
    }
}

/// The version the caller names, or the current one for callers that did not send `If-Match`.
async fn expected_version(
    s: &Service,
    cx: &Ctx,
    namespace: &str,
    name: &str,
    if_match: &IfMatch,
) -> Result<Version, ApiError> {
    let pre = precondition(if_match, None)?;
    match pre.expected() {
        Some(version) => Ok(version),
        None => RegistryService::get_definition(s, cx, namespace, name)
            .await
            .map(|d| d.version)
            .map_err(problem),
    }
}

fn definition_response(view: EventDefinitionView) -> Response {
    let version = view.version;
    Versioned::new(version, view).respond(&IfNoneMatch::default())
}

/// Defines an event: `draft` unless `status: active`. A new `object_action` name in a namespace
/// of an existing property.
#[utoipa::path(post,path="/analytics/catalog/events",operation_id="analytics_events_create",tag="analytics",
    params(("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key.")),
    request_body=NewEventDefinition,
    responses((status=201,description="The definition",body=EventDefinitionView,headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Json(body): Json<NewEventDefinition>,
) -> Result<Response, ApiError> {
    let view = RegistryService::create_definition(&s, &cx, body)
        .await
        .map_err(problem)?;
    let location = format!("{EVENTS}/{}/{}", view.namespace, view.name);
    let version = view.version;
    Ok(Versioned::new(version, view).created(location))
}

/// One definition with its properties and the metrics that read it. The `ETag` is its row
/// version.
#[utoipa::path(get,path="/analytics/catalog/events/{namespace}/{name}",operation_id="analytics_events_get",tag="analytics",
    params(("namespace"=String,Path,description="The identity namespace."),("name"=String,Path,description="The event name."),("If-None-Match"=Option<String>,Header,description="A version tag; the answer is 304 when it is current.")),
    responses((status=200,description="The definition",body=EventDefinitionView,headers(("ETag"=String))),
        (status=304,description="Not modified",headers(("ETag"=String)))))]
pub(crate) async fn get(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Path((namespace, name)): Path<(String, String)>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let view = RegistryService::get_definition(&s, &cx, &namespace, &name)
        .await
        .map_err(problem)?;
    let version = view.version;
    Ok(Versioned::new(version, view).respond(&if_none))
}

/// Changes a definition: description, owner, source, task, status (`active` or `blocked`) and
/// the whole property list; the fields sent replace the stored ones.
#[utoipa::path(patch,path="/analytics/catalog/events/{namespace}/{name}",operation_id="analytics_events_update",tag="analytics",
    params(("namespace"=String,Path,description="The identity namespace."),("name"=String,Path,description="The event name."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((UpdateEventDefinition="application/merge-patch+json"),(UpdateEventDefinition="application/json"))),
    responses((status=200,description="The updated definition",body=EventDefinitionView,headers(("ETag"=String)))))]
pub(crate) async fn update(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Path((namespace, name)): Path<(String, String)>,
    if_match: IfMatch,
    Json(patch): Json<UpdateEventDefinition>,
) -> Result<Response, ApiError> {
    let expected = expected_version(&s, &cx, &namespace, &name, &if_match).await?;
    match RegistryService::update_definition(&s, &cx, &namespace, &name, patch, expected).await {
        Ok(view) => Ok(definition_response(view)),
        Err(e) => Err(failure(&s, &cx, &namespace, &name, expected, e).await),
    }
}

/// Deprecates an event (its owner or an administrator). It stays queryable, with warnings on the
/// metrics that read it; `block_after` blocks it at the edge from that time on.
#[utoipa::path(post,path="/analytics/catalog/events/{namespace}/{name}:deprecate",operation_id="analytics_events_deprecate",tag="analytics",
    params(("namespace"=String,Path,description="The identity namespace."),("name"=String,Path,description="The event name."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    request_body=DeprecateEvent,
    responses((status=200,description="The definition",body=EventDefinitionView,headers(("ETag"=String)))))]
pub(crate) async fn deprecate(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Path((namespace, name)): Path<(String, String)>,
    if_match: IfMatch,
    Json(body): Json<DeprecateEvent>,
) -> Result<Response, ApiError> {
    let expected = expected_version(&s, &cx, &namespace, &name, &if_match).await?;
    match RegistryService::deprecate_definition(&s, &cx, &namespace, &name, body, expected).await {
        Ok(view) => Ok(definition_response(view)),
        Err(e) => Err(failure(&s, &cx, &namespace, &name, expected, e).await),
    }
}

/// Declares or replaces one property of an event (`PATCH`: ADR-0004 has no `PUT`). The body is
/// the whole property definition, so a member left out takes its default. The name in the body
/// is the one in the path.
#[utoipa::path(patch,path="/analytics/catalog/events/{namespace}/{name}/properties/{property}",operation_id="analytics_events_property_patch",tag="analytics",
    params(("namespace"=String,Path,description="The identity namespace."),("name"=String,Path,description="The event name."),("property"=String,Path,description="The property name."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((EventPropertyDef="application/merge-patch+json"),(EventPropertyDef="application/json"))),
    responses((status=200,description="The definition",body=EventDefinitionView,headers(("ETag"=String)))))]
pub(crate) async fn put_property(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Path((namespace, name, property)): Path<(String, String, String)>,
    if_match: IfMatch,
    Json(body): Json<EventPropertyDef>,
) -> Result<Response, ApiError> {
    if body.name != property {
        return Err(problem(AnalyticsError::Invalid(vec![FieldError::new(
            "/name",
            "name_mismatch",
            "the property name in the body is not the one in the path",
        )])));
    }
    let expected = expected_version(&s, &cx, &namespace, &name, &if_match).await?;
    match RegistryService::put_property(&s, &cx, &namespace, &name, body, expected).await {
        Ok(view) => Ok(definition_response(view)),
        Err(e) => Err(failure(&s, &cx, &namespace, &name, expected, e).await),
    }
}

/// Removes one property of an event; the answer is the definition without it.
#[utoipa::path(delete,path="/analytics/catalog/events/{namespace}/{name}/properties/{property}",operation_id="analytics_events_property_delete",tag="analytics",
    params(("namespace"=String,Path,description="The identity namespace."),("name"=String,Path,description="The event name."),("property"=String,Path,description="The property name."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The definition",body=EventDefinitionView,headers(("ETag"=String)))))]
pub(crate) async fn delete_property(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Path((namespace, name, property)): Path<(String, String, String)>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = expected_version(&s, &cx, &namespace, &name, &if_match).await?;
    match RegistryService::delete_property(&s, &cx, &namespace, &name, &property, expected).await {
        Ok(view) => Ok(definition_response(view)),
        Err(e) => Err(failure(&s, &cx, &namespace, &name, expected, e).await),
    }
}

/// A namespace's plan state: strict mode, newest version and the number of events.
#[utoipa::path(get,path="/analytics/catalog/events/{namespace}/plan",operation_id="analytics_events_plan_get",tag="analytics",
    params(("namespace"=String,Path,description="The identity namespace.")),
    responses((status=200,description="The plan",body=TrackingPlan)))]
pub(crate) async fn plan(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Path(namespace): Path<String>,
) -> Result<axum::Json<TrackingPlan>, ApiError> {
    RegistryService::plan(&s, &cx, &namespace)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Turns strict mode on or off (administrators). In strict mode the edge drops unplanned events
/// and violations.
#[utoipa::path(patch,path="/analytics/catalog/events/{namespace}/plan",operation_id="analytics_events_plan_patch",tag="analytics",
    params(("namespace"=String,Path,description="The identity namespace."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((SetStrict="application/merge-patch+json"),(SetStrict="application/json"))),
    responses((status=200,description="The plan",body=TrackingPlan)))]
pub(crate) async fn set_strict(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Path(namespace): Path<String>,
    Json(body): Json<SetStrict>,
) -> Result<axum::Json<TrackingPlan>, ApiError> {
    RegistryService::set_strict(&s, &cx, &namespace, body)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// The tracking plan versions of a namespace, newest first.
#[utoipa::path(get,path="/analytics/catalog/events/{namespace}/plan/versions",operation_id="analytics_events_plan_versions",tag="analytics",
    params(("namespace"=String,Path,description="The identity namespace.")),
    responses((status=200,description="The versions",body=Vec<TrackingPlanVersion>)))]
pub(crate) async fn plan_versions(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Path(namespace): Path<String>,
) -> Result<axum::Json<Vec<TrackingPlanVersion>>, ApiError> {
    RegistryService::plan_versions(&s, &cx, &namespace)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// One tracking plan version with the whole plan as it was.
#[utoipa::path(get,path="/analytics/catalog/events/{namespace}/plan/versions/{n}",operation_id="analytics_events_plan_version",tag="analytics",
    params(("namespace"=String,Path,description="The identity namespace."),("n"=u32,Path,description="The version number.")),
    responses((status=200,description="The version",body=TrackingPlanVersion)))]
pub(crate) async fn plan_version(
    axum::extract::State(s): axum::extract::State<Service>,
    cx: Ctx,
    Path((namespace, n)): Path<(String, String)>,
) -> Result<axum::Json<TrackingPlanVersion>, ApiError> {
    let n = n
        .parse::<u32>()
        .map_err(|_| problem(AnalyticsError::NotFound))?;
    RegistryService::plan_version(&s, &cx, &namespace, n)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Adds the registry routes to the module's router.
pub(crate) fn add_routes(api: ApiRouter<Service>) -> ApiRouter<Service> {
    api.routes(routes!(create))
        .routes(routes!(get, update))
        .routes(routes!(deprecate))
        .routes(routes!(put_property, delete_property))
        .routes(routes!(plan, set_strict))
        .routes(routes!(plan_versions))
        .routes(routes!(plan_version))
}
