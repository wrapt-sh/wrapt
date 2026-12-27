//! The comment handlers (plan D10).

use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use uuid::Uuid;
use wrapt_core::page::{Cursor, Page};
use wrapt_core::refs::Ref;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::{ApiError, Ctx, IdempotencyKey, IfMatch, Json, Versioned, precondition};
use wrapt_shell_api::{CommentId, NewComment, ShellError};

use super::ShellHttp;
use super::dto::{CommentDto, CreateCommentBody, UpdateCommentBody};
use crate::comments::{self, DEFAULT_LIMIT, MAX_LIMIT};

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

struct ListParams {
    subject: Ref,
    cursor: Option<String>,
    limit: u32,
}

/// `subject` (required), `cursor` and `limit` (1 to 200, default 50); anything else, or a
/// repeated parameter, is `invalid_query`.
fn parse_list(raw: Option<&str>) -> Result<ListParams, ApiError> {
    let mut subject = None;
    let mut cursor = None;
    let mut limit = DEFAULT_LIMIT;
    let mut seen: Vec<String> = Vec::new();
    for (name, value) in form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
        let name = name.into_owned();
        if seen.contains(&name) {
            return Err(invalid_query(&name, "given more than once"));
        }
        match name.as_str() {
            "subject" => {
                subject =
                    Some(value.parse::<Ref>().map_err(|_| {
                        invalid_query("subject", "expected a reference such as T-205")
                    })?);
            }
            "cursor" => {
                if value.is_empty() || comments::decode_cursor(&value).is_err() {
                    return Err(invalid_query("cursor", "not a cursor of this endpoint"));
                }
                cursor = Some(value.into_owned());
            }
            "limit" => {
                limit = value
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=MAX_LIMIT).contains(n))
                    .ok_or_else(|| invalid_query("limit", "expected a number from 1 to 200"))?;
            }
            _ => return Err(invalid_query(&name, "unknown parameter")),
        }
        seen.push(name);
    }
    let subject = subject.ok_or_else(|| invalid_query("subject", "is required"))?;
    Ok(ListParams {
        subject,
        cursor,
        limit,
    })
}

fn id_of(text: &str) -> Result<CommentId, ApiError> {
    text.parse::<Uuid>()
        .map(CommentId::from_uuid)
        .map_err(|_| ApiError::from_code(ErrorCode::NotFound))
}

/// The comment with its version as `ETag`; it carries the commented entity's reference, so an
/// idempotent replay is authorized for that entity again.
fn versioned(comment: CommentDto) -> Versioned<CommentDto> {
    let version =
        wrapt_core::Version::try_from(comment.version).unwrap_or(wrapt_core::Version::INITIAL);
    let subject = comment.subject_id;
    Versioned::new(version, comment).resource(subject)
}

/// Lists the comments on an entity, oldest first, replies inline with their `parent_id`.
#[utoipa::path(
    get,
    path = "/comments",
    operation_id = "comments_list",
    tag = "comments",
    params(
        ("subject" = String, Query, description = "The commented entity, such as `T-205`."),
        ("limit" = Option<u16>, Query, description = "Page size, 1 to 200 (default 50)."),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
    ),
    responses((status = 200, description = "A page of comments", body = Page<CommentDto>))
)]
pub(super) async fn list(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    RawQuery(raw): RawQuery,
) -> Result<Json<Page<CommentDto>>, ApiError> {
    let params = parse_list(raw.as_deref())?;
    let page = st
        .comments
        .list_comments(
            &ctx,
            &params.subject,
            params.cursor.as_deref(),
            params.limit,
        )
        .await?;
    let items = page.comments.into_iter().map(CommentDto::from).collect();
    Ok(Json(Page::new(items, page.next.map(Cursor::new))))
}

/// Writes a comment. `@handle` mentions people and `[[REF]]` links entities; a reply to a
/// reply attaches to the root of its thread.
#[utoipa::path(
    post,
    path = "/comments",
    operation_id = "comments_create",
    tag = "comments",
    params(("Idempotency-Key" = Option<String>, Header,
        description = "A client-chosen key (1 to 64 visible ASCII characters); a retry with the same key and body returns the first outcome. Required for agents.")),
    request_body = CreateCommentBody,
    responses((status = 201, description = "The new comment", body = CommentDto,
        headers(("Location" = String, description = "The thread the comment is in"),
                ("ETag" = String, description = "The comment's version"))))
)]
pub(super) async fn create(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    key: IdempotencyKey,
    Json(body): Json<CreateCommentBody>,
) -> Result<Response, ApiError> {
    let subject: Ref = body.subject.parse().map_err(|_| {
        ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail("1 field(s) are invalid.")
                .field_error(FieldError::new(
                    "/subject",
                    "invalid_reference",
                    "Expected a reference such as T-205.",
                )),
        )
    })?;
    let comment = st
        .comments
        .create_comment(
            &ctx,
            NewComment {
                subject,
                parent_id: body.parent_id.map(CommentId::from_uuid),
                body_md: body.body_md,
                anchor: body.anchor,
            },
            key.0.as_deref(),
        )
        .await?;
    let location = format!(
        "/api/v1/comments?subject={}",
        form_urlencoded::byte_serialize(comment.subject_ref.to_string().as_bytes())
            .collect::<String>()
    );
    Ok(versioned(comment.into()).created(location))
}

/// Edits the body of the caller's own comment (an agent edits only what its own run wrote).
#[utoipa::path(
    patch,
    path = "/comments/{id}",
    operation_id = "comments_update",
    tag = "comments",
    params(
        ("id" = Uuid, Path, description = "The comment's id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`. Optional for people, required for agents (or `expected_version` in the body)."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body(content(
        (UpdateCommentBody = "application/merge-patch+json"),
        (UpdateCommentBody = "application/json"),
    )),
    responses((status = 200, description = "The updated comment", body = CommentDto,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(super) async fn update(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
    key: IdempotencyKey,
    Json(body): Json<UpdateCommentBody>,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    let precondition = precondition(&if_match, body.expected_version)?;
    precondition.require_for(&ctx)?;
    let comment = st
        .comments
        .edit_comment(
            &ctx,
            id,
            body.body_md,
            precondition.expected(),
            key.0.as_deref(),
        )
        .await?;
    Ok(versioned(comment.into()).into_response())
}

/// Deletes a comment: the thread stays and the body is emptied. The author or an admin may;
/// agents never.
#[utoipa::path(
    delete,
    path = "/comments/{id}",
    operation_id = "comments_delete",
    tag = "comments",
    params(
        ("id" = Uuid, Path, description = "The comment's id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`; a different current version is `412`."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 204, description = "Deleted"))
)]
pub(super) async fn delete(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
    key: IdempotencyKey,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    let precondition = precondition(&if_match, None)?;
    st.comments
        .delete_comment(&ctx, id, precondition.expected(), key.0.as_deref())
        .await
        .map_err(|e: ShellError| ApiError::from(e))?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Closes (resolves) a thread: the root comment is marked resolved by the caller. Idempotent;
/// whoever may comment on the subject may close. Replies cannot be closed.
#[utoipa::path(
    post,
    path = "/comments/{id}:close",
    operation_id = "comments_close",
    tag = "comments",
    params(
        ("id" = Uuid, Path, description = "The root comment's id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome. Required for agents."),
    ),
    responses((status = 200, description = "The root comment, closed", body = CommentDto,
        headers(("ETag" = String, description = "The comment's version"))))
)]
pub(super) async fn close(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    key: IdempotencyKey,
) -> Result<Response, ApiError> {
    let comment = st
        .comments
        .resolve_comment(&ctx, id_of(&id)?, true, key.0.as_deref())
        .await?;
    Ok(versioned(comment.into()).into_response())
}

/// Reopens a closed thread. Idempotent.
#[utoipa::path(
    post,
    path = "/comments/{id}:reopen",
    operation_id = "comments_reopen",
    tag = "comments",
    params(
        ("id" = Uuid, Path, description = "The root comment's id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome. Required for agents."),
    ),
    responses((status = 200, description = "The root comment, open", body = CommentDto,
        headers(("ETag" = String, description = "The comment's version"))))
)]
pub(super) async fn reopen(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    Path(id): Path<String>,
    key: IdempotencyKey,
) -> Result<Response, ApiError> {
    let comment = st
        .comments
        .resolve_comment(&ctx, id_of(&id)?, false, key.0.as_deref())
        .await?;
    Ok(versioned(comment.into()).into_response())
}
