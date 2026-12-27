//! `GET /companies/{key}/timeline` (CC4 D6, D11).

use axum::extract::{Path, Query, State};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::routes;
use wrapt_crm_api::TimelinePage;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};

use super::failure;
use crate::service::Service;

/// Filters and paging of a company timeline.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct TimelineParams {
    /// Comma-separated kind groups: `crm`, `meeting`, `task`, `note`; empty means all.
    kinds: Option<String>,
    /// The opaque continuation of the previous page.
    cursor: Option<String>,
    /// The page size, 1 to 200 (default 50).
    limit: Option<u32>,
}

/// The company's timeline, newest first, with the number of items the caller may not read.
#[utoipa::path(get, path = "/companies/{key}/timeline", operation_id = "companies_timeline", tag = "crm",
    params(("key" = String, Path), TimelineParams),
    responses((status = 200, description = "Timeline page", body = TimelinePage)))]
async fn timeline(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Query(p): Query<TimelineParams>,
) -> Result<Json<TimelinePage>, ApiError> {
    let kinds: Vec<String> = p
        .kinds
        .as_deref()
        .map(|k| {
            k.split(',')
                .map(str::trim)
                .filter(|k| !k.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    s.company_timeline(&cx, &key, &kinds, p.cursor.as_deref(), p.limit)
        .await
        .map(Json)
        .map_err(failure)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new().routes(routes!(timeline))
}
