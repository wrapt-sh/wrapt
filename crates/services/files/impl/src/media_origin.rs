//! The app-served media origin (CC3 plan D2): `GET /api/v1/media/g/{token}/{*rel}` serves
//! `prefix + rel` from the media bucket for the holder of a valid grant token.
//!
//! The token, not the session, authorizes the request, so the route is a plain axum router that
//! the app merges next to the OpenAPI router (it is not an API operation). Agent principals are
//! refused even with a token (PRD-03 section 9). Every answer is `no-store` except served
//! objects, which carry the cache headers of the object kind.

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Request, State};
use axum::http::header::{
    ACCEPT_RANGES, CACHE_CONTROL, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, RANGE,
    X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderName, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use futures_util::StreamExt as _;
use wrapt_files_api::FilesError;
use wrapt_http::Authentication;

use crate::media::grant::{self, GrantError};
use crate::media::origin_path::{
    RangeRequest, cache_control_of, content_type_of, parse_range, safe_rel,
};
use crate::service::{Files, FilesDeps};
use crate::store::StoreError;

const REFERRER_POLICY: HeaderName = HeaderName::from_static("referrer-policy");

/// The router of the media origin. Merge it into the application before the standard layers.
pub fn media_origin(deps: FilesDeps) -> Router {
    Router::new()
        .route("/api/v1/media/g/{token}/{*rel}", get(serve))
        .with_state(Arc::new(Files::new(deps)))
}

fn status(code: StatusCode) -> Response {
    let mut response = code.into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn serve(
    State(files): State<Arc<Files>>,
    Path((token, rel)): Path<(String, String)>,
    request: Request,
) -> Response {
    let is_agent = matches!(
        request.extensions().get::<Authentication>(),
        Some(Authentication::Authenticated(who)) if who.principal.agent.is_some()
    );
    if is_agent {
        return status(StatusCode::FORBIDDEN);
    }
    let Some(key) = files.grant_key.as_deref() else {
        return status(StatusCode::SERVICE_UNAVAILABLE);
    };
    let now_ms = files.clock.now().as_jiff().as_millisecond();
    let claims = match grant::verify(key, &token, now_ms, None) {
        Ok(claims) => claims,
        Err(GrantError::Malformed | GrantError::BadSignature | GrantError::WrongPrefix) => {
            return status(StatusCode::FORBIDDEN);
        }
        Err(GrantError::Expired) => return status(StatusCode::FORBIDDEN),
    };
    match files
        .grant_revoked(&claims.prefix, claims.issued_at_ms)
        .await
    {
        Ok(false) => {}
        Ok(true) => return status(StatusCode::FORBIDDEN),
        Err(FilesError::Unavailable) => return status(StatusCode::SERVICE_UNAVAILABLE),
        Err(_) => return status(StatusCode::INTERNAL_SERVER_ERROR),
    }
    let Some(rel) = safe_rel(&rel) else {
        return status(StatusCode::BAD_REQUEST);
    };
    let range = request
        .headers()
        .get(RANGE)
        .and_then(|v| v.to_str().ok())
        .map(ToOwned::to_owned);
    let head_only = request.method() == Method::HEAD;
    drop(request);
    object_response(&files, &claims.prefix, rel, range.as_deref(), head_only).await
}

async fn object_response(
    files: &Files,
    prefix: &str,
    rel: &str,
    range_header: Option<&str>,
    head_only: bool,
) -> Response {
    let bucket = files.config.media_bucket();
    let key = format!("{prefix}{rel}");
    let store_failure = |e: &StoreError| match e {
        StoreError::NotFound => status(StatusCode::NOT_FOUND),
        other => {
            tracing::warn!(error = %other, "files media origin: the store failed");
            status(StatusCode::BAD_GATEWAY)
        }
    };
    let total = match files.store.head(&bucket, &key).await {
        Ok(Some(head)) => head.size,
        Ok(None) => return status(StatusCode::NOT_FOUND),
        Err(e) => return store_failure(&e),
    };
    let (range, partial) = match parse_range(range_header, total) {
        RangeRequest::Full => (None, false),
        RangeRequest::Part(start, end) => (Some(start..end), true),
        RangeRequest::Unsatisfiable => {
            let mut response = status(StatusCode::RANGE_NOT_SATISFIABLE);
            if let Ok(value) = HeaderValue::from_str(&format!("bytes */{total}")) {
                response.headers_mut().insert(CONTENT_RANGE, value);
            }
            return response;
        }
    };
    let (start, end) = range.as_ref().map_or((0, total), |r| (r.start, r.end));
    let body = if head_only || start >= end {
        Body::empty()
    } else {
        match files.store.get_stream(&bucket, &key, range).await {
            Ok(stream) => Body::from_stream(
                stream
                    .body
                    .map(|chunk| chunk.map_err(|e| std::io::Error::other(e.to_string()))),
            ),
            Err(e) => return store_failure(&e),
        }
    };
    let mut response = Response::new(body);
    *response.status_mut() = if partial {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static(content_type_of(rel)));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static(cache_control_of(rel)),
    );
    headers.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(CONTENT_LENGTH, HeaderValue::from(end - start));
    if partial
        && let Ok(value) = HeaderValue::from_str(&format!("bytes {start}-{}/{total}", end - 1))
    {
        headers.insert(CONTENT_RANGE, value);
    }
    response
}
