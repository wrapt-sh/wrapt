//! Thin REST handlers (ADR-0004): `POST/GET /outreach/messages`, `GET /outreach/messages/{id}`
//! and the two draft reads. Authorization and mutation stay in the service.

mod drafts;
mod messages;

use wrapt_core::{ErrorCode, Problem};
use wrapt_http::{ApiError, ApiRouter};
use wrapt_outreach_api::OutreachError;

use crate::service::Service;

/// A request body that is a `wrapt-outreach-api` command: validation lives in the service, so
/// the wrapper only satisfies the platform's `garde` bound.
macro_rules! body {
    ($name:ident, $command:ty) => {
        #[derive(Debug, Clone, serde::Deserialize, garde::Validate, utoipa::ToSchema)]
        #[serde(transparent)]
        pub(crate) struct $name(#[garde(skip)] pub(crate) $command);
    };
}
pub(crate) use body;

/// Maps a service failure to its problem. A domain failure carries its stable `reason`; a bad
/// `limit` or `cursor` is an invalid query (400), every other bad field a `422` with its code.
pub(crate) fn problem(e: OutreachError) -> ApiError {
    let reason = e.reason();
    let error = match e {
        OutreachError::Invalid(errors)
            if errors
                .iter()
                .all(|f| f.pointer == "/limit" || f.pointer == "/cursor") =>
        {
            ApiError::new(
                Problem::new(ErrorCode::InvalidQuery)
                    .detail("The parameter `limit` or `cursor` is not valid.".to_owned()),
            )
        }
        OutreachError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        OutreachError::Disabled => {
            ApiError::from_code(ErrorCode::ServiceUnavailable).with_detail("Mail is turned off.")
        }
        other => ApiError::from(other),
    };
    match reason {
        Some(reason) => error.with_extension("reason", reason),
        None => error,
    }
}

pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .merge(messages::routes())
        .merge(drafts::routes());
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
