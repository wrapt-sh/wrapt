//! The public flag payload routes (plan D11). The SDKs fetch
//! `{flagsHost}/{client_key}.json` and `{flagsHost}/{client_key}/{payload_version}.json` without
//! credentials; the object store (Garage) has no anonymous endpoint, so the server answers from
//! the `payload` table with the headers the CDN gives in production: `Cache-Control` per form, a
//! strong `ETag`, `304` on `If-None-Match`, and CORS for any origin.

use axum::Router;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, header};
use axum::response::Response;
use axum::routing::get;
use wrapt_core::Ctx;

use crate::flags::publish::StoredPayload;
use crate::payload_store::{IMMUTABLE_CACHE_CONTROL, LATEST_CACHE_CONTROL};
use crate::service::Service;

fn cors(headers: &mut HeaderMap) {
    for (name, value) in [
        ("access-control-allow-origin", "*"),
        ("access-control-expose-headers", "ETag"),
        (
            "access-control-allow-headers",
            "If-None-Match, Cache-Control, Content-Type",
        ),
        ("access-control-allow-methods", "GET, OPTIONS"),
    ] {
        headers.insert(
            HeaderName::from_static(name),
            HeaderValue::from_static(value),
        );
    }
}

fn reply(status: StatusCode, extra: &[(HeaderName, String)], body: Vec<u8>) -> Response {
    let mut response = Response::new(axum::body::Body::from(body));
    *response.status_mut() = status;
    let headers = response.headers_mut();
    cors(headers);
    for (name, value) in extra {
        if let Ok(v) = HeaderValue::from_str(value) {
            headers.insert(name.clone(), v);
        }
    }
    response
}

fn not_found() -> Response {
    reply(
        StatusCode::NOT_FOUND,
        &[(header::CONTENT_TYPE, "application/json".to_owned())],
        br#"{"error":"not found"}"#.to_vec(),
    )
}

/// Whether `If-None-Match` names `etag` (a list, `*`, and weak validators are understood).
fn matches(request: &HeaderMap, etag: &str) -> bool {
    request
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.split(',')
                .map(|t| t.trim().trim_start_matches("W/"))
                .any(|t| t == "*" || t == etag)
        })
}

async fn serve(
    s: &Service,
    request: &HeaderMap,
    client_key: &str,
    version: Option<i64>,
    cache_control: &str,
) -> Response {
    let cx = Ctx::system("ab.flags_delivery", s.deps.clock.clone());
    let stored: Option<StoredPayload> = match s.stored_payload(&cx, client_key, version).await {
        Ok(stored) => stored,
        Err(_) => {
            return reply(
                StatusCode::SERVICE_UNAVAILABLE,
                &[(header::CONTENT_TYPE, "application/json".to_owned())],
                br#"{"error":"unavailable"}"#.to_vec(),
            );
        }
    };
    let Some(stored) = stored else {
        return not_found();
    };
    let etag = format!("\"{}\"", stored.etag);
    let mut headers = vec![
        (header::ETAG, etag.clone()),
        (header::CACHE_CONTROL, cache_control.to_owned()),
    ];
    if matches(request, &etag) {
        return reply(StatusCode::NOT_MODIFIED, &headers, Vec::new());
    }
    headers.push((header::CONTENT_TYPE, "application/json".to_owned()));
    reply(StatusCode::OK, &headers, stored.bytes.to_vec())
}

async fn latest(
    State(s): State<Service>,
    Path(file): Path<String>,
    request: HeaderMap,
) -> Response {
    match file.strip_suffix(".json") {
        Some(client_key) if !client_key.is_empty() => {
            serve(&s, &request, client_key, None, LATEST_CACHE_CONTROL).await
        }
        _ => not_found(),
    }
}

async fn versioned(
    State(s): State<Service>,
    Path((client_key, file)): Path<(String, String)>,
    request: HeaderMap,
) -> Response {
    let version = file
        .strip_suffix(".json")
        .and_then(|v| v.parse::<i64>().ok())
        .filter(|v| *v >= 1);
    match version {
        Some(version) => {
            serve(
                &s,
                &request,
                &client_key,
                Some(version),
                IMMUTABLE_CACHE_CONTROL,
            )
            .await
        }
        None => not_found(),
    }
}

async fn preflight() -> Response {
    let mut response = reply(StatusCode::NO_CONTENT, &[], Vec::new());
    response.headers_mut().insert(
        HeaderName::from_static("access-control-max-age"),
        HeaderValue::from_static("86400"),
    );
    response
}

pub(crate) fn routes(service: Service) -> Router {
    Router::new()
        .route("/flags/v1/{file}", get(latest).options(preflight))
        .route(
            "/flags/v1/{client_key}/{file}",
            get(versioned).options(preflight),
        )
        .with_state(service)
}
