//! Thin REST handlers of the experiment registry (ADR-0004, plan D17). Authorization and
//! mutation stay in the service; the handlers map its failures to problems and put the
//! entity's version in the `ETag`.

mod experiments;
mod flags;
mod lifecycle;
pub(crate) mod public;
mod results;
mod targeting;

use axum::response::Response;
use serde::Serialize;
use uuid::Uuid;
use wrapt_ab_api::AbError;
use wrapt_core::{ErrorCode, Problem, Version};
use wrapt_http::{ApiError, ApiRouter, Versioned};

use crate::service::Service;

/// A request body that is a `wrapt-ab-api` command: validation lives in the service, so the
/// wrapper only satisfies the platform's `garde` bound.
macro_rules! body {
    ($name:ident, $command:ty) => {
        #[derive(Debug, Clone, serde::Deserialize, garde::Validate, utoipa::ToSchema)]
        #[serde(transparent)]
        pub(crate) struct $name(#[garde(skip)] pub(crate) $command);
    };
}
pub(crate) use body;

/// Maps a service failure to its problem.
pub(crate) fn problem(e: AbError) -> ApiError {
    match e {
        AbError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        AbError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The A/B tests module is turned off."),
        AbError::MetricsUnavailable => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The metric catalog is not available yet.")
            .with_extension("reason", "metrics_unavailable"),
        AbError::TasksUnavailable => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("A test starts from a task, and the Tasks module is not enabled.")
            .with_extension("reason", "tasks_unavailable"),
        AbError::RateLimited { retry_after_secs } => ApiError::from_code(ErrorCode::RateLimited)
            .with_detail(
                "The results were refreshed a moment ago; retry after the time in Retry-After.",
            )
            .with_header(
                axum::http::header::RETRY_AFTER,
                axum::http::HeaderValue::from(retry_after_secs),
            ),
        AbError::InvalidQuery(detail) => {
            ApiError::from_code(ErrorCode::InvalidQuery).with_detail(detail)
        }
        AbError::Conflict { existing } => {
            let error = ApiError::from(AbError::Conflict { existing: None });
            match existing {
                Some(key) => error.with_extension("existing", key),
                None => error,
            }
        }
        AbError::VersionConflict { current } => {
            ApiError::from(AbError::VersionConflict { current })
                .with_extension("current_version", current.get())
        }
        AbError::ProjectRequired => ApiError::from_code(ErrorCode::ProjectRequired),
        AbError::ProjectModuleDisabled => ApiError::from_code(ErrorCode::ProjectModuleDisabled),
        AbError::ProjectArchived => ApiError::from_code(ErrorCode::ProjectArchived),
        other => ApiError::from(other),
    }
}

/// An entity body with its version as `ETag`. Names depend on the viewer, so `If-None-Match`
/// never short-circuits it.
pub(crate) fn versioned<T: Serialize>(version: Version, id: Uuid, body: T) -> Versioned<T> {
    Versioned::new(version, body)
        .resource(id)
        .varies_with_access()
}

pub(crate) fn ok<T: Serialize>(v: Versioned<T>) -> Response {
    v.respond(&wrapt_http::IfNoneMatch::default())
}

/// The A/B tests routes, mounted at `/api/v1`.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .merge(experiments::routes())
        .merge(flags::routes())
        .merge(lifecycle::routes())
        .merge(results::routes())
        .merge(targeting::routes());
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
