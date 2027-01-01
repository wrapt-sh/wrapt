//! The plugins REST API (ADR-0115, ADR-0004): thin handlers over [`PluginsService`], which
//! authorizes every call itself. Handlers run no SQL and check no permissions.
//!
//! * Reads take a person who is not a guest and agents and tokens with `plugins:read`; changes take
//!   a workspace admin and `plugins:admin`, never an agent (`403`).
//! * A plugin is addressed by its id; an unknown id is `404`.
//! * Custom methods follow AIP-136: `POST /plugins/{id}:enable|:disable|:remove|:purge`.
//! * Marketplaces and installs (`http_market`) add `/marketplaces...`, `POST /plugins:plan`,
//!   `POST /plugins:install` and `POST /plugins/{id}:upgrade`; a typed refusal carries its reason
//!   as `module_code` and its facts (a plan, the key fingerprints) as `details`.
//! * `GET /plugins/{id}/content` shows a content plugin's registered pieces to an admin (PL6).
//! * Refusals are `409` with a stable `module_code` (`plugin_not_removable`, `plugin_core`,
//!   `plugin_required_by`, `plugin_requires_disabled`, `plugin_invalid_state`,
//!   `plugin_not_in_maintenance`, `privacy_request_open`, `plugin_legal_hold`,
//!   `plugin_external_deletion_pending`, `plugin_purge_unsupported`).
//! * Foundation plugins: `:disable` and `:remove` take an optional `cascade` body, `:enable` an
//!   optional `with_requirements` and `restore` body; no body is the plain call. Their problems
//!   are `409 plugin_dependents_changed` (`dependents`), `409 plugin_requirements_changed`
//!   (`requires`), `409 plugin_dependents_not_purged` (`dependents`) and
//!   `422 plugin_cascade_unsupported`.

use std::sync::Arc;

use axum::extract::{FromRequest, Path, Query, Request, State};
use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::{IntoParams, ToSchema};
use utoipa_axum::routes;
use wrapt_core::{ErrorCode, FieldError, Problem};
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};
use wrapt_plugins_api::{
    ContentBundle, MarketplacesService, PluginAvailability, PluginChangeRequest,
    PluginEnableRequest, PluginInstallService, PluginPref, PluginView, PluginsError,
    PluginsService, PurgeBlocker, PurgePreview,
};

type Svc = Arc<dyn PluginsService>;

const IDEMPOTENCY_KEY_DOC: &str = "A client-chosen key (1 to 64 visible ASCII characters); a retry with the same key returns the first outcome.";

/// `POST /plugins/{id}:purge`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginPurgeBody {
    /// The plugin id, typed again.
    #[garde(skip)]
    confirm: String,
}

/// The most an optional change body may be: a list of plugin ids.
const OPTIONAL_BODY_LIMIT: usize = 64 * 1024;

/// A JSON body that may be left out: no body, or only white space, is `T::default()`, which is
/// what a client written before the body existed sends. A JSON `null` counts as no body, as
/// the OpenAPI document says.
struct OptionalBody<T>(T);

impl<S, T> FromRequest<S> for OptionalBody<T>
where
    S: Send + Sync,
    T: serde::de::DeserializeOwned + Default,
{
    type Rejection = ApiError;

    async fn from_request(req: Request, _state: &S) -> Result<Self, Self::Rejection> {
        let (parts, body) = req.into_parts();
        let bytes = axum::body::to_bytes(body, OPTIONAL_BODY_LIMIT)
            .await
            .map_err(|_| {
                ApiError::from_code(ErrorCode::PayloadTooLarge)
                    .with_detail("The request body is too large.")
            })?;
        if bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(Self(T::default()));
        }
        let json = parts
            .headers
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| {
                let essence = v.split(';').next().unwrap_or("").trim();
                essence.eq_ignore_ascii_case("application/json") || essence.ends_with("+json")
            });
        if !json {
            return Err(ApiError::from_code(ErrorCode::UnsupportedMediaType)
                .with_detail("Send the body as application/json."));
        }
        serde_json::from_slice::<Option<T>>(&bytes)
            .map(|v| Self(v.unwrap_or_default()))
            .map_err(|e| {
                ApiError::from_code(ErrorCode::MalformedRequest)
                    .with_detail("The request body is not valid.")
                    .with_errors(vec![FieldError::new(
                        "",
                        "invalid_body",
                        format!("The body could not be read: {e}"),
                    )])
            })
    }
}

/// `GET /plugins`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct PluginList {
    /// Every plugin, by id.
    items: Vec<PluginView>,
}

/// `GET /plugins/availability`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct AvailabilityList {
    /// Every plugin's id and state.
    items: Vec<PluginAvailability>,
}

/// `GET /me/plugin-prefs/{plugin_id}`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct PluginPrefList {
    /// The caller's preferences for the plugin, by key.
    items: Vec<PluginPref>,
}

/// `POST /me/plugin-prefs/{plugin_id}/{key}`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct PluginPrefBody {
    /// Any JSON value, at most 16 KiB serialized.
    #[garde(skip)]
    value: serde_json::Value,
}

/// A JSON answer that may carry a token or a signing secret (shown once): with `secret` the body
/// is never kept in the idempotency store (`OmitStoredBody`, ADR-0004, PL8 amendment A8).
pub(crate) fn credential_response<T: Serialize>(body: T, secret: bool) -> axum::response::Response {
    use axum::response::IntoResponse;
    let mut response = Json(body).into_response();
    if secret {
        response.extensions_mut().insert(OmitStoredBody);
    }
    response
}

/// A service error as a problem with the stable `module_code` and, where the refusal names
/// plugins, the list.
pub(crate) fn problem(e: PluginsError) -> ApiError {
    let code = e.module_code();
    if let PluginsError::Invalid(errors) = e {
        return ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        );
    }
    let mut error = ApiError::from(e.clone());
    match e {
        PluginsError::VersionConflict { current } => {
            error = error.with_extension("current_version", current);
        }
        PluginsError::RequiredBy(ids) => error = error.with_extension("required_by", ids),
        PluginsError::RequiresDisabled(ids) | PluginsError::RequirementsChanged(ids) => {
            error = error.with_extension("requires", ids);
        }
        PluginsError::DependentsChanged(ids) | PluginsError::DependentsNotPurged(ids) => {
            error = error.with_extension("dependents", ids);
        }
        PluginsError::Refused {
            details: Some(details),
            ..
        } => error = error.with_extension("details", details),
        PluginsError::PurgeBlocked(blockers) => {
            let list: Vec<serde_json::Value> = blockers.iter().map(blocker).collect();
            error = error.with_extension("blockers", list);
        }
        _ => {}
    }
    match code {
        Some(code) => error.with_extension("module_code", code),
        None => error,
    }
}

fn blocker(b: &PurgeBlocker) -> serde_json::Value {
    match b {
        PurgeBlocker::OpenPrivacyRequest { count } => {
            serde_json::json!({"code": b.code(), "count": count})
        }
        PurgeBlocker::LegalHold { count } => serde_json::json!({"code": b.code(), "count": count}),
        PurgeBlocker::PendingExternalDeletion { store, count } => {
            serde_json::json!({"code": b.code(), "store": store, "count": count})
        }
        PurgeBlocker::SafeguardsUnavailable => serde_json::json!({"code": b.code()}),
    }
}

/// Every installed plugin with its state.
#[utoipa::path(
    get,
    path = "/plugins",
    operation_id = "plugins_list",
    tag = "plugins",
    responses((status = 200, description = "The plugins", body = PluginList))
)]
async fn list(State(svc): State<Svc>, ctx: Ctx) -> Result<Json<PluginList>, ApiError> {
    let items = svc.list(&ctx).await.map_err(problem)?;
    Ok(Json(PluginList { items }))
}

/// Every plugin's id and state, for the shell to hide what is switched off. Readable by any
/// signed-in person, guests included; carries no versions, tiers or admin data. An agent is
/// refused (`403`).
#[utoipa::path(
    get,
    path = "/plugins/availability",
    operation_id = "plugins_availability",
    tag = "plugins",
    responses((status = 200, description = "Each plugin's state", body = AvailabilityList))
)]
async fn availability(
    State(svc): State<Svc>,
    ctx: Ctx,
) -> Result<Json<AvailabilityList>, ApiError> {
    let items = svc.availability(&ctx).await.map_err(problem)?;
    Ok(Json(AvailabilityList { items }))
}

/// The caller's own preferences for a plugin's screens, by key. Any signed-in person, guests
/// included; an unknown plugin is `404`.
#[utoipa::path(
    get,
    path = "/me/plugin-prefs/{plugin_id}",
    operation_id = "me_plugin_prefs_list",
    tag = "plugins",
    params(("plugin_id" = String, Path, description = "The plugin id.")),
    responses((status = 200, description = "The caller's preferences", body = PluginPrefList))
)]
async fn prefs_list(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(plugin_id): Path<String>,
) -> Result<Json<PluginPrefList>, ApiError> {
    let items = svc.prefs_list(&ctx, &plugin_id).await.map_err(problem)?;
    Ok(Json(PluginPrefList { items }))
}

/// Writes one of the caller's preferences for a plugin, replacing any earlier value. The key is
/// 1 to 64 characters of `a-z`, `0-9`, `_`, `.` and `-`; the value is at most 16 KiB (`422`).
#[utoipa::path(
    post,
    path = "/me/plugin-prefs/{plugin_id}/{key}",
    operation_id = "me_plugin_prefs_set",
    tag = "plugins",
    params(
        ("plugin_id" = String, Path, description = "The plugin id."),
        ("key" = String, Path, description = "The preference key."),
    ),
    request_body = PluginPrefBody,
    responses((status = 200, description = "The stored preference", body = PluginPref))
)]
async fn pref_set(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path((plugin_id, key)): Path<(String, String)>,
    Json(body): Json<PluginPrefBody>,
) -> Result<Json<PluginPref>, ApiError> {
    svc.pref_put(&ctx, &plugin_id, &key, body.value)
        .await
        .map(Json)
        .map_err(problem)
}

/// Deletes one of the caller's preferences for a plugin; a missing key succeeds.
#[utoipa::path(
    delete,
    path = "/me/plugin-prefs/{plugin_id}/{key}",
    operation_id = "me_plugin_prefs_delete",
    tag = "plugins",
    params(
        ("plugin_id" = String, Path, description = "The plugin id."),
        ("key" = String, Path, description = "The preference key."),
    ),
    responses((status = 204, description = "Deleted"))
)]
async fn pref_delete(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path((plugin_id, key)): Path<(String, String)>,
) -> Result<axum::http::StatusCode, ApiError> {
    svc.pref_delete(&ctx, &plugin_id, &key)
        .await
        .map_err(problem)?;
    Ok(axum::http::StatusCode::NO_CONTENT)
}

/// One plugin.
#[utoipa::path(
    get,
    path = "/plugins/{id}",
    operation_id = "plugins_get",
    tag = "plugins",
    params(("id" = String, Path, description = "The plugin id.")),
    responses((status = 200, description = "The plugin", body = PluginView))
)]
async fn get_one(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<PluginView>, ApiError> {
    svc.get(&ctx, &id).await.map(Json).map_err(problem)
}

/// The registered content of one content plugin: the validated pieces, whether the core's own
/// behaviour shadows the whole harness (`shadowed`), the pieces dropped because the core owns the
/// id (`dropped`) and the requirements nothing satisfies (`unmet`). A workspace admin; an agent is
/// refused (`403`); a plugin that is not installed, purged or not a content plugin is `404`.
#[utoipa::path(
    get,
    path = "/plugins/{id}/content",
    operation_id = "plugins_content",
    tag = "plugins",
    params(("id" = String, Path, description = "The plugin id.")),
    responses((status = 200, description = "The plugin's registered content", body = ContentBundle))
)]
async fn content(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<ContentBundle>, ApiError> {
    svc.content(&ctx, &id).await.map(Json).map_err(problem)
}

/// `GET /plugins/{id}/log`.
#[derive(Debug, Clone, Serialize, ToSchema)]
pub(crate) struct PluginLog {
    /// The last lines, oldest first.
    lines: Vec<String>,
}

/// How many lines `GET /plugins/{id}/log` gives.
#[derive(Debug, Clone, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct LogQuery {
    /// How many lines: 200 when left out, at most 1,000.
    lines: Option<usize>,
}

/// The most lines one answer has.
const MAX_LOG_LINES: usize = 1_000;

/// The last lines that the program of a process plugin wrote. A workspace admin; an agent is
/// refused (`403`); a plugin without a program is `404`.
#[utoipa::path(
    get,
    path = "/plugins/{id}/log",
    operation_id = "plugins_log",
    tag = "plugins",
    params(("id" = String, Path, description = "The plugin id."), LogQuery),
    responses((status = 200, description = "The end of the log", body = PluginLog))
)]
async fn log(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
    Query(query): Query<LogQuery>,
) -> Result<Json<PluginLog>, ApiError> {
    let lines = query.lines.unwrap_or(200).min(MAX_LOG_LINES);
    let lines = svc.program_log(&ctx, &id, lines).await.map_err(problem)?;
    Ok(Json(PluginLog { lines }))
}

/// What purging a plugin would do to the Directory, for the purge dialog: the people and
/// organizations deleted, and the ones that stay because another plugin still asserts them, with
/// the plugins that keep them. `directory` is `null` for a plugin that does not require the
/// Directory and for the Directory itself. A workspace admin (as `:purge`); changes nothing.
#[utoipa::path(
    get,
    path = "/plugins/{id}/purge-preview",
    operation_id = "plugins_purge_preview",
    tag = "plugins",
    params(("id" = String, Path, description = "The plugin id.")),
    responses((status = 200, description = "What a purge deletes and keeps", body = PurgePreview))
)]
async fn purge_preview(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<PurgePreview>, ApiError> {
    svc.purge_preview(&ctx, &id)
        .await
        .map(Json)
        .map_err(problem)
}

/// Enables a disabled or removed plugin; its `requires` closure must be enabled
/// (`409 plugin_requires_disabled`). The optional body names the requirements to enable with it
/// (`with_requirements`, which must equal what is off, else `409 plugin_requirements_changed`) and,
/// for a foundation, the plugins to switch back on with it (`restore`).
#[utoipa::path(
    post,
    path = "/plugins/{id}:enable",
    operation_id = "plugins_enable",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body(content = Option<PluginEnableRequest>, description = "Optional."),
    responses((status = 200, description = "The enabled plugin", body = PluginView))
)]
async fn enable(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
    OptionalBody(body): OptionalBody<PluginEnableRequest>,
) -> Result<axum::response::Response, ApiError> {
    svc.enable_with(&ctx, &id, &body)
        .await
        .map(|p| {
            let secret = p.credentials.is_some();
            credential_response(p, secret)
        })
        .map_err(problem)
}

/// Replaces a service plugin's token and signing secret. The old token stops working at once and
/// queued webhook deliveries are cancelled; the new credentials are in the answer, once (the body
/// is never kept in the idempotency store). Admin only.
#[utoipa::path(
    post,
    path = "/plugins/{id}:rotateCredentials",
    operation_id = "plugins_rotate_credentials",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    responses((status = 200, description = "The plugin with its new credentials", body = PluginView))
)]
async fn rotate_credentials(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<axum::response::Response, ApiError> {
    svc.rotate_credentials(&ctx, &id)
        .await
        .map(|p| credential_response(p, true))
        .map_err(problem)
}

/// Disables an enabled plugin: its routes, tools, jobs and search providers are gated, its data
/// is kept. Refused while an enabled plugin requires it (`409 plugin_required_by`) and for a core
/// plugin (`409 plugin_core`). The optional body carries `cascade: {expected: [ids]}` for a
/// foundation: its enabled dependents are disabled with it when they are exactly `expected`
/// (`409 plugin_dependents_changed` otherwise); a plugin that is not a foundation answers
/// `422 plugin_cascade_unsupported`.
#[utoipa::path(
    post,
    path = "/plugins/{id}:disable",
    operation_id = "plugins_disable",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body(content = Option<PluginChangeRequest>, description = "Optional."),
    responses((status = 200, description = "The disabled plugin", body = PluginView))
)]
async fn disable(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
    OptionalBody(body): OptionalBody<PluginChangeRequest>,
) -> Result<Json<PluginView>, ApiError> {
    svc.disable_with(&ctx, &id, &body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Removes a plugin into `maintenance`: data kept, privacy handlers and retention running. Only
/// when its manifest says `removable` (`409 plugin_not_removable`). The optional body is the
/// `cascade` of `:disable`; the dependents go to `disabled`.
#[utoipa::path(
    post,
    path = "/plugins/{id}:remove",
    operation_id = "plugins_remove",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body(content = Option<PluginChangeRequest>, description = "Optional."),
    responses((status = 200, description = "The plugin in maintenance", body = PluginView))
)]
async fn remove(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
    OptionalBody(body): OptionalBody<PluginChangeRequest>,
) -> Result<Json<PluginView>, ApiError> {
    svc.remove_with(&ctx, &id, &body)
        .await
        .map(Json)
        .map_err(problem)
}

/// Deletes the data of a plugin in `maintenance`. The body repeats the plugin id; refused while a
/// privacy request, a legal hold or a pending external deletion needs the data (`409`, the
/// blockers are listed).
#[utoipa::path(
    post,
    path = "/plugins/{id}:purge",
    operation_id = "plugins_purge",
    tag = "plugins",
    params(
        ("id" = String, Path, description = "The plugin id."),
        ("Idempotency-Key" = Option<String>, Header, description = IDEMPOTENCY_KEY_DOC),
    ),
    request_body = PluginPurgeBody,
    responses((status = 200, description = "The purged plugin", body = PluginView))
)]
async fn purge(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<PluginPurgeBody>,
) -> Result<Json<PluginView>, ApiError> {
    svc.purge(&ctx, &id, &body.confirm)
        .await
        .map(Json)
        .map_err(problem)
}

/// The plugins API mounted at `/api/v1`: the installed plugins, then the marketplaces and the
/// install flow over the same service.
#[must_use]
pub fn routes(
    service: Arc<dyn PluginsService>,
    marketplaces: Arc<dyn MarketplacesService>,
    installs: Arc<dyn PluginInstallService>,
) -> ApiRouter {
    let api = ApiRouter::<Svc>::new()
        .routes(routes!(list))
        .routes(routes!(availability))
        .routes(routes!(prefs_list))
        .routes(routes!(pref_set, pref_delete))
        .routes(routes!(get_one))
        .routes(routes!(content))
        .routes(routes!(purge_preview))
        .routes(routes!(log))
        .routes(routes!(enable))
        .routes(routes!(rotate_credentials))
        .routes(routes!(disable))
        .routes(routes!(remove))
        .routes(routes!(purge));
    let installed = ApiRouter::<Svc>::new()
        .nest("/api/v1", api)
        .with_state(service);
    installed.merge(crate::http_market::routes(marketplaces, installs))
}
