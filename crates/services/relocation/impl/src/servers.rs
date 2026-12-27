//! Servers that run Wrapt itself (OV4g, plan D3): what Wrapt renders and serves so a person can
//! create one: the installer, the cloud-init block, the AWS quick-create link and template, the
//! Helm chart and its line, the one-command install for an own server.
//!
//! The assets sit in `assets/server/`. Everything here is a pure function of its input; the three
//! files Wrapt serves publicly (no authentication, no secrets) are routed by [`assets_router`].

pub mod helm;
pub mod install;
pub mod store;

use axum::Router;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::get;

/// A public, cacheable answer of `content_type`.
fn public(content_type: &'static str, body: impl Into<Vec<u8>>) -> Response {
    let mut response = (StatusCode::OK, body.into()).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("public, max-age=300"),
    );
    response
}

/// `GET /move/install-server.sh`, `GET /move/aws-wrapt.yaml` and `GET /move/wrapt-chart.tgz`:
/// public, outside the OpenAPI document like `runner.v1`. They hold nothing secret: the AWS
/// template and the chart take every value as a parameter.
pub fn assets_router() -> Router {
    Router::new()
        .route(
            "/move/install-server.sh",
            get(|| async { public("text/x-shellscript; charset=utf-8", install::INSTALLER) }),
        )
        .route(
            "/move/aws-wrapt.yaml",
            get(|| async { public("application/yaml; charset=utf-8", install::AWS_TEMPLATE) }),
        )
        .route(
            "/move/wrapt-chart.tgz",
            get(|| async { public("application/gzip", helm::chart_tgz()) }),
        )
}
