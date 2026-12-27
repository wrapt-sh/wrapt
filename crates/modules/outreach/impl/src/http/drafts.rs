//! `GET /outreach/drafts` and `GET /outreach/drafts/{key}`: the agent-written drafts the caller
//! may read (the on-behalf-of person, administrators, readers of the source). The body is present
//! only while a draft is `proposed`. A draft is created by the `outreach.draft` tool, never here.

use axum::extract::{Path, Query, State};
use serde::Deserialize;
use utoipa_axum::routes;
use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ProjectParam};
use wrapt_outreach_api::{
    DraftStatus, ListDrafts, OutreachDraft, OutreachDraftList, OutreachService,
};

use super::problem;
use crate::service::Service;

#[derive(Debug, Deserialize)]
struct ListParams {
    status: Option<String>,
    limit: Option<u32>,
    cursor: Option<String>,
}

fn bad_query(detail: &str) -> ApiError {
    ApiError::new(Problem::new(ErrorCode::InvalidQuery).detail(detail.to_owned()))
}

/// The drafts the caller may read, newest first.
#[utoipa::path(get, path = "/outreach/drafts", operation_id = "outreach_drafts_list", tag = "outreach",
    params(
        ("status" = Option<DraftStatus>, Query, description = "Only drafts in this status."),
        ("limit" = Option<u32>, Query, description = "1 to 200; default 50."),
        ("cursor" = Option<String>, Query)),
    responses((status = 200, description = "A page of drafts", body = OutreachDraftList)))]
async fn list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(params): Query<ListParams>,
) -> Result<Json<OutreachDraftList>, ApiError> {
    let status = match params.status.as_deref() {
        None => None,
        Some(v) => Some(
            DraftStatus::parse(v)
                .ok_or_else(|| bad_query("The parameter `status` is not a draft status."))?,
        ),
    };
    if params.limit.is_some_and(|n| !(1..=200).contains(&n)) {
        return Err(bad_query("The parameter `limit` is 1 to 200."));
    }
    s.in_project(project.0)
        .list_drafts(
            &cx,
            ListDrafts {
                status,
                limit: params.limit,
                cursor: params.cursor,
            },
        )
        .await
        .map(Json)
        .map_err(problem)
}

/// One draft by key (`MD-12`) or id. The body is present only while the draft is `proposed`.
#[utoipa::path(get, path = "/outreach/drafts/{key}", operation_id = "outreach_drafts_get", tag = "outreach",
    params(("key" = String, Path, description = "The draft key (MD-12) or id.")),
    responses((status = 200, description = "The draft", body = OutreachDraft)))]
async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<OutreachDraft>, ApiError> {
    s.get_draft(&cx, &key).await.map(Json).map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list))
        .routes(routes!(get))
}
