//! The Directory's REST routes (ADR-0126 section 13, plan DR5c part 2) under `/api/v1/directory`:
//! the peek of a person or an organization, its duplicate candidates, the administrators' merge
//! and undo, the fields a plugin that runs as its own service sets, and the creation sources
//! administrators switch on and off (section 6). Authorization stays in the reads, in the merger
//! and in the sources; the handlers map their failures to problems (ADR-0004).

mod backfills;
pub(crate) mod dto;
mod merge;
mod sources;

use std::sync::Arc;

use axum::extract::{Path, State};
use utoipa_axum::routes;
use wrapt_core::ErrorCode;
use wrapt_db::Db;
use wrapt_directory_api::{DirectoryError, DirectoryMerges, PluginLabels, SectionProvider};
use wrapt_events::Events;
use wrapt_graph::Graph;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};
use wrapt_jobs::LateJobs;
use wrapt_projects_api::ProjectDirectory;

use crate::backfill::{BackfillSources, Backfills};
use crate::creation::Sources;
use crate::extensions::ExtensionCatalog;
use crate::fields::{Denied, Door};
use crate::peek::{Failed, Reader, is_admin};
use dto::{
    DirectoryCandidates, DirectoryFields, DirectoryFieldsBody, DirectoryMergeBody,
    DirectoryMergeDone, DirectoryPeek, DirectoryUnmergeBody, DirectoryUnmergeDone,
};
use merge::Refused;

/// What the routes read from: the platform's database, the module whose access rules decide who
/// may read a person or an organization, the plugins' names and states, and what they add.
#[derive(Clone)]
pub struct DirectoryHttp {
    reader: Reader,
    merges: Arc<dyn DirectoryMerges>,
    door: Door,
    sources: Sources,
    backfills: Backfills,
}

/// The handles [`DirectoryHttp`] is built from.
pub struct DirectoryHttpDeps {
    /// The platform's database.
    pub db: Db,
    /// The module whose access rules apply to people and organizations (the CRM's, as for the
    /// merges).
    pub access_module: String,
    /// The plugins' names and states.
    pub plugins: Arc<dyn PluginLabels>,
    /// What the installed plugins add.
    pub extensions: Arc<dyn ExtensionCatalog>,
    /// The sources whose earlier records can be added.
    pub backfills: Arc<BackfillSources>,
    /// The jobs registry, which runs a back-fill.
    pub jobs: LateJobs,
    /// The sections plugins show on a record.
    pub sections: Vec<Arc<dyn SectionProvider>>,
    /// The administrators' merge and undo.
    pub merges: Arc<dyn DirectoryMerges>,
    /// The platform's events: a plugin's fields announce the change of the record.
    pub events: Events,
    /// The platform's graph, which is told when a plugin's fields change who opens the record.
    /// Without it nothing is told.
    pub graph: Option<Graph>,
    /// The registry that says whether a project is archived.
    pub projects: Option<Arc<dyn ProjectDirectory>>,
}

impl std::fmt::Debug for DirectoryHttpDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryHttpDeps").finish_non_exhaustive()
    }
}

impl DirectoryHttp {
    /// The routes over `deps`.
    #[must_use]
    pub fn new(deps: DirectoryHttpDeps) -> Self {
        let sources = Sources {
            db: deps.db.clone(),
            plugins: Arc::clone(&deps.plugins),
            extensions: Arc::clone(&deps.extensions),
        };
        Self {
            backfills: Backfills {
                db: deps.db.clone(),
                sources: sources.clone(),
                wired: deps.backfills,
                jobs: deps.jobs,
            },
            sources,
            reader: Reader {
                db: deps.db,
                access_module: deps.access_module,
                plugins: deps.plugins,
                extensions: deps.extensions,
                sections: deps.sections,
            },
            merges: deps.merges,
            door: Door {
                events: deps.events,
                graph: deps.graph,
                projects: deps.projects,
            },
        }
    }
}

impl std::fmt::Debug for DirectoryHttp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryHttp").finish_non_exhaustive()
    }
}

fn problem(failed: Failed) -> ApiError {
    match failed {
        Failed::NotFound => ApiError::from_code(ErrorCode::NotFound),
        Failed::Forbidden => ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("Only administrators can see possible duplicates."),
        Failed::Internal(error) => {
            tracing::error!(%error, "directory: the peek failed");
            ApiError::from_code(ErrorCode::Internal)
        }
    }
}

fn refused(refused: Refused) -> ApiError {
    match refused {
        Refused::Forbidden => ApiError::from_code(ErrorCode::Forbidden)
            .with_detail("Only administrators can merge or undo a merge."),
        Refused::NotFound => ApiError::from_code(ErrorCode::NotFound),
        Refused::Invalid(detail) => {
            ApiError::from_code(ErrorCode::ValidationFailed).with_detail(detail)
        }
        Refused::Internal(error) => {
            tracing::error!(%error, "directory: the merge failed");
            ApiError::from_code(ErrorCode::Internal)
        }
        Refused::Directory(error) => match error {
            DirectoryError::Forbidden => ApiError::from_code(ErrorCode::Forbidden)
                .with_detail("Only administrators who can change both records can merge."),
            DirectoryError::NotFound => ApiError::from_code(ErrorCode::NotFound),
            DirectoryError::Invalid(_) => ApiError::from_code(ErrorCode::ValidationFailed)
                .with_detail("The records cannot be merged."),
            DirectoryError::Refused(rule) if rule == "project_archived" => {
                ApiError::from_code(ErrorCode::ProjectArchived)
                    .with_extension("reason", "project_archived")
            }
            DirectoryError::Refused(rule) => ApiError::from_code(ErrorCode::Conflict)
                .with_detail("The merge is refused.")
                .with_extension("reason", rule),
            DirectoryError::Fenced | DirectoryError::Unavailable | DirectoryError::Transient(_) => {
                ApiError::from_code(ErrorCode::ServiceUnavailable)
            }
            DirectoryError::NotATransaction | DirectoryError::Internal(_) => {
                tracing::error!(%error, "directory: the merge failed");
                ApiError::from_code(ErrorCode::Internal)
            }
        },
    }
}

fn denied(denied: Denied) -> ApiError {
    match denied {
        Denied::Forbidden(detail) => ApiError::from_code(ErrorCode::Forbidden).with_detail(detail),
        Denied::NotFound => ApiError::from_code(ErrorCode::NotFound),
        Denied::Fields(errors) => {
            ApiError::from_code(ErrorCode::ValidationFailed).with_errors(errors)
        }
        Denied::Gone(reason) => ApiError::from_code(ErrorCode::Conflict)
            .with_detail("The record was merged into another one or is in the trash.")
            .with_extension("reason", reason),
        Denied::Archived => ApiError::from_code(ErrorCode::ProjectArchived)
            .with_extension("reason", "project_archived"),
        Denied::Directory(DirectoryError::NotFound) => ApiError::from_code(ErrorCode::NotFound),
        Denied::Directory(
            DirectoryError::Fenced | DirectoryError::Unavailable | DirectoryError::Transient(_),
        ) => ApiError::from_code(ErrorCode::ServiceUnavailable),
        Denied::Directory(error) => {
            tracing::error!(%error, "directory: a plugin's fields were not set");
            ApiError::from_code(ErrorCode::Internal)
        }
    }
}

/// The peek of a person (`P-n`) or an organization (`C-n`): its name, the plugins that know it,
/// its identifiers with the plugins that assert them, its relations, merges and, for
/// administrators, possible duplicates. A value the caller may not see is `null` with the data
/// classes that would open it. A record the caller may not read is 404.
#[utoipa::path(get, path = "/directory/{ref}", operation_id = "directory_peek", tag = "directory",
    params(("ref" = String, Path, description = "A person or organization key, `P-n` or `C-n`.")),
    responses((status = 200, description = "The peek", body = DirectoryPeek)))]
async fn get_peek(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
    Path(reference): Path<String>,
) -> Result<Json<DirectoryPeek>, ApiError> {
    s.reader
        .peek(&cx, &reference)
        .await
        .map(Json)
        .map_err(problem)
}

/// Possible duplicates of a person or an organization (administrators only): people at the same
/// organization with the same name, people sharing an email match key, organizations with the
/// same name. At most 20.
#[utoipa::path(get, path = "/directory/{ref}/candidates", operation_id = "directory_candidates", tag = "directory",
    params(("ref" = String, Path, description = "A person or organization key, `P-n` or `C-n`.")),
    responses((status = 200, description = "The candidates", body = DirectoryCandidates)))]
async fn get_candidates(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
    Path(reference): Path<String>,
) -> Result<Json<DirectoryCandidates>, ApiError> {
    s.reader
        .candidates(&cx, &reference)
        .await
        .map(|candidates| Json(DirectoryCandidates { candidates }))
        .map_err(problem)
}

/// Merges the record `from` into the addressed one (administrators only; an agent's merge is
/// refused, there is no proposal). Both are people or both are organizations. What the merge
/// moved can be undone until `undo_until`.
#[utoipa::path(post, path = "/directory/{ref}:merge", operation_id = "directory_merge", tag = "directory",
    params(("ref" = String, Path, description = "The survivor's key, `P-n` or `C-n`.")),
    request_body = DirectoryMergeBody,
    responses((status = 200, description = "The merge", body = DirectoryMergeDone)))]
async fn post_merge(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
    Path(reference): Path<String>,
    Json(body): Json<DirectoryMergeBody>,
) -> Result<Json<DirectoryMergeDone>, ApiError> {
    s.merge(&cx, &reference, body)
        .await
        .map(Json)
        .map_err(refused)
}

/// Undoes a merge for 90 days after it (administrators only). The addressed record is the
/// survivor or the record that was merged away. What changed after the merge keeps its newer
/// state and is listed in `kept`. 409 with a `reason`: `already_undone`, `unmerge_unavailable`,
/// `unmerge_window_closed` or `unmerge_conflict` (undo the later merge first).
#[utoipa::path(post, path = "/directory/{ref}:unmerge", operation_id = "directory_unmerge", tag = "directory",
    params(("ref" = String, Path, description = "A record of the merge, `P-n` or `C-n`.")),
    request_body = DirectoryUnmergeBody,
    responses((status = 200, description = "The undo", body = DirectoryUnmergeDone)))]
async fn post_unmerge(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
    Path(reference): Path<String>,
    Json(body): Json<DirectoryUnmergeBody>,
) -> Result<Json<DirectoryUnmergeDone>, ApiError> {
    s.unmerge(&cx, &reference, body.merge_id)
        .await
        .map(Json)
        .map_err(refused)
}

/// Sets fields of the calling plugin on a person, an organization or a product account. Only the
/// token of a plugin that runs as its own service may call it, with `directory:write` and only
/// for fields the plugin's approved manifest declares. A value that does not fit its field is 422
/// with a pointer to the field, and then nothing is set. 409 with the `reason` `merged` or
/// `trashed` for a record that is gone.
#[utoipa::path(patch, path = "/directory/{ref}/attributes", operation_id = "directory_set_attributes", tag = "directory",
    params(("ref" = String, Path, description = "A person or organization key, `P-n` or `C-n`, or an account's, `<namespace>:<account id>`.")),
    request_body = DirectoryFieldsBody,
    responses((status = 200, description = "The plugin's fields on the record", body = DirectoryFields)))]
async fn patch_attributes(
    State(s): State<DirectoryHttp>,
    cx: Ctx,
    Path(reference): Path<String>,
    Json(body): Json<DirectoryFieldsBody>,
) -> Result<Json<DirectoryFields>, ApiError> {
    s.reader
        .set_fields(&s.door, &cx, &reference, &body.attributes)
        .await
        .map(Json)
        .map_err(denied)
}

/// The Directory's routes, mounted at `/api/v1`.
pub fn routes(http: DirectoryHttp) -> ApiRouter {
    let api = ApiRouter::<DirectoryHttp>::new()
        .routes(routes!(sources::get_sources))
        .routes(routes!(sources::patch_source))
        .routes(routes!(backfills::post_preview))
        .routes(routes!(backfills::post_backfill))
        .routes(routes!(backfills::get_backfill))
        .routes(routes!(get_peek))
        .routes(routes!(get_candidates))
        .routes(routes!(patch_attributes))
        .routes(routes!(post_merge))
        .routes(routes!(post_unmerge));
    ApiRouter::<DirectoryHttp>::new()
        .nest("/api/v1", api)
        .with_state(http)
}
