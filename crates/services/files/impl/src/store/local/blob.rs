//! The blob server (OS3c plan D5, T5): `GET`, `HEAD`, `PUT` and `OPTIONS` on
//! `/b/{bucket}/{*key}` for the URLs [`LocalDiskStore`] signs, plus (when the files service is
//! given) the media grant route, so both are served from the origin that carries no session.
//!
//! There is no authentication layer: `Cookie` and `Authorization` are never read and
//! `Set-Cookie` is never set. The signature is the only authority. A refused request gets an
//! empty body and `no-store`, never a reason.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::{Path, Query, Request, State};
use axum::http::header::{
    ACCEPT_RANGES, ACCESS_CONTROL_ALLOW_CREDENTIALS, ACCESS_CONTROL_ALLOW_HEADERS,
    ACCESS_CONTROL_ALLOW_METHODS, ACCESS_CONTROL_ALLOW_ORIGIN, ACCESS_CONTROL_EXPOSE_HEADERS,
    CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_RANGE, CONTENT_SECURITY_POLICY,
    CONTENT_TYPE, ETAG, ORIGIN, RANGE, REFERRER_POLICY, VARY, X_CONTENT_TYPE_OPTIONS,
};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use futures_util::StreamExt as _;
use wrapt_core::time::Clock;

use super::{BlobOp, LocalDiskStore, SignedQuery};
use crate::media::origin_path::{RangeRequest, parse_range};
use crate::service::FilesDeps;
use crate::store::{ByteStream, StoreError};

const CORP: HeaderName = HeaderName::from_static("cross-origin-resource-policy");

#[derive(Clone)]
struct BlobState {
    store: Arc<LocalDiskStore>,
    clock: Arc<dyn Clock>,
}

/// The router of the blob origin. `deps`, when given, also mounts the media grant route
/// (`/api/v1/media/g/{token}/{*rel}`) there.
pub fn blob_router(
    store: Arc<LocalDiskStore>,
    clock: Arc<dyn Clock>,
    deps: Option<FilesDeps>,
) -> Router {
    let state = BlobState { store, clock };
    let mut router: Router = Router::new()
        .route("/b/{bucket}/{*key}", any(handle))
        .with_state(state.clone());
    if let Some(deps) = deps {
        router = router.merge(crate::media_origin::media_origin(deps));
    }
    router.layer(from_fn_with_state(state, cors))
}

fn denied(code: StatusCode) -> Response {
    let mut response = code.into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// CORS for the app origin only; answers preflights itself.
async fn cors(State(state): State<BlobState>, request: Request, next: Next) -> Response {
    let origin = request.headers().get(ORIGIN).cloned();
    let allowed = origin
        .as_ref()
        .is_some_and(|o| o.as_bytes() == state.store.app_origin().as_bytes());
    let mut response = if request.method() == Method::OPTIONS {
        denied(StatusCode::NO_CONTENT)
    } else {
        next.run(request).await
    };
    let headers = response.headers_mut();
    headers.append(VARY, HeaderValue::from_static("Origin"));
    if let (true, Some(origin)) = (allowed, origin) {
        headers.insert(ACCESS_CONTROL_ALLOW_ORIGIN, origin);
        // The blob origin has no cookies or authentication, so this grants nothing; browsers
        // need it for `fetch(..., { credentials: 'include' })`. Only ever with the one app
        // origin, never with a wildcard.
        headers.insert(
            ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, HEAD, PUT, OPTIONS"),
        );
        headers.insert(
            ACCESS_CONTROL_ALLOW_HEADERS,
            HeaderValue::from_static("Content-Type, Range"),
        );
        headers.insert(
            ACCESS_CONTROL_EXPOSE_HEADERS,
            HeaderValue::from_static("ETag, Content-Range, Content-Length, Accept-Ranges"),
        );
    }
    response
}

fn security_headers(headers: &mut HeaderMap) {
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    headers.insert(
        CONTENT_SECURITY_POLICY,
        HeaderValue::from_static("sandbox; default-src 'none'"),
    );
    headers.insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    headers.insert(CACHE_CONTROL, HeaderValue::from_static("private, no-store"));
    headers.insert(CORP, HeaderValue::from_static("cross-origin"));
}

/// The marker of a body that went over its cap (see [`capped`]).
const TOO_LARGE: &str = "too large: the request body is over the upload limit";

/// `stream` cut off with an error as soon as it yields more than `cap` bytes in total, so the
/// store's temp file is removed and the listener answers 413.
fn capped(stream: ByteStream, cap: u64) -> ByteStream {
    let mut seen = 0u64;
    stream
        .map(move |chunk| {
            let chunk = chunk?;
            seen = seen.saturating_add(chunk.len() as u64);
            if seen > cap {
                return Err(StoreError::Other(TOO_LARGE.to_owned()));
            }
            Ok(chunk)
        })
        .boxed()
}

fn store_failure(e: &StoreError) -> Response {
    match e {
        StoreError::NotFound | StoreError::NoSuchUpload => denied(StatusCode::NOT_FOUND),
        StoreError::Other(m) if m.starts_with("invalid ") => denied(StatusCode::BAD_REQUEST),
        StoreError::Other(m) if m == TOO_LARGE => denied(StatusCode::PAYLOAD_TOO_LARGE),
        other => {
            tracing::warn!(error = %other, "blob server: the store failed");
            denied(StatusCode::INTERNAL_SERVER_ERROR)
        }
    }
}

async fn handle(
    State(state): State<BlobState>,
    method: Method,
    Path((bucket, key)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let reading = method == Method::GET || method == Method::HEAD;
    if !reading && method != Method::PUT {
        return denied(StatusCode::METHOD_NOT_ALLOWED);
    }
    // The path was decoded once by the extractor; validate the decoded form.
    if super::paths::validate_bucket(&bucket).is_err() || super::paths::validate_key(&key).is_err()
    {
        return denied(StatusCode::BAD_REQUEST);
    }
    let Some(verified) = verify(&state, &method, &bucket, &key, &query) else {
        return denied(StatusCode::FORBIDDEN);
    };
    let store = &state.store;
    if reading {
        return read(
            store,
            &bucket,
            &key,
            &verified,
            &headers,
            method == Method::HEAD,
        )
        .await;
    }
    let (single_cap, part_cap) = store.upload_caps();
    let cap = if verified.op == BlobOp::Put {
        single_cap
    } else {
        part_cap
    };
    let declared = headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > cap) {
        return denied(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let stream: ByteStream = capped(
        body.into_data_stream()
            .map(|chunk| chunk.map_err(|_| StoreError::Other("the request body failed".to_owned())))
            .boxed(),
        cap,
    );
    let etag = match (verified.op, verified.upload_id.as_deref(), verified.part) {
        (BlobOp::Put, ..) => {
            let content_type = headers
                .get(CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("application/octet-stream");
            store
                .put_stream(&bucket, &key, content_type, None, stream)
                .await
                .map(|head| head.etag)
        }
        (BlobOp::Part, Some(id), Some(n)) => {
            store.put_part_stream(&bucket, &key, id, n, stream).await
        }
        _ => return denied(StatusCode::FORBIDDEN),
    };
    match etag {
        Ok(etag) => {
            let mut response = Response::new(Body::empty());
            let h = response.headers_mut();
            h.insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
            if let Ok(v) = HeaderValue::from_str(&etag) {
                h.insert(ETAG, v);
            }
            response
        }
        Err(e) => store_failure(&e),
    }
}

struct Verified {
    op: BlobOp,
    ct: Option<String>,
    cd: Option<String>,
    upload_id: Option<String>,
    part: Option<u32>,
}

fn verify(
    state: &BlobState,
    method: &Method,
    bucket: &str,
    key: &str,
    query: &HashMap<String, String>,
) -> Option<Verified> {
    let op = BlobOp::parse(query.get("op")?)?;
    let allowed = if *method == Method::PUT {
        matches!(op, BlobOp::Put | BlobOp::Part)
    } else {
        op == BlobOp::Get
    };
    if !allowed {
        return None;
    }
    let part = match query.get("partNumber") {
        Some(p) => Some(p.parse::<u32>().ok()?),
        None => None,
    };
    let q = SignedQuery {
        exp: query.get("exp")?.parse::<i64>().ok()?,
        ct: query.get("ct").map(String::as_str),
        cd: query.get("cd").map(String::as_str),
        upload_id: query.get("uploadId").map(String::as_str),
        part,
        sig: query.get("sig")?,
    };
    let now = state.clock.now().as_jiff().as_second();
    state
        .store
        .verify_signed(op, bucket, key, &q, now)
        .then(|| Verified {
            op,
            ct: query.get("ct").cloned(),
            cd: query.get("cd").cloned(),
            upload_id: query.get("uploadId").cloned(),
            part,
        })
}

async fn read(
    store: &LocalDiskStore,
    bucket: &str,
    key: &str,
    verified: &Verified,
    request_headers: &HeaderMap,
    head_only: bool,
) -> Response {
    // Opened once: the size, the range bounds and the body all come from this generation.
    let pinned = match store.open_pinned(bucket, key).await {
        Ok(p) => p,
        Err(e) => return store_failure(&e),
    };
    let total = pinned.record.size;
    let range_header = request_headers.get(RANGE).and_then(|v| v.to_str().ok());
    let (range, partial) = match parse_range(range_header, total) {
        RangeRequest::Full => (None, false),
        RangeRequest::Part(start, end) => (Some(start..end), true),
        RangeRequest::Unsatisfiable => {
            let mut response = denied(StatusCode::RANGE_NOT_SATISFIABLE);
            if let Ok(v) = HeaderValue::from_str(&format!("bytes */{total}")) {
                response.headers_mut().insert(CONTENT_RANGE, v);
            }
            return response;
        }
    };
    let (start, end) = range.as_ref().map_or((0, total), |r| (r.start, r.end));
    let opened = match pinned.into_opened(range).await {
        Ok(o) => o,
        Err(e) => return store_failure(&e),
    };
    let body = if head_only {
        Body::empty()
    } else {
        Body::from_stream(
            opened
                .stream
                .body
                .map(|c| c.map_err(|e| std::io::Error::other(e.to_string()))),
        )
    };
    let mut response = Response::new(body);
    if partial {
        *response.status_mut() = StatusCode::PARTIAL_CONTENT;
    }
    let h = response.headers_mut();
    security_headers(h);
    let content_type = verified
        .ct
        .as_deref()
        .unwrap_or(&opened.record.content_type);
    h.insert(
        CONTENT_TYPE,
        HeaderValue::from_str(content_type)
            .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream")),
    );
    if let Some(cd) = verified
        .cd
        .as_deref()
        .and_then(|cd| HeaderValue::from_str(cd).ok())
    {
        h.insert(CONTENT_DISPOSITION, cd);
    }
    if let Ok(v) = HeaderValue::from_str(&opened.record.etag) {
        h.insert(ETAG, v);
    }
    // An object written with an explicit Cache-Control (the flags SDK file) keeps it, as it does
    // on S3; every other object is `private, no-store`.
    if let Some(cc) = opened
        .record
        .cache_control
        .as_deref()
        .and_then(|cc| HeaderValue::from_str(cc).ok())
    {
        h.insert(CACHE_CONTROL, cc);
    }
    h.insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    h.insert(CONTENT_LENGTH, HeaderValue::from(end.saturating_sub(start)));
    if partial && let Ok(v) = HeaderValue::from_str(&format!("bytes {start}-{}/{total}", end - 1)) {
        h.insert(CONTENT_RANGE, v);
    }
    response
}
