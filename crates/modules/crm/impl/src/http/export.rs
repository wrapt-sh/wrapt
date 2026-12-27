//! `GET /crm/export` (CC4 D7, CRM-FR-36).

use axum::{
    extract::{Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::routes;
use wrapt_crm_api::ExportEntity;
use wrapt_http::{ApiError, ApiRouter, Ctx, ProjectParam};

use super::failure;
use crate::service::Service;

/// Which list to export.
#[derive(Debug, Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExportParams {
    /// The project (ADR-0112), read by the `project` extractor.
    #[param(ignore)]
    #[allow(dead_code)]
    project: Option<String>,
    /// `companies`, `contacts` or `deals`.
    #[param(inline)]
    entity: ExportEntity,
}

/// Exports the readable rows as CSV (RFC 4180, formulas escaped); contact details are masked
/// without `dc:crm.pii`, agents are refused, and the export is audited with its row count.
#[utoipa::path(get, path = "/crm/export", operation_id = "crm_export", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see."), ExportParams),
    responses((status = 200, description = "CSV", content_type = "text/csv", body = String)))]
async fn export(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(p): Query<ExportParams>,
) -> Result<Response, ApiError> {
    let s = s.in_project(project.0);
    let csv = s.export_in(&cx, p.entity).await.map_err(failure)?;
    let name = match p.entity {
        ExportEntity::Companies => "companies",
        ExportEntity::Contacts => "contacts",
        ExportEntity::Deals => "deals",
    };
    let mut response = (StatusCode::OK, csv).into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/csv; charset=utf-8"),
    );
    if let Ok(value) = HeaderValue::from_str(&format!("attachment; filename=\"crm-{name}.csv\"")) {
        headers.insert(header::CONTENT_DISPOSITION, value);
    }
    Ok(response)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new().routes(routes!(export))
}
