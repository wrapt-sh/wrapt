//! `POST /campaigns/{key}/attendees:import`.

use axum::extract::{Path, State};
use utoipa_axum::routes;
use wrapt_campaigns_api::{CampaignAttendeeImport, CampaignImportAttendees, CampaignsService};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};

use super::{body, problem};
use crate::service::Service;

body!(ImportAttendeesBody, CampaignImportAttendees);

/// Links the people of an attendee CSV who are in the CRM, by exact email, with basis
/// `event_import`. Unmatched rows come back as suggestions and are never stored. Needs write
/// access to the campaign and `dc:crm.pii`; an agent may send 20 rows.
#[utoipa::path(post, path = "/campaigns/{key}/attendees:import", operation_id = "campaigns_attendees_import", tag = "campaigns",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ImportAttendeesBody,
    responses((status = 200, description = "What was linked, and what was not", body = CampaignAttendeeImport)))]
async fn import(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<ImportAttendeesBody>,
) -> Result<Json<CampaignAttendeeImport>, ApiError> {
    CampaignsService::import_attendees(&s, &cx, &key, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new().routes(routes!(import))
}
