//! The RUM handler (plan D13).

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use wrapt_http::{ApiError, Ctx, Json};

use super::ShellHttp;
use super::dto::RumBody;
use crate::rum::{self, Metric};

/// Reports Web Vitals from a browser session. Recorded as log events until Product Analytics
/// exists; nothing identifies the person.
#[utoipa::path(
    post,
    path = "/rum",
    operation_id = "rum_create",
    tag = "rum",
    request_body = RumBody,
    responses((status = 204, description = "Recorded"))
)]
pub(super) async fn create(
    State(_st): State<ShellHttp>,
    ctx: Ctx,
    Json(body): Json<RumBody>,
) -> Result<Response, ApiError> {
    let metrics: Vec<Metric> = body
        .metrics
        .into_iter()
        .map(|m| Metric {
            name: m.name,
            value: m.value,
            rating: m.rating,
            route: m.route,
        })
        .collect();
    rum::record(&ctx, &metrics)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
