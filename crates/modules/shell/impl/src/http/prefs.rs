//! The preferences handlers (plan D13).

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use wrapt_core::{ErrorCode, FieldError, Problem, Version};
use wrapt_http::{ApiError, Ctx, IfMatch, Json, Versioned, precondition};

use super::ShellHttp;
use super::dto::PreferencesPatchBody;
use crate::prefs::{self, Preferences, PreferencesPatch, PrefsError, QuietHours};

fn versioned(prefs: Preferences) -> Versioned<Preferences> {
    let version = Version::try_from(prefs.version).unwrap_or(Version::INITIAL);
    Versioned::new(version, prefs)
}

fn fields(errors: Vec<FieldError>) -> ApiError {
    ApiError::new(
        Problem::new(ErrorCode::ValidationFailed)
            .detail(format!("{} field(s) are invalid.", errors.len()))
            .errors(errors),
    )
}

/// The caller's preferences; the defaults until she changes one.
#[utoipa::path(
    get,
    path = "/me/preferences",
    operation_id = "preferences_get",
    tag = "preferences",
    responses((status = 200, description = "The preferences", body = Preferences,
        headers(("ETag" = String, description = "The version"))))
)]
pub(super) async fn get(State(st): State<ShellHttp>, ctx: Ctx) -> Result<Response, ApiError> {
    let prefs = prefs::get(&st.deps, &ctx).await?;
    Ok(versioned(prefs).into_response())
}

/// Changes the caller's preferences with an RFC 7396 merge patch.
#[utoipa::path(
    patch,
    path = "/me/preferences",
    operation_id = "preferences_update",
    tag = "preferences",
    params(("If-Match" = Option<String>, Header, description = "The version read, such as `\"3\"`.")),
    request_body(content(
        (PreferencesPatchBody = "application/merge-patch+json"),
        (PreferencesPatchBody = "application/json"),
    )),
    responses((status = 200, description = "The preferences after the change", body = Preferences,
        headers(("ETag" = String, description = "The new version"))))
)]
pub(super) async fn update(
    State(st): State<ShellHttp>,
    ctx: Ctx,
    if_match: IfMatch,
    Json(body): Json<PreferencesPatchBody>,
) -> Result<Response, ApiError> {
    let precondition = precondition(&if_match, body.expected_version)?;
    let quiet_hours = match body.quiet_hours {
        None => None,
        Some(None) => Some(None),
        Some(Some(value)) => match serde_json::from_value::<QuietHours>(value) {
            Ok(q) => Some(Some(q)),
            Err(_) => {
                return Err(fields(vec![FieldError::new(
                    "/quiet_hours",
                    "invalid",
                    "Expected {\"start\": \"HH:MM\", \"end\": \"HH:MM\"} or null.",
                )]));
            }
        },
    };
    let patch = PreferencesPatch {
        theme: body.theme,
        single_key_shortcuts: body.single_key_shortcuts,
        time_zone: body.time_zone,
        working_days: body.working_days,
        digest_time: body.digest_time,
        quiet_hours,
        recent_refs: body.recent_refs,
        notifications: body.notifications,
    };
    match prefs::update(&st.deps, &ctx, patch, precondition.expected()).await {
        Ok(prefs) => Ok(versioned(prefs).into_response()),
        Err(PrefsError::Shell(e)) => Err(e.into()),
        Err(PrefsError::Fields(errors)) => Err(fields(errors)),
    }
}
