//! `GET /api/v1/version` (OS3b D8, ADR-0116): public, anonymous, exactly the server's version and
//! the oldest desktop app it accepts. Nothing else is revealed.

use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_http::ApiRouter;

use crate::config::ReleaseConfig;

/// The version document.
#[derive(Debug, Serialize, ToSchema)]
pub struct VersionInfo {
    /// The running server version (`[release] version`).
    #[schema(example = "1.4.0")]
    pub server_version: String,
    /// The oldest desktop app version the server accepts (`[release] min_desktop_version`).
    #[schema(example = "1.0.0")]
    pub min_desktop_version: String,
    /// The deep-link callbacks the desktop authorize endpoint accepts (ADR-0124). Sent only to a
    /// client that asks with the request header `x-wrapt-capabilities: desktop-callbacks`, because
    /// a desktop shell from before the rename rejects unknown fields. A shell sends `wrapt://auth`
    /// only when this lists it, and `workplace://auth` otherwise.
    #[schema(example = json!(["wrapt://auth", "workplace://auth"]))]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub desktop_callbacks: Option<Vec<String>>,
}

/// The server version and the oldest desktop app it accepts. Anonymous.
#[utoipa::path(
    get,
    path = "/api/v1/version",
    operation_id = "version_get",
    tag = "platform",
    security(()),
    responses((status = 200, description = "The version document", body = VersionInfo))
)]
async fn version(State(release): State<ReleaseConfig>, headers: HeaderMap) -> Json<VersionInfo> {
    let asked = headers
        .get_all("x-wrapt-capabilities")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|c| c.trim() == "desktop-callbacks");
    Json(VersionInfo {
        server_version: release.version,
        min_desktop_version: release.min_desktop_version,
        desktop_callbacks: asked.then(|| {
            wrapt_identity::DESKTOP_DEEP_LINKS
                .iter()
                .map(|link| (*link).to_owned())
                .collect()
        }),
    })
}

/// The version route over `release`.
pub(crate) fn routes(release: ReleaseConfig) -> ApiRouter {
    ApiRouter::<ReleaseConfig>::new()
        .routes(routes!(version))
        .with_state(release)
}
