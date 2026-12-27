//! The projects REST API (ADR-0112 "Creating and listing", ADR-0004): thin handlers over
//! [`ProjectsService`], which authorizes every call itself. Handlers run no SQL and check no
//! permissions.
//!
//! * A project is addressed by slug or id (an old slug still resolves); anything else is `404`.
//! * Reads and edits carry the row version as `ETag` and `PATCH` takes `If-Match`; there is no
//!   `PUT` anywhere.
//! * Mutations accept `Idempotency-Key` (the stack's layer stores the outcome).
//! * Agent principals get `403` with `module_code` `projects.agent_unsupported` on every route.
//! * Custom methods follow AIP-136: `POST /projects/{slug}:archive`, `:restore`, `:changeCurrency`,
//!   `POST /projects/{slug}/modules/{module}:enable|:disable` and `POST /projects:activateIsolation`.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::id::UserId;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, Versioned, precondition};
use wrapt_projects_api::{
    ActivationReport, ChangeCurrency, Member, ModuleSetup, ModuleState, NewProject, NewResource,
    Project, ProjectPatch, ProjectRole, ProjectView, ProjectsError, ProjectsService,
    ResourceBinding, ResourceId, ResourcePatch,
};

type Svc = Arc<dyn ProjectsService>;

const IDEMPOTENCY_KEY_DOC: &str = "A client-chosen key (1 to 64 visible ASCII characters); a retry with the same key returns the first outcome.";

// ------------------------------------------------------------------------------------- bodies

/// `POST /projects`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectCreateBody {
    /// The slug, `^[a-z][a-z0-9-]{1,39}$`, not a reserved word.
    #[garde(skip)]
    slug: String,
    /// The display name, unique ignoring case.
    #[garde(skip)]
    name: String,
    /// A free description.
    #[serde(default)]
    #[garde(skip)]
    description: String,
    /// The currency, three capital letters; `USD` when omitted.
    #[serde(default)]
    #[garde(skip)]
    currency: Option<String>,
}

/// `PATCH /projects/{slug}` (RFC 7396 shape: absent fields stay).
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectPatchBody {
    /// A new slug; the old one keeps redirecting.
    #[serde(default)]
    #[garde(skip)]
    slug: Option<String>,
    /// A new name.
    #[serde(default)]
    #[garde(skip)]
    name: Option<String>,
    /// A new description.
    #[serde(default)]
    #[garde(skip)]
    description: Option<String>,
}

/// `POST /projects/{slug}:changeCurrency`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectChangeCurrencyBody {
    /// The new currency, three capital letters.
    #[garde(skip)]
    currency: String,
    /// Proceed although a module holds amounts: no amount is converted, only the label changes.
    #[serde(default)]
    #[garde(skip)]
    acknowledge_relabel: bool,
}

/// `POST /projects/{slug}/members`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectMemberAddBody {
    /// The person to add.
    #[garde(skip)]
    user_id: Uuid,
    /// `admin` or `member`; `member` when omitted.
    #[serde(default)]
    #[garde(skip)]
    role: Option<ProjectRole>,
}

/// `PATCH /projects/{slug}/members/{user}`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectMemberRoleBody {
    /// The new role.
    #[garde(skip)]
    role: ProjectRole,
}

/// `POST /projects/{slug}/resources`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectResourceBindBody {
    /// The kind, `[a-z][a-z0-9_]{1,39}`: `github_repo`, `stripe_account`, `web_property`, ...
    #[garde(skip)]
    kind: String,
    /// The provider's id of the resource.
    #[garde(skip)]
    external_id: String,
    /// The connection, when the resource is read through one.
    #[serde(default)]
    #[garde(skip)]
    connection_id: Option<Uuid>,
    /// An optional human label.
    #[serde(default)]
    #[garde(skip)]
    label: Option<String>,
    /// Non-secret configuration.
    #[serde(default)]
    #[garde(skip)]
    #[schema(value_type = Option<Object>)]
    config: Option<serde_json::Value>,
}

/// `PATCH /projects/{slug}/resources/{id}`: only `config.base_branch` may change; any other field
/// is a 422 naming it.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
pub(crate) struct ProjectResourcePatchBody {
    /// `{"base_branch": "main"}`, the only editable setting.
    #[serde(default)]
    #[garde(skip)]
    #[schema(value_type = Option<Object>)]
    config: Option<serde_json::Value>,
    /// Any other field is refused with 422.
    #[serde(flatten)]
    #[garde(skip)]
    #[schema(ignore)]
    other: std::collections::BTreeMap<String, serde_json::Value>,
}

// ---------------------------------------------------------------------------------- responses

/// `GET /projects`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ProjectList {
    /// The projects, oldest first.
    items: Vec<ProjectView>,
}

/// `GET /projects/{slug}/members`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ProjectMemberList {
    /// The members.
    items: Vec<Member>,
}

/// `GET /projects/{slug}/modules`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ProjectModuleList {
    /// Every switchable module with its state.
    items: Vec<ModuleState>,
}

/// `GET /projects/{slug}/resources`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct ProjectResourceList {
    /// The bindings.
    items: Vec<ResourceBinding>,
}

// -------------------------------------------------------------------------------- conversions

/// A service error as a problem: field errors, the stable `module_code`, the module that blocks a
/// currency change, the items that block activation and the current version of a stale write.
pub(crate) fn problem(e: ProjectsError) -> ApiError {
    let code = e.module_code();
    let error = match e {
        ProjectsError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        ProjectsError::VersionConflict { current } => {
            ApiError::from(ProjectsError::VersionConflict { current })
                .with_extension("current_version", current.get())
        }
        ProjectsError::CurrencyGuardsMissing(modules) => {
            ApiError::from(ProjectsError::CurrencyGuardsMissing(modules.clone()))
                .with_extension("modules", modules)
        }
        ProjectsError::CurrencyHasAmounts { module, reason } => ApiError::new(
            Problem::new(ErrorCode::ProjectCurrencyHasAmounts)
                .detail(format!("The {module} module holds amounts: {reason}."))
                .extension("module", module),
        ),
        ProjectsError::IsolationNotReady(items) => {
            let list: Vec<serde_json::Value> = items
                .iter()
                .map(|n| serde_json::json!({"what": n.what, "reason": n.reason}))
                .collect();
            ApiError::new(
                Problem::new(ErrorCode::Conflict)
                    .detail(format!(
                        "Isolation cannot be activated: {} item(s) are not ready.",
                        items.len()
                    ))
                    .extension("not_ready", list),
            )
        }
        ProjectsError::CrmAmountsBeforeCurrency => ApiError::from(e),
        other => ApiError::from(other),
    };
    match code {
        Some(code) => error.with_extension("module_code", code),
        None => error,
    }
}

/// A path id; anything that is not a UUID is the same `404` as a missing one.
fn uuid_of(raw: &str) -> Result<Uuid, ApiError> {
    Uuid::parse_str(raw).map_err(|_| problem(ProjectsError::NotFound))
}

/// The project a path segment names (slug, old slug or id), visible to the caller.
async fn project_of(svc: &Svc, cx: &Ctx, key: &str) -> Result<Project, ApiError> {
    svc.resolve(cx, key)
        .await
        .map(|r| r.project)
        .map_err(problem)
}

fn versioned(project: Project) -> Versioned<Project> {
    Versioned::new(project.version, project)
}

// ----------------------------------------------------------------------------------- handlers

/// The caller's projects with their role and the modules switched off; `scope=all` (workspace
/// admins) adds the rest, including archived ones.
#[utoipa::path(
    get,
    path = "/projects",
    operation_id = "projects_list",
    tag = "projects",
    params(("scope" = Option<String>, Query,
        description = "`all` lists every project including archived ones (workspace admins only).")),
    responses((status = 200, description = "The projects", body = ProjectList))
)]
async fn list(
    State(svc): State<Svc>,
    ctx: Ctx,
    query: ScopeQuery,
) -> Result<Json<ProjectList>, ApiError> {
    let items = svc.list(&ctx, query.all).await.map_err(problem)?;
    Ok(Json(ProjectList { items }))
}

/// `?scope=all`.
struct ScopeQuery {
    all: bool,
}

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for ScopeQuery {
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _: &S,
    ) -> Result<Self, Self::Rejection> {
        let mut all = false;
        for (key, value) in form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
        {
            if key == "scope" {
                if value == "all" {
                    all = true;
                } else {
                    return Err(problem(ProjectsError::Invalid(vec![FieldError::new(
                        "/scope",
                        "invalid",
                        "`scope` is `all` or absent.",
                    )])));
                }
            }
        }
        Ok(Self { all })
    }
}

/// Creates a project (workspace admin). While isolation is off only the first project exists.
#[utoipa::path(
    post,
    path = "/projects",
    operation_id = "projects_create",
    tag = "projects",
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC)),
    request_body = ProjectCreateBody,
    responses((status = 201, description = "The project", body = Project,
        headers(("Location" = String, description = "The project's URL"),
                ("ETag" = String, description = "The version"))))
)]
async fn create(
    State(svc): State<Svc>,
    ctx: Ctx,
    Json(body): Json<ProjectCreateBody>,
) -> Result<Response, ApiError> {
    let project = svc
        .create(
            &ctx,
            NewProject {
                slug: body.slug,
                name: body.name,
                description: body.description,
                currency: body.currency,
            },
        )
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/projects/{}", project.slug);
    Ok(versioned(project).created(location))
}

/// One project by slug or id (an old slug still resolves).
#[utoipa::path(
    get,
    path = "/projects/{slug}",
    operation_id = "projects_get",
    tag = "projects",
    params(("slug" = String, Path, description = "The slug (or an old slug) or the id.")),
    responses((status = 200, description = "The project", body = Project,
        headers(("ETag" = String, description = "The version"))))
)]
async fn get_one(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
    if_none_match: IfNoneMatch,
) -> Result<Response, ApiError> {
    let project = project_of(&svc, &ctx, &slug).await?;
    Ok(versioned(project).respond(&if_none_match))
}

/// Edits name, description or slug (project admin or workspace admin). `If-Match` carries the
/// version read.
#[utoipa::path(
    patch,
    path = "/projects/{slug}",
    operation_id = "projects_update",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("If-Match" = Option<String>, Header, description = "The version read, as a strong tag such as `\"3\"`; a stale one is 412."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = ProjectPatchBody,
    responses((status = 200, description = "The project", body = Project,
        headers(("ETag" = String, description = "The new version"))))
)]
async fn update(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
    if_match: IfMatch,
    Json(body): Json<ProjectPatchBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?;
    let current = project_of(&svc, &ctx, &slug).await?;
    let project = svc
        .update(
            &ctx,
            current.id,
            expected.expected(),
            ProjectPatch {
                slug: body.slug,
                name: body.name,
                description: body.description,
            },
        )
        .await
        .map_err(problem)?;
    Ok(versioned(project).into_response())
}

/// Archives a project (workspace admin): it leaves the switcher and becomes read-only.
#[utoipa::path(
    post,
    path = "/projects/{slug}:archive",
    operation_id = "projects_archive",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 200, description = "The archived project", body = Project))
)]
async fn archive(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    let current = project_of(&svc, &ctx, &slug).await?;
    let project = svc.archive(&ctx, current.id).await.map_err(problem)?;
    Ok(versioned(project).into_response())
}

/// Restores an archived project (workspace admin).
#[utoipa::path(
    post,
    path = "/projects/{slug}:restore",
    operation_id = "projects_restore",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 200, description = "The restored project", body = Project))
)]
async fn restore(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    let current = project_of(&svc, &ctx, &slug).await?;
    let project = svc.restore(&ctx, current.id).await.map_err(problem)?;
    Ok(versioned(project).into_response())
}

/// Changes the project's currency (project admin or workspace admin), audited. Refused while a
/// module that stores amounts has no guard (`409 projects.currency_guards_missing`) and while a
/// guard blocks (`409 project.currency_has_amounts`) unless `acknowledge_relabel` is true.
#[utoipa::path(
    post,
    path = "/projects/{slug}:changeCurrency",
    operation_id = "projects_change_currency",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = ProjectChangeCurrencyBody,
    responses((status = 200, description = "The project with its new currency", body = Project))
)]
async fn change_currency(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
    Json(body): Json<ProjectChangeCurrencyBody>,
) -> Result<Response, ApiError> {
    let current = project_of(&svc, &ctx, &slug).await?;
    let project = svc
        .change_currency(
            &ctx,
            current.id,
            ChangeCurrency {
                currency: body.currency,
                acknowledge_relabel: body.acknowledge_relabel,
            },
        )
        .await
        .map_err(problem)?;
    Ok(versioned(project).into_response())
}

/// The members of a project.
#[utoipa::path(
    get,
    path = "/projects/{slug}/members",
    operation_id = "projects_members_list",
    tag = "projects",
    params(("slug" = String, Path, description = "The slug or id.")),
    responses((status = 200, description = "The members", body = ProjectMemberList))
)]
async fn members_list(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
) -> Result<Json<ProjectMemberList>, ApiError> {
    let project = project_of(&svc, &ctx, &slug).await?;
    let items = svc.members(&ctx, project.id).await.map_err(problem)?;
    Ok(Json(ProjectMemberList { items }))
}

/// Adds a member. While isolation is off only the first project takes member changes.
#[utoipa::path(
    post,
    path = "/projects/{slug}/members",
    operation_id = "projects_members_add",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = ProjectMemberAddBody,
    responses((status = 201, description = "The member", body = Member))
)]
async fn members_add(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
    Json(body): Json<ProjectMemberAddBody>,
) -> Result<Response, ApiError> {
    let project = project_of(&svc, &ctx, &slug).await?;
    let member = svc
        .add_member(
            &ctx,
            project.id,
            UserId::from_uuid(body.user_id),
            body.role.unwrap_or(ProjectRole::Member),
        )
        .await
        .map_err(problem)?;
    Ok((StatusCode::CREATED, Json(member)).into_response())
}

/// Changes a member's role; the last admin cannot be demoted.
#[utoipa::path(
    patch,
    path = "/projects/{slug}/members/{user}",
    operation_id = "projects_members_update",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("user" = Uuid, Path, description = "The member's user id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = ProjectMemberRoleBody,
    responses((status = 200, description = "The member", body = Member))
)]
async fn members_update(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path((slug, user)): Path<(String, String)>,
    Json(body): Json<ProjectMemberRoleBody>,
) -> Result<Json<Member>, ApiError> {
    let user = uuid_of(&user)?;
    let project = project_of(&svc, &ctx, &slug).await?;
    svc.set_member_role(&ctx, project.id, UserId::from_uuid(user), body.role)
        .await
        .map(Json)
        .map_err(problem)
}

/// Removes a member; the last admin cannot be removed.
#[utoipa::path(
    delete,
    path = "/projects/{slug}/members/{user}",
    operation_id = "projects_members_remove",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("user" = Uuid, Path, description = "The member's user id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 204, description = "Removed"))
)]
async fn members_remove(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path((slug, user)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let user = uuid_of(&user)?;
    let project = project_of(&svc, &ctx, &slug).await?;
    svc.remove_member(&ctx, project.id, UserId::from_uuid(user))
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Every switchable module of the project with its state (a module with no row is on).
#[utoipa::path(
    get,
    path = "/projects/{slug}/modules",
    operation_id = "projects_modules_list",
    tag = "projects",
    params(("slug" = String, Path, description = "The slug or id.")),
    responses((status = 200, description = "The modules", body = ProjectModuleList))
)]
async fn modules_list(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
) -> Result<Json<ProjectModuleList>, ApiError> {
    let project = project_of(&svc, &ctx, &slug).await?;
    let items = svc.modules(&ctx, project.id).await.map_err(problem)?;
    Ok(Json(ProjectModuleList { items }))
}

/// Switches a module on in the project; its data was kept.
#[utoipa::path(
    post,
    path = "/projects/{slug}/modules/{module}:enable",
    operation_id = "projects_modules_enable",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("module" = String, Path, description = "The module id of the manifest."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 200, description = "The module's state", body = ModuleState))
)]
async fn modules_enable(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path((slug, module)): Path<(String, String)>,
) -> Result<Json<ModuleState>, ApiError> {
    switch(&svc, &ctx, &slug, &module, true).await
}

/// Switches a module off in the project: it leaves the nav and its API answers 404 for the
/// project; nothing is deleted.
#[utoipa::path(
    post,
    path = "/projects/{slug}/modules/{module}:disable",
    operation_id = "projects_modules_disable",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("module" = String, Path, description = "The module id of the manifest."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 200, description = "The module's state", body = ModuleState))
)]
async fn modules_disable(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path((slug, module)): Path<(String, String)>,
) -> Result<Json<ModuleState>, ApiError> {
    switch(&svc, &ctx, &slug, &module, false).await
}

/// `POST /projects/{slug}/modules/{module}:finishSetup`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectModuleSetupBody {
    /// How the setup ended.
    #[garde(skip)]
    outcome: ModuleSetup,
}

/// Records that the module's setup was finished or skipped in the project, so the app does not
/// offer it by itself again. A finished setup stays finished.
#[utoipa::path(
    post,
    path = "/projects/{slug}/modules/{module}:finishSetup",
    operation_id = "projects_modules_finish_setup",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("module" = String, Path, description = "The module id of the manifest."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = ProjectModuleSetupBody,
    responses((status = 200, description = "The module's state", body = ModuleState))
)]
async fn modules_finish_setup(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path((slug, module)): Path<(String, String)>,
    Json(body): Json<ProjectModuleSetupBody>,
) -> Result<Json<ModuleState>, ApiError> {
    let project = project_of(&svc, &ctx, &slug).await?;
    svc.finish_module_setup(&ctx, project.id, &module, body.outcome)
        .await
        .map(Json)
        .map_err(problem)
}

async fn switch(
    svc: &Svc,
    ctx: &Ctx,
    slug: &str,
    module: &str,
    enabled: bool,
) -> Result<Json<ModuleState>, ApiError> {
    let project = project_of(svc, ctx, slug).await?;
    svc.set_module(ctx, project.id, module, enabled)
        .await
        .map(Json)
        .map_err(problem)
}

/// The project's integration resource bindings.
#[utoipa::path(
    get,
    path = "/projects/{slug}/resources",
    operation_id = "projects_resources_list",
    tag = "projects",
    params(("slug" = String, Path, description = "The slug or id.")),
    responses((status = 200, description = "The bindings", body = ProjectResourceList))
)]
async fn resources_list(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
) -> Result<Json<ProjectResourceList>, ApiError> {
    let project = project_of(&svc, &ctx, &slug).await?;
    let items = svc.resources(&ctx, project.id).await.map_err(problem)?;
    Ok(Json(ProjectResourceList { items }))
}

/// Binds an integration resource (a repo, a Stripe account, a site, ...) to the project.
#[utoipa::path(
    post,
    path = "/projects/{slug}/resources",
    operation_id = "projects_resources_bind",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = ProjectResourceBindBody,
    responses((status = 201, description = "The binding", body = ResourceBinding))
)]
async fn resources_bind(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(slug): Path<String>,
    Json(body): Json<ProjectResourceBindBody>,
) -> Result<Response, ApiError> {
    let project = project_of(&svc, &ctx, &slug).await?;
    let binding = svc
        .bind_resource(
            &ctx,
            project.id,
            NewResource {
                kind: body.kind,
                external_id: body.external_id,
                connection_id: body.connection_id,
                label: body.label,
                config: body.config,
            },
        )
        .await
        .map_err(problem)?;
    Ok((StatusCode::CREATED, Json(binding)).into_response())
}

/// Edits a binding: only `config.base_branch` (project admin or workspace admin).
#[utoipa::path(
    patch,
    path = "/projects/{slug}/resources/{id}",
    operation_id = "projects_resources_update",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("id" = Uuid, Path, description = "The binding id."),
        ("If-Match" = Option<String>, Header, description = "The version read, as a strong tag such as `\"3\"`; a stale one is 412."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = ProjectResourcePatchBody,
    responses((status = 200, description = "The binding", body = ResourceBinding,
        headers(("ETag" = String, description = "The new version"))))
)]
async fn resources_update(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path((slug, id)): Path<(String, String)>,
    if_match: IfMatch,
    Json(body): Json<ProjectResourcePatchBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?;
    let id = uuid_of(&id)?;
    let project = project_of(&svc, &ctx, &slug).await?;
    let binding = svc
        .update_resource(
            &ctx,
            project.id,
            ResourceId::from_uuid(id),
            expected.expected(),
            ResourcePatch {
                config: body.config,
                unsupported_fields: body.other.into_keys().collect(),
            },
        )
        .await
        .map_err(problem)?;
    Ok(Versioned::new(binding.version, binding).into_response())
}

/// Removes a resource binding.
#[utoipa::path(
    delete,
    path = "/projects/{slug}/resources/{id}",
    operation_id = "projects_resources_unbind",
    tag = "projects",
    params(
        ("slug" = String, Path, description = "The slug or id."),
        ("id" = Uuid, Path, description = "The binding id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 204, description = "Removed"))
)]
async fn resources_unbind(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path((slug, id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let id = uuid_of(&id)?;
    let project = project_of(&svc, &ctx, &slug).await?;
    svc.unbind_resource(&ctx, project.id, ResourceId::from_uuid(id))
        .await
        .map_err(problem)?;
    Ok(StatusCode::NO_CONTENT)
}

/// Switches project isolation on (workspace admin, recent sign-in, audited). It succeeds only
/// when every switchable module reports that it has adopted projects and the platform tables are
/// done; otherwise `409 conflict` with `module_code` `projects.isolation_not_ready` and the
/// `not_ready` list. Running it again when isolation is on is safe.
#[utoipa::path(
    post,
    path = "/projects:activateIsolation",
    operation_id = "projects_activate_isolation",
    tag = "projects",
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC)),
    responses((status = 200, description = "Isolation is on", body = ActivationReport))
)]
async fn activate_isolation(
    State(svc): State<Svc>,
    ctx: Ctx,
) -> Result<Json<ActivationReport>, ApiError> {
    svc.activate_isolation(&ctx)
        .await
        .map(Json)
        .map_err(problem)
}

/// The projects API mounted at `/api/v1`.
#[must_use]
pub fn routes(service: Arc<dyn ProjectsService>) -> ApiRouter {
    let api = ApiRouter::<Svc>::new()
        .routes(routes!(list, create))
        .routes(routes!(activate_isolation))
        .routes(routes!(get_one, update))
        .routes(routes!(archive))
        .routes(routes!(restore))
        .routes(routes!(change_currency))
        .routes(routes!(members_list, members_add))
        .routes(routes!(members_update, members_remove))
        .routes(routes!(modules_list))
        .routes(routes!(modules_enable))
        .routes(routes!(modules_disable))
        .routes(routes!(modules_finish_setup))
        .routes(routes!(resources_list, resources_bind))
        .routes(routes!(resources_update, resources_unbind));
    ApiRouter::<Svc>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
