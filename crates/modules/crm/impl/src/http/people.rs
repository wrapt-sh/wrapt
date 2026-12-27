//! Person routes.

use axum::{
    extract::{Path, Query, State},
    response::Response,
};
use utoipa_axum::routes;
use wrapt_crm_api::{CreatePerson, MergePerson, MergePreview, Person, PersonPatch};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IdempotencyKey, IfMatch, Json, ProjectParam, precondition,
};

use super::{body, failure, meta, ok, proposed, versioned};
use crate::service::{Service, is_agent};

body!(CreatePersonBody, CreatePerson);
body!(PersonPatchBody, PersonPatch);
body!(MergePersonBody, MergePerson);

/// The survivor of a merge preview.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct MergePreviewParams {
    /// The surviving person's key, such as `P-9`.
    #[param(required = true, nullable = false)]
    into: Option<String>,
}

fn entity(p: Person) -> Response {
    ok(versioned(p.version, p.id.as_uuid(), p))
}

/// Creates a person by hand; emails, phone and LinkedIn need `dc:crm.pii`.
#[utoipa::path(post, path = "/people", operation_id = "people_create", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("Idempotency-Key" = Option<String>, Header)),
    request_body = CreatePersonBody,
    responses((status = 201, description = "Created person", body = Person, headers(("Location" = String), ("ETag" = String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<CreatePersonBody>,
) -> Result<Response, ApiError> {
    let s = s.in_project(project.0);
    let p = s.create_person_in(&cx, body.0).await.map_err(failure)?;
    let location = format!("/api/v1/people/{}", p.key);
    Ok(versioned(p.version, p.id.as_uuid(), p).created(location))
}

/// Reads a person; emails, phone and LinkedIn are masked without `dc:crm.pii`.
#[utoipa::path(get, path = "/people/{key}", operation_id = "people_get", tag = "crm",
    params(("key" = String, Path)),
    responses((status = 200, description = "Person", body = Person, headers(("ETag" = String)))))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    Ok(entity(s.get_person(&cx, &key).await.map_err(failure)?))
}

/// Merge patch; `emails` is a full replacement list and never part of a URL.
#[utoipa::path(patch, path = "/people/{key}", operation_id = "people_update", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PersonPatchBody,
    responses(
        (status = 200, description = "Updated person", body = Person, headers(("ETag" = String))),
        (status = 202, description = "An agent's change waits for review", body = super::Proposed),
    ))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idem: IdempotencyKey,
    Json(body): Json<PersonPatchBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    if is_agent(&cx) {
        let changes = serde_json::to_value(&body.0)
            .map_err(|_| failure(crate::service::unavailable("patch").into()))?;
        let gated = s
            .propose_field(&cx, &key, changes, expected, meta(idem), false)
            .await
            .map_err(failure)?;
        if let Some(response) = proposed(&gated) {
            return Ok(response);
        }
        return Ok(entity(s.get_person(&cx, &key).await.map_err(failure)?));
    }
    Ok(entity(
        s.update_person_in(&cx, &key, body.0, expected)
            .await
            .map_err(failure)?,
    ))
}

/// What merging the person into another would do: the differing fields with their defaults, the
/// rows that move and the refusal, if any. Administrators with `dc:crm.pii` only.
#[utoipa::path(get, path = "/people/{key}/merge-preview", operation_id = "people_merge_preview", tag = "crm",
    params(("key" = String, Path), MergePreviewParams),
    responses((status = 200, description = "Merge preview", body = MergePreview)))]
pub(crate) async fn merge_preview(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Query(p): Query<MergePreviewParams>,
) -> Result<Json<MergePreview>, ApiError> {
    let into = p.into.filter(|i| !i.is_empty()).ok_or_else(|| {
        failure(crate::service::invalid("/into", "The survivor's key is required.").into())
    })?;
    s.merge_preview_person_in(&cx, &key, &into)
        .await
        .map(Json)
        .map_err(failure)
}

/// Merges the person (the loser) into another and returns the survivor. Administrators only;
/// an agent's merge becomes a reviewed proposal and is never applied directly.
#[utoipa::path(post, path = "/people/{key}:merge", operation_id = "people_merge", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = MergePersonBody,
    responses(
        (status = 200, description = "The surviving person", body = Person, headers(("ETag" = String))),
        (status = 202, description = "An agent's merge waits for review", body = super::Proposed),
    ))]
pub(crate) async fn merge(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idem: IdempotencyKey,
    Json(body): Json<MergePersonBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    if is_agent(&cx) {
        let input = body.0;
        let payload = crate::apply::MergePayload {
            entity: crate::apply::MergeEntity::Person,
            into: input.into,
            fields: input.fields,
            deal_survivors: None,
            reason: None,
            evidence: None,
        };
        let gated = s
            .propose_merge(&cx, &key, &payload, meta(idem))
            .await
            .map_err(failure)?;
        return proposed(&gated)
            .ok_or_else(|| failure(crate::service::unavailable("merge proposal").into()));
    }
    Ok(entity(
        s.merge_person_in(&cx, &key, body.0, expected)
            .await
            .map_err(failure)?,
    ))
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(create))
        .routes(routes!(get, update))
        .routes(routes!(merge_preview))
        .routes(routes!(merge))
}
