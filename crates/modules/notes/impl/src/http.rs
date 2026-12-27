//! The spaces and pages operations (plan D16, ADR-0004): request bodies with `garde` rules, thin
//! handlers that call the service with the caller's context, and the router. Handlers never run
//! SQL or check permissions.

use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::StatusCode;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::query::QueryRequest;
use wrapt_core::{ErrorCode, Problem, Version, VersionConflict};
use wrapt_http::query::QueryResult;
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, ListQuery, ProjectParam,
    QueryBody, ResponseResources, Versioned, precondition,
};
use wrapt_notes_api::{
    AddMember, AddShare, AgentEditList, AgentPolicy, ContentFormat, ContentRequest, CreateNote,
    CreateSpace, EditMode, EditOp, EditOutcome, EditRequest, EditStatus, MemberPatch, MoveNote,
    Note, NoteContent, NotePatch, NoteShare, NoteShares, NoteSummary, NotesError, RevertOutcome,
    SharePatch, ShareRole, SharedNode, Space, SpaceId, SpaceKind, SpaceMember, SpacePatch,
    SpaceRole, TrashedNote, TreeNode,
};

use crate::fields::fields;
use crate::pages::Done;
use crate::service::{Failure, Service};

/// The spaces the caller can see.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct SpaceList {
    /// The spaces, in order.
    pub(crate) items: Vec<Space>,
}

/// The member rows of a space.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct MemberList {
    /// The members.
    pub(crate) items: Vec<SpaceMember>,
}

/// The body of `POST /api/v1/notes/spaces`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateSpaceBody {
    /// The name, 1 to 100 characters.
    #[garde(length(chars, min = 1, max = 100))]
    pub(crate) name: String,
    /// An emoji or icon name.
    #[serde(default)]
    #[garde(length(chars, min = 1, max = 64))]
    pub(crate) icon: Option<String>,
    /// `workspace` (admins) or `restricted` (members).
    #[garde(skip)]
    pub(crate) kind: SpaceKind,
    /// `viewer`, `commenter` or `editor` (the default).
    #[serde(default)]
    #[garde(skip)]
    pub(crate) default_role: Option<SpaceRole>,
    /// `direct` (the default), `review` or `read_only`.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) default_agent_policy: Option<AgentPolicy>,
    /// The workspace project, by slug or id (ADR-0112); `?project=` is the same and wins.
    /// Absent: the caller's only project, else `422 project.required`.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) project: Option<String>,
}

impl From<CreateSpaceBody> for CreateSpace {
    fn from(body: CreateSpaceBody) -> Self {
        Self {
            name: body.name,
            icon: body.icon,
            kind: body.kind,
            default_role: body.default_role,
            default_agent_policy: body.default_agent_policy,
            project: body.project,
        }
    }
}

/// The body of `PATCH /api/v1/notes/spaces/{id}` (RFC 7396 merge patch).
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpacePatchBody {
    /// A new name.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String)]
    #[garde(length(chars, min = 1, max = 100))]
    pub(crate) name: Option<String>,
    /// A new icon; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    #[garde(skip)]
    pub(crate) icon: Option<Option<String>>,
    /// A new default role.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = SpaceRole)]
    #[garde(skip)]
    pub(crate) default_role: Option<SpaceRole>,
    /// A new default agent policy.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = AgentPolicy)]
    #[garde(skip)]
    pub(crate) default_agent_policy: Option<AgentPolicy>,
    /// The version the caller read, as an alternative to `If-Match`.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) expected_version: Option<Version>,
}

/// A member that may be absent but not `null`: `null` is a type error (`400`).
fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// A supplied nullable member becomes `Some(None)` for `null`.
fn nullable<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

impl From<&SpacePatchBody> for SpacePatch {
    fn from(body: &SpacePatchBody) -> Self {
        Self {
            name: body.name.clone(),
            icon: body.icon.clone(),
            default_role: body.default_role,
            default_agent_policy: body.default_agent_policy,
        }
    }
}

/// The body of `POST /api/v1/notes/spaces/{id}/members`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AddMemberBody {
    /// The user to add.
    #[garde(skip)]
    pub(crate) user_id: UserId,
    /// Their role.
    #[garde(skip)]
    pub(crate) role: SpaceRole,
}

/// The body of `PATCH /api/v1/notes/spaces/{id}/members/{user_id}`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MemberPatchBody {
    /// The new role.
    #[garde(skip)]
    pub(crate) role: SpaceRole,
}

/// A service error as a problem; invalid input carries its field errors.
pub(crate) fn problem(error: NotesError) -> ApiError {
    match error {
        NotesError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors.clone()),
        ),
        NotesError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The notes module is turned off."),
        // The field errors name the operations; `operations` carries each one's details
        // (line, closest text, occurrences, outline) that a field error has no room for.
        NotesError::Ops(problems) => {
            let errors = problems
                .iter()
                .map(|p| {
                    wrapt_core::FieldError::new(
                        format!("/ops/{}", p.index),
                        p.code.clone(),
                        format!("Operation {} cannot be applied ({}).", p.index, p.code),
                    )
                })
                .collect();
            ApiError::new(
                Problem::new(ErrorCode::ValidationFailed)
                    .detail(format!(
                        "{} operation(s) cannot be applied.",
                        problems.len()
                    ))
                    .errors(errors)
                    .extension(
                        "operations",
                        serde_json::to_value(&problems).unwrap_or_default(),
                    ),
            )
        }
        // A 409 that names its reason with a field code (`notes.cross_project_move`).
        NotesError::CodedConflict(errors) => {
            let detail = errors
                .first()
                .map_or_else(|| "conflict".to_owned(), |e| e.message.clone());
            ApiError::new(
                Problem::new(ErrorCode::Conflict)
                    .detail(detail)
                    .errors(errors),
            )
        }
        other => ApiError::from(other),
    }
}

/// A failed write as a problem: a stale version is `412` with the entity as it is now.
fn failure(failure: Failure) -> ApiError {
    match failure {
        Failure::Error(error) => problem(error),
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
        Failure::StaleNote {
            expected,
            current,
            resources,
        } => {
            let error = ApiError::from(VersionConflict {
                expected,
                actual: current.version,
            });
            match serde_json::to_value(&*current) {
                Ok(json) => resources
                    .into_iter()
                    .filter(|id| *id != current.id.as_uuid())
                    .fold(
                        error.with_current(current.id.as_uuid(), json),
                        ApiError::with_resource,
                    ),
                Err(_) => error,
            }
        }
        other => problem(other.into()),
    }
}

/// A space id in a path; anything else is the same `404` as a missing or invisible space.
fn space_id(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| problem(NotesError::NotFound))
}

fn versioned(space: &Space) -> Versioned<Space> {
    // `my_role` depends on who asks, so the representation is not identified by the version.
    Versioned::new(space.version, space.clone())
        .resource(space.id.as_uuid())
        .varies_with_access()
}

/// Lists the spaces the caller can see; the caller's private space is created on first call.
#[utoipa::path(
    get,
    path = "/notes/spaces",
    operation_id = "notes_spaces_list",
    tag = "notes",
    params(("project" = Option<String>, Query,
        description = "Workspace project, slug or id, or `all`; absent lists every project the caller can see.")),
    responses((status = 200, description = "The visible spaces", body = SpaceList))
)]
pub(crate) async fn spaces_list(
    State(service): State<Service>,
    ctx: Ctx,
    project: ProjectParam,
) -> Result<Json<SpaceList>, ApiError> {
    let items = service
        .spaces_list_in(&ctx, project.as_deref())
        .await
        .map_err(problem)?;
    Ok(Json(SpaceList { items }))
}

/// Creates a space: admins a workspace space, members a restricted space.
#[utoipa::path(
    post,
    path = "/notes/spaces",
    operation_id = "notes_spaces_create",
    tag = "notes",
    params(("Idempotency-Key" = Option<String>, Header,
        description = "A client-chosen key; a retry with the same key and body returns the first outcome."),
        ("project" = Option<String>, Query, description = "Workspace project, slug or id; wins over the body `project`.")),
    request_body = CreateSpaceBody,
    responses((status = 201, description = "The new space", body = Space,
        headers(("Location" = String, description = "The space's URL"),
                ("ETag" = String, description = "The space's version"))))
)]
pub(crate) async fn spaces_create(
    State(service): State<Service>,
    ctx: Ctx,
    key: IdempotencyKey,
    project: ProjectParam,
    Json(body): Json<CreateSpaceBody>,
) -> Result<Response, ApiError> {
    let mut input: CreateSpace = body.into();
    input.project = project.or(input.project.as_deref()).map(str::to_owned);
    let space = service
        .spaces_create(&ctx, input, key.0.as_deref())
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/notes/spaces/{}", space.id.as_uuid());
    Ok(versioned(&space).created(location))
}

/// Updates a space's settings with an RFC 7396 merge patch (space admins).
#[utoipa::path(
    patch,
    path = "/notes/spaces/{id}",
    operation_id = "notes_spaces_update",
    tag = "notes",
    params(
        ("id" = String, Path, description = "The space's id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body(content(
        (SpacePatchBody = "application/merge-patch+json"),
        (SpacePatchBody = "application/json"),
    )),
    responses((status = 200, description = "The updated space", body = Space,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(crate) async fn spaces_update(
    State(service): State<Service>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<SpacePatchBody>,
) -> Result<Response, ApiError> {
    let id = space_id(&id)?;
    let precondition = precondition(&if_match, body.expected_version)?;
    precondition.require_for(&ctx)?;
    let space = service
        .spaces_update(
            &ctx,
            id,
            SpacePatch::from(&body),
            precondition.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned(&space).respond(&IfNoneMatch::default()))
}

/// Archives a space that holds no live or trashed pages (space admins).
#[utoipa::path(
    post,
    path = "/notes/spaces/{id}:archive",
    operation_id = "notes_spaces_archive",
    tag = "notes",
    params(
        ("id" = String, Path, description = "The space's id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 200, description = "The archived space", body = Space,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(crate) async fn spaces_archive(
    State(service): State<Service>,
    ctx: Ctx,
    Path(id): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    let id = space_id(&id)?;
    let precondition = precondition(&if_match, None)?;
    precondition.require_for(&ctx)?;
    let space = service
        .spaces_archive(&ctx, id, precondition.expected(), idempotency.0.as_deref())
        .await
        .map_err(failure)?;
    Ok(versioned(&space).respond(&IfNoneMatch::default()))
}

/// Lists a space's member rows.
#[utoipa::path(
    get,
    path = "/notes/spaces/{id}/members",
    operation_id = "notes_spaces_members_list",
    tag = "notes",
    params(("id" = String, Path, description = "The space's id.")),
    responses((status = 200, description = "The members", body = MemberList))
)]
pub(crate) async fn members_list(
    State(service): State<Service>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<MemberList>, ApiError> {
    let items = service
        .members_list(&ctx, space_id(&id)?)
        .await
        .map_err(problem)?;
    Ok(Json(MemberList { items }))
}

/// Adds a member to a space (space admins).
#[utoipa::path(
    post,
    path = "/notes/spaces/{id}/members",
    operation_id = "notes_spaces_members_add",
    tag = "notes",
    params(
        ("id" = String, Path, description = "The space's id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = AddMemberBody,
    responses((status = 201, description = "The new member", body = SpaceMember))
)]
pub(crate) async fn members_add(
    State(service): State<Service>,
    ctx: Ctx,
    Path(id): Path<String>,
    key: IdempotencyKey,
    Json(body): Json<AddMemberBody>,
) -> Result<Response, ApiError> {
    let id = space_id(&id)?;
    let member = service
        .member_add(
            &ctx,
            id,
            AddMember {
                user_id: body.user_id,
                role: body.role,
            },
            key.0.as_deref(),
        )
        .await
        .map_err(problem)?;
    let location = format!(
        "/api/v1/notes/spaces/{id}/members/{}",
        member.user_id.as_uuid()
    );
    let mut response = (StatusCode::CREATED, Json(member)).into_response();
    response
        .extensions_mut()
        .insert(ResponseResources(vec![id]));
    if let Ok(value) = axum::http::HeaderValue::from_str(&location) {
        response
            .headers_mut()
            .insert(axum::http::header::LOCATION, value);
    }
    Ok(response)
}

/// Changes a member's role (space admins).
#[utoipa::path(
    patch,
    path = "/notes/spaces/{id}/members/{user_id}",
    operation_id = "notes_spaces_members_update",
    tag = "notes",
    params(
        ("id" = String, Path, description = "The space's id."),
        ("user_id" = String, Path, description = "The member's user id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = MemberPatchBody,
    responses((status = 200, description = "The member", body = SpaceMember))
)]
pub(crate) async fn members_update(
    State(service): State<Service>,
    ctx: Ctx,
    Path((id, user)): Path<(String, String)>,
    key: IdempotencyKey,
    Json(body): Json<MemberPatchBody>,
) -> Result<Response, ApiError> {
    let space = space_id(&id)?;
    let member = service
        .member_update(
            &ctx,
            space,
            space_id(&user)?,
            MemberPatch { role: body.role },
            key.0.as_deref(),
        )
        .await
        .map_err(problem)?;
    // The member row shows the space's membership: replay needs read access to the space.
    let mut response = Json(member).into_response();
    response
        .extensions_mut()
        .insert(ResponseResources(vec![space]));
    Ok(response)
}

/// Removes a member from a space (space admins; a restricted space keeps one admin).
#[utoipa::path(
    delete,
    path = "/notes/spaces/{id}/members/{user_id}",
    operation_id = "notes_spaces_members_remove",
    tag = "notes",
    params(
        ("id" = String, Path, description = "The space's id."),
        ("user_id" = String, Path, description = "The member's user id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 204, description = "Removed"))
)]
pub(crate) async fn members_remove(
    State(service): State<Service>,
    ctx: Ctx,
    Path((id, user)): Path<(String, String)>,
    key: IdempotencyKey,
) -> Result<Response, ApiError> {
    service
        .member_remove(&ctx, space_id(&id)?, space_id(&user)?, key.0.as_deref())
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// The Notes API mounted at `/api/v1`.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let notes = ApiRouter::<Service>::new()
        .routes(routes!(notes_list, notes_create))
        .routes(routes!(notes_shared_list))
        .routes(routes!(notes_shares_list, notes_shares_add))
        .routes(routes!(notes_shares_update, notes_shares_remove))
        .routes(routes!(notes_query))
        .routes(routes!(notes_trash_list))
        .routes(routes!(spaces_tree))
        .routes(routes!(notes_get, notes_update, notes_delete))
        .routes(routes!(notes_content))
        .routes(routes!(notes_export))
        .routes(routes!(notes_move))
        .routes(routes!(notes_move_to_project))
        .routes(routes!(notes_restore))
        .routes(routes!(notes_attach))
        .routes(routes!(notes_detach))
        .routes(routes!(notes_edit))
        .routes(routes!(notes_edits_list))
        .routes(routes!(notes_edits_revert))
        .routes(routes!(spaces_list, spaces_create))
        .routes(routes!(spaces_update))
        .routes(routes!(spaces_archive))
        .routes(routes!(members_list, members_add))
        .routes(routes!(members_update, members_remove));
    ApiRouter::<Service>::new()
        .nest("/api/v1", notes)
        .with_state(service)
}

// ------------------------------------------------------------------------------------ pages

/// The pages the caller can see.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct TrashList {
    /// The trashed batch roots, newest first.
    pub(crate) items: Vec<TrashedNote>,
}

/// The live pages of a space.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct TreeList {
    /// The pages, parents first, siblings in order.
    pub(crate) items: Vec<TreeNode>,
}

/// The body of `POST /api/v1/notes`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CreateNoteBody {
    /// The space.
    #[garde(skip)]
    pub(crate) space_id: SpaceId,
    /// The parent's key or id; the top level when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) parent: Option<String>,
    /// The title, 1 to 255 characters; "Untitled" when absent.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) title: Option<String>,
    /// An emoji or icon name.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) icon: Option<String>,
    /// The initial body in Wrapt Markdown, at most 1 MB.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) markdown: Option<String>,
    /// References to attach the page to, at most 20.
    #[serde(default)]
    #[schema(max_items = 20)]
    #[garde(skip)]
    pub(crate) attach_to: Vec<String>,
    /// Place the page after this sibling.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) after: Option<String>,
    /// Place the page before this sibling.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) before: Option<String>,
    /// The workspace project, by slug or id (ADR-0112); a page belongs to its space's project, a
    /// different one is `422 notes.space_other_project`. `?project=` is the same and wins.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) project: Option<String>,
}

impl From<CreateNoteBody> for CreateNote {
    fn from(body: CreateNoteBody) -> Self {
        Self {
            space_id: body.space_id,
            parent: body.parent,
            title: body.title,
            icon: body.icon,
            markdown: body.markdown,
            attach_to: body.attach_to,
            after: body.after,
            before: body.before,
            project: body.project,
            idempotency_key: None,
        }
    }
}

/// The body of `PATCH /api/v1/notes/{key}` (RFC 7396 merge patch).
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct NotePatchBody {
    /// A new title.
    #[serde(default, deserialize_with = "present")]
    #[schema(value_type = String)]
    #[garde(skip)]
    pub(crate) title: Option<String>,
    /// A new icon; `null` clears it.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    #[garde(skip)]
    pub(crate) icon: Option<Option<String>>,
    /// A new own agent policy; `null` inherits.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<AgentPolicy>)]
    #[garde(skip)]
    pub(crate) agent_policy: Option<Option<AgentPolicy>>,
    /// The version the caller read, as an alternative to `If-Match`.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) expected_version: Option<Version>,
}

/// The body of `POST /api/v1/notes/{key}:move`.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MoveNoteBody {
    /// The new parent's key; `null` moves to the top level; absent keeps the parent.
    #[serde(default, deserialize_with = "nullable")]
    #[schema(value_type = Option<String>)]
    #[garde(skip)]
    pub(crate) parent: Option<Option<String>>,
    /// The new space.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) space_id: Option<SpaceId>,
    /// Place the page after this sibling.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) after: Option<String>,
    /// Place the page before this sibling.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) before: Option<String>,
    /// Confirms that moving changes who can see the pages.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) confirm_visibility_change: bool,
}

/// The body of `POST /api/v1/notes/{key}:moveToProject` (ADR-0112).
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MoveNoteToProjectBody {
    /// The target project, a slug or an id. The caller needs write access in it.
    #[garde(length(min = 1))]
    pub(crate) project: String,
    /// The target space of that project (shared, restricted or the caller's own private space).
    /// Absent: the caller's private space of the target project, made when missing.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) space_id: Option<SpaceId>,
    /// Confirms that moving changes who can see the pages.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) confirm_visibility_change: bool,
}

/// The body of `POST /api/v1/notes/{key}/shares`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AddShareBody {
    /// The person: an active member of the page's project, not a guest.
    #[garde(skip)]
    pub(crate) user_id: UserId,
    /// Their role.
    #[garde(skip)]
    pub(crate) role: ShareRole,
}

/// The body of `PATCH /api/v1/notes/{key}/shares/{user_id}`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct SharePatchBody {
    /// The new role.
    #[garde(skip)]
    pub(crate) role: ShareRole,
}

/// The pages of the Shared section.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct SharedList {
    /// Pages shared with the caller and the caller's own shared private pages, with their
    /// sub-pages; a page without `parent` is at the top.
    pub(crate) pages: Vec<SharedNode>,
}

/// The body of `POST /api/v1/notes/{key}:attach` and `:detach`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct AttachNoteBody {
    /// The reference of the entity, such as `T-205`.
    #[garde(skip)]
    pub(crate) target: String,
}

fn versioned_note(done: Done) -> Versioned<Note> {
    let (version, id) = (done.note.version, done.note.id.as_uuid());
    done.resources
        .into_iter()
        .filter(|related| *related != id)
        .fold(
            Versioned::new(version, done.note)
                .resource(id)
                .varies_with_access(),
            Versioned::resource,
        )
}

/// Creates a page, allocating its `N` key; the first document update and the projection are
/// written in the same transaction.
#[utoipa::path(
    post,
    path = "/notes",
    operation_id = "notes_create",
    tag = "notes",
    params(("Idempotency-Key" = Option<String>, Header,
        description = "A client-chosen key; a retry with the same key and body returns the first outcome."),
        ("project" = Option<String>, Query, description = "Workspace project, slug or id; wins over the body `project`.")),
    request_body = CreateNoteBody,
    responses((status = 201, description = "The new page", body = Note,
        headers(("Location" = String, description = "The page's URL"),
                ("ETag" = String, description = "The page's version"))))
)]
pub(crate) async fn notes_create(
    State(service): State<Service>,
    ctx: Ctx,
    key: IdempotencyKey,
    project: ProjectParam,
    Json(body): Json<CreateNoteBody>,
) -> Result<Response, ApiError> {
    let mut input: CreateNote = body.into();
    input.project = project.or(input.project.as_deref()).map(str::to_owned);
    let done = service
        .page_create(&ctx, input, key.0.as_deref())
        .await
        .map_err(failure)?;
    let location = format!("/api/v1/notes/{}", done.note.key);
    Ok(versioned_note(done).created(location))
}

/// Reads a page by key or id. The body shows other pages, so it is never answered with `304`.
#[utoipa::path(
    get,
    path = "/notes/{key}",
    operation_id = "notes_get",
    tag = "notes",
    params(("key" = String, Path, description = "The page's key (`N-12`) or id.")),
    responses((status = 200, description = "The page", body = Note,
        headers(("ETag" = String, description = "The page's version"))))
)]
pub(crate) async fn notes_get(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let done = service.page_get(&ctx, &key).await.map_err(failure)?;
    Ok(versioned_note(done).respond(&if_none))
}

/// The query of `GET /api/v1/notes/{key}/content`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContentQuery {
    #[serde(default)]
    format: ContentFormat,
    #[serde(default)]
    block_ids: bool,
    #[serde(default)]
    section: Option<String>,
    #[serde(default)]
    min_version: Option<i64>,
    #[serde(default)]
    cursor: Option<String>,
}

/// Extracts [`ContentQuery`], answering a bad query as a problem.
pub(crate) struct ContentParams(ContentQuery);

impl<S: Send + Sync> FromRequestParts<S> for ContentParams {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        Query::<ContentQuery>::from_request_parts(parts, state)
            .await
            .map(|Query(query)| Self(query))
            .map_err(|_| {
                ApiError::from_code(ErrorCode::MalformedRequest)
                    .with_detail("The query string is not valid for this operation.")
            })
    }
}

/// Reads a page's body as Markdown (in windows of at most 24,000 characters) or ProseMirror
/// JSON. The `ETag` is the page's version; `304` when unchanged.
#[utoipa::path(
    get,
    path = "/notes/{key}/content",
    operation_id = "notes_content",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("format" = Option<ContentFormat>, Query, description = "`markdown` (default) or `prosemirror` (whole, no cursor)."),
        ("block_ids" = Option<bool>, Query, description = "Mark blocks with `<!-- id:… -->` lines (Markdown only). A window continuation then needs the page unchanged."),
        ("section" = Option<String>, Query, description = "Only the section under this heading (its text or block id)."),
        ("min_version" = Option<i64>, Query, description = "Render the live document when the stored projection is older than this document version."),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous window; windows come from one version. An expired or malformed cursor is `409`."),
        ("If-None-Match" = Option<String>, Header, description = "A version tag; `304` when the page is unchanged."),
    ),
    responses(
        (status = 200, description = "The content", body = NoteContent,
            headers(("ETag" = String, description = "The page's version"))),
        (status = 304, description = "Unchanged"),
    )
)]
pub(crate) async fn notes_content(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    ContentParams(query): ContentParams,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let request = ContentRequest {
        format: query.format,
        block_ids: query.block_ids,
        section: query.section,
        min_version: query.min_version,
        cursor: query.cursor,
    };
    let read = service
        .note_content(&ctx, &key, request)
        .await
        .map_err(failure)?;
    // The read above already checked the caller's access: `304` leaks nothing.
    Ok(Versioned::new(read.version, read.content)
        .resource(read.note_id.as_uuid())
        .respond(&if_none))
}

/// Downloads a page as a Markdown document with YAML front matter.
#[utoipa::path(
    get,
    path = "/notes/{key}/export",
    operation_id = "notes_export",
    tag = "notes",
    params(("key" = String, Path, description = "The page's key or id.")),
    responses((status = 200, description = "The page as `text/markdown`",
        body = String, content_type = "text/markdown",
        headers(("ETag" = String, description = "The page's version"),
                ("Content-Disposition" = String, description = "An attachment named after the page's key"))))
)]
pub(crate) async fn notes_export(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    use axum::http::{HeaderValue, header};
    let export = service.note_export(&ctx, &key).await.map_err(failure)?;
    let mut response = export.document.into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/markdown; charset=utf-8"),
    );
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"{}.md\"", export.key))
    {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    if let Ok(value) = HeaderValue::from_str(&format!("\"{}\"", export.version)) {
        headers.insert(header::ETAG, value);
    }
    // The front matter lists what the viewer may see: never a shared-cache entry.
    headers.insert(
        header::VARY,
        HeaderValue::from_static("Cookie, Authorization"),
    );
    Ok(response)
}

/// Changes a page's title, icon or agent policy with an RFC 7396 merge patch.
#[utoipa::path(
    patch,
    path = "/notes/{key}",
    operation_id = "notes_update",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`; people may omit it."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body(content(
        (NotePatchBody = "application/merge-patch+json"),
        (NotePatchBody = "application/json"),
    )),
    responses((status = 200, description = "The updated page", body = Note,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(crate) async fn notes_update(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idempotency: IdempotencyKey,
    Json(body): Json<NotePatchBody>,
) -> Result<Response, ApiError> {
    let precondition = precondition(&if_match, body.expected_version)?;
    let patch = NotePatch {
        title: body.title,
        icon: body.icon,
        agent_policy: body.agent_policy,
    };
    let done = service
        .page_update(
            &ctx,
            &key,
            patch,
            precondition.expected(),
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned_note(done).respond(&IfNoneMatch::default()))
}

/// Puts a page and its live subtree in the trash (restorable for 30 days).
#[utoipa::path(
    delete,
    path = "/notes/{key}",
    operation_id = "notes_delete",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 204, description = "Trashed"))
)]
pub(crate) async fn notes_delete(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    service
        .page_trash(&ctx, &key, idempotency.0.as_deref())
        .await
        .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Lists the Shared section: the pages shared with the caller that no teamspace of theirs gives,
/// and the caller's own private pages that are shared.
#[utoipa::path(
    get,
    path = "/notes/shared",
    operation_id = "notes_shared_list",
    tag = "notes",
    params(("project" = Option<String>, Query,
        description = "Workspace project, slug or id, or `all`; absent lists every project the caller can see.")),
    responses((status = 200, description = "The shared pages", body = SharedList))
)]
pub(crate) async fn notes_shared_list(
    State(service): State<Service>,
    ctx: Ctx,
    project: ProjectParam,
) -> Result<Json<SharedList>, ApiError> {
    let pages = service
        .shared_pages(&ctx, project.as_deref())
        .await
        .map_err(failure)?;
    Ok(Json(SharedList { pages }))
}

/// Lists the people a page is shared with, here and on the pages above it.
#[utoipa::path(
    get,
    path = "/notes/{key}/shares",
    operation_id = "notes_shares_list",
    tag = "notes",
    params(("key" = String, Path, description = "The page's key or id.")),
    responses((status = 200, description = "The shares that reach the page", body = NoteShares))
)]
pub(crate) async fn notes_shares_list(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<NoteShares>, ApiError> {
    Ok(Json(
        service.shares_list(&ctx, &key).await.map_err(failure)?,
    ))
}

/// Shares a page and its sub-pages with a person of the page's project (the owner of a private
/// page, or whoever manages the teamspace's people; never an agent).
#[utoipa::path(
    post,
    path = "/notes/{key}/shares",
    operation_id = "notes_shares_add",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = AddShareBody,
    responses((status = 201, description = "The new share", body = NoteShare))
)]
pub(crate) async fn notes_shares_add(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<AddShareBody>,
) -> Result<Response, ApiError> {
    let (note, share) = service
        .share_add(
            &ctx,
            &key,
            AddShare {
                user_id: body.user_id,
                role: body.role,
            },
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    let location = format!("/api/v1/notes/{note}/shares/{}", share.user_id.as_uuid());
    let mut response = (StatusCode::CREATED, Json(share)).into_response();
    response
        .extensions_mut()
        .insert(ResponseResources(vec![note]));
    if let Ok(value) = axum::http::HeaderValue::from_str(&location) {
        response
            .headers_mut()
            .insert(axum::http::header::LOCATION, value);
    }
    Ok(response)
}

/// Changes the role a share gives.
#[utoipa::path(
    patch,
    path = "/notes/{key}/shares/{user_id}",
    operation_id = "notes_shares_update",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("user_id" = String, Path, description = "The person's user id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = SharePatchBody,
    responses((status = 200, description = "The share", body = NoteShare))
)]
pub(crate) async fn notes_shares_update(
    State(service): State<Service>,
    ctx: Ctx,
    Path((key, user)): Path<(String, String)>,
    idempotency: IdempotencyKey,
    Json(body): Json<SharePatchBody>,
) -> Result<Response, ApiError> {
    let (note, share) = service
        .share_update(
            &ctx,
            &key,
            space_id(&user)?,
            SharePatch { role: body.role },
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    let mut response = Json(share).into_response();
    response
        .extensions_mut()
        .insert(ResponseResources(vec![note]));
    Ok(response)
}

/// Removes a share: the person loses the page and its sub-pages at once, unless they have them
/// another way.
#[utoipa::path(
    delete,
    path = "/notes/{key}/shares/{user_id}",
    operation_id = "notes_shares_remove",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("user_id" = String, Path, description = "The person's user id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 204, description = "Removed"))
)]
pub(crate) async fn notes_shares_remove(
    State(service): State<Service>,
    ctx: Ctx,
    Path((key, user)): Path<(String, String)>,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    service
        .share_remove(&ctx, &key, space_id(&user)?, idempotency.0.as_deref())
        .await
        .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Moves a page, with its live subtree when the space changes, or reorders it among its siblings.
#[utoipa::path(
    post,
    path = "/notes/{key}:move",
    operation_id = "notes_move",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = MoveNoteBody,
    responses((status = 200, description = "The moved page", body = Note,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(crate) async fn notes_move(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<MoveNoteBody>,
) -> Result<Response, ApiError> {
    let input = MoveNote {
        parent: body.parent,
        space_id: body.space_id,
        after: body.after,
        before: body.before,
        confirm_visibility_change: body.confirm_visibility_change,
    };
    let done = service
        .page_move(&ctx, &key, input, idempotency.0.as_deref())
        .await
        .map_err(failure)?;
    Ok(versioned_note(done).respond(&IfNoneMatch::default()))
}

/// Moves a page and its live subtree into a space of another project.
#[utoipa::path(
    post,
    path = "/notes/{key}:moveToProject",
    operation_id = "notes_move_to_project",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = MoveNoteToProjectBody,
    responses((status = 200, description = "The moved page in its new project", body = Note,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(crate) async fn notes_move_to_project(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<MoveNoteToProjectBody>,
) -> Result<Response, ApiError> {
    let input = crate::move_project::MoveToProject {
        project: body.project,
        space_id: body.space_id,
        confirm_visibility_change: body.confirm_visibility_change,
    };
    let done = service
        .page_move_to_project(&ctx, &key, input, idempotency.0.as_deref())
        .await
        .map_err(failure)?;
    Ok(versioned_note(done).respond(&IfNoneMatch::default()))
}

/// Restores a trashed page and its batch (within 30 days).
#[utoipa::path(
    post,
    path = "/notes/{key}:restore",
    operation_id = "notes_restore",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The trashed page's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 200, description = "The restored page", body = Note,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(crate) async fn notes_restore(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
) -> Result<Response, ApiError> {
    let done = service
        .page_restore(&ctx, &key, idempotency.0.as_deref())
        .await
        .map_err(failure)?;
    Ok(versioned_note(done).respond(&IfNoneMatch::default()))
}

/// Attaches a page to an entity (idempotent).
#[utoipa::path(
    post,
    path = "/notes/{key}:attach",
    operation_id = "notes_attach",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = AttachNoteBody,
    responses((status = 200, description = "The page", body = Note,
        headers(("ETag" = String, description = "The page's version"))))
)]
pub(crate) async fn notes_attach(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<AttachNoteBody>,
) -> Result<Response, ApiError> {
    let done = service
        .page_attach(
            &ctx,
            &key,
            wrapt_notes_api::AttachNote {
                target: body.target,
            },
            true,
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned_note(done).respond(&IfNoneMatch::default()))
}

/// The body of `POST /api/v1/notes/{key}:edit`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct EditBody {
    /// The operations, at most 20, applied atomically in order.
    #[garde(skip)]
    pub(crate) ops: Vec<EditOp>,
    /// `auto` (the default) or `propose`.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) mode: EditMode,
    /// The `doc_version` the caller read.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) base_version: Option<i64>,
    /// Why the edit is made.
    #[serde(default)]
    #[garde(length(chars, max = 2000))]
    pub(crate) reason: Option<String>,
    /// The agent's confidence, 0 to 1.
    #[serde(default)]
    #[garde(skip)]
    pub(crate) confidence: Option<f64>,
    /// Defaults to the `Idempotency-Key` header.
    #[serde(default)]
    #[garde(length(chars, min = 1, max = 64))]
    pub(crate) idempotency_key: Option<String>,
}

impl From<EditBody> for EditRequest {
    fn from(body: EditBody) -> Self {
        Self {
            ops: body.ops,
            mode: body.mode,
            base_version: body.base_version,
            reason: body.reason,
            confidence: body.confidence,
            idempotency_key: body.idempotency_key,
        }
    }
}

/// Applies targeted Markdown operations to a page's body (plan D13).
///
/// A person's operations apply at once. An agent's apply at once when its write policy and the
/// page's agent policy allow it and `mode` is `auto`; otherwise the edit is proposed for review
/// (`202`). A repeat with the same `Idempotency-Key` returns the first outcome.
#[utoipa::path(
    post,
    path = "/notes/{key}:edit",
    operation_id = "notes_edit",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "Required of agents; a retry returns the first outcome."),
    ),
    request_body = EditBody,
    responses(
        (status = 200, description = "The edit is in the document", body = EditOutcome),
        (status = 202, description = "The edit waits for review", body = EditOutcome),
    )
)]
pub(crate) async fn notes_edit(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<EditBody>,
) -> Result<Response, ApiError> {
    let mut body = EditRequest::from(body);
    if body.idempotency_key.is_none() {
        body.idempotency_key = idempotency.0; // gitleaks:allow (a field, not a key)
    }
    let (note, outcome) = service.note_edit(&ctx, &key, body).await.map_err(problem)?;
    let status = match outcome.status {
        EditStatus::Applied => StatusCode::OK,
        EditStatus::Proposed => StatusCode::ACCEPTED,
    };
    // The answer shows text of the page (or its proposal), so a replay needs read access to it.
    let mut response = (status, Json(outcome)).into_response();
    response
        .extensions_mut()
        .insert(ResponseResources(vec![note]));
    Ok(response)
}

/// The query of `GET /api/v1/notes/{key}/edits`.
#[derive(Debug, Clone, Deserialize, ToSchema, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct EditsQuery {
    /// How many edits to return, 1 to 200 (default 50), newest first.
    #[serde(default)]
    pub(crate) limit: Option<u16>,
}

/// Lists a page's agent edits, newest first (plan D15): who made each (the agent's source
/// reference and the user it acted for), when, what changed, whether the caller can revert it
/// now (not reverted, not from a proposal, and the caller may write the page) and the proposal
/// it came through, if any.
#[utoipa::path(
    get,
    path = "/notes/{key}/edits",
    operation_id = "notes_edits_list",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        EditsQuery,
    ),
    responses((status = 200, description = "The page's agent edits", body = AgentEditList))
)]
pub(crate) async fn notes_edits_list(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    Query(query): Query<EditsQuery>,
) -> Result<Json<AgentEditList>, ApiError> {
    let limit = query.limit.unwrap_or(crate::edit::DEFAULT_EDIT_LIST);
    if !(1..=crate::edit::MAX_EDIT_LIST).contains(&limit) {
        return Err(problem(NotesError::Invalid(vec![
            wrapt_core::FieldError::new(
                "/limit",
                "out_of_range",
                "The limit is between 1 and 200.",
            ),
        ])));
    }
    let items = service
        .edit_list(&ctx, &key, limit)
        .await
        .map_err(problem)?;
    Ok(Json(AgentEditList { items }))
}

/// Reverts an agent's edit (plan D15, ADR-0034 "Revert"): the blocks it changed go back, unless
/// someone changed them since; those are listed in `conflicts` and left alone. For people who
/// can write the page. An edit that came through a proposal is `409` naming it (revert it from
/// the review), and so is an edit that was reverted already.
#[utoipa::path(
    post,
    path = "/notes/{key}/edits/{edit_id}:revert",
    operation_id = "notes_edits_revert",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("edit_id" = String, Path, description = "The edit's id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 200, description = "The blocks restored and the blocks left alone", body = RevertOutcome))
)]
pub(crate) async fn notes_edits_revert(
    State(service): State<Service>,
    ctx: Ctx,
    Path((key, edit_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let edit = Uuid::parse_str(&edit_id).map_err(|_| problem(NotesError::NotFound))?;
    let (note, outcome) = service
        .edit_revert(&ctx, &key, edit)
        .await
        .map_err(problem)?;
    // The body shows page text (the conflicting blocks), so a replay needs read access to it.
    let mut response = Json(outcome).into_response();
    response
        .extensions_mut()
        .insert(ResponseResources(vec![note]));
    Ok(response)
}

/// Detaches a page from an entity (idempotent).
#[utoipa::path(
    post,
    path = "/notes/{key}:detach",
    operation_id = "notes_detach",
    tag = "notes",
    params(
        ("key" = String, Path, description = "The page's key or id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    request_body = AttachNoteBody,
    responses((status = 200, description = "The page", body = Note,
        headers(("ETag" = String, description = "The page's version"))))
)]
pub(crate) async fn notes_detach(
    State(service): State<Service>,
    ctx: Ctx,
    Path(key): Path<String>,
    idempotency: IdempotencyKey,
    Json(body): Json<AttachNoteBody>,
) -> Result<Response, ApiError> {
    let done = service
        .page_attach(
            &ctx,
            &key,
            wrapt_notes_api::AttachNote {
                target: body.target,
            },
            false,
            idempotency.0.as_deref(),
        )
        .await
        .map_err(failure)?;
    Ok(versioned_note(done).respond(&IfNoneMatch::default()))
}

/// Lists the trashed pages (batch roots) the caller can read.
#[utoipa::path(
    get,
    path = "/notes/trash",
    operation_id = "notes_trash_list",
    tag = "notes",
    responses((status = 200, description = "The trashed pages", body = TrashList))
)]
pub(crate) async fn notes_trash_list(
    State(service): State<Service>,
    ctx: Ctx,
) -> Result<Json<TrashList>, ApiError> {
    let items = service.page_trash_list(&ctx).await.map_err(failure)?;
    Ok(Json(TrashList { items }))
}

/// The live pages of a space as a flat, sorted tree.
#[utoipa::path(
    get,
    path = "/notes/spaces/{id}/tree",
    operation_id = "notes_spaces_tree",
    tag = "notes",
    params(("id" = String, Path, description = "The space's id."),
        ("project" = Option<String>, Query, description = "Workspace project, slug or id; a space of another project is `404`.")),
    responses((status = 200, description = "The pages", body = TreeList))
)]
pub(crate) async fn spaces_tree(
    State(service): State<Service>,
    ctx: Ctx,
    Path(id): Path<String>,
    project: ProjectParam,
) -> Result<Json<TreeList>, ApiError> {
    let items = service
        .page_tree_in(&ctx, space_id(&id)?, project.as_deref())
        .await
        .map_err(failure)?;
    Ok(Json(TreeList { items }))
}

/// Lists the pages the caller can read with the text expression syntax.
#[utoipa::path(
    get,
    path = "/notes",
    operation_id = "notes_list",
    tag = "notes",
    params(
        ("q" = Option<String>, Query, description = "Text expression, for example `title:roadmap space:<id> launch`."),
        ("sort" = Option<String>, Query, description = "Comma-separated fields, `-` for descending."),
        ("limit" = Option<u16>, Query, description = "Page size, 1 to 200 (default 50)."),
        ("cursor" = Option<String>, Query, description = "The `next_cursor` of the previous page."),
        ("include_total" = Option<bool>, Query, description = "Add the total (capped at 10,000)."),
        ("project" = Option<String>, Query, description = "Workspace project, slug or id, or `all`; absent lists every project the caller can see."),
    ),
    responses((status = 200, description = "A page of pages", body = QueryResult<NoteSummary>))
)]
pub(crate) async fn notes_list(
    State(service): State<Service>,
    ctx: Ctx,
    project: ProjectParam,
    NotesList(list): NotesList,
) -> Result<Json<QueryResult<NoteSummary>>, ApiError> {
    let request = list.into_request(fields())?;
    service
        .list_notes(&ctx, request, project.as_deref())
        .await
        .map(Json)
}

/// The list parameters of `GET /notes`: the platform's, and `project`, which [`ProjectParam`]
/// reads (the platform list parser knows no `project`, so it is taken out before parsing).
pub(crate) struct NotesList(ListQuery);

impl<S: Send + Sync> FromRequestParts<S> for NotesList {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        let rest = parts.uri.query().map(|query| {
            form_urlencoded::Serializer::new(String::new())
                .extend_pairs(
                    form_urlencoded::parse(query.as_bytes()).filter(|(k, _)| k != "project"),
                )
                .finish()
        });
        ListQuery::parse(rest.as_deref().unwrap_or("")).map(Self)
    }
}

/// Runs a structured query over the pages the caller can read.
#[utoipa::path(
    post,
    path = "/notes:query",
    operation_id = "notes_query",
    tag = "notes",
    request_body = QueryRequest,
    params(("project" = Option<String>, Query, description = "Workspace project, slug or id, or `all`; absent lists every project the caller can see.")),
    responses((status = 200, description = "A page of pages, or groups when `group_by` is set",
        body = QueryResult<NoteSummary>))
)]
pub(crate) async fn notes_query(
    State(service): State<Service>,
    ctx: Ctx,
    project: ProjectParam,
    QueryBody(request): QueryBody,
) -> Result<Json<QueryResult<NoteSummary>>, ApiError> {
    service
        .list_notes(&ctx, request, project.as_deref())
        .await
        .map(Json)
}
