//! Seat pool REST handlers (plan D6, D20). The whole pool is administrators' (members and guests
//! get `403`, ADR-0054 as decided 2026-10-26); recording the acceptance of pooled seats and
//! removing a bucket also need a recent sign-in. The credential route is write-only and its idempotent replays never store a body.

use std::sync::Arc;

use axum::{
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_http::{
    ApiError, Ctx, IdempotencyKey, IfMatch, IfNoneMatch, Json, Versioned,
    idempotency::OmitStoredBody, precondition,
};
use wrapt_threads_api::{
    AcceptPooled, AiPayerView, BucketAction, BucketId, CreateBucket, PoolBucket, PoolSummary,
    PooledAcceptance, SeatPoolService, SetAiPayer, SetCredential, UpdateBucket,
};

use crate::http::{Valid, problem};
use crate::service::Service;

fn pool(state: &Service) -> Arc<dyn SeatPoolService> {
    Arc::new(state.clone())
}

fn versioned(bucket: &PoolBucket) -> Versioned<PoolBucket> {
    Versioned::new(bucket.version, bucket.clone()).varies_with_access()
}

fn ok(bucket: &PoolBucket) -> Response {
    versioned(bucket).respond(&IfNoneMatch::default())
}

/// The seat buckets, with the look of each credential (never its secret). Administrators only.
#[utoipa::path(get, path = "/threads/pool/buckets", operation_id = "threads_pool_buckets", tag = "threads",
    responses((status = 200, description = "The buckets", body = Vec<PoolBucket>)))]
pub(crate) async fn buckets(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<Vec<PoolBucket>>, ApiError> {
    pool(&s).buckets(&cx).await.map(Json).map_err(problem)
}

/// "4 of 6 accounts busy": the pool at a glance. Administrators only.
#[utoipa::path(get, path = "/threads/pool/summary", operation_id = "threads_pool_summary", tag = "threads",
    responses((status = 200, description = "The summary", body = PoolSummary)))]
pub(crate) async fn summary(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<PoolSummary>, ApiError> {
    pool(&s).summary(&cx).await.map(Json).map_err(problem)
}

/// Creates a seat bucket (administrators).
#[utoipa::path(post, path = "/threads/pool/buckets", operation_id = "threads_pool_bucket_create", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header, description = "Client-chosen retry key.")),
    request_body = CreateBucket,
    responses((status = 201, description = "The bucket", body = PoolBucket,
        headers(("Location" = String), ("ETag" = String)))))]
pub(crate) async fn bucket_create(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<CreateBucket>>,
) -> Result<Response, ApiError> {
    let bucket = pool(&s).create_bucket(&cx, body).await.map_err(problem)?;
    let location = format!("/api/v1/threads/pool/buckets/{}", bucket.id.as_uuid());
    Ok(versioned(&bucket).created(location))
}

/// Changes a bucket's label, plan or slot count (administrators).
#[utoipa::path(patch, path = "/threads/pool/buckets/{id}", operation_id = "threads_pool_bucket_update", tag = "threads",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    request_body = UpdateBucket,
    responses((status = 200, description = "The bucket", body = PoolBucket, headers(("ETag" = String)))))]
pub(crate) async fn bucket_update(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<UpdateBucket>>,
) -> Result<Response, ApiError> {
    let pre = precondition(&if_match, None)?;
    pool(&s)
        .update_bucket(&cx, BucketId::from_uuid(id), body, pre.expected())
        .await
        .map(|b| ok(&b))
        .map_err(problem)
}

/// Adds or rotates the credential of a bucket (administrators). Write-only: the secret is sealed
/// at once and never returned, logged or kept in an idempotent replay. `503
/// seat_store_unconfigured` while `[threads] seat_key` is not set.
#[utoipa::path(post, path = "/threads/pool/buckets/{id}/credential", operation_id = "threads_pool_credential_set", tag = "threads",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = SetCredential,
    responses((status = 200, description = "The bucket, without the secret", body = PoolBucket,
        headers(("ETag" = String))),
        (status = 409, description = "A retry with the same Idempotency-Key: the original completed (`completed_status` 200) and the secret is never kept, so the response is not replayed; read the bucket instead (ADR-0004)",
            body = wrapt_core::Problem, content_type = "application/problem+json")))]
pub(crate) async fn credential_set(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<SetCredential>>,
) -> Result<Response, ApiError> {
    let bucket = pool(&s)
        .set_credential(&cx, BucketId::from_uuid(id), body)
        .await
        .map_err(problem)?;
    let mut response = ok(&bucket);
    response.extensions_mut().insert(OmitStoredBody);
    Ok(response)
}

/// Removes a bucket (administrators, with a sign-in from the last 15 minutes): it leaves every
/// list and lease choice while its leases and usage keep their history. `409 bucket_in_use`
/// while a lease is live; `404` for an unknown or already removed bucket.
#[utoipa::path(delete, path = "/threads/pool/buckets/{id}", operation_id = "threads_pool_bucket_remove", tag = "threads",
    params(("id" = Uuid, Path), ("If-Match" = Option<String>, Header),
        ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Removed")))]
pub(crate) async fn bucket_remove(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    if_match: IfMatch,
    _key: IdempotencyKey,
) -> Result<StatusCode, ApiError> {
    let pre = precondition(&if_match, None)?;
    pool(&s)
        .remove_bucket(&cx, BucketId::from_uuid(id), pre.expected())
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(problem)
}

macro_rules! action {
    ($name:ident, $verb:literal, $op:literal, $action:expr, $doc:literal) => {
        #[doc = $doc]
        #[utoipa::path(post, path = concat!("/threads/pool/buckets/{id}:", $verb), operation_id = $op, tag = "threads",
            params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
            responses((status = 200, description = "The bucket", body = PoolBucket, headers(("ETag" = String)))))]
        pub(crate) async fn $name(
            State(s): State<Service>,
            cx: Ctx,
            Path(id): Path<Uuid>,
            _key: IdempotencyKey,
        ) -> Result<Response, ApiError> {
            pool(&s)
                .bucket_action(&cx, BucketId::from_uuid(id), $action)
                .await
                .map(|b| ok(&b))
                .map_err(problem)
        }
    };
}

action!(
    bucket_disable,
    "disable",
    "threads_pool_bucket_disable",
    BucketAction::Disable,
    "Stops new leases and the probe for a bucket (administrators)."
);
action!(
    bucket_enable,
    "enable",
    "threads_pool_bucket_enable",
    BucketAction::Enable,
    "Makes a disabled, draining or unhealthy bucket usable again (administrators)."
);
action!(
    bucket_drain,
    "drain",
    "threads_pool_bucket_drain",
    BucketAction::Drain,
    "No new leases for a bucket; existing ones finish (administrators)."
);

/// Runs the health probe on one bucket now (administrators).
#[utoipa::path(post, path = "/threads/pool/buckets/{id}:check", operation_id = "threads_pool_bucket_check", tag = "threads",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "The bucket after the probe", body = PoolBucket, headers(("ETag" = String)))))]
pub(crate) async fn bucket_check(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    _key: IdempotencyKey,
) -> Result<Response, ApiError> {
    pool(&s)
        .check_bucket(&cx, BucketId::from_uuid(id))
        .await
        .map(|b| ok(&b))
        .map_err(problem)
}

/// The recorded acceptances of pooled seats, newest first (administrators).
#[utoipa::path(get, path = "/threads/pool/pooled-acceptance", operation_id = "threads_pool_acceptances", tag = "threads",
    responses((status = 200, description = "The acceptances", body = Vec<PooledAcceptance>)))]
pub(crate) async fn acceptances(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<Vec<PooledAcceptance>>, ApiError> {
    pool(&s)
        .pooled_acceptances(&cx)
        .await
        .map(Json)
        .map_err(problem)
}

/// Records the owner's acceptance of pooled seats (ADR-0054 option d). Administrators, with a
/// sign-in from the last 15 minutes; without an acceptance no pooled bucket is ever leased.
#[utoipa::path(post, path = "/threads/pool/pooled-acceptance", operation_id = "threads_pool_accept", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = AcceptPooled,
    responses((status = 201, description = "The acceptance", body = PooledAcceptance)))]
pub(crate) async fn accept(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<AcceptPooled>>,
) -> Result<Response, ApiError> {
    pool(&s)
        .accept_pooled(&cx, body)
        .await
        .map(|a| (StatusCode::CREATED, Json(a)).into_response())
        .map_err(problem)
}

/// Who pays for AI on this instance: the stored choice and what can be chosen now
/// (administrators; agents are refused).
#[utoipa::path(get, path = "/admin/ai-payer", operation_id = "admin_ai_payer_get", tag = "threads",
    responses((status = 200, description = "The choice and the options", body = AiPayerView)))]
pub(crate) async fn ai_payer_get(
    State(s): State<Service>,
    cx: Ctx,
) -> Result<Json<AiPayerView>, ApiError> {
    pool(&s).ai_payer(&cx).await.map(Json).map_err(problem)
}

/// Records who pays for AI (a merge patch; administrators). `409 no_organization_seat` for
/// `company_account` without an active organization seat; `409 not_available_yet` for
/// `bring_your_own`. The first `pooled_seats` choice carries the acceptance of pooled seats and
/// needs a sign-in from the last 15 minutes. It never changes a seat: a personal seat stays
/// personal.
#[utoipa::path(patch, path = "/admin/ai-payer", operation_id = "admin_ai_payer_set", tag = "threads",
    params(("Idempotency-Key" = Option<String>, Header)),
    request_body = SetAiPayer,
    responses((status = 200, description = "The choice and the options", body = AiPayerView)))]
pub(crate) async fn ai_payer_set(
    State(s): State<Service>,
    cx: Ctx,
    _key: IdempotencyKey,
    Json(Valid(body)): Json<Valid<SetAiPayer>>,
) -> Result<Json<AiPayerView>, ApiError> {
    pool(&s)
        .set_ai_payer(&cx, body)
        .await
        .map(Json)
        .map_err(problem)
}

pub(crate) fn add(api: wrapt_http::ApiRouter<Service>) -> wrapt_http::ApiRouter<Service> {
    api.routes(routes!(buckets, bucket_create))
        .routes(routes!(summary))
        .routes(routes!(bucket_update, bucket_remove))
        .routes(routes!(credential_set))
        .routes(routes!(bucket_disable))
        .routes(routes!(bucket_enable))
        .routes(routes!(bucket_drain))
        .routes(routes!(bucket_check))
        .routes(routes!(acceptances, accept))
        .routes(routes!(ai_payer_get, ai_payer_set))
}
