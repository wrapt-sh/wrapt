//! Audience, attribute, layer and SDK client routes (plan D17).

use axum::extract::{Path, Query, State};
use axum::response::{IntoResponse, Response};
use serde::{Deserialize, Serialize};
use utoipa_axum::routes;
use wrapt_ab_api::{
    Attribute, Audience, CreateAttribute, CreateAudience, CreateLayer, CreateSdkClient, Layer,
    ListSdkClients, SdkClient,
};
use wrapt_authz::Action;
use wrapt_core::page::Page;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ProjectParam};

use super::{body, problem};
use crate::service::Service;

body!(AudienceBody, CreateAudience);
body!(AttributeBody, CreateAttribute);
body!(LayerBody, CreateLayer);
body!(ClientBody, CreateSdkClient);

#[derive(Debug, Deserialize)]
struct PropertyQuery {
    property: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ClientsQuery {
    property: Option<String>,
    environment: Option<String>,
    include_revoked: Option<bool>,
}

fn created<T: serde::Serialize>(location: String, value: T) -> Response {
    (
        axum::http::StatusCode::CREATED,
        [(axum::http::header::LOCATION, location)],
        Json(value),
    )
        .into_response()
}

/// Saved audiences, optionally of one property.
#[utoipa::path(get, path = "/ab/audiences", operation_id = "ab_audiences_list", tag = "ab",
    params(("property" = Option<String>, Query, description = "A property slug or id.")),
    responses((status = 200, description = "Audiences", body = Page<Audience>)))]
async fn audiences(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<PropertyQuery>,
) -> Result<Json<Page<Audience>>, ApiError> {
    s.list_audiences_impl(&cx, q.property.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// Saves an audience; the condition is validated against the property's attribute catalogue.
#[utoipa::path(post, path = "/ab/audiences", operation_id = "ab_audiences_create", tag = "ab",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = AudienceBody,
    responses((status = 201, description = "The audience", body = Audience)))]
async fn create_audience(
    State(s): State<Service>,
    cx: Ctx,
    Json(body): Json<AudienceBody>,
) -> Result<Response, ApiError> {
    let a = s.create_audience_impl(&cx, body.0).await.map_err(problem)?;
    Ok(created("/api/v1/ab/audiences".to_owned(), a))
}

/// The attribute catalogue of a property, built-ins included.
#[utoipa::path(get, path = "/ab/attributes", operation_id = "ab_attributes_list", tag = "ab",
    params(("property" = String, Query, description = "A property slug or id.")),
    responses((status = 200, description = "Attributes", body = Page<Attribute>)))]
async fn attributes(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<PropertyQuery>,
) -> Result<Json<Page<Attribute>>, ApiError> {
    let property = q.property.unwrap_or_default();
    s.list_attributes_impl(&cx, &property)
        .await
        .map(Json)
        .map_err(problem)
}

/// Adds a custom attribute to a property's catalogue.
#[utoipa::path(post, path = "/ab/attributes", operation_id = "ab_attributes_create", tag = "ab",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = AttributeBody,
    responses((status = 201, description = "The attribute", body = Attribute)))]
async fn create_attribute(
    State(s): State<Service>,
    cx: Ctx,
    Json(body): Json<AttributeBody>,
) -> Result<Response, ApiError> {
    let a = s
        .create_attribute_impl(&cx, body.0)
        .await
        .map_err(problem)?;
    Ok(created("/api/v1/ab/attributes".to_owned(), a))
}

/// Layers with their disjoint allocations, optionally of one property.
#[utoipa::path(get, path = "/ab/layers", operation_id = "ab_layers_list", tag = "ab",
    params(("property" = Option<String>, Query, description = "A property slug or id."),
        ("project" = Option<String>, Query, description = "The project (slug or id); `all` lists every project the caller reaches. Ignored while project isolation is off.")),
    responses((status = 200, description = "Layers", body = Page<Layer>)))]
async fn layers(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(q): Query<PropertyQuery>,
) -> Result<Json<Page<Layer>>, ApiError> {
    s.list_layers_impl(&cx, q.property.as_deref(), project.as_deref())
        .await
        .map(Json)
        .map_err(problem)
}

/// Creates a layer; experiments take their ranges with `PATCH /ab/{key}`.
#[utoipa::path(post, path = "/ab/layers", operation_id = "ab_layers_create", tag = "ab",
    params(("Idempotency-Key" = Option<String>, Header),
        ("project" = Option<String>, Query, description = "The project (slug or id); the caller's only project, or the first while isolation is off, when absent.")),
    request_body = LayerBody,
    responses((status = 201, description = "The layer", body = Layer)))]
async fn create_layer(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<LayerBody>,
) -> Result<Response, ApiError> {
    let l = s
        .create_layer_impl(&cx, body.0, project.as_deref())
        .await
        .map_err(problem)?;
    Ok(created("/api/v1/ab/layers".to_owned(), l))
}

/// SDK clients; revoked ones only on request.
#[utoipa::path(get, path = "/ab/sdk-clients", operation_id = "ab_sdk_clients_list", tag = "ab",
    params(
        ("property" = Option<String>, Query, description = "A property slug or id."),
        ("environment" = Option<String>, Query),
        ("include_revoked" = Option<bool>, Query)),
    responses((status = 200, description = "SDK clients", body = Page<SdkClient>)))]
async fn clients(
    State(s): State<Service>,
    cx: Ctx,
    Query(q): Query<ClientsQuery>,
) -> Result<Json<Page<SdkClient>>, ApiError> {
    s.list_clients_impl(
        &cx,
        ListSdkClients {
            property: q.property,
            environment: q.environment,
            include_revoked: q.include_revoked.unwrap_or(false),
        },
    )
    .await
    .map(Json)
    .map_err(problem)
}

/// Creates an SDK client key for a property, environment and kind.
#[utoipa::path(post, path = "/ab/sdk-clients", operation_id = "ab_sdk_clients_create", tag = "ab",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = ClientBody,
    responses((status = 201, description = "The client", body = SdkClient)))]
async fn create_client(
    State(s): State<Service>,
    cx: Ctx,
    Json(body): Json<ClientBody>,
) -> Result<Response, ApiError> {
    let c = s.create_client_impl(&cx, body.0).await.map_err(problem)?;
    let location = format!("/api/v1/ab/sdk-clients/{}", c.client_key);
    Ok(created(location, c))
}

/// Revokes an SDK client key.
#[utoipa::path(post, path = "/ab/sdk-clients/{client_key}:revoke", operation_id = "ab_sdk_clients_revoke", tag = "ab",
    params(("client_key" = String, Path)),
    responses((status = 200, description = "The revoked client", body = SdkClient)))]
async fn revoke_client(
    State(s): State<Service>,
    cx: Ctx,
    Path(client_key): Path<String>,
) -> Result<Json<SdkClient>, ApiError> {
    s.revoke_client_impl(&cx, &client_key)
        .await
        .map(Json)
        .map_err(problem)
}

/// A compiled payload document (DT9's format v1).
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[serde(transparent)]
#[schema(value_type = Object)]
struct PayloadDoc(serde_json::Value);

/// The latest compiled payload of an SDK client, for inspection (`ab:admin`).
#[utoipa::path(get, path = "/ab/sdk-clients/{client_key}/payload", operation_id = "ab_sdk_clients_payload", tag = "ab",
    params(("client_key" = String, Path)),
    responses((status = 200, description = "The latest payload", body = PayloadDoc)))]
async fn client_payload(
    State(s): State<Service>,
    cx: Ctx,
    Path(client_key): Path<String>,
) -> Result<Json<PayloadDoc>, ApiError> {
    s.module_access(&cx, Action::Admin).map_err(problem)?;
    let stored = s
        .stored_payload(&cx, &client_key, None)
        .await
        .map_err(problem)?
        .ok_or_else(|| problem(wrapt_ab_api::AbError::NotFound))?;
    let doc = serde_json::from_slice(&stored.bytes)
        .map_err(|_| problem(wrapt_ab_api::AbError::Unavailable))?;
    Ok(Json(PayloadDoc(doc)))
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(audiences, create_audience))
        .routes(routes!(attributes, create_attribute))
        .routes(routes!(layers, create_layer))
        .routes(routes!(clients, create_client))
        .routes(routes!(revoke_client))
        .routes(routes!(client_payload))
}
