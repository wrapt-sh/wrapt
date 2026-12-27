//! Thin REST handlers for `/api/v1/analytics/properties` (ADR-0004, plan DT3 D9). The service
//! authorizes and mutates; these handlers extract, call it and shape the response.

use axum::extract::{Path, Query, State, rejection::QueryRejection};
use axum::http::{HeaderValue, StatusCode, header::CACHE_CONTROL};
use axum::response::{IntoResponse, Response};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_analytics_api::{
    AnalyticsError, ConsentPolicy, CreateProperty, CreateWriteKey, CreatedProperty, DataThrough,
    NewWriteKey, Property, PropertyList, QueryService, SetConsentPolicy, UpdateProperty,
};
use wrapt_core::{ErrorCode, Problem, Version, VersionConflict};
use wrapt_http::{
    ApiError, ApiRouter, Ctx, IfMatch, IfNoneMatch, Json, ProjectParam, Versioned, precondition,
};

use crate::service::Service;

/// A service error as a problem. Every analytics problem uses the nearest platform class
/// (`ErrorCode`) and names the specific case in a `reason` member (plan D16 "As built").
pub(crate) fn problem(error: AnalyticsError) -> ApiError {
    let reason = error.reason();
    let retry_after = match &error {
        AnalyticsError::Busy { retry_after_secs } => Some(*retry_after_secs),
        _ => None,
    };
    let api = match error {
        AnalyticsError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        AnalyticsError::UnsupportedMetricType(kind) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("Metric type `{kind}` is not supported yet."))
                .field_error(wrapt_core::FieldError::new(
                    "/type",
                    reason,
                    "this metric type waits for a later version",
                )),
        ),
        AnalyticsError::UnsupportedMetricShape(why) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!(
                    "The metric cannot be a campaign conversion: {why}."
                ))
                .field_error(wrapt_core::FieldError::new(
                    "/metric",
                    reason,
                    "only a unique metric with a person unit is accepted",
                )),
        ),
        AnalyticsError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The analytics module is turned off."),
        AnalyticsError::Unavailable => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail(
                "The analytics store (ClickHouse) is not configured or cannot be reached.",
            ),
        AnalyticsError::Conflict(detail) => {
            ApiError::from_code(ErrorCode::Conflict).with_detail(detail)
        }
        other => ApiError::from(other),
    };
    let api = api.with_extension("reason", reason);
    match retry_after {
        Some(secs) => match HeaderValue::from_str(&secs.to_string()) {
            Ok(value) => api.with_header(axum::http::header::RETRY_AFTER, value),
            Err(_) => api,
        },
        None => api,
    }
}

/// A failed write; a stale version is `412` with the property as it is now.
async fn failure(
    s: &Service,
    cx: &Ctx,
    slug: &str,
    expected: Option<Version>,
    error: AnalyticsError,
) -> ApiError {
    let AnalyticsError::VersionConflict { current } = error else {
        return problem(error);
    };
    let conflict = ApiError::from(VersionConflict {
        expected: expected.unwrap_or(current),
        actual: current,
    });
    match s.get(cx, slug).await {
        Ok(property) => match serde_json::to_value(&property) {
            Ok(json) => conflict.with_current(Uuid::from_u128(u128::from(property.id)), json),
            Err(_) => conflict,
        },
        Err(_) => conflict,
    }
}

fn property_response(property: Property) -> Response {
    let version = property.version;
    Versioned::new(version, property).respond(&IfNoneMatch::default())
}

/// Creates a property with its browser key, first write key and default consent policy.
#[utoipa::path(post,path="/analytics/properties",operation_id="analytics_properties_create",tag="analytics",
    params(("Idempotency-Key"=Option<String>,Header,description="Client-chosen retry key."),
        ("project"=Option<String>,Query,description="The project (slug or id); the caller's only project, or the first while isolation is off, when absent.")),
    request_body=CreateProperty,
    responses((status=201,description="The property and its first write key; the secret is shown only here",body=CreatedProperty,
        headers(("Location"=String),("ETag"=String)))))]
pub(crate) async fn create(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Json(body): Json<CreateProperty>,
) -> Result<Response, ApiError> {
    let made = s
        .create_in(&cx, body, project.as_deref())
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/analytics/properties/{}", made.property.slug);
    let version = made.property.version;
    let mut response = Versioned::new(version, made).created(location);
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Lists the properties.
#[utoipa::path(get,path="/analytics/properties",operation_id="analytics_properties_list",tag="analytics",
    params(("project"=Option<String>,Query,description="The project (slug or id); `all` lists every project the caller reaches. Ignored while project isolation is off.")),
    responses((status=200,description="The properties",body=PropertyList)))]
pub(crate) async fn list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
) -> Result<axum::Json<PropertyList>, ApiError> {
    s.list_in(&cx, project.as_deref())
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// Reads a property. The `ETag` is its version.
#[utoipa::path(get,path="/analytics/properties/{slug}",operation_id="analytics_properties_get",tag="analytics",
    params(("slug"=String,Path,description="The property's slug."),("If-None-Match"=Option<String>,Header,description="A version tag; the answer is 304 when it is current.")),
    responses((status=200,description="The property",body=Property,headers(("ETag"=String))),
        (status=304,description="Not modified",headers(("ETag"=String)))))]
pub(crate) async fn get(
    State(s): State<Service>,
    cx: Ctx,
    Path(slug): Path<String>,
    if_none: IfNoneMatch,
) -> Result<Response, ApiError> {
    let property = s.get(&cx, &slug).await.map_err(problem)?;
    let version = property.version;
    Ok(Versioned::new(version, property).respond(&if_none))
}

/// Changes name, time zone, cookie domain, hosts or internal networks as a JSON merge patch.
#[utoipa::path(patch,path="/analytics/properties/{slug}",operation_id="analytics_properties_update",tag="analytics",
    params(("slug"=String,Path,description="The property's slug."),("If-Match"=Option<String>,Header,description="The version read, such as `\"3\"`."),("Idempotency-Key"=Option<String>,Header)),
    request_body(content((UpdateProperty="application/merge-patch+json"),(UpdateProperty="application/json"))),
    responses((status=200,description="The updated property",body=Property,headers(("ETag"=String)))))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    Path(slug): Path<String>,
    if_match: IfMatch,
    Json(body): Json<UpdateProperty>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    pre.require_for(&cx)?;
    let expected = pre.expected();
    match s.update(&cx, &slug, body, expected).await {
        Ok(property) => Ok(property_response(property)),
        Err(e) => Err(failure(&s, &cx, &slug, expected, e).await),
    }
}

/// Issues a new browser key; the previous one keeps working for 7 days.
#[utoipa::path(post,path="/analytics/properties/{slug}:rotateBrowserKey",operation_id="analytics_properties_rotate_browser_key",tag="analytics",
    params(("slug"=String,Path,description="The property's slug."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The property with both keys",body=Property,headers(("ETag"=String)))))]
pub(crate) async fn rotate_browser_key(
    State(s): State<Service>,
    cx: Ctx,
    Path(slug): Path<String>,
) -> Result<Response, ApiError> {
    s.rotate_browser_key(&cx, &slug)
        .await
        .map(property_response)
        .map_err(problem)
}

/// Creates a server write key. The secret is in this response only.
#[utoipa::path(post,path="/analytics/properties/{slug}/write-keys",operation_id="analytics_write_keys_create",tag="analytics",
    params(("slug"=String,Path,description="The property's slug."),("Idempotency-Key"=Option<String>,Header)),
    request_body=CreateWriteKey,
    responses((status=201,description="The key with its secret",body=NewWriteKey)))]
pub(crate) async fn create_write_key(
    State(s): State<Service>,
    cx: Ctx,
    Path(slug): Path<String>,
    Json(body): Json<CreateWriteKey>,
) -> Result<Response, ApiError> {
    let key = s
        .create_write_key(&cx, &slug, body)
        .await
        .map_err(problem)?;
    let mut response = (StatusCode::CREATED, axum::Json(key)).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    Ok(response)
}

/// Revokes a write key; revoking twice keeps the first time.
#[utoipa::path(post,path="/analytics/properties/{slug}/write-keys/{id}:revoke",operation_id="analytics_write_keys_revoke",tag="analytics",
    params(("slug"=String,Path,description="The property's slug."),("id"=String,Path,description="The write key's id."),("Idempotency-Key"=Option<String>,Header)),
    responses((status=200,description="The property",body=Property,headers(("ETag"=String)))))]
pub(crate) async fn revoke_write_key(
    State(s): State<Service>,
    cx: Ctx,
    Path((slug, id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    let id = id
        .parse::<Uuid>()
        .map_err(|_| problem(AnalyticsError::NotFound))?;
    s.revoke_write_key(&cx, &slug, id)
        .await
        .map(property_response)
        .map_err(problem)
}

/// Sets the next version of the consent policy.
#[utoipa::path(post,path="/analytics/properties/{slug}/consent-policies",operation_id="analytics_consent_policies_set",tag="analytics",
    params(("slug"=String,Path,description="The property's slug."),("Idempotency-Key"=Option<String>,Header)),
    request_body=SetConsentPolicy,
    responses((status=201,description="The new policy version",body=ConsentPolicy)))]
pub(crate) async fn set_consent_policy(
    State(s): State<Service>,
    cx: Ctx,
    Path(slug): Path<String>,
    Json(body): Json<SetConsentPolicy>,
) -> Result<(StatusCode, axum::Json<ConsentPolicy>), ApiError> {
    s.set_consent_policy(&cx, &slug, body)
        .await
        .map(|policy| (StatusCode::CREATED, axum::Json(policy)))
        .map_err(problem)
}

/// The query string of the watermark route.
#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct WatermarkQuery {
    /// The property's slug.
    property: String,
}

/// How far a property's data is complete. Reports that need complete data stop at `data_through`.
#[utoipa::path(get,path="/analytics/watermark",operation_id="analytics_watermark_get",tag="analytics",
    params(WatermarkQuery),
    responses((status=200,description="The watermark",body=DataThrough)))]
pub(crate) async fn watermark(
    State(s): State<Service>,
    cx: Ctx,
    params: Result<Query<WatermarkQuery>, QueryRejection>,
) -> Result<axum::Json<DataThrough>, ApiError> {
    let Query(q) = params.map_err(|e| {
        ApiError::new(
            Problem::new(ErrorCode::InvalidQuery)
                .detail(format!("Invalid query: {}", e.body_text()))
                .field_error(wrapt_core::FieldError::new(
                    "/property",
                    "invalid_parameter",
                    "`property` (the slug) is required",
                )),
        )
    })?;
    s.data_through(&cx, &q.property)
        .await
        .map(axum::Json)
        .map_err(problem)
}

/// The module's routes, mounted once under the standard API prefix.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .routes(routes!(create, list))
        .routes(routes!(get, update))
        .routes(routes!(rotate_browser_key))
        .routes(routes!(create_write_key))
        .routes(routes!(revoke_write_key))
        .routes(routes!(set_consent_policy))
        .routes(routes!(watermark));
    let api = crate::http_catalog::add_routes(api);
    let api = crate::http_query::add_routes(api);
    let api = crate::http_registry::add_routes(api);
    let api = crate::attribution::http::add_routes(api);
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
