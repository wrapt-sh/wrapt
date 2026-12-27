//! The upload API (plan D6, D8, D11): request bodies with `garde` rules, thin handlers that call
//! the [`FilesService`] with the caller's context, and the router. Handlers run no SQL and check
//! no permissions; the service authorizes every call itself.
//!
//! * Every response carries `Cache-Control: no-store` (presigned URLs and file metadata are
//!   per-caller and short-lived).
//! * The three `POST` responses (register, refresh, complete) carry
//!   [`OmitStoredBody`] and declare no response resources: no files response is ever replayed
//!   from `api.idempotency`, so a retry with the same key is `409 conflict` and the client reads
//!   the state instead (D11).

use std::sync::Arc;

use axum::extract::{Path, Request, State};
use axum::http::header::{CACHE_CONTROL, LOCATION};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use garde::Validate;
use serde::Deserialize;
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::refs::Ref;
use wrapt_core::{ErrorCode, Problem};
use wrapt_files_api::{
    CompleteUpload, CompletedPart, DownloadUrl, FileMeta, FilesError, FilesService, Purpose,
    RegisterUpload, UploadState, UploadTicket, UploadUrls,
};
use wrapt_http::idempotency::OmitStoredBody;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json};

use crate::sniff;
use crate::{FilesDeps, service};

type Svc = Arc<dyn FilesService>;

const NO_STORE: HeaderValue = HeaderValue::from_static("no-store");
const REFERRER_POLICY: HeaderName = HeaderName::from_static("referrer-policy");

/// The body of `POST /api/v1/files/uploads`.
#[derive(Debug, Clone, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RegisterUploadBody {
    /// The file name as the user knows it; the service sanitises it (1 to 255 characters).
    #[garde(custom(valid_filename))]
    filename: String,
    /// The declared MIME type; the service sniffs the bytes and may override it.
    #[garde(custom(valid_content_type))]
    content_type: String,
    /// The size in bytes, at most 5 GiB (a module's policy may set a lower limit).
    #[garde(skip)]
    size: u64,
    /// The SHA-256 of the content, 64 lowercase hex characters; single uploads only.
    #[serde(default)]
    #[garde(custom(valid_sha256))]
    sha256: Option<String>,
    /// Why the file is uploaded: `attachment` (any type) or `image` (a raster image).
    #[garde(skip)]
    purpose: Purpose,
    /// The reference of the entity the file belongs to, such as `T-205`.
    #[garde(custom(valid_owner_ref))]
    owner_ref: String,
}

fn valid_filename(value: &str, _: &()) -> garde::Result {
    if sniff::sanitize_filename(value).is_some() {
        Ok(())
    } else {
        Err(garde::Error::new(
            "the file name is empty after removing paths and control characters",
        ))
    }
}

fn valid_content_type(value: &str, _: &()) -> garde::Result {
    if sniff::parse_mime(value).is_some() {
        Ok(())
    } else {
        Err(garde::Error::new("not a valid MIME type"))
    }
}

fn valid_owner_ref(value: &str, _: &()) -> garde::Result {
    if value.parse::<Ref>().is_ok() {
        Ok(())
    } else {
        Err(garde::Error::new("not a valid reference"))
    }
}

fn valid_sha256(value: &Option<String>, _: &()) -> garde::Result {
    match value.as_deref() {
        None => Ok(()),
        Some(text)
            if text.len() == 64
                && text
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)) =>
        {
            Ok(())
        }
        Some(_) => Err(garde::Error::new(
            "expected 64 lowercase hexadecimal characters",
        )),
    }
}

impl From<RegisterUploadBody> for RegisterUpload {
    fn from(body: RegisterUploadBody) -> Self {
        Self {
            filename: body.filename,
            content_type: body.content_type,
            size: body.size,
            sha256: body.sha256,
            purpose: body.purpose,
            owner_ref: body.owner_ref,
        }
    }
}

/// The body of `POST /api/v1/files/uploads/{id}:refresh`.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct RefreshUploadBody {
    /// The parts to issue fresh URLs for; absent means every part not yet uploaded.
    #[serde(default)]
    #[garde(inner(length(max = 10_000)))]
    parts: Option<Vec<u32>>,
}

/// The body of `POST /api/v1/files/uploads/{id}:complete`.
#[derive(Debug, Clone, Default, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompleteUploadBody {
    /// Every part with its ETag; required for multipart, refused for single.
    #[serde(default)]
    #[garde(inner(length(max = 10_000)))]
    parts: Option<Vec<CompletedPart>>,
}

impl From<CompleteUploadBody> for CompleteUpload {
    fn from(body: CompleteUploadBody) -> Self {
        Self { parts: body.parts }
    }
}

/// A service error as a problem; invalid input carries its field errors.
fn problem(error: FilesError) -> ApiError {
    match error {
        FilesError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        other => ApiError::from(other),
    }
}

/// A path id; anything that is not a UUID is the same `404` as a missing file.
fn id_of(raw: &str) -> Result<Uuid, ApiError> {
    if raw.len() == 36
        && let Ok(id) = Uuid::parse_str(raw)
    {
        return Ok(id);
    }
    Err(problem(FilesError::NotFound))
}

/// Marks a response so the idempotency layer keeps no copy of its body (D11).
fn unstored(mut response: Response) -> Response {
    response.extensions_mut().insert(OmitStoredBody);
    response
}

async fn no_store(request: Request, next: Next) -> Response {
    let mut response = next.run(request).await;
    response.headers_mut().insert(CACHE_CONTROL, NO_STORE);
    response
}

/// Registers an upload for an entity and returns presigned URLs.
#[utoipa::path(
    post,
    path = "/files/uploads",
    operation_id = "files_create_upload",
    tag = "files",
    params(("Idempotency-Key" = Option<String>, Header,
        description = "A client-chosen key (1 to 64 visible ASCII characters). Required for agents. A retry with the same key is a 409 and registers nothing: the response carries live upload URLs and is never stored; register again with a new key.")),
    request_body = RegisterUploadBody,
    responses((status = 201, description = "The upload and its presigned URLs", body = UploadTicket,
        headers(("Location" = String, description = "The upload's URL"),
                ("Cache-Control" = String, description = "`no-store`"))))
)]
async fn create_upload(
    State(svc): State<Svc>,
    ctx: Ctx,
    Json(body): Json<RegisterUploadBody>,
) -> Result<Response, ApiError> {
    let ticket = svc
        .register_upload(&ctx, body.into())
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/files/uploads/{}", ticket.upload_id);
    let mut response = (StatusCode::CREATED, Json(ticket)).into_response();
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(LOCATION, value);
    }
    Ok(unstored(response))
}

/// Reads the state of a pending upload: which parts the store holds (resume). Creator only.
#[utoipa::path(
    get,
    path = "/files/uploads/{id}",
    operation_id = "files_get_upload",
    tag = "files",
    params(("id" = Uuid, Path, description = "The upload id, which is also the file id.")),
    responses((status = 200, description = "The upload", body = UploadState,
        headers(("Cache-Control" = String, description = "`no-store`"))))
)]
async fn get_upload(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<UploadState>, ApiError> {
    let id = id_of(&id)?;
    svc.upload(&ctx, id).await.map(Json).map_err(problem)
}

/// Issues fresh presigned URLs for the given parts (default: every part not yet uploaded).
#[utoipa::path(
    post,
    path = "/files/uploads/{id}:refresh",
    operation_id = "files_refresh_upload",
    tag = "files",
    params(
        ("id" = Uuid, Path, description = "The upload id."),
        ("Idempotency-Key" = Option<String>, Header,
            description = "A client-chosen key. A retry with the same key is a 409: the response carries live URLs and is never stored; refresh again."),
    ),
    request_body = RefreshUploadBody,
    responses((status = 200, description = "Fresh URLs", body = UploadUrls,
        headers(("Cache-Control" = String, description = "`no-store`"))))
)]
async fn refresh_upload(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<RefreshUploadBody>,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    let urls = svc
        .refresh_upload(&ctx, id, body.parts)
        .await
        .map_err(problem)?;
    Ok(unstored(Json(urls).into_response()))
}

/// Verifies and publishes an upload. Completing twice answers the same file.
#[utoipa::path(
    post,
    path = "/files/uploads/{id}:complete",
    operation_id = "files_complete_upload",
    tag = "files",
    params(
        ("id" = Uuid, Path, description = "The upload id."),
        ("Idempotency-Key" = Option<String>, Header,
            description = "A client-chosen key. A retry with the same key is a 409 and stores nothing: read the file (`GET /files/{id}`) or complete again with a new key."),
    ),
    request_body = CompleteUploadBody,
    responses((status = 200, description = "The published file", body = FileMeta,
        headers(("Cache-Control" = String, description = "`no-store`"))))
)]
async fn complete_upload(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
    Json(body): Json<CompleteUploadBody>,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    let CompleteUpload { parts } = body.into();
    let meta = svc
        .complete_upload(&ctx, id, parts.unwrap_or_default())
        .await
        .map_err(problem)?;
    Ok(unstored(Json(meta).into_response()))
}

/// Reads the metadata of a ready file.
#[utoipa::path(
    get,
    path = "/files/{id}",
    operation_id = "files_get",
    tag = "files",
    params(("id" = Uuid, Path, description = "The file id.")),
    responses((status = 200, description = "The file", body = FileMeta,
        headers(("Cache-Control" = String, description = "`no-store`"))))
)]
async fn get_file(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Json<FileMeta>, ApiError> {
    let id = id_of(&id)?;
    svc.get(&ctx, id).await.map(Json).map_err(problem)
}

/// Redirects to a presigned GET of the file on the store's origin, valid 5 minutes. The
/// response type and disposition are the server's (`attachment` unless sniffed media).
#[utoipa::path(
    get,
    path = "/files/{id}/content",
    operation_id = "files_get_content",
    tag = "files",
    params(("id" = Uuid, Path, description = "The file id.")),
    responses((status = 302, description = "Redirect to the bytes",
        headers(("Location" = String, description = "The presigned URL"),
                ("Cache-Control" = String, description = "`no-store`"),
                ("Referrer-Policy" = String, description = "`no-referrer`"))))
)]
async fn get_content(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = id_of(&id)?;
    let DownloadUrl { url, .. } = svc.download_url(&ctx, id).await.map_err(problem)?;
    let location = HeaderValue::from_str(&url).map_err(|_| {
        tracing::error!("files: a presigned URL is not a valid header value");
        problem(FilesError::Internal)
    })?;
    let mut response = StatusCode::FOUND.into_response();
    response.headers_mut().insert(LOCATION, location);
    response
        .headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    Ok(response)
}

/// Soft-deletes a file; `409 conflict` under legal hold.
#[utoipa::path(
    delete,
    path = "/files/{id}",
    operation_id = "files_delete",
    tag = "files",
    params(
        ("id" = Uuid, Path, description = "The file id."),
        ("Idempotency-Key" = Option<String>, Header, description = "A client-chosen key; a retry returns the first outcome."),
    ),
    responses((status = 204, description = "Deleted",
        headers(("Cache-Control" = String, description = "`no-store`"))))
)]
async fn delete_file(
    State(svc): State<Svc>,
    ctx: Ctx,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = id_of(&id)?;
    svc.delete(&ctx, id).await.map_err(problem)?;
    Ok(StatusCode::NO_CONTENT)
}

/// The files API mounted at `/api/v1`.
#[must_use]
pub fn routes(deps: FilesDeps) -> ApiRouter {
    let files = ApiRouter::<Svc>::new()
        .routes(routes!(create_upload))
        .routes(routes!(get_upload))
        .routes(routes!(refresh_upload))
        .routes(routes!(complete_upload))
        .routes(routes!(get_file, delete_file))
        .routes(routes!(get_content));
    ApiRouter::<Svc>::new()
        .nest("/api/v1", files)
        .layer(middleware::from_fn(no_store))
        .with_state(service(deps))
}
