//! Company, domain and contact routes.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use utoipa_axum::routes;
use wrapt_crm_api::{
    AddContact, AddDomain, Company, CompanyPatch, Contact, ContactPatch, CreateCompany,
    MergeCompany, MergePreview,
};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IdempotencyKey, IfMatch, Json, ProjectParam, precondition,
};

use super::{body, failure, meta, ok, proposed, versioned_with};
use crate::service::{Service, agent::Gated, is_agent};

body!(CreateCompanyBody, CreateCompany);
body!(CompanyPatchBody, CompanyPatch);
body!(AddDomainBody, AddDomain);
body!(AddContactBody, AddContact);
body!(ContactPatchBody, ContactPatch);
body!(MergeCompanyBody, MergeCompany);

/// The survivor of a merge preview.
#[derive(Debug, serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct MergePreviewParams {
    /// The surviving company's key, such as `C-7`.
    #[param(required = true, nullable = false)]
    into: Option<String>,
}

/// The company as a response. Its open deal's next action, deals and contacts are other
/// entities' content, so they are declared for idempotent replay authorization (ADR-0004;
/// review B1).
async fn with_related(
    s: &Service,
    cx: &Ctx,
    c: Company,
) -> Result<wrapt_http::Versioned<Company>, ApiError> {
    let keys: Vec<String> = c
        .deal
        .iter()
        .filter_map(|d| d.next_action.as_ref())
        .map(|n| n.task_key.clone())
        .collect();
    let mut related: Vec<uuid::Uuid> = s.task_ids(cx, &keys).await.map_err(failure)?;
    related.extend(c.deals.iter().map(|d| d.id.as_uuid()));
    related.extend(c.contacts.iter().map(|k| k.person_id.as_uuid()));
    Ok(versioned_with(c.version, c.id.as_uuid(), related, c))
}

async fn entity(s: &Service, cx: &Ctx, c: Company) -> Result<axum::response::Response, ApiError> {
    Ok(ok(with_related(s, cx, c).await?))
}

/// Creates a company, its domains and optionally its Inbound deal in one transaction.
#[utoipa::path(post, path = "/companies", operation_id = "companies_create", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("Idempotency-Key" = Option<String>, Header)),
    request_body = CreateCompanyBody,
    responses(
        (status = 201, description = "Created company", body = Company, headers(("Location" = String), ("ETag" = String))),
        (status = 202, description = "An agent's creation waits for review", body = super::Proposed),
    ))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    idem: IdempotencyKey,
    Json(body): Json<CreateCompanyBody>,
) -> Result<Response, ApiError> {
    let s = s.in_project(project.0);
    if is_agent(&cx) {
        let gated = s
            .propose_company(&cx, &body.0, meta(idem))
            .await
            .map_err(failure)?;
        if let Some(response) = proposed(&gated) {
            return Ok(response);
        }
        let Gated::Applied { created: Some(key) } = gated else {
            return Err(failure(
                crate::service::unavailable("created company").into(),
            ));
        };
        let c = s.get_company(&cx, &key).await.map_err(failure)?;
        let location = format!("/api/v1/companies/{}", c.key);
        return Ok(with_related(&s, &cx, c).await?.created(location));
    }
    let c = s.create_company_in(&cx, body.0).await.map_err(failure)?;
    let location = format!("/api/v1/companies/{}", c.key);
    Ok(with_related(&s, &cx, c).await?.created(location))
}

/// Reads a company with provenance, domains, deals and contacts; contact details are masked
/// without `dc:crm.pii`.
#[utoipa::path(get, path = "/companies/{key}", operation_id = "companies_get", tag = "crm",
    params(("key" = String, Path),
        ("If-None-Match" = Option<String>, Header, description = "Answers 304 only to the exact ETag of this viewer's representation; the bare version never matches.")),
    responses((status = 200, description = "Company", body = Company, headers(("ETag" = String), ("Cache-Control" = String, description = "private, no-cache"))),
        (status = 304, description = "The viewer's representation is unchanged")))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_none: wrapt_http::IfNoneMatch,
) -> Result<Response, ApiError> {
    let company = s.get_company(&cx, &key).await.map_err(failure)?;
    Ok(with_related(&s, &cx, company)
        .await?
        .revalidatable()
        .respond(&if_none))
}

/// Merge patch; `status` hides or restores a company, `custom` merges by key.
#[utoipa::path(patch, path = "/companies/{key}", operation_id = "companies_update", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = CompanyPatchBody,
    responses(
        (status = 200, description = "Updated company", body = Company, headers(("ETag" = String))),
        (status = 202, description = "An agent's change waits for review", body = super::Proposed),
    ))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idem: IdempotencyKey,
    Json(body): Json<CompanyPatchBody>,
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
        return entity(&s, &cx, s.get_company(&cx, &key).await.map_err(failure)?).await;
    }
    entity(
        &s,
        &cx,
        s.update_company_in(&cx, &key, body.0, expected)
            .await
            .map_err(failure)?,
    )
    .await
}

/// Soft-deletes the company and its deals; its creator or an administrator, never agents.
#[utoipa::path(delete, path = "/companies/{key}", operation_id = "companies_delete", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Deleted")))]
pub(crate) async fn delete(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    s.delete_company_in(&cx, &key, expected)
        .await
        .map_err(failure)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

/// Restores a deleted company and its deals within thirty days.
#[utoipa::path(post, path = "/companies/{key}:restore", operation_id = "companies_restore", tag = "crm",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "Restored company", body = Company, headers(("ETag" = String)))))]
pub(crate) async fn restore(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Response, ApiError> {
    entity(
        &s,
        &cx,
        s.restore_company_in(&cx, &key).await.map_err(failure)?,
    )
    .await
}

/// What merging the company into another would do: the differing fields with their defaults,
/// the deal conflicts, the rows that move and the refusal, if any. Administrators only.
#[utoipa::path(get, path = "/companies/{key}/merge-preview", operation_id = "companies_merge_preview", tag = "crm",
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
    s.merge_preview_company_in(&cx, &key, &into)
        .await
        .map(Json)
        .map_err(failure)
}

/// Merges the company (the loser) into another and returns the survivor. Administrators only;
/// an agent's merge becomes a reviewed proposal and is never applied directly.
#[utoipa::path(post, path = "/companies/{key}:merge", operation_id = "companies_merge", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = MergeCompanyBody,
    responses(
        (status = 200, description = "The surviving company", body = Company, headers(("ETag" = String))),
        (status = 202, description = "An agent's merge waits for review", body = super::Proposed),
    ))]
pub(crate) async fn merge(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    idem: IdempotencyKey,
    Json(body): Json<MergeCompanyBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    if is_agent(&cx) {
        let input = body.0;
        let payload = crate::apply::MergePayload {
            entity: crate::apply::MergeEntity::Company,
            into: input.into,
            fields: input.fields,
            deal_survivors: input.deal_survivors,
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
    entity(
        &s,
        &cx,
        s.merge_company_in(&cx, &key, body.0, expected)
            .await
            .map_err(failure)?,
    )
    .await
}

/// Adds a domain; a domain another company holds is `409` with `existing`.
#[utoipa::path(post, path = "/companies/{key}/domains", operation_id = "companies_domains_add", tag = "crm",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = AddDomainBody,
    responses((status = 200, description = "Company", body = Company, headers(("ETag" = String)))))]
pub(crate) async fn domains_add(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<AddDomainBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    entity(
        &s,
        &cx,
        s.add_domain_in(&cx, &key, body.0, expected)
            .await
            .map_err(failure)?,
    )
    .await
}

/// Removes a domain; a company keeps at least one.
#[utoipa::path(delete, path = "/companies/{key}/domains/{domain}", operation_id = "companies_domains_remove", tag = "crm",
    params(("key" = String, Path), ("domain" = String, Path), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "Company", body = Company, headers(("ETag" = String)))))]
pub(crate) async fn domains_remove(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, domain)): Path<(String, String)>,
    if_match: IfMatch,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    entity(
        &s,
        &cx,
        s.remove_domain_in(&cx, &key, &domain, expected)
            .await
            .map_err(failure)?,
    )
    .await
}

/// Adds an existing person or creates one as a contact of the company.
#[utoipa::path(post, path = "/companies/{key}/contacts", operation_id = "companies_contacts_add", tag = "crm",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = AddContactBody,
    responses(
        (status = 201, description = "Contact", body = Contact),
        (status = 202, description = "An agent's contact waits for review", body = super::Proposed),
    ))]
pub(crate) async fn contacts_add(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    idem: IdempotencyKey,
    Json(body): Json<AddContactBody>,
) -> Result<Response, ApiError> {
    if is_agent(&cx) {
        let gated = s
            .propose_contact(&cx, &key, &body.0, meta(idem))
            .await
            .map_err(failure)?;
        if let Some(response) = proposed(&gated) {
            return Ok(response);
        }
        let person = match (&body.0.person, &gated) {
            (wrapt_crm_api::PersonRef::Existing(person), _) => person.clone(),
            (
                _,
                Gated::Applied {
                    created: Some(person),
                },
            ) => person.clone(),
            _ => {
                return Err(failure(
                    crate::service::unavailable("created contact").into(),
                ));
            }
        };
        let contact = s.contact_of(&cx, &key, &person).await.map_err(failure)?;
        return Ok((StatusCode::CREATED, Json(contact)).into_response());
    }
    s.add_contact_in(&cx, &key, body.0)
        .await
        .map(|c| (StatusCode::CREATED, Json(c)).into_response())
        .map_err(failure)
}

/// Changes a contact's role or flags; one primary contact per company.
#[utoipa::path(patch, path = "/companies/{key}/contacts/{person}", operation_id = "companies_contacts_update", tag = "crm",
    params(("key" = String, Path), ("person" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ContactPatchBody,
    responses((status = 200, description = "Contact", body = Contact)))]
pub(crate) async fn contacts_update(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, person)): Path<(String, String)>,
    Json(body): Json<ContactPatchBody>,
) -> Result<Json<Contact>, ApiError> {
    s.update_contact_in(&cx, &key, &person, body.0)
        .await
        .map(Json)
        .map_err(failure)
}

/// Ends the person's link to the company; the person stays.
#[utoipa::path(delete, path = "/companies/{key}/contacts/{person}", operation_id = "companies_contacts_remove", tag = "crm",
    params(("key" = String, Path), ("person" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Removed")))]
pub(crate) async fn contacts_remove(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, person)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    s.remove_contact_in(&cx, &key, &person)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(failure)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(create))
        .routes(routes!(get, update, delete))
        .routes(routes!(restore))
        .routes(routes!(merge_preview))
        .routes(routes!(merge))
        .routes(routes!(domains_add))
        .routes(routes!(domains_remove))
        .routes(routes!(contacts_add))
        .routes(routes!(contacts_update, contacts_remove))
}
