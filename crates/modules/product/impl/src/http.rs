//! Thin REST handlers for `/api/v1/product` (ADR-0004, plan DT6 D9). The service authorizes and
//! mutates; these handlers extract, call it and shape the response. There is no `PUT`.

use axum::extract::{Path, Query, State, rejection::QueryRejection};
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::{ErrorCode, FieldError, Problem, Version, VersionConflict};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, ProjectParam, Versioned, precondition,
};
use wrapt_product_api::{
    CreateDashboard, CreateInsight, Dashboard, DashboardList, InsightList, ListInsights,
    ListWorkspaces, ProductError, ProductService, ProductWorkspaces, SavedInsight, UpdateDashboard,
    UpdateInsight, WorkspaceDetail, WorkspaceList,
};

use crate::service::Service;

/// A service error as a problem.
pub(crate) fn problem(error: ProductError, expected: Option<Version>) -> ApiError {
    match error {
        ProductError::Validation(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        ProductError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The product analytics module is turned off."),
        ProductError::AnalyticsUnavailable => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The analytics module is not enabled.")
            .with_extension("module_code", "analytics_unavailable"),
        ProductError::NotFound => ApiError::from_code(ErrorCode::NotFound),
        ProductError::Forbidden => ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("Only the owner or an administrator can change this."),
        ProductError::AgentWriteUnavailable => ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("Agents cannot write dashboards or insights yet.")
            .with_extension("reason", "agent_write_unavailable"),
        ProductError::Conflict(reason) => ApiError::from_code(ErrorCode::Conflict)
            .with_detail(match reason.as_str() {
                "archived" => "The resource is archived.",
                "slug_in_use" => "The slug is already used by a dashboard.",
                other => other,
            })
            .with_extension("reason", reason),
        ProductError::PreconditionFailed { current } => ApiError::from(VersionConflict {
            expected: expected.unwrap_or(current),
            actual: current,
        }),
        ProductError::ProjectRequired => ApiError::from_code(ErrorCode::ProjectRequired),
        ProductError::ProjectModuleDisabled => {
            ApiError::from_code(ErrorCode::ProjectModuleDisabled)
        }
        ProductError::ProjectArchived => ApiError::from_code(ErrorCode::ProjectArchived),
        ProductError::Unavailable => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The analytics data is not available now."),
        ProductError::Internal => ApiError::from_code(ErrorCode::Internal),
    }
}

fn plain(error: ProductError) -> ApiError {
    problem(error, None)
}

/// The query string of the dashboard list.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct ArchivedQuery {
    /// `true` lists archived dashboards, `false` (the default) the others.
    #[serde(default)]
    archived: bool,
}

fn invalid_query(e: &QueryRejection) -> ApiError {
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(format!("Invalid query: {}", e.body_text()))
            .field_error(FieldError::new(
                "/",
                "invalid_parameter",
                "`archived` is true or false and `kind` a known insight kind",
            )),
    )
}

/// Lists dashboards by name.
#[utoipa::path(get,path="/product/dashboards",operation_id="product_dashboards_list",tag="product",
    params(ArchivedQuery,("project"=Option<String>,Query,description="The project (slug or id); `all` lists every project the caller reaches. Ignored while project isolation is off.")),
    responses((status=200,description="The dashboards",body=DashboardList)))]
pub(crate) async fn list_dashboards(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    q: Result<Query<ArchivedQuery>, QueryRejection>,
) -> Result<axum::Json<DashboardList>, ApiError> {
    let Query(q) = q.map_err(|e| invalid_query(&e))?;
    s.list_dashboards_in(&cx, q.archived, project.as_deref())
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// Creates a dashboard owned by the caller.
#[utoipa::path(post,path="/product/dashboards",operation_id="product_dashboards_create",tag="product",
    params(("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key."),
        ("project"=Option<String>,Query,description="The project (slug or id); the caller's only project, or the first while isolation is off, when absent.")),
    request_body=CreateDashboard,
    responses((status=201,description="The dashboard",body=Dashboard,headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create_dashboard(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<CreateDashboard>,
) -> Result<Response, ApiError> {
    let made = s
        .create_dashboard_in(&cx, body, project.as_deref())
        .await
        .map_err(plain)?;
    let location = format!("/api/v1/product/dashboards/{}", made.slug);
    Ok(Versioned::new(made.version, made).created(location))
}

/// Reads a dashboard. The `ETag` is its version.
#[utoipa::path(get,path="/product/dashboards/{slug}",operation_id="product_dashboards_get",tag="product",
    params(("slug"=String,Path,description="The dashboard's slug."),("If-None-Match"=Option<String>,Header,description="A version tag; the answer is 304 when it is current.")),
    responses((status=200,description="The dashboard",body=Dashboard,headers(("ETag"=String))),
        (status=304,description="Not modified",headers(("ETag"=String)))))]
pub(crate) async fn get_dashboard(
    State(s): State<Service>,
    cx: Ctx,
    Path(slug): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let made = s.get_dashboard(&cx, &slug).await.map_err(plain)?;
    Ok(Versioned::new(made.version, made).respond(&if_none))
}

/// Changes a dashboard as a JSON merge patch; `cards` replaces the ordered list.
#[utoipa::path(patch,path="/product/dashboards/{slug}",operation_id="product_dashboards_update",tag="product",
    params(("slug"=String,Path,description="The dashboard's slug."),("If-Match"=Option<String>,Header,description="The version read, such as `\"3\"`."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((UpdateDashboard="application/merge-patch+json"),(UpdateDashboard="application/json"))),
    responses((status=200,description="The updated dashboard",body=Dashboard,headers(("ETag"=String)))))]
pub(crate) async fn update_dashboard(
    State(s): State<Service>,
    cx: Ctx,
    Path(slug): Path<String>,
    if_match: IfMatch,
    Json(body): Json<UpdateDashboard>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let made = s
        .update_dashboard(&cx, &slug, body, expected)
        .await
        .map_err(|e| problem(e, expected))?;
    Ok(Versioned::new(made.version, made).into_response())
}

/// Archives a dashboard; it leaves the lists and keeps its slug.
#[utoipa::path(post,path="/product/dashboards/{slug}:archive",operation_id="product_dashboards_archive",tag="product",
    params(("slug"=String,Path,description="The dashboard's slug."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The archived dashboard",body=Dashboard,headers(("ETag"=String)))))]
pub(crate) async fn archive_dashboard(
    State(s): State<Service>,
    cx: Ctx,
    Path(slug): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let made = s
        .archive_dashboard(&cx, &slug, expected)
        .await
        .map_err(|e| problem(e, expected))?;
    Ok(Versioned::new(made.version, made).into_response())
}

/// Lists saved insights by name.
#[utoipa::path(get,path="/product/insights",operation_id="product_insights_list",tag="product",
    params(ListInsights,("project"=Option<String>,Query,description="The project (slug or id); `all` lists every project the caller reaches. Ignored while project isolation is off.")),
    responses((status=200,description="The insights",body=InsightList)))]
pub(crate) async fn list_insights(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    q: Result<Query<ListInsights>, QueryRejection>,
) -> Result<axum::Json<InsightList>, ApiError> {
    let Query(q) = q.map_err(|e| invalid_query(&e))?;
    s.list_insights_in(&cx, q, project.as_deref())
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// Creates a saved insight owned by the caller.
#[utoipa::path(post,path="/product/insights",operation_id="product_insights_create",tag="product",
    params(("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key."),
        ("project"=Option<String>,Query,description="The project (slug or id); the caller's only project, or the first while isolation is off, when absent.")),
    request_body=CreateInsight,
    responses((status=201,description="The insight",body=SavedInsight,headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create_insight(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<CreateInsight>,
) -> Result<Response, ApiError> {
    let made = s
        .create_insight_in(&cx, body, project.as_deref())
        .await
        .map_err(plain)?;
    let location = format!("/api/v1/product/insights/{}", made.id);
    Ok(Versioned::new(made.version, made).created(location))
}

/// Reads a saved insight. The `ETag` is its version.
#[utoipa::path(get,path="/product/insights/{id}",operation_id="product_insights_get",tag="product",
    params(("id"=Uuid,Path,description="The insight's id."),("If-None-Match"=Option<String>,Header,description="A version tag; the answer is 304 when it is current.")),
    responses((status=200,description="The insight",body=SavedInsight,headers(("ETag"=String))),
        (status=304,description="Not modified",headers(("ETag"=String)))))]
pub(crate) async fn get_insight(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let made = s.get_insight(&cx, id).await.map_err(plain)?;
    Ok(Versioned::new(made.version, made).respond(&if_none))
}

/// Changes an insight's name, query or namespace as a JSON merge patch.
#[utoipa::path(patch,path="/product/insights/{id}",operation_id="product_insights_update",tag="product",
    params(("id"=Uuid,Path,description="The insight's id."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((UpdateInsight="application/merge-patch+json"),(UpdateInsight="application/json"))),
    responses((status=200,description="The updated insight",body=SavedInsight,headers(("ETag"=String)))))]
pub(crate) async fn update_insight(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    Json(body): Json<UpdateInsight>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let made = s
        .update_insight(&cx, id, body, expected)
        .await
        .map_err(|e| problem(e, expected))?;
    Ok(Versioned::new(made.version, made).into_response())
}

/// Archives an insight; dashboards that already embed it keep the card.
#[utoipa::path(post,path="/product/insights/{id}:archive",operation_id="product_insights_archive",tag="product",
    params(("id"=Uuid,Path,description="The insight's id."),("If-Match"=Option<String>,Header,description="The version read."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The archived insight",body=SavedInsight,headers(("ETag"=String)))))]
pub(crate) async fn archive_insight(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let made = s
        .archive_insight(&cx, id, expected)
        .await
        .map_err(|e| problem(e, expected))?;
    Ok(Versioned::new(made.version, made).into_response())
}

/// Lists workspaces (product accounts), most active first, with their CRM company chip, weekly
/// active users and account metrics; MRR and plan only for callers holding `dc:revenue`.
#[utoipa::path(get,path="/product/workspaces",operation_id="product_workspaces_list",tag="product",
    params(ListWorkspaces),
    responses((status=200,description="The workspaces",body=WorkspaceList)))]
pub(crate) async fn list_workspaces(
    State(s): State<Service>,
    cx: Ctx,
    q: Result<Query<ListWorkspaces>, QueryRejection>,
) -> Result<axum::Json<WorkspaceList>, ApiError> {
    let Query(q) = q.map_err(|e| invalid_query(&e))?;
    s.workspaces(&cx, q).await.map(axum::Json).map_err(plain)
}

/// Reads one workspace with its last 28 days of active users (the account drawer).
#[utoipa::path(get,path="/product/workspaces/{namespace}/{account_id}",operation_id="product_workspaces_get",tag="product",
    params(("namespace"=String,Path,description="The identity namespace."),("account_id"=String,Path,description="The account key; percent-encode a `/` in it.")),
    responses((status=200,description="The workspace",body=WorkspaceDetail)))]
pub(crate) async fn get_workspace(
    State(s): State<Service>,
    cx: Ctx,
    Path((namespace, account_id)): Path<(String, String)>,
) -> Result<axum::Json<WorkspaceDetail>, ApiError> {
    s.workspace(&cx, &namespace, &account_id)
        .await
        .map(axum::Json)
        .map_err(plain)
}

/// The module's routes, mounted once under the standard API prefix.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .routes(routes!(list_dashboards, create_dashboard))
        .routes(routes!(get_dashboard, update_dashboard))
        .routes(routes!(archive_dashboard))
        .routes(routes!(list_insights, create_insight))
        .routes(routes!(get_insight, update_insight))
        .routes(routes!(archive_insight))
        .routes(routes!(list_workspaces))
        .routes(routes!(get_workspace));
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
