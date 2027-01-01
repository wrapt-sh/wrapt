//! The marketplace and install REST API (ADR-0115 sections 4 and 5, PL3b T6): thin handlers over
//! [`MarketplacesService`] and [`PluginInstallService`], which authorize every call themselves.
//!
//! * Reads (`GET /marketplaces...`) take a person who is not a guest and agents and tokens with
//!   `plugins:read`, except `GET /marketplaces/{id}/pending-builds` and `GET /marketplaces/{id}/usage`,
//!   which are admin reads (the remove pre-check and the build requests); everything else needs a workspace admin and `plugins:admin`, never an agent.
//! * Collection methods are `POST /marketplaces:preview`, `POST /plugins:plan` and
//!   `POST /plugins:install`; item methods are `POST /marketplaces/{id}:refresh|:remove` and
//!   `POST /plugins/{id}:upgrade`. There is no `PUT`.
//! * A typed refusal answers its status (`409` by default) with `module_code` and, where it has
//!   facts, `details`: the plan of `permission_review_required`, the fingerprints of
//!   `marketplace_keys_not_approved` and `marketplace_keys_changed`. `fetch_failed` answers `503`
//!   until the platform error table has a 502.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::response::Response;
use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};
use wrapt_plugins_api::{
    AddMarketplace, InstallOutcome, InstallPlan, InstallRequest, MarketplacePlugin,
    MarketplacePreview, MarketplaceSource, MarketplaceUsage, MarketplaceView, MarketplacesService,
    PendingBuildItem, PlanRequest, PluginInstallService, RefreshMarketplace, UpgradeRequest,
};

use crate::http::problem;

#[derive(Clone)]
struct MarketState {
    marketplaces: Arc<dyn MarketplacesService>,
    installs: Arc<dyn PluginInstallService>,
}

const IDEMPOTENCY_KEY_DOC: &str = "A client-chosen key (1 to 64 visible ASCII characters); a retry with the same key returns the first outcome.";

/// `POST /marketplaces:preview`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MarketplacePreviewBody {
    /// A git URL (`https://`, `ssh://`, `git@host:path`); a local path only when the instance
    /// allows it.
    #[garde(skip)]
    url: String,
    /// A branch or tag; the default branch when absent.
    #[serde(default)]
    #[garde(skip)]
    ref_name: Option<String>,
    /// The directory of the index in the repository; the root when absent.
    #[serde(default)]
    #[garde(skip)]
    subdir: Option<String>,
}

/// `POST /marketplaces`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MarketplaceAddBody {
    /// A git URL (see the preview).
    #[garde(skip)]
    url: String,
    /// A branch or tag; the default branch when absent.
    #[serde(default)]
    #[garde(skip)]
    ref_name: Option<String>,
    /// The directory of the index in the repository; the root when absent.
    #[serde(default)]
    #[garde(skip)]
    subdir: Option<String>,
    /// The fingerprints of the keys the admin approved; they must equal the index's key set.
    #[serde(default)]
    #[garde(skip)]
    approved_fingerprints: Vec<String>,
    /// Accept an index that lists no keys (versions are pinned by commit and hash only).
    #[serde(default)]
    #[garde(skip)]
    accept_unsigned: bool,
}

/// `POST /marketplaces/{id}:refresh`.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct MarketplaceRefreshBody {
    /// The new key set's fingerprints, after the admin reviewed them.
    #[serde(default)]
    #[garde(skip)]
    approved_fingerprints: Vec<String>,
}

/// `POST /plugins:plan`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginPlanBody {
    /// The marketplace to take the plugin from.
    #[garde(skip)]
    marketplace: String,
    /// The plugin id.
    #[garde(skip)]
    id: String,
    /// The version; the highest compatible one when absent.
    #[serde(default)]
    #[garde(skip)]
    version: Option<String>,
}

/// `POST /plugins:install`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginInstallBody {
    /// The marketplace to take the plugin from.
    #[garde(skip)]
    marketplace: String,
    /// The plugin id.
    #[garde(skip)]
    id: String,
    /// The version; the highest compatible one when absent.
    #[serde(default)]
    #[garde(skip)]
    version: Option<String>,
    /// The `plan_digest` the admin reviewed. An install always needs it.
    #[serde(default)]
    #[garde(skip)]
    approve: Option<String>,
    /// A service plugin only: the projects its token reaches while project isolation is on.
    #[serde(default)]
    #[garde(skip)]
    projects: Vec<uuid::Uuid>,
}

/// `POST /plugins/{id}:upgrade`.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginUpgradeBody {
    /// The version; the highest compatible one when absent.
    #[serde(default)]
    #[garde(skip)]
    version: Option<String>,
    /// The `plan_digest` the admin reviewed.
    #[serde(default)]
    #[garde(skip)]
    approve: Option<String>,
}

/// `GET /marketplaces`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct MarketplaceList {
    /// Every marketplace that was not removed, the official one first.
    items: Vec<MarketplaceView>,
}

/// `GET /marketplaces/{id}/plugins`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct MarketplacePluginList {
    /// The plugins of the stored index.
    items: Vec<MarketplacePlugin>,
}

/// `GET /marketplaces/{id}/pending-builds`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct PendingBuildList {
    /// The requests, newest first.
    items: Vec<PendingBuildItem>,
}

/// Reads a marketplace's index without storing anything: its signing keys with fingerprints and
/// the plugins it lists. Admin only.
#[utoipa::path(
    post,
    path = "/marketplaces:preview",
    operation_id = "marketplaces_preview",
    tag = "plugins",
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC)),
    request_body = MarketplacePreviewBody,
    responses((status = 200, description = "The proposed marketplace", body = MarketplacePreview))
)]
async fn preview(
    State(s): State<MarketState>,
    ctx: Ctx,
    Json(b): Json<MarketplacePreviewBody>,
) -> Result<Json<MarketplacePreview>, ApiError> {
    let source = MarketplaceSource {
        url: b.url,
        ref_name: b.ref_name,
        subdir: b.subdir,
    };
    s.marketplaces
        .marketplace_preview(&ctx, source)
        .await
        .map(Json)
        .map_err(problem)
}

/// Every marketplace that was not removed, first-party first.
#[utoipa::path(
    get,
    path = "/marketplaces",
    operation_id = "marketplaces_list",
    tag = "plugins",
    responses((status = 200, description = "The marketplaces", body = MarketplaceList))
)]
async fn list(State(s): State<MarketState>, ctx: Ctx) -> Result<Json<MarketplaceList>, ApiError> {
    let items = s
        .marketplaces
        .marketplace_list(&ctx)
        .await
        .map_err(problem)?;
    Ok(Json(MarketplaceList { items }))
}

/// Adds a marketplace. The approved fingerprints must equal the index's keys, or `accept_unsigned`
/// for an index with none (`409 marketplace_keys_not_approved`, the fingerprints are in
/// `details`). Admin only.
#[utoipa::path(
    post,
    path = "/marketplaces",
    operation_id = "marketplaces_add",
    tag = "plugins",
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC)),
    request_body = MarketplaceAddBody,
    responses((status = 200, description = "The added marketplace", body = MarketplaceView))
)]
async fn add(
    State(s): State<MarketState>,
    ctx: Ctx,
    Json(b): Json<MarketplaceAddBody>,
) -> Result<Json<MarketplaceView>, ApiError> {
    let input = AddMarketplace {
        url: b.url,
        ref_name: b.ref_name,
        subdir: b.subdir,
        approved_fingerprints: b.approved_fingerprints,
        accept_unsigned: b.accept_unsigned,
    };
    s.marketplaces
        .marketplace_add(&ctx, input)
        .await
        .map(Json)
        .map_err(problem)
}

/// One marketplace.
#[utoipa::path(
    get,
    path = "/marketplaces/{id}",
    operation_id = "marketplaces_get",
    tag = "plugins",
    params(("id" = String, Path, description = "The marketplace id.")),
    responses((status = 200, description = "The marketplace", body = MarketplaceView))
)]
async fn get_one(
    State(s): State<MarketState>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<MarketplaceView>, ApiError> {
    s.marketplaces
        .marketplace_get(&ctx, &id)
        .await
        .map(Json)
        .map_err(problem)
}

/// The plugins of a marketplace's stored index, with the installed versions.
#[utoipa::path(
    get,
    path = "/marketplaces/{id}/plugins",
    operation_id = "marketplaces_plugins",
    tag = "plugins",
    params(("id" = String, Path, description = "The marketplace id.")),
    responses((status = 200, description = "The listed plugins", body = MarketplacePluginList))
)]
async fn plugins_of(
    State(s): State<MarketState>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<MarketplacePluginList>, ApiError> {
    let items = s
        .marketplaces
        .marketplace_plugins(&ctx, &id)
        .await
        .map_err(problem)?;
    Ok(Json(MarketplacePluginList { items }))
}

/// The native plugins an admin was asked to build from a marketplace, newest request first, with
/// the steps recorded when the build was requested. Admin only.
#[utoipa::path(
    get,
    path = "/marketplaces/{id}/pending-builds",
    operation_id = "marketplaces_pending_builds",
    tag = "plugins",
    params(("id" = String, Path, description = "The marketplace id.")),
    responses((status = 200, description = "The pending builds", body = PendingBuildList))
)]
async fn pending_builds(
    State(s): State<MarketState>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<PendingBuildList>, ApiError> {
    let items = s
        .marketplaces
        .marketplace_pending_builds(&ctx, &id)
        .await
        .map_err(problem)?;
    Ok(Json(PendingBuildList { items }))
}

/// What removing a marketplace would meet: the plugins that block it (enabled, disabled and
/// removed ones; only a purged plugin stops blocking) and the pending builds a removal deletes.
/// Advisory: `:remove` enforces the rule itself. Admin only.
#[utoipa::path(
    get,
    path = "/marketplaces/{id}/usage",
    operation_id = "marketplaces_usage",
    tag = "plugins",
    params(("id" = String, Path, description = "The marketplace id.")),
    responses((status = 200, description = "What a removal would meet", body = MarketplaceUsage))
)]
async fn usage(
    State(s): State<MarketState>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<MarketplaceUsage>, ApiError> {
    s.marketplaces
        .marketplace_usage(&ctx, &id)
        .await
        .map(Json)
        .map_err(problem)
}

/// Reads the marketplace again and replaces the stored index when it verifies with the stored
/// keys. A different key set is `409 marketplace_keys_changed` with the new fingerprints in
/// `details`; retry with them in `approved_fingerprints`. The body may be `{}`. Admin only.
#[utoipa::path(
    post,
    path = "/marketplaces/{id}:refresh",
    operation_id = "marketplaces_refresh",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The marketplace id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = MarketplaceRefreshBody,
    responses((status = 200, description = "The refreshed marketplace", body = MarketplaceView))
)]
async fn refresh(
    State(s): State<MarketState>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(b): Json<MarketplaceRefreshBody>,
) -> Result<Json<MarketplaceView>, ApiError> {
    let input = RefreshMarketplace {
        approved_fingerprints: b.approved_fingerprints,
    };
    s.marketplaces
        .marketplace_refresh(&ctx, &id, input)
        .await
        .map(Json)
        .map_err(problem)
}

/// Removes a marketplace nothing is installed from (`409 marketplace_in_use`,
/// `409 first_party_managed`). Admin only.
#[utoipa::path(
    post,
    path = "/marketplaces/{id}:remove",
    operation_id = "marketplaces_remove",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The marketplace id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 204, description = "Removed"))
)]
async fn remove_one(
    State(s): State<MarketState>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<axum::http::StatusCode, ApiError> {
    s.marketplaces
        .marketplace_remove(&ctx, &id)
        .await
        .map_err(problem)?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// Fetches and verifies a version and returns what installing it would do; writes nothing. Admin
/// only.
#[utoipa::path(
    post,
    path = "/plugins:plan",
    operation_id = "plugins_plan",
    tag = "plugins",
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC)),
    request_body = PluginPlanBody,
    responses((status = 200, description = "The reviewed facts", body = InstallPlan))
)]
async fn plan(
    State(s): State<MarketState>,
    ctx: Ctx,
    Json(b): Json<PluginPlanBody>,
) -> Result<Json<InstallPlan>, ApiError> {
    let input = PlanRequest {
        marketplace: b.marketplace,
        id: b.id,
        version: b.version,
    };
    s.installs
        .plugin_plan(&ctx, input)
        .await
        .map(Json)
        .map_err(problem)
}

/// The answer of an install or upgrade. One that minted a service plugin's token and signing
/// secret carries them once, so its body is never kept in the idempotency store (ADR-0004
/// `OmitStoredBody`, PL8 amendment A8); a retry with the same key is a `409` without a body.
fn outcome_response(outcome: InstallOutcome) -> Response {
    let secret = matches!(
        &outcome,
        InstallOutcome::Installed { plugin } if plugin.credentials.is_some()
    );
    crate::http::credential_response(outcome, secret)
}

/// Installs a version after the admin approved the plan digest. A missing or stale `approve` is
/// `409 permission_review_required` with the plan in `details`. A native plugin answers
/// `needs_admin_build`: nothing is installed here. Admin only.
#[utoipa::path(
    post,
    path = "/plugins:install",
    operation_id = "plugins_install",
    tag = "plugins",
    params(("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC)),
    request_body = PluginInstallBody,
    responses((status = 200, description = "What the install did", body = InstallOutcome))
)]
async fn install(
    State(s): State<MarketState>,
    ctx: Ctx,
    Json(b): Json<PluginInstallBody>,
) -> Result<Response, ApiError> {
    let input = InstallRequest {
        marketplace: b.marketplace,
        id: b.id,
        version: b.version,
        approve: b.approve,
        projects: b.projects,
    };
    s.installs
        .plugin_install(&ctx, input)
        .await
        .map(outcome_response)
        .map_err(problem)
}

/// Upgrades an installed marketplace plugin, keeping the old version's rows and files. The body
/// may be `{}`; `approve` carries the reviewed `plan_digest`. Admin only.
#[utoipa::path(
    post,
    path = "/plugins/{id}:upgrade",
    operation_id = "plugins_upgrade",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = PluginUpgradeBody,
    responses((status = 200, description = "What the upgrade did", body = InstallOutcome))
)]
async fn upgrade(
    State(s): State<MarketState>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(b): Json<PluginUpgradeBody>,
) -> Result<Response, ApiError> {
    let input = UpgradeRequest {
        version: b.version,
        approve: b.approve,
    };
    s.installs
        .plugin_upgrade(&ctx, &id, input)
        .await
        .map(outcome_response)
        .map_err(problem)
}

/// The marketplace and install routes mounted at `/api/v1`.
pub(crate) fn routes(
    marketplaces: Arc<dyn MarketplacesService>,
    installs: Arc<dyn PluginInstallService>,
) -> ApiRouter {
    let api = ApiRouter::<MarketState>::new()
        .routes(routes!(list, add))
        .routes(routes!(preview))
        .routes(routes!(get_one))
        .routes(routes!(plugins_of))
        .routes(routes!(pending_builds))
        .routes(routes!(usage))
        .routes(routes!(refresh))
        .routes(routes!(remove_one))
        .routes(routes!(plan))
        .routes(routes!(install))
        .routes(routes!(upgrade));
    ApiRouter::<MarketState>::new()
        .nest("/api/v1", api)
        .with_state(MarketState {
            marketplaces,
            installs,
        })
}
