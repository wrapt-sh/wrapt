//! The boards operations (ADR-0004): thin handlers that call the service with the caller's
//! context, and the router. Handlers never run SQL or check permissions. Every unsafe route
//! takes `Idempotency-Key` (passed on as the events' client key); overwriting routes take
//! `If-Match` or `expected_version` and answer `412` with the board as it is now.

use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_boards_api::{
    AddBoardMember, AgentPolicy, BoardFilter, BoardFolder, BoardFolderPatch, BoardMember,
    BoardMemberPatch, BoardPage, BoardPatch, BoardRecord, BoardRole, BoardShortcuts, BoardSort,
    BoardTemplate, BoardVersion, BoardVersionDetail, BoardVisibility, BoardsError, CreateBoard,
    CreateBoardFolder, DuplicateBoard, FolderFilter, ListBoards, RestoreOutcome, SaveAsTemplate,
    SaveFrameAsTemplate, TemplateShape, ViewerHistory, ViewerRange,
};
use wrapt_core::{ErrorCode, FieldError, Problem, Version, VersionConflict};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, ProjectParam,
    ResponseResources, Versioned, precondition,
};

use crate::service::{Failure, Service};
use crate::unfurl::LinkPreview;

/// The members of a board.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct BoardMemberList {
    /// The owner and the member rows.
    pub(crate) items: Vec<BoardMember>,
}

/// The versions of a board, newest first.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct BoardVersionList {
    /// The versions.
    pub(crate) items: Vec<BoardVersion>,
}

/// The query of `GET /api/v1/boards`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ListParams {
    filter: Option<BoardFilter>,
    sort: Option<BoardSort>,
    q: Option<String>,
    limit: Option<u32>,
    cursor: Option<String>,
    folder: Option<String>,
    project: Option<String>,
}

/// The body of `POST /api/v1/boards`.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateBoardBody {
    /// The title, 1 to 255 characters; "Untitled board" when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) title: Option<String>,
    /// The description, up to 10,000 characters.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) description: Option<String>,
    /// `org` (the default) or `restricted`.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) visibility: Option<BoardVisibility>,
    /// The role of everyone on an `org` board: `viewer`, `commenter` or `editor` (the default).
    #[serde(default)]
    #[garde(skip)]
    pub(crate) org_role: Option<BoardRole>,
    /// The template to start from: a built-in id (`retro`) or a company template's key (`B-12`).
    #[serde(default)]
    #[garde(skip)]
    pub(crate) template: Option<String>,
    /// The platform project to create the board in, by slug or id; the `project` query parameter
    /// is the same and wins. Absent: your only project (the first project while project
    /// isolation is off).
    #[serde(default)]
    #[garde(skip)]
    pub(crate) project: Option<String>,
}

/// The body of `POST /api/v1/boards/{key}:saveAsTemplate`.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveAsTemplateBody {
    /// The template's title; the board's title when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) title: Option<String>,
    /// The category, up to 64 characters; `Company` when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) category: Option<String>,
    /// What the template is for; the board's description when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) description: Option<String>,
}

/// The body of `POST /api/v1/boards/{key}:saveFrameAsTemplate`.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SaveFrameAsTemplateBody {
    /// The frame to save: its item id on the board.
    #[garde(skip)]
    pub(crate) frame_id: String,
    /// The template's title; the frame's title, else the board's, when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) title: Option<String>,
    /// The category, up to 64 characters; `Company` when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) category: Option<String>,
    /// What the template is for; the board's description when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) description: Option<String>,
}

/// A portable board (`harness-board` v1, ADR-0101): documented loosely here; the item grammar is
/// ADR-0101's and is validated server-side.
#[derive(Debug, Clone, ToSchema)]
#[allow(dead_code)]
pub(crate) struct PortableBoard {
    /// Always `harness-board`.
    format: String,
    /// Always 1.
    version: u32,
    /// The items in the flat form: `id`, `t`, `x`, `y`, `w`, `h`, `p`, `d`, `text`, `c`, ...
    #[schema(value_type = Vec<Object>)]
    items: Vec<serde_json::Value>,
}

/// The query of `GET /api/v1/board-templates`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TemplateParams {
    kind: Option<TemplateShape>,
}

/// The template picker's list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct BoardTemplateList {
    /// The built-in templates, then the company templates the caller can see.
    pub(crate) items: Vec<BoardTemplate>,
}

impl From<CreateBoardBody> for CreateBoard {
    fn from(body: CreateBoardBody) -> Self {
        Self {
            title: body.title,
            description: body.description,
            visibility: body.visibility,
            org_role: body.org_role,
            template: body.template,
            project: body.project,
        }
    }
}

/// The body of `POST /api/v1/boards/{key}:duplicate`.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct DuplicateBoardBody {
    /// The copy's title; "Copy of ..." when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) title: Option<String>,
}

/// The body of `POST /api/v1/boards/{key}/members`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AddBoardMemberBody {
    /// The user to add.
    #[schema(value_type = String)]
    #[garde(skip)]
    pub(crate) principal: Uuid,
    /// Their role.
    #[garde(skip)]
    pub(crate) role: BoardRole,
}

/// The body of `PATCH /api/v1/boards/{key}/members/{principal}`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoardMemberPatchBody {
    /// The new role.
    #[garde(skip)]
    pub(crate) role: BoardRole,
}

/// The body of `POST /api/v1/boards/{key}/versions`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateVersionBody {
    /// The name, 1 to 255 characters.
    #[garde(skip)]
    pub(crate) label: String,
}

/// The body of `POST /api/v1/boards/{key}:setThumbnail`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SetBoardThumbnail {
    /// The file (owned by the board) that is the new thumbnail.
    #[garde(skip)]
    #[schema(value_type = String)]
    pub(crate) file_id: Uuid,
}

/// The body of `PATCH /api/v1/boards/{key}` (RFC 7396 merge patch).
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoardPatchBody {
    /// A new title, 1 to 255 characters.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) title: Option<String>,
    /// A new description, up to 10,000 characters.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) description: Option<String>,
    /// A new visibility (the owner).
    #[serde(default)]
    #[garde(skip)]
    pub(crate) visibility: Option<BoardVisibility>,
    /// A new role for everyone (the owner).
    #[serde(default)]
    #[garde(skip)]
    pub(crate) org_role: Option<BoardRole>,
    /// A new agent policy (the owner).
    #[serde(default)]
    #[garde(skip)]
    pub(crate) agent_policy: Option<AgentPolicy>,
    /// A new data class; `null` clears it (the owner).
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    #[garde(skip)]
    pub(crate) data_class: Option<Option<String>>,
    /// The folder to file the board in; `null` takes it out of its folder (editors).
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    #[garde(skip)]
    pub(crate) folder_id: Option<Option<Uuid>>,
    /// The version the caller read, as an alternative to `If-Match`.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) expected_version: Option<Version>,
}

/// A supplied nullable member becomes `Some(None)` for `null`.
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

impl From<&BoardPatchBody> for BoardPatch {
    fn from(body: &BoardPatchBody) -> Self {
        Self {
            title: body.title.clone(),
            description: body.description.clone(),
            visibility: body.visibility,
            org_role: body.org_role,
            agent_policy: body.agent_policy,
            data_class: body.data_class.clone(),
            folder_id: body.folder_id,
        }
    }
}

/// A service error as a problem; invalid input carries its field errors.
pub(crate) fn problem(error: BoardsError) -> ApiError {
    match error {
        BoardsError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        BoardsError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The boards module is turned off."),
        BoardsError::EditConflict(conflicts) => {
            let detail = format!(
                "{} item(s) changed since they were read; nothing was applied.",
                conflicts.len()
            );
            let error = ApiError::from_code(ErrorCode::Conflict).with_detail(detail);
            match serde_json::to_value(&conflicts) {
                Ok(json) => error.with_extension("conflicts", json),
                Err(_) => error,
            }
        }
        BoardsError::RateLimited { retry_after_secs } => {
            ApiError::from_code(ErrorCode::RateLimited)
                .with_detail(format!(
                    "at most 30 write batches per minute; retry in {retry_after_secs} seconds"
                ))
                .with_extension("retry_after", retry_after_secs)
        }
        other => ApiError::from(other),
    }
}

/// A failed write as a problem: a stale version is `412` with the board as it is now.
fn failure(failure: Failure) -> ApiError {
    match failure {
        Failure::Error(error) => problem(error),
        Failure::Fenced => problem(BoardsError::Unavailable),
        Failure::Stale { expected, current } => {
            let error = ApiError::from(VersionConflict {
                expected,
                actual: current.version,
            });
            match serde_json::to_value(&*current) {
                Ok(json) => error.with_current(current.id.as_uuid(), json),
                Err(_) => error,
            }
        }
    }
}

fn versioned(board: &BoardRecord) -> Versioned<BoardRecord> {
    // `my_role` and `starred` depend on who asks, so the representation is not identified by
    // the version alone.
    Versioned::new(board.version, board.clone())
        .resource(board.id.as_uuid())
        .varies_with_access()
}

fn uuid_in_path(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| problem(BoardsError::NotFound))
}

fn no_content() -> Response {
    StatusCode::NO_CONTENT.into_response()
}

/// Lists the boards the caller can see.
#[utoipa::path(
    get,
    path = "/boards",
    operation_id = "boards_list",
    tag = "boards",
    params(
        ("filter" = Option<String>, Query, description = "`all` (default), `mine`, `starred`, `templates`, `archived` or `trash`."),
        ("sort" = Option<String>, Query, description = "`opened` (default), `edited`, `created` or `title`."),
        ("q" = Option<String>, Query, description = "A case-insensitive title search."),
        ("limit" = Option<u32>, Query, description = "Page size, 1 to 200 (default 50)."),
        ("folder" = Option<String>, Query, description = "Only the boards in one folder (its id), or in none (`none`)."),
        ("project" = Option<String>, Query, description = "The platform project, by slug or id, or `all` for every project you can see. Absent: your only project (every board while project isolation is off)."),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page (opaque, keyset; bound to the same filter, sort, search, folder and caller, else `400 cursor_mismatch`)."),
    ),
    responses((status = 200, description = "A page of boards", body = BoardPage))
)]
pub(crate) async fn boards_list(
    State(service): State<Service>,
    ctx: Ctx,
    params: Result<Query<ListParams>, QueryRejection>,
) -> Result<Json<BoardPage>, ApiError> {
    let Query(params) = params.map_err(|e| {
        ApiError::new(
            Problem::new(ErrorCode::InvalidQuery)
                .detail(format!("Invalid query: {}", e.body_text()))
                .field_error(FieldError::new("/", "invalid_parameter", e.body_text())),
        )
    })?;
    let folder = match params.folder.as_deref() {
        None => None,
        Some(text) => Some(FolderFilter::parse(text).ok_or_else(|| {
            ApiError::new(
                Problem::new(ErrorCode::InvalidQuery)
                    .detail("The folder is `none` or a folder id.")
                    .field_error(FieldError::new(
                        "/folder",
                        "invalid_parameter",
                        "The folder is `none` or a folder id.",
                    )),
            )
        })?),
    };
    let query = ListBoards {
        filter: params.filter.unwrap_or(BoardFilter::All),
        sort: params.sort.unwrap_or(BoardSort::Opened),
        q: params.q,
        limit: params.limit,
        cursor: params.cursor,
        folder,
        project: params.project,
    };
    service
        .board_list(&ctx, query)
        .await
        .map(Json)
        .map_err(failure)
}

/// Creates a board owned by the caller: blank, or from a template (`template`: a built-in id or
/// a company template's key).
#[utoipa::path(
    post,
    path = "/boards",
    operation_id = "boards_create",
    tag = "boards",
    params(("Idempotency-Key" = Option<String>, Header,
        description = "A client-chosen key; a retry with the same key and body returns the first outcome."),
        ("project" = Option<String>, Query, description = "The platform project to create the board in, by slug or id; the body's `project` is the same. Absent: your only project (the first project while project isolation is off).")),
    request_body = CreateBoardBody,
    responses((status = 201, description = "The new board", body = BoardRecord,
        headers(("Location" = String, description = "The board's URL"),
                ("ETag" = String, description = "The board's version"))))
)]
pub(crate) async fn boards_create(
    State(service): State<Service>,
    ctx: Ctx,
    key: IdempotencyKey,
    project: ProjectParam,
    Json(body): Json<CreateBoardBody>,
) -> Result<Response, ApiError> {
    let mut input = CreateBoard::from(body);
    // The query parameter wins over the body's field, as everywhere else (ADR-0004 amendment).
    if let Some(p) = project.as_deref() {
        input.project = Some(p.to_owned());
    }
    let board = service
        .board_create(&ctx, input, key.0.as_deref())
        .await
        .map_err(failure)?;
    let location = format!("/api/v1/boards/{}", board.key);
    Ok(versioned(&board).created(location))
}

/// Reads a board.
#[utoipa::path(
    get,
    path = "/boards/{key}",
    operation_id = "boards_get",
    tag = "boards",
    params(("key" = String, Path, description = "The board's key (`B-12`) or id."),
        ("If-None-Match" = Option<String>, Header, description = "Answers 304 only to the exact ETag of this viewer's representation; the bare version never matches.")),
    responses((status = 200, description = "The board", body = BoardRecord,
        headers(("ETag" = String, description = "The board's version and a hash of this viewer's representation"),
            ("Cache-Control" = String, description = "private, no-cache"))),
        (status = 304, description = "The viewer's representation is unchanged"))
)]
pub(crate) async fn boards_get(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let board = service.board_get(&ctx, &key).await.map_err(failure)?;
    Ok(versioned(&board).revalidatable().respond(&if_none))
}

/// Changes a board with an RFC 7396 merge patch: title and description (editors), sharing
/// fields (the owner).
#[utoipa::path(
    patch,
    path = "/boards/{key}",
    operation_id = "boards_update",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body(content(
        (BoardPatchBody = "application/merge-patch+json"),
        (BoardPatchBody = "application/json"),
    )),
    responses((status = 200, description = "The updated board", body = BoardRecord,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(crate) async fn boards_update(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<BoardPatchBody>,
) -> Result<Response, ApiError> {
    let precondition = precondition(&if_match, body.expected_version)?;
    precondition.require_for(&ctx)?;
    let board = service
        .board_update(
            &ctx,
            &key,
            BoardPatch::from(&body),
            precondition.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&board).respond(&IfNoneMatch::default()))
}

/// Moves a board to the trash: restorable for 30 days, then purged (the owner).
#[utoipa::path(
    delete,
    path = "/boards/{key}",
    operation_id = "boards_delete",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 204, description = "Trashed"))
)]
pub(crate) async fn boards_delete(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    let precondition = precondition(&if_match, None)?;
    service
        .board_delete(
            &ctx,
            &key,
            precondition.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(no_content())
}

macro_rules! lifecycle_route {
    ($(#[$doc:meta])* $name:ident, $path:literal, $op:literal, $method:ident, $what:literal) => {
        $(#[$doc])*
        #[utoipa::path(
            post,
            path = $path,
            operation_id = $op,
            tag = "boards",
            params(
                ("key" = String, Path, description = "The board's key or id."),
                ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
                ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
            ),
            responses((status = 200, description = $what, body = BoardRecord,
                headers(("ETag" = String, description = "The new version"))))
        )]
        pub(crate) async fn $name(
            State(service): State<Service>,
            ctx: Ctx,
            Path(key): Path<String>,
            if_match: IfMatch,
            idempotency: IdempotencyKey,
        ) -> Result<Response, ApiError> {
            let precondition = precondition(&if_match, None)?;
            let board = service
                .$method(&ctx, &key, precondition.expected(), idempotency.0.as_deref())
                .await
                .map_err(failure)?;
            Ok(versioned(&board).respond(&IfNoneMatch::default()))
        }
    };
}

lifecycle_route!(
    /// Archives a board: reversible, hidden from the default lists, still resolvable (the owner).
    boards_archive, "/boards/{key}:archive", "boards_archive", board_archive, "The archived board"
);
lifecycle_route!(
    /// Brings an archived board back (the owner).
    boards_unarchive, "/boards/{key}:unarchive", "boards_unarchive", board_unarchive, "The board"
);

/// Restores a board from the trash within 30 days (the owner).
#[utoipa::path(
    post,
    path = "/boards/{key}:restore",
    operation_id = "boards_restore",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 200, description = "The restored board", body = BoardRecord,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(crate) async fn boards_restore(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    let board = service
        .board_restore(&ctx, &key, idempotency.0.as_deref())
        .await
        .map_err(failure)?;
    Ok(versioned(&board).respond(&IfNoneMatch::default()))
}

/// Copies a board, document included, into a new board owned by the caller.
#[utoipa::path(
    post,
    path = "/boards/{key}:duplicate",
    operation_id = "boards_duplicate",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = DuplicateBoardBody,
    responses((status = 201, description = "The copy", body = BoardRecord,
        headers(("Location" = String, description = "The copy's URL"),
                ("ETag" = String, description = "The copy's version"))))
)]
pub(crate) async fn boards_duplicate(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<DuplicateBoardBody>,
) -> Result<Response, ApiError> {
    let board = service
        .board_duplicate(
            &ctx,
            &key,
            DuplicateBoard { title: body.title },
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    let location = format!("/api/v1/boards/{}", board.key);
    Ok(versioned(&board).created(location))
}

/// Records that the caller opened the board now (their own "last opened" order).
#[utoipa::path(
    post,
    path = "/boards/{key}:opened",
    operation_id = "boards_opened",
    tag = "boards",
    params(("key" = String, Path, description = "The board's key or id.")),
    responses((status = 204, description = "Recorded"))
)]
pub(crate) async fn boards_opened(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    service.board_opened(&ctx, &key).await.map_err(failure)?;
    Ok(no_content())
}

/// Stars the board for the caller. Idempotent.
#[utoipa::path(
    post,
    path = "/boards/{key}:star",
    operation_id = "boards_star",
    tag = "boards",
    params(("key" = String, Path, description = "The board's key or id.")),
    responses((status = 204, description = "Starred"))
)]
pub(crate) async fn boards_star(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    service
        .board_star(&ctx, &key, true)
        .await
        .map_err(failure)?;
    Ok(no_content())
}

/// Removes the caller's star. Idempotent.
#[utoipa::path(
    post,
    path = "/boards/{key}:unstar",
    operation_id = "boards_unstar",
    tag = "boards",
    params(("key" = String, Path, description = "The board's key or id.")),
    responses((status = 204, description = "Unstarred"))
)]
pub(crate) async fn boards_unstar(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    service
        .board_star(&ctx, &key, false)
        .await
        .map_err(failure)?;
    Ok(no_content())
}

/// Lists the owner and the member rows of a board.
#[utoipa::path(
    get,
    path = "/boards/{key}/members",
    operation_id = "boards_members_list",
    tag = "boards",
    params(("key" = String, Path, description = "The board's key or id.")),
    responses((status = 200, description = "The members", body = BoardMemberList))
)]
pub(crate) async fn members_list(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<BoardMemberList>, ApiError> {
    let items = service.members_list(&ctx, &key).await.map_err(failure)?;
    Ok(Json(BoardMemberList { items }))
}

fn member_response(status: StatusCode, member: BoardMember, board: Uuid) -> Response {
    let mut response = (status, Json(member)).into_response();
    response
        .extensions_mut()
        .insert(ResponseResources(vec![board]));
    response
}

/// Adds a member to a board (the owner).
#[utoipa::path(
    post,
    path = "/boards/{key}/members",
    operation_id = "boards_members_add",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = AddBoardMemberBody,
    responses((status = 201, description = "The new member", body = BoardMember))
)]
pub(crate) async fn members_add(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<AddBoardMemberBody>,
) -> Result<Response, ApiError> {
    let member = service
        .member_add(
            &ctx,
            &key,
            AddBoardMember {
                principal: body.principal,
                role: body.role,
            },
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    let board = service.board_get(&ctx, &key).await.map_err(failure)?;
    let location = format!("/api/v1/boards/{key}/members/{}", member.principal);
    let mut response = member_response(StatusCode::CREATED, member, board.id.as_uuid());
    if let Ok(value) = axum::http::HeaderValue::from_str(&location) {
        response
            .headers_mut()
            .insert(axum::http::header::LOCATION, value);
    }
    Ok(response)
}

/// Changes a member's role (the owner).
#[utoipa::path(
    patch,
    path = "/boards/{key}/members/{principal}",
    operation_id = "boards_members_update",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("principal" = String, Path, description = "The member's user id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = BoardMemberPatchBody,
    responses((status = 200, description = "The member", body = BoardMember))
)]
pub(crate) async fn members_update(
    State(service): State<Service>,
    ctx: Ctx,
    Path((key, principal)): Path<(String, String)>,
    idempotency: IdempotencyKey,
    Json(body): Json<BoardMemberPatchBody>,
) -> Result<Response, ApiError> {
    let member = service
        .member_update(
            &ctx,
            &key,
            uuid_in_path(&principal)?,
            BoardMemberPatch { role: body.role },
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    let board = service.board_get(&ctx, &key).await.map_err(failure)?;
    Ok(member_response(StatusCode::OK, member, board.id.as_uuid()))
}

/// Removes a member (the owner, or a member leaving).
#[utoipa::path(
    delete,
    path = "/boards/{key}/members/{principal}",
    operation_id = "boards_members_remove",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("principal" = String, Path, description = "The member's user id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 204, description = "Removed"))
)]
pub(crate) async fn members_remove(
    State(service): State<Service>,
    ctx: Ctx,
    Path((key, principal)): Path<(String, String)>,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    service
        .member_remove(
            &ctx,
            &key,
            uuid_in_path(&principal)?,
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(no_content())
}

/// Lists a board's versions, newest first.
#[utoipa::path(
    get,
    path = "/boards/{key}/versions",
    operation_id = "boards_versions_list",
    tag = "boards",
    params(("key" = String, Path, description = "The board's key or id.")),
    responses((status = 200, description = "The versions", body = BoardVersionList))
)]
pub(crate) async fn versions_list(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<BoardVersionList>, ApiError> {
    let items = service.versions_list(&ctx, &key).await.map_err(failure)?;
    Ok(Json(BoardVersionList { items }))
}

/// Saves a named version of the document (editors; at most 100 per board).
#[utoipa::path(
    post,
    path = "/boards/{key}/versions",
    operation_id = "boards_versions_create",
    tag = "boards",
    params(("key" = String, Path, description = "The board's key or id.")),
    request_body = CreateVersionBody,
    responses((status = 201, description = "The new version", body = BoardVersion))
)]
pub(crate) async fn versions_create(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<CreateVersionBody>,
) -> Result<Response, ApiError> {
    let version = service
        .version_create(&ctx, &key, &body.label)
        .await
        .map_err(failure)?;
    Ok((StatusCode::CREATED, Json(version)).into_response())
}

/// Reads one version with its saved items, for a read-only preview (anyone who reads the board).
#[utoipa::path(
    get,
    path = "/boards/{key}/versions/{id}",
    operation_id = "boards_versions_get",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("id" = String, Path, description = "The version's id."),
    ),
    responses((status = 200, description = "The version and its items", body = BoardVersionDetail))
)]
pub(crate) async fn versions_get(
    State(service): State<Service>,
    ctx: Ctx,
    Path((key, id)): Path<(String, String)>,
) -> Result<Json<BoardVersionDetail>, ApiError> {
    service
        .version_detail(&ctx, &key, uuid_in_path(&id)?)
        .await
        .map(Json)
        .map_err(failure)
}

/// Sets the board's thumbnail (editors; agents never). The file is one uploaded for the board;
/// the previous thumbnail file is retired. It changes neither the version nor the edit time.
#[utoipa::path(
    post,
    path = "/boards/{key}:setThumbnail",
    operation_id = "boards_thumbnail_set",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = SetBoardThumbnail,
    responses((status = 200, description = "The board with its new thumbnail", body = BoardRecord,
        headers(("ETag" = String, description = "The board's version, unchanged"))))
)]
pub(crate) async fn boards_thumbnail_set(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<SetBoardThumbnail>,
) -> Result<Response, ApiError> {
    let board = service
        .thumbnail_set(&ctx, &key, body.file_id)
        .await
        .map_err(failure)?;
    Ok(versioned(&board).respond(&IfNoneMatch::default()))
}

/// Deletes a version (editors).
#[utoipa::path(
    delete,
    path = "/boards/{key}/versions/{id}",
    operation_id = "boards_versions_delete",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("id" = String, Path, description = "The version's id."),
    ),
    responses((status = 204, description = "Deleted"))
)]
pub(crate) async fn versions_delete(
    State(service): State<Service>,
    ctx: Ctx,
    Path((key, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    service
        .version_delete(&ctx, &key, uuid_in_path(&id)?)
        .await
        .map_err(failure)?;
    Ok(no_content())
}

/// Restores a version as one forward change of the live document (editors).
#[utoipa::path(
    post,
    path = "/boards/{key}/versions/{id}:restore",
    operation_id = "boards_versions_restore",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("id" = String, Path, description = "The version's id."),
    ),
    responses((status = 200, description = "What the restore changed", body = RestoreOutcome))
)]
pub(crate) async fn versions_restore(
    State(service): State<Service>,
    ctx: Ctx,
    Path((key, id)): Path<(String, String)>,
) -> Result<Json<RestoreOutcome>, ApiError> {
    service
        .version_restore(&ctx, &key, uuid_in_path(&id)?)
        .await
        .map(Json)
        .map_err(failure)
}

/// Lists the templates of the picker: the built-in ones, then the company templates the caller
/// can see.
#[utoipa::path(
    get,
    path = "/board-templates",
    operation_id = "boards_templates_list",
    tag = "boards",
    params(("kind" = Option<String>, Query, description = "`board` (default: the new-board picker's templates) or `frame` (company frame templates).")),
    responses((status = 200, description = "The templates", body = BoardTemplateList))
)]
pub(crate) async fn templates_list(
    State(service): State<Service>,
    ctx: Ctx,
    params: Result<Query<TemplateParams>, QueryRejection>,
) -> Result<Json<BoardTemplateList>, ApiError> {
    let Query(params) = params.map_err(|e| {
        ApiError::new(
            Problem::new(ErrorCode::InvalidQuery)
                .detail(format!("Invalid query: {}", e.body_text()))
                .field_error(FieldError::new("/kind", "invalid_parameter", e.body_text())),
        )
    })?;
    let items = service
        .templates_of(&ctx, params.kind.unwrap_or(TemplateShape::Board))
        .await
        .map_err(failure)?;
    Ok(Json(BoardTemplateList { items }))
}

/// Reads a company template's items as portable board JSON: what a client pastes to use a frame
/// template. Needs read access to the template (company templates: every member); anything else
/// is `404`.
#[utoipa::path(
    get,
    path = "/board-templates/{key}/items",
    operation_id = "boards_template_items",
    tag = "boards",
    params(("key" = String, Path, description = "The template board's key (`B-12`).")),
    responses((status = 200, description = "The template's items as portable board JSON", body = PortableBoard))
)]
pub(crate) async fn template_items(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    service
        .template_content(&ctx, &key)
        .await
        .map(|board| Json(board.to_portable_value()))
        .map_err(failure)
}

/// Saves one frame of a board, with its children and the connectors inside it, as a company
/// frame template (any editor of the board). A connector end outside the frame becomes a free end. `422`
/// when the item is not a frame, `404` when there is none; the answer is the new template board.
#[utoipa::path(
    post,
    path = "/boards/{key}:saveFrameAsTemplate",
    operation_id = "boards_save_frame_as_template",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = SaveFrameAsTemplateBody,
    responses((status = 201, description = "The template board", body = BoardRecord,
        headers(("Location" = String, description = "The template board's URL"),
                ("ETag" = String, description = "The board's version"))))
)]
pub(crate) async fn boards_save_frame_as_template(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<SaveFrameAsTemplateBody>,
) -> Result<Response, ApiError> {
    let template = service
        .save_frame_template(
            &ctx,
            &key,
            SaveFrameAsTemplate {
                frame_id: body.frame_id,
                title: body.title,
                category: body.category,
                description: body.description,
            },
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    let location = format!("/api/v1/boards/{}", template.key);
    Ok(versioned(&template).created(location))
}

/// Saves a copy of a board as a company template (the board's owner). The board is unchanged;
/// the answer is the new template board.
#[utoipa::path(
    post,
    path = "/boards/{key}:saveAsTemplate",
    operation_id = "boards_save_as_template",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = SaveAsTemplateBody,
    responses((status = 201, description = "The template board", body = BoardRecord,
        headers(("Location" = String, description = "The template board's URL"),
                ("ETag" = String, description = "The board's version"))))
)]
pub(crate) async fn boards_save_as_template(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<SaveAsTemplateBody>,
) -> Result<Response, ApiError> {
    let template = service
        .save_template(
            &ctx,
            &key,
            SaveAsTemplate {
                title: body.title,
                category: body.category,
                description: body.description,
            },
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    let location = format!("/api/v1/boards/{}", template.key);
    Ok(versioned(&template).created(location))
}

/// The body of `POST /api/v1/boards/{key}/link-preview`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct LinkPreviewBody {
    /// The page to preview: an absolute `http` or `https` URL on port 80 or 443, at most 2,000
    /// characters, without user information.
    #[garde(skip)]
    pub(crate) url: String,
}

/// Fetches the title, description and site name of a page for an embed card. The server fetches
/// it under strict outbound controls (public addresses only, 3 redirects, 5 seconds, 512 KiB,
/// HTML only); a page that cannot be read answers `200` with `status: unavailable` and no
/// fields. Needs edit access to the board, and is for deliberate human actions only: an agent
/// is refused.
#[utoipa::path(
    post,
    path = "/boards/{key}/link-preview",
    operation_id = "boards_link_preview",
    tag = "boards",
    params(("key" = String, Path, description = "The board's key or id.")),
    request_body = LinkPreviewBody,
    responses(
        (status = 200, description = "The preview, or `status: unavailable`", body = LinkPreview),
        (status = 403, description = "The caller cannot edit the board, or is an agent"),
        (status = 422, description = "The URL is not an acceptable http or https URL"),
    )
)]
pub(crate) async fn boards_link_preview(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<LinkPreviewBody>,
) -> Result<Json<LinkPreview>, ApiError> {
    service
        .link_preview(&ctx, &key, &body.url)
        .await
        .map(Json)
        .map_err(failure)
}

/// The query of `GET /api/v1/boards/{key}/viewers/history`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryParams {
    range: Option<ViewerRange>,
}

/// The body of `PATCH /api/v1/boards/shortcuts`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoardShortcutsBody {
    /// Binding id to chord; replaces the whole map. At most 64 entries; empty resets all.
    #[garde(skip)]
    pub(crate) bindings: std::collections::BTreeMap<String, String>,
}

/// Reads the caller's own keyboard shortcut overrides: binding id to chord, empty when they
/// never changed any.
#[utoipa::path(
    get,
    path = "/boards/shortcuts",
    operation_id = "boards_shortcuts_get",
    tag = "boards",
    responses((status = 200, description = "The caller's overrides", body = BoardShortcuts))
)]
pub(crate) async fn shortcuts_get(
    State(service): State<Service>,
    ctx: Ctx,
) -> Result<Json<BoardShortcuts>, ApiError> {
    service.shortcuts_get(&ctx).await.map(Json).map_err(failure)
}

/// Replaces the caller's keyboard shortcut overrides with the body's `bindings` (not a merge: a
/// binding left out goes back to its default, and an empty map resets all). At most 64 entries;
/// the server checks the chord grammar, not conflicts.
#[utoipa::path(
    patch,
    path = "/boards/shortcuts",
    operation_id = "boards_shortcuts_replace",
    tag = "boards",
    params(("Idempotency-Key" = Option<String>, Header,
        description = "A client-chosen key; a retry returns the first outcome.")),
    request_body = BoardShortcutsBody,
    responses((status = 200, description = "The overrides now in force", body = BoardShortcuts))
)]
pub(crate) async fn shortcuts_replace(
    State(service): State<Service>,
    ctx: Ctx,
    Json(body): Json<BoardShortcutsBody>,
) -> Result<Json<BoardShortcuts>, ApiError> {
    service
        .shortcuts_replace(
            &ctx,
            BoardShortcuts {
                bindings: body.bindings,
            },
        )
        .await
        .map(Json)
        .map_err(failure)
}

/// The viewer count history of a board: the most people (and editors) who had it open, per span,
/// at most 96 points, oldest first. Aggregates only: no person is named.
#[utoipa::path(
    get,
    path = "/boards/{key}/viewers/history",
    operation_id = "boards_viewers_history",
    tag = "boards",
    params(
        ("key" = String, Path, description = "The board's key or id."),
        ("range" = Option<ViewerRange>, Query, description = "`day` (default), `week` or `month`."),
    ),
    responses((status = 200, description = "The history", body = ViewerHistory))
)]
pub(crate) async fn viewers_history(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    params: Result<Query<HistoryParams>, QueryRejection>,
) -> Result<Json<ViewerHistory>, ApiError> {
    let Query(params) = params.map_err(|e| {
        ApiError::new(
            Problem::new(ErrorCode::InvalidQuery)
                .detail("The range is `day`, `week` or `month`.")
                .field_error(FieldError::new(
                    "/range",
                    "invalid_parameter",
                    e.body_text(),
                )),
        )
    })?;
    service
        .viewers_history(&ctx, &key, params.range.unwrap_or(ViewerRange::Day))
        .await
        .map(Json)
        .map_err(failure)
}

/// The Boards API mounted at `/api/v1`.
/// The folders of the Boards list.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct BoardFolderList {
    /// The folders by name, each with the number of boards the caller can see in it.
    pub(crate) items: Vec<BoardFolder>,
}

/// The body of `POST /api/v1/board-folders`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateBoardFolderBody {
    /// The name, 1 to 80 characters, unique ignoring case.
    #[garde(skip)]
    pub(crate) name: String,
    /// The platform project to create the folder in, by slug or id; the `project` query parameter
    /// is the same and wins. Absent: your only project (the first project while project
    /// isolation is off).
    #[serde(default)]
    #[garde(skip)]
    pub(crate) project: Option<String>,
}

/// The body of `PATCH /api/v1/board-folders/{id}`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct BoardFolderPatchBody {
    /// The new name, 1 to 80 characters, unique ignoring case.
    #[garde(skip)]
    pub(crate) name: String,
    /// The version the caller read, as an alternative to `If-Match`.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) expected_version: Option<Version>,
}

fn versioned_folder(folder: &BoardFolder) -> Versioned<BoardFolder> {
    // `board_count` depends on who asks. A folder is not a graph entity, so it declares no
    // resource, and the idempotency layer answers a retry with `409` and `completed_status`
    // (the write still happens once); the client reads the list.
    Versioned::new(folder.version, folder.clone()).varies_with_access()
}

/// Lists the folders, by name, with the number of boards the caller can see in each (not for
/// guests).
#[utoipa::path(
    get,
    path = "/board-folders",
    operation_id = "boards_folders_list",
    tag = "boards",
    params(("project" = Option<String>, Query, description = "The platform project, by slug or id, or `all` for every project you can see. Absent: your only project (every folder while project isolation is off).")),
    responses((status = 200, description = "The folders", body = BoardFolderList))
)]
pub(crate) async fn folders_list(
    State(service): State<Service>,
    ctx: Ctx,
    project: ProjectParam,
) -> Result<Json<BoardFolderList>, ApiError> {
    let items = service
        .folder_list(&ctx, project.as_deref())
        .await
        .map_err(failure)?;
    Ok(Json(BoardFolderList { items }))
}

/// Creates a folder (any member; not guests): 1 to 80 characters, unique ignoring case, at most
/// 200 folders.
#[utoipa::path(
    post,
    path = "/board-folders",
    operation_id = "boards_folders_create",
    tag = "boards",
    params(("Idempotency-Key" = Option<String>, Header,
        description = "A client-chosen key; a retry with the same key and body returns the first outcome."),
        ("project" = Option<String>, Query, description = "The platform project to create the folder in, by slug or id; the body's `project` is the same. Absent: your only project (the first project while project isolation is off).")),
    request_body = CreateBoardFolderBody,
    responses((status = 201, description = "The new folder", body = BoardFolder,
        headers(("Location" = String, description = "The folder's URL"),
                ("ETag" = String, description = "The folder's version"))))
)]
pub(crate) async fn folders_create(
    State(service): State<Service>,
    ctx: Ctx,
    project: ProjectParam,
    Json(body): Json<CreateBoardFolderBody>,
) -> Result<Response, ApiError> {
    let folder = service
        .folder_create(
            &ctx,
            CreateBoardFolder {
                project: project.or(body.project.as_deref()).map(str::to_owned),
                name: body.name,
            },
        )
        .await
        .map_err(failure)?;
    let location = format!("/api/v1/board-folders/{}", folder.id);
    Ok(versioned_folder(&folder).created(location))
}

/// Renames a folder (any member; not guests).
#[utoipa::path(
    patch,
    path = "/board-folders/{id}",
    operation_id = "boards_folders_rename",
    tag = "boards",
    params(
        ("id" = String, Path, description = "The folder's id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body(content(
        (BoardFolderPatchBody = "application/merge-patch+json"),
        (BoardFolderPatchBody = "application/json"),
    )),
    responses((status = 200, description = "The renamed folder", body = BoardFolder,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(crate) async fn folders_rename(
    State(service): State<Service>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
    Json(body): Json<BoardFolderPatchBody>,
) -> Result<Response, ApiError> {
    let precondition = precondition(&if_match, body.expected_version)?;
    precondition.require_for(&ctx)?;
    let folder = service
        .folder_rename(
            &ctx,
            uuid_in_path(&id)?,
            BoardFolderPatch { name: body.name },
            precondition.expected(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned_folder(&folder).respond(&IfNoneMatch::default()))
}

/// Deletes a folder (any member; not guests). Its boards go to "No folder".
#[utoipa::path(
    delete,
    path = "/board-folders/{id}",
    operation_id = "boards_folders_delete",
    tag = "boards",
    params(
        ("id" = String, Path, description = "The folder's id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 204, description = "Deleted"))
)]
pub(crate) async fn folders_delete(
    State(service): State<Service>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let precondition = precondition(&if_match, None)?;
    precondition.require_for(&ctx)?;
    service
        .folder_delete(&ctx, uuid_in_path(&id)?, precondition.expected())
        .await
        .map_err(failure)?;
    Ok(no_content())
}

pub(crate) fn routes(service: Service) -> ApiRouter {
    let boards = ApiRouter::<Service>::new()
        .routes(routes!(boards_list, boards_create))
        .routes(routes!(shortcuts_get, shortcuts_replace))
        .routes(routes!(viewers_history))
        .routes(routes!(boards_get, boards_update, boards_delete))
        .routes(routes!(boards_archive))
        .routes(routes!(boards_unarchive))
        .routes(routes!(boards_restore))
        .routes(routes!(boards_duplicate))
        .routes(routes!(boards_save_as_template))
        .routes(routes!(boards_link_preview))
        .routes(routes!(templates_list))
        .routes(routes!(template_items))
        .routes(routes!(boards_save_frame_as_template))
        .routes(routes!(boards_opened))
        .routes(routes!(boards_star))
        .routes(routes!(boards_unstar))
        .routes(routes!(members_list, members_add))
        .routes(routes!(members_update, members_remove))
        .routes(routes!(versions_list, versions_create))
        .routes(routes!(folders_list, folders_create))
        .routes(routes!(folders_rename, folders_delete))
        .routes(routes!(versions_get, versions_delete))
        .routes(routes!(boards_thumbnail_set))
        .routes(routes!(versions_restore));
    ApiRouter::<Service>::new()
        .nest("/api/v1", boards)
        .with_state(service)
}
