//! Read-only maintenance on the API router (KR11 D15).

use axum::extract::{MatchedPath, Request, State};
use axum::http::{HeaderValue, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use wrapt_core::ErrorCode;
use wrapt_http::{ApiError, RouteTable, is_read_class};
use wrapt_settings::Settings;

use crate::settings::MAINTENANCE;

pub(super) async fn guard(
    State((settings, routes)): State<(Settings, RouteTable)>,
    request: Request,
    next: Next,
) -> Response {
    let matched = request
        .extensions()
        .get::<MatchedPath>()
        .map_or("", MatchedPath::as_str);
    let template = routes.public_template(matched).unwrap_or(matched);
    if settings.get(&MAINTENANCE).read_only
        && !is_read_class(request.method(), template)
        && !template.starts_with("/api/v1/admin/settings")
        && !template.starts_with("/api/v1/auth/")
        && !(request.method() == axum::http::Method::POST
            && template == "/api/v1/admin/audit:export")
    {
        return ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("Read-only maintenance")
            .with_header(header::RETRY_AFTER, HeaderValue::from_static("60"))
            .into_response();
    }
    next.run(request).await
}
