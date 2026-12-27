//! Project REST handlers after ADR-0112. A project is the platform's: its repos are bindings under
//! `/api/v1/projects`. The `/threads/projects` aliases were removed in PJ8e (ADR-0112 "N+2").
//! What Threads still serves here is
//!
//! * `GET /threads/repos[?project=]`: the allow-list administrators bind repos from;
//! * `GET /threads/repos/available`: the paged, searchable list from the GitHub connection (OV4h);
//! * `GET|PATCH /threads/skillsets/{project-slug}`: the skills a project's threads start with.
//!
//! The static segments `repos` and `skillsets` win over the `{key}` of a thread.

use axum::{
    extract::{Path, Query, State, rejection::QueryRejection},
    response::Response,
};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use utoipa_axum::routes;
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{
    ApiError, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, Versioned, precondition,
};
use wrapt_threads_api::{RepoOption, RepoPage, Skillset, UpdateSkillset};

use crate::http::{Valid, invalid_query, problem};
use crate::service::Service;
use crate::service::projects::{DEFAULT_PAGE, MAX_PAGE};

/// The query of `GET /api/v1/threads/repos`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct RepoParams {
    /// A platform project, by slug or id: the repos it already binds are marked.
    project: Option<String>,
}

/// The repositories administrators may bind to a project: `[threads] repos`, in configuration
/// order (administrators). With `project`, the ones it already binds are marked `bound`.
#[utoipa::path(get, path = "/threads/repos", operation_id = "threads_repos", tag = "threads",
    params(RepoParams),
    responses((status = 200, description = "The allowed repositories", body = Vec<RepoOption>)))]
pub(crate) async fn repos(
    State(s): State<Service>,
    cx: Ctx,
    params: Result<Query<RepoParams>, QueryRejection>,
) -> Result<Json<Vec<RepoOption>>, ApiError> {
    let Query(p) = params.map_err(|e| invalid_query("query", &e.body_text()))?;
    s.repos_for(&cx, p.project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// The query of `GET /api/v1/threads/repos/available`.
#[derive(Debug, Clone, Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct AvailableParams {
    /// A platform project, by slug or id: the repos it already binds are marked.
    project: Option<String>,
    /// A case-insensitive search in the repository name.
    q: Option<String>,
    /// Page size, 1 to 200 (default 50).
    limit: Option<u16>,
    /// The `next_cursor` of the previous page (for the same `project` and `q`).
    cursor: Option<String>,
}

/// What an opaque cursor holds: where the page starts and the search it was issued for.
#[derive(Serialize, Deserialize)]
struct RepoCursor {
    /// The lower-cased name the page starts after.
    a: String,
    /// The `project` and `q` of the request, so a cursor of another search is refused.
    f: String,
}

fn filter_of(p: &AvailableParams) -> String {
    format!(
        "{}\u{1}{}",
        p.project.as_deref().map(str::trim).unwrap_or_default(),
        p.q.as_deref()
            .map(str::trim)
            .unwrap_or_default()
            .to_lowercase()
    )
}

fn decode_cursor(cursor: &str, filter: &str) -> Result<String, ApiError> {
    let parsed: Option<RepoCursor> = URL_SAFE_NO_PAD
        .decode(cursor)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let Some(parsed) = parsed else {
        return Err(invalid_query("cursor", "The cursor is not valid."));
    };
    if parsed.f != filter {
        return Err(ApiError::new(
            Problem::new(ErrorCode::CursorMismatch)
                .detail("The cursor was issued for another project or search."),
        ));
    }
    Ok(parsed.a)
}

fn encode_cursor(after: &str, filter: &str) -> String {
    let cursor = RepoCursor {
        a: after.to_owned(),
        f: filter.to_owned(),
    };
    URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor).unwrap_or_default())
}

/// A page of the repositories administrators may bind: the GitHub connection's (visibility and
/// default branch included, plus the allow-list entries it lacks), or the allow-list when no
/// GitHub connection exists. Same access as `GET /threads/repos`.
#[utoipa::path(get, path = "/threads/repos/available", operation_id = "threads_repos_available", tag = "threads",
    params(AvailableParams),
    responses((status = 200, description = "A page of bindable repositories", body = RepoPage)))]
pub(crate) async fn repos_available(
    State(s): State<Service>,
    cx: Ctx,
    params: Result<Query<AvailableParams>, QueryRejection>,
) -> Result<Json<RepoPage>, ApiError> {
    let Query(p) = params.map_err(|e| invalid_query("query", &e.body_text()))?;
    if p.limit.is_some_and(|l| !(1..=MAX_PAGE).contains(&l)) {
        return Err(invalid_query("limit", "The limit is between 1 and 200."));
    }
    let filter = filter_of(&p);
    let after = p
        .cursor
        .as_deref()
        .map(|c| decode_cursor(c, &filter))
        .transpose()?;
    let mut page = s
        .repos_available(
            &cx,
            p.project.as_deref(),
            p.q.as_deref(),
            after.as_deref(),
            p.limit.unwrap_or(DEFAULT_PAGE),
        )
        .await
        .map_err(problem)?;
    page.next_cursor = page
        .next_cursor
        .as_deref()
        .map(|a| encode_cursor(a, &filter));
    Ok(Json(page))
}

fn versioned(skillset: &Skillset) -> Versioned<Skillset> {
    Versioned::new(skillset.version, skillset.clone())
        .resource(skillset.project.id.as_uuid())
        .varies_with_access()
}

/// The skills threads of a project start with.
#[utoipa::path(get, path = "/threads/skillsets/{project}", operation_id = "threads_skillset_get", tag = "threads",
    params(("project" = String, Path, description = "The project's slug (or id).")),
    responses((status = 200, description = "The skillset", body = Skillset, headers(("ETag" = String)))))]
pub(crate) async fn skillset_get(
    State(s): State<Service>,
    cx: Ctx,
    Path(project): Path<String>,
) -> Result<Response, ApiError> {
    let set = s.skillset_get(&cx, &project).await.map_err(problem)?;
    Ok(versioned(&set).respond(&IfNoneMatch::default()))
}

/// Changes the skills threads of a project start with (project admins and workspace admins).
/// Threads that already started keep the skills they pinned.
#[utoipa::path(patch, path = "/threads/skillsets/{project}", operation_id = "threads_skillset_update", tag = "threads",
    params(("project" = String, Path, description = "The project's slug (or id)."),
        ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = UpdateSkillset,
    responses((status = 200, description = "The skillset", body = Skillset, headers(("ETag" = String)))))]
pub(crate) async fn skillset_update(
    State(s): State<Service>,
    cx: Ctx,
    Path(project): Path<String>,
    if_match: IfMatch,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<UpdateSkillset>>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    let set = s
        .skillset_update(&cx, &project, body, pre.expected())
        .await
        .map_err(problem)?;
    Ok(versioned(&set).respond(&IfNoneMatch::default()))
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(repos))
        .routes(routes!(repos_available))
        .routes(routes!(skillset_get, skillset_update))
}
