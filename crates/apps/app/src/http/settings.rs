//! Admin runtime settings routes (KR11 D11); authorization and updates live in the service.

use axum::extract::{Path, State};
use axum::response::Response;
use garde::Validate;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::{Actor, ErrorCode, FieldError, Problem, Timestamp, Version};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, Versioned, precondition};
use wrapt_settings::{SettingKind, SettingPatch, SettingView, Settings, SettingsError};

pub(crate) fn routes(settings: Settings) -> ApiRouter {
    let api = ApiRouter::<Settings>::new()
        .routes(routes!(admin_settings_list))
        .routes(routes!(admin_settings_get, admin_settings_update));
    ApiRouter::new().nest("/api/v1", api).with_state(settings)
}

/// Whether a key holds an ordinary value or a principal-evaluated gate.
#[derive(Debug, Clone, Copy, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum AdminSettingKind {
    Value,
    Gate,
}

/// The accountable user and the actor through which they changed the setting (ADR-0004).
#[derive(Debug, Clone, Serialize, ToSchema)]
struct SettingActor {
    user_id: Uuid,
    via: Actor,
}

/// A registered key's metadata and exact persisted state, for administrators only.
#[derive(Debug, Clone, Serialize, ToSchema)]
struct AdminSetting {
    key: String,
    owner: String,
    description: String,
    kind: AdminSettingKind,
    admin_only: bool,
    /// The value type's JSON Schema.
    #[schema(value_type = std::collections::BTreeMap<String, Value>, additional_properties = true)]
    schema: Value,
    /// Registered default; any JSON value, including null.
    default: Value,
    /// Stored override, or null when the default applies.
    #[schema(required = true)]
    value: Option<Value>,
    /// Normalized value, falling back to the default if the override is invalid.
    effective: Value,
    invalid: bool,
    version: Version,
    #[schema(required = true)]
    updated_at: Option<Timestamp>,
    #[schema(required = true)]
    updated_by: Option<SettingActor>,
}

impl From<SettingView> for AdminSetting {
    fn from(view: SettingView) -> Self {
        Self {
            key: view.key,
            owner: view.owner,
            description: view.description,
            kind: match view.kind {
                SettingKind::Value => AdminSettingKind::Value,
                SettingKind::Gate => AdminSettingKind::Gate,
            },
            admin_only: view.admin_only,
            schema: view.schema,
            default: view.default,
            value: view.value,
            effective: view.effective,
            invalid: view.invalid,
            version: view.version,
            updated_at: view.updated_at,
            updated_by: view.updated_by.map(|via| SettingActor {
                user_id: via.user_id().as_uuid(),
                via,
            }),
        }
    }
}

/// All registered keys, sorted by full key name.
#[derive(Debug, Serialize, ToSchema)]
struct AdminSettingList {
    items: Vec<AdminSetting>,
}

/// RFC 7396 patch: a missing value is invalid, null resets, anything else merges.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct AdminSettingPatch {
    /// The new value, merged into the effective one; `null` resets the key to its default.
    #[serde(default, deserialize_with = "wrapt_http::merge_patch::double_option")]
    #[garde(skip)]
    #[schema(required = true)]
    value: Option<Option<Value>>,
}

#[utoipa::path(
    get,
    path = "/admin/settings",
    operation_id = "admin_settings_list",
    tag = "settings",
    responses(
        (status = 200, description = "Registered settings sorted by key", body = AdminSettingList,
            headers(("Cache-Control" = String, description = "no-store"))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_settings_list(
    State(settings): State<Settings>,
    ctx: Ctx,
) -> Result<Json<AdminSettingList>, ApiError> {
    let items = settings.list(&ctx).await.map_err(problem)?;
    Ok(Json(AdminSettingList {
        items: items.into_iter().map(Into::into).collect(),
    }))
}

#[utoipa::path(
    get,
    path = "/admin/settings/{key}",
    operation_id = "admin_settings_get",
    tag = "settings",
    params(
        ("key" = String, Path, description = "The full registered setting key."),
        ("If-None-Match" = Option<String>, Header, description = "A previously read ETag."),
    ),
    responses(
        (status = 200, description = "The exact current setting", body = AdminSetting,
            headers(("ETag" = String, description = "The strong version tag."),
                ("Cache-Control" = String, description = "no-store"))),
        (status = 304, description = "The setting version has not changed",
            headers(("ETag" = String, description = "The strong version tag."),
                ("Cache-Control" = String, description = "no-store"))),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Administrator access required", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Unregistered key", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_settings_get(
    State(settings): State<Settings>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_none_match: IfNoneMatch,
) -> Result<Response, ApiError> {
    let view = settings.view(&ctx, &key).await.map_err(problem)?;
    Ok(Versioned::new(view.version, AdminSetting::from(view)).respond(&if_none_match))
}

#[utoipa::path(
    patch,
    path = "/admin/settings/{key}",
    operation_id = "admin_settings_update",
    tag = "settings",
    params(
        ("key" = String, Path, description = "The full registered setting key."),
        ("If-Match" = Option<String>, Header, description = "The strong version tag read by the caller."),
        ("Idempotency-Key" = Option<String>, Header,
            description = "A retry is a 409 with completed_status; settings are not entities."),
    ),
    request_body(content(
        (AdminSettingPatch = "application/merge-patch+json"),
        (AdminSettingPatch = "application/json"),
    )),
    responses(
        (status = 200, description = "The updated setting", body = AdminSetting,
            headers(("ETag" = String, description = "The strong version tag."),
                ("Cache-Control" = String, description = "no-store"))),
        (status = 400, description = "Unknown field or malformed request", body = Problem,
            content_type = "application/problem+json"),
        (status = 401, description = "No valid credentials", body = Problem,
            content_type = "application/problem+json"),
        (status = 403, description = "Administrator access or recent sign-in required", body = Problem,
            content_type = "application/problem+json"),
        (status = 404, description = "Unregistered key", body = Problem,
            content_type = "application/problem+json"),
        (status = 412, description = "Version conflict, with current_version and current", body = Problem,
            content_type = "application/problem+json"),
        (status = 422, description = "Missing or invalid value", body = Problem,
            content_type = "application/problem+json"),
    )
)]
async fn admin_settings_update(
    State(settings): State<Settings>,
    ctx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<AdminSettingPatch>,
) -> Result<Versioned<AdminSetting>, ApiError> {
    let patch = match body.value {
        None => {
            return Err(
                ApiError::from_code(ErrorCode::ValidationFailed).with_errors(vec![
                    FieldError::new(
                        "/value",
                        "required",
                        "A value is required; null resets the key",
                    ),
                ]),
            );
        }
        Some(None) => SettingPatch::Reset,
        Some(Some(value)) => SettingPatch::Merge(value),
    };
    let expected = precondition(&if_match, None)?.expected();
    let view = settings
        .update(&ctx, &key, patch, expected)
        .await
        .map_err(problem)?;
    Ok(Versioned::new(view.version, view.into()))
}

/// Preserve service error codes, adding field errors and the authorized conflict view.
fn problem(error: SettingsError) -> ApiError {
    match &error {
        SettingsError::Validation(errors) => {
            let errors = errors.clone();
            ApiError::from(error).with_errors(errors)
        }
        SettingsError::VersionConflict { current } => {
            let version = current.version.get();
            let current = serde_json::to_value(AdminSetting::from((**current).clone()));
            match current {
                Ok(current) => ApiError::from(error)
                    .with_extension("current_version", version)
                    // A setting is not an entity: do not declare an invented resource UUID.
                    .with_extension("current", current),
                Err(_) => ApiError::from_code(ErrorCode::Internal),
            }
        }
        _ => ApiError::from(error),
    }
}
