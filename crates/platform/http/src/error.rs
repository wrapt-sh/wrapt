//! [`ApiError`]: errors as RFC 9457 problems (plan D4).
//!
//! # Rendering happens once
//!
//! A layer that produces a problem itself (timeout, authentication, CSRF, rate limit,
//! idempotency) calls [`ApiError::render`] with the [`RequestInfo`] the request-context layer put
//! into the request extensions. Handlers and extractors have no request, so
//! `ApiError::into_response` builds a placeholder response that carries the error in a response
//! extension; the problem finalizer, the innermost layer around every route, renders it. Nothing
//! after that rewrites a body, so compression always sees the final bytes.
//!
//! # Logging a 5xx
//!
//! One `error` event with allow-listed fields only: `request_id`, `code`, `status`, `operation`
//! and the Rust type name of the source. The source's message is logged only when the source
//! is a type on the allow-list of [`log_safe_message`] (today `wrapt_db::DbError`, whose
//! `Display` is built to hold no values, URLs or secrets). Nothing of a source is ever returned.

use std::error::Error;
use std::sync::Arc;

use axum::body::Body;
use axum::http::header::{CONTENT_LENGTH, CONTENT_TYPE};
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::Value;
use uuid::Uuid;
use wrapt_core::{ErrorCode, HasErrorCode, Problem, VersionConflict};

use crate::context::RequestInfo;

/// What a 5xx problem says instead of the error's message.
const INTERNAL_DETAIL: &str = "An unexpected error occurred; quote the request id.";

/// Entities whose content a response body carries: a response extension that the idempotency
/// layer stores so a replay can be authorized again (plan D10).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ResponseResources(pub Vec<Uuid>);

/// The source of an error, kept for logging only.
#[derive(Clone)]
struct Source {
    type_name: &'static str,
    error: Arc<dyn Error + Send + Sync>,
}

#[derive(Clone)]
struct Inner {
    problem: Problem,
    headers: HeaderMap,
    source: Option<Source>,
    resources: Vec<Uuid>,
}

/// An error that renders as `application/problem+json`. Boxed inside, so a `Result` carrying
/// it stays small.
#[derive(Clone)]
pub struct ApiError(Box<Inner>);

impl std::fmt::Debug for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiError")
            .field("code", &self.0.problem.code)
            .field("status", &self.0.problem.status)
            .field("source_type", &self.0.source.as_ref().map(|s| s.type_name))
            .finish_non_exhaustive()
    }
}

/// The placeholder response extension: a handler's error waiting for the finalizer.
#[derive(Clone)]
pub(crate) struct Pending(pub(crate) ApiError);

/// Whether `response` is an [`ApiError`] that no layer has rendered yet.
#[must_use]
pub fn is_unrendered(response: &Response) -> bool {
    response.extensions().get::<Pending>().is_some()
}

impl ApiError {
    /// An error for `code` with no detail (a 5xx gets the fixed sentence).
    #[must_use]
    pub fn from_code(code: ErrorCode) -> Self {
        let mut problem = Problem::new(code);
        if code.status() >= 500 {
            problem = problem.detail(INTERNAL_DETAIL);
        }
        Self::new(problem)
    }

    /// An error with a prepared problem.
    #[must_use]
    pub fn new(problem: Problem) -> Self {
        Self(Box::new(Inner {
            problem,
            headers: HeaderMap::new(),
            source: None,
            resources: Vec::new(),
        }))
    }

    /// Sets `detail`.
    #[must_use]
    pub fn with_detail(mut self, detail: impl Into<String>) -> Self {
        self.0.problem = self.0.problem.detail(detail);
        self
    }

    /// Adds a response header (`Retry-After`, `Allow`, `WWW-Authenticate`, `ETag`, ...).
    #[must_use]
    pub fn with_header(mut self, name: HeaderName, value: HeaderValue) -> Self {
        self.0.headers.insert(name, value);
        self
    }

    /// Adds an extension member to the problem document.
    #[must_use]
    pub fn with_extension(mut self, name: impl Into<String>, value: impl Into<Value>) -> Self {
        self.0.problem = self.0.problem.extension(name, value);
        self
    }

    /// Adds `current` (the entity the caller may read) and declares it as a resource of the
    /// response, so an idempotent replay is authorized for it again.
    #[must_use]
    pub fn with_current(mut self, resource_id: Uuid, current: impl Into<Value>) -> Self {
        self.0.problem = self.0.problem.extension("current", current);
        self.0.resources.push(resource_id);
        self
    }

    /// Declares one more entity whose content the response carries, next to the ones
    /// [`ApiError::with_current`] declared (a referenced entity's key or title, say), so an
    /// idempotent replay is authorized for it too. Repeat for every entity.
    #[must_use]
    pub fn with_resource(mut self, resource_id: Uuid) -> Self {
        self.0.resources.push(resource_id);
        self
    }

    /// Replaces the field errors.
    #[must_use]
    pub fn with_errors(mut self, errors: Vec<wrapt_core::FieldError>) -> Self {
        self.0.problem = self.0.problem.errors(errors);
        self
    }

    /// The problem document so far.
    #[must_use]
    pub fn problem(&self) -> &Problem {
        &self.0.problem
    }

    /// The HTTP status.
    #[must_use]
    pub fn status(&self) -> u16 {
        self.0.problem.status
    }

    /// Entities declared through [`ApiError::with_current`].
    #[must_use]
    pub fn resources(&self) -> &[Uuid] {
        &self.0.resources
    }

    /// Renders the problem now with the request's identity.
    #[must_use]
    pub fn render(self, info: &RequestInfo) -> Response {
        let response = self.clone().placeholder();
        finish(response, self, info)
    }

    /// The response a handler returns: status and headers, no body, the error in an extension.
    fn placeholder(self) -> Response {
        let status = StatusCode::from_u16(self.0.problem.status)
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let mut response = Response::new(Body::empty());
        *response.status_mut() = status;
        for (name, value) in &self.0.headers {
            response.headers_mut().append(name.clone(), value.clone());
        }
        if !self.0.resources.is_empty() {
            response
                .extensions_mut()
                .insert(ResponseResources(self.0.resources.clone()));
        }
        response.extensions_mut().insert(Pending(self));
        response
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        self.placeholder()
    }
}

impl<E> From<E> for ApiError
where
    E: HasErrorCode + Error + Send + Sync + 'static,
{
    fn from(error: E) -> Self {
        let code = error.error_code();
        let mut problem = Problem::new(code);
        problem = if code.status() >= 500 {
            problem.detail(INTERNAL_DETAIL)
        } else {
            problem.detail(error.to_string())
        };
        if let Some(conflict) = version_conflict(&error) {
            problem = problem.extension("current_version", conflict.actual.get());
        }
        Self(Box::new(Inner {
            problem,
            headers: HeaderMap::new(),
            source: Some(Source {
                type_name: std::any::type_name::<E>(),
                error: Arc::new(error),
            }),
            resources: Vec::new(),
        }))
    }
}

/// The version conflict inside `error`, directly or wrapped in a [`wrapt_db::DbError`].
fn version_conflict(error: &(dyn Error + 'static)) -> Option<VersionConflict> {
    if let Some(conflict) = error.downcast_ref::<VersionConflict>() {
        return Some(*conflict);
    }
    match error.downcast_ref::<wrapt_db::DbError>() {
        Some(wrapt_db::DbError::VersionConflict(conflict)) => Some(*conflict),
        _ => None,
    }
}

/// The message of `error` when its type is on the allow-list of types whose `Display` holds no
/// values, URLs or secrets; `None` for everything else (plan D4).
#[must_use]
pub fn log_safe_message(error: &(dyn Error + 'static)) -> Option<String> {
    error
        .downcast_ref::<wrapt_db::DbError>()
        .map(ToString::to_string)
}

/// Writes `err` as the body of `response`, with the request's `request_id` and `instance`.
pub(crate) fn finish(mut response: Response, err: ApiError, info: &RequestInfo) -> Response {
    let Inner {
        problem, source, ..
    } = *err.0;
    response.extensions_mut().remove::<Pending>();
    let problem = problem
        .request_id(info.request_id)
        .instance(info.instance());
    if problem.status >= 500 {
        // A 503 that says the instance is moving or receiving is the freeze working as designed
        // (OV4f, plan D2): it is an expected refusal, logged at `info`, never as an error.
        let expected = matches!(
            problem.extensions().get("reason").and_then(|r| r.as_str()),
            Some("moving" | "receiving")
        );
        if expected {
            tracing::info!(
                request_id = %info.request_id,
                code = %problem.code,
                status = problem.status,
                operation = %info.operation,
                "request refused while the instance is moving"
            );
        } else {
            log_server_error(&problem, source.as_ref(), info);
        }
    }
    let body = serde_json::to_vec(&problem).unwrap_or_else(|_| b"{}".to_vec());
    let headers = response.headers_mut();
    headers.remove(CONTENT_LENGTH);
    headers.insert(
        CONTENT_TYPE,
        HeaderValue::from_static("application/problem+json"),
    );
    *response.body_mut() = Body::from(body);
    response
}

fn log_server_error(problem: &Problem, source: Option<&Source>, info: &RequestInfo) {
    let source_type = source.map(|s| s.type_name);
    let source_message = source.and_then(|s| log_safe_message(s.error.as_ref()));
    match source_message {
        Some(message) => tracing::error!(
            request_id = %info.request_id,
            code = %problem.code,
            status = problem.status,
            operation = %info.operation,
            source_type,
            source_message = %message,
            "request failed"
        ),
        None => tracing::error!(
            request_id = %info.request_id,
            code = %problem.code,
            status = problem.status,
            operation = %info.operation,
            source_type,
            "request failed"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_and_extra_resources_are_all_declared_in_order() {
        let (widget, gadget) = (Uuid::now_v7(), Uuid::now_v7());
        let error = ApiError::from_code(ErrorCode::Internal)
            .with_current(widget, serde_json::json!({"key": "WG-1"}))
            .with_resource(gadget);
        assert_eq!(error.resources(), [widget, gadget]);
    }
}
