//! The saved-view handlers (plan D12).

use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use uuid::Uuid;
use wrapt_core::page::Page;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::{ApiError, Ctx, IdempotencyKey, IfMatch, Json, Versioned, precondition};

use super::ShellHttp;
use super::dto::{CreateViewBody, SavedViewDto, UpdateViewBody};
use crate::views::{self, NewView, ViewPatch};

fn invalid_query(name: &str, message: &str) -> ApiError {
    ApiError::new(
        Problem::new(ErrorCode::InvalidQuery)
            .detail(format!("Invalid query parameter `{name}`: {message}"))
            .field_error(FieldError::new(
                format!("/{name}"),
                "invalid_parameter",
                message,
            )),
    )
}

fn parse_list(raw: Option<&str>) -> Result<Option<String>, ApiError> {
    let mut collection = None;
    for (name, value) in form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
        match name.as_ref() {
            "collection" if collection.is_none() => {
                if !views::collection_is_valid(&value) {
                    return Err(invalid_query("collection", "expected [a-z][a-z0-9_]{0,63}"));
                }
                collection = Some(value.into_owned());
            }
            "collection" => return Err(invalid_query("collection", "given more than once")),
            other => return Err(invalid_query(other, "unknown parameter")),
        }
    }
    Ok(collection)
}

fn id_of(text: &str) -> Result<Uuid, ApiError> {
    text.parse()
        .map_err(|_| ApiError::from_code(ErrorCode::NotFound))
}

fn versioned(view: SavedViewDto) -> Versioned<SavedViewDto> {
    let version =
        wrapt_core::Version::try_from(view.version).unwrap_or(wrapt_core::Version::INITIAL);
    Versioned::new(version, view)
}

/// Lists the caller's saved views and the shared ones, by rank.
#[utoipa::path(
    get,
    path = "/views",
    operation_id = "views_list",
    tag = "views",
    params(("collection" = Option<String>, Query, description = "Only this collection's views.")),
    responses((status = 200, description = "The views", body = Page<SavedViewDto>))
)]
pub(super) async fn list(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Json<Page<SavedViewDto>>, ApiError> {
    let collection = parse_list(raw.as_deref())?;
    let rows = views::list(&st.deps, &ctx, collection.as_deref()).await?;
    Ok(Json(Page::new(
        rows.into_iter().map(SavedViewDto::from).collect(),
        None,
    )))
}

/// Saves a view of a collection.
#[utoipa::path(
    post,
    path = "/views",
    operation_id = "views_create",
    tag = "views",
    params(("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome.")),
    request_body = CreateViewBody,
    responses((status = 201, description = "The new view", body = SavedViewDto,
        headers(("Location" = String, description = "The collection's views"),
                ("ETag" = String, description = "The view's version"))))
)]
pub(super) async fn create(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    _key: IdempotencyKey,
    Json(body): Json<CreateViewBody>,
) -> Result<Response, ApiError> {
    let new = NewView {
        collection: body.collection,
        name: body.name.trim().to_owned(),
        query: body.query,
        layout: body.layout.unwrap_or_else(|| serde_json::json!({})),
        shared: body.shared.unwrap_or(false),
        rank: body.rank.unwrap_or(0),
    };
    let row = views::create(&st.deps, &ctx, new).await?;
    let location = format!("/api/v1/views?collection={}", row.collection);
    Ok(versioned(row.into()).created(location))
}

/// Changes a view the caller owns (an RFC 7396 merge patch).
#[utoipa::path(
    patch,
    path = "/views/{id}",
    operation_id = "views_update",
    tag = "views",
    params(
        ("id" = Uuid, Path, description = "The view's id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
    ),
    request_body(content(
        (UpdateViewBody = "application/merge-patch+json"),
        (UpdateViewBody = "application/json"),
    )),
    responses((status = 200, description = "The updated view", body = SavedViewDto,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(super) async fn update(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
    Json(body): Json<UpdateViewBody>,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    let precondition = precondition(&if_match, body.expected_version)?;
    let patch = ViewPatch {
        name: body.name.map(|n| n.trim().to_owned()),
        query: body.query,
        layout: body.layout,
        shared: body.shared,
        rank: body.rank,
    };
    let row = views::update(&st.deps, &ctx, id, patch, precondition.expected()).await?;
    Ok(versioned(row.into()).into_response())
}

/// Deletes a view: the owner's own, or any shared one for an admin.
#[utoipa::path(
    delete,
    path = "/views/{id}",
    operation_id = "views_delete",
    tag = "views",
    params(
        ("id" = Uuid, Path, description = "The view's id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`; a different current version is `412`."),
    ),
    responses((status = 204, description = "Deleted"))
)]
pub(super) async fn delete(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    let precondition = precondition(&if_match, None)?;
    views::delete(&st.deps, &ctx, id, precondition.expected()).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
