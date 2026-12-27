//! The six widgets operations (ADR-0004 D16). Handlers stay thin: extract, call the service with
//! the caller's context, map to a response.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use wrapt_core::query::QueryRequest;
use wrapt_http::query::QueryResult;
use wrapt_http::{
    ApiError, Ctx, IfMatch, IfNoneMatch, Json, ListQuery, QueryBody, Versioned, precondition,
};

use super::WidgetsHttp;
use super::dto::{Widget, WidgetCreate, WidgetPatch};
use super::fields::fields;
use super::service;

fn respond(done: &service::Done, if_none_match: &IfNoneMatch) -> Response {
    versioned(done).respond(if_none_match)
}

/// The widget with its version as `ETag`, its declared resources, and the access-dependence
/// mark when it references a gadget (visibility can change in either direction).
fn versioned(done: &service::Done) -> Versioned<Widget> {
    let versioned = done.resource_ids().fold(
        Versioned::new(done.widget.version, done.widget.clone()),
        Versioned::resource,
    );
    if done.references_gadget {
        versioned.varies_with_access()
    } else {
        versioned
    }
}

/// Creates a widget and allocates its key `WG-n`.
#[utoipa::path(
    post,
    path = "/widgets",
    operation_id = "widgets_create",
    tag = "widgets",
    params(("Idempotency-Key" = Option<String>, Header,
        description = "A client-chosen key (1 to 64 visible ASCII characters); a retry with the same key and body returns the first outcome. Required for agents.")),
    request_body = WidgetCreate,
    responses((status = 201, description = "The new widget", body = Widget,
        headers(("Location" = String, description = "The widget's URL"),
                ("ETag" = String, description = "The widget's version"))))
)]
pub(super) async fn create(
    State(st): State<WidgetsHttp>,
    ctx: Ctx,
    Json(body): Json<WidgetCreate>,
) -> Result<Response, ApiError> {
    let done = service::create(&st, &ctx, body).await?;
    let location = format!("/api/v1/widgets/{}", done.widget.key);
    Ok(versioned(&done).created(location))
}

/// Lists the widgets the caller can read, filtered by the `q` text expression.
#[utoipa::path(
    get,
    path = "/widgets",
    operation_id = "widgets_list",
    tag = "widgets",
    params(
        ("q" = Option<String>, Query, description = "Text expression, for example `status:doing priority>=2 cable`."),
        ("sort" = Option<String>, Query, description = "Comma-separated fields, `-` for descending."),
        ("limit" = Option<u16>, Query, description = "Page size, 1 to 200 (default 50)."),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
        ("include_total" = Option<bool>, Query, description = "Add the total (capped at 10,000)."),
    ),
    responses((status = 200, description = "A page of widgets", body = QueryResult<Widget>))
)]
pub(super) async fn list(
    State(st): State<WidgetsHttp>,
    ctx: Ctx,
    list: ListQuery,
) -> Result<Json<QueryResult<Widget>>, ApiError> {
    let request = list.into_request(fields())?;
    service::query(&st, &ctx, request).await.map(Json)
}

/// Runs a structured collection query, flat or grouped.
#[utoipa::path(
    post,
    path = "/widgets:query",
    operation_id = "widgets_query",
    tag = "widgets",
    request_body = QueryRequest,
    responses((status = 200, description = "A page of widgets, or groups of them when `group_by` is set",
        body = QueryResult<Widget>))
)]
pub(super) async fn query(
    State(st): State<WidgetsHttp>,
    ctx: Ctx,
    QueryBody(request): QueryBody,
) -> Result<Json<QueryResult<Widget>>, ApiError> {
    service::query(&st, &ctx, request).await.map(Json)
}

/// Reads a widget by key (`WG-12`) or id.
#[utoipa::path(
    get,
    path = "/widgets/{key}",
    operation_id = "widgets_get",
    tag = "widgets",
    params(
        ("key" = String, Path, description = "The widget's key (`WG-12`) or id."),
        ("If-None-Match" = Option<String>, Header, description = "A version tag; the answer is 304 when it is current."),
    ),
    responses(
        (status = 200, description = "The widget", body = Widget,
            headers(("ETag" = String, description = "The widget's version"))),
        (status = 304, description = "Not modified", headers(("ETag" = String))),
    )
)]
pub(super) async fn get_one(
    State(st): State<WidgetsHttp>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_none_match: IfNoneMatch,
) -> Result<Response, ApiError> {
    let done = service::get(&st, &ctx, key.parse()?).await?;
    Ok(respond(&done, &if_none_match))
}

/// Updates a widget with an RFC 7396 merge patch.
#[utoipa::path(
    patch,
    path = "/widgets/{key}",
    operation_id = "widgets_update",
    tag = "widgets",
    params(
        ("key" = String, Path, description = "The widget's key (`WG-12`) or id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`. Required for agents (or `expected_version` in the body)."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body(content(
        (WidgetPatch = "application/merge-patch+json"),
        (WidgetPatch = "application/json"),
    )),
    responses((status = 200, description = "The updated widget", body = Widget,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(super) async fn update(
    State(st): State<WidgetsHttp>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(patch): Json<WidgetPatch>,
) -> Result<Response, ApiError> {
    let precondition = precondition(&if_match, patch.expected_version)?;
    precondition.require_for(&ctx)?;
    let done = service::update(&st, &ctx, key.parse()?, precondition.expected(), patch).await?;
    Ok(respond(&done, &IfNoneMatch::default()))
}

/// Archives a widget: it leaves the default lists and stays readable by key.
#[utoipa::path(
    post,
    path = "/widgets/{key}:archive",
    operation_id = "widgets_archive",
    tag = "widgets",
    params(
        ("key" = String, Path, description = "The widget's key (`WG-12`) or id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`. Required for agents."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome. Required for agents."),
    ),
    responses((status = 200, description = "The archived widget", body = Widget,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(super) async fn archive(
    State(st): State<WidgetsHttp>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let precondition = precondition(&if_match, None)?;
    precondition.require_for(&ctx)?;
    let done = service::archive(&st, &ctx, key.parse()?, precondition.expected()).await?;
    Ok(respond(&done, &IfNoneMatch::default()).into_response())
}
