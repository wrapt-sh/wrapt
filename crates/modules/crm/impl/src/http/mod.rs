//! Thin REST handlers and request bodies (ADR-0004, CC4 D6). Authorization and mutation stay in
//! the service; the handlers map its failures to problems and put the entity's version in the
//! `ETag`.

mod companies;
mod deals;
mod export;
mod matching;
mod people;
mod pipelines;
mod query;
mod signals;
mod timeline;

use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use serde::Serialize;
use uuid::Uuid;
use wrapt_core::{ErrorCode, Problem, Version, VersionConflict};
use wrapt_crm_api::CrmError;
use wrapt_http::{ApiError, ApiRouter, Versioned};

use crate::service::{Failure, Service, agent::Gated};

/// A request body that is a `wrapt-crm-api` command: validation lives in the service, so the
/// wrapper only satisfies the platform's `garde` bound.
macro_rules! body {
    ($name:ident, $command:ty) => {
        #[derive(Debug, Clone, serde::Deserialize, garde::Validate, utoipa::ToSchema)]
        #[serde(transparent)]
        pub(crate) struct $name(#[garde(skip)] pub(crate) $command);
    };
}
pub(crate) use body;

/// `202`: an agent's write waits for review (ADR-0004).
#[derive(Debug, Serialize, utoipa::ToSchema)]
pub(crate) struct Proposed {
    /// `proposed`, or `recorded` when the grant only records.
    pub(crate) status: String,
    /// The proposal key, `PC-n`.
    pub(crate) proposal: String,
    /// Where a person reviews it.
    pub(crate) review_url: String,
    /// The grant decided and the apply is still settling.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) settling: Option<bool>,
}

/// The `202` answer of a write that was proposed rather than applied; `None` when it applied.
pub(crate) fn proposed(gated: &Gated) -> Option<Response> {
    let (status, key, settling) = match gated {
        Gated::Applied { .. } => return None,
        Gated::Proposed(key) => ("proposed", key, None),
        Gated::Pending(key) => ("proposed", key, Some(true)),
        Gated::Recorded(key) => ("recorded", key, None),
    };
    Some(
        (
            StatusCode::ACCEPTED,
            axum::Json(Proposed {
                status: status.to_owned(),
                proposal: key.clone(),
                review_url: format!("/review/{key}"),
                settling,
            }),
        )
            .into_response(),
    )
}

/// What an agent write says besides the change: the replay key.
pub(crate) fn meta(key: wrapt_http::IdempotencyKey) -> crate::service::agent::Meta {
    crate::service::agent::Meta {
        idempotency_key: key.0,
        ..Default::default()
    }
}

/// Maps a service failure to its problem.
pub(crate) fn failure(e: Failure) -> ApiError {
    match e {
        Failure::Stale {
            expected,
            current,
            id,
            body,
        } => ApiError::from(VersionConflict {
            expected,
            actual: current,
        })
        .with_current(id, body),
        other => problem(other.into()),
    }
}

pub(crate) fn problem(e: CrmError) -> ApiError {
    match e {
        CrmError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        CrmError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The CRM module is turned off."),
        CrmError::Conflict { existing } => {
            let error = ApiError::from(CrmError::Conflict { existing: None });
            match existing {
                Some(key) => error.with_extension("existing", key),
                None => error,
            }
        }
        CrmError::NoOpenDeal => ApiError::from(CrmError::NoOpenDeal)
            .with_detail("The company has no open deal.")
            .with_extension("reason", "no_open_deal"),
        CrmError::AlreadyMerged { survivor } => ApiError::from(CrmError::AlreadyMerged {
            survivor: survivor.clone(),
        })
        .with_detail(format!("This record was merged into {survivor}."))
        .with_extension("reason", "already_merged")
        .with_extension("survivor", survivor),
        CrmError::MergeRefused { code } => ApiError::from(CrmError::MergeRefused { code })
            .with_detail("The merge is refused.")
            .with_extension("reason", code),
        CrmError::VersionConflict { current } => {
            ApiError::from(CrmError::VersionConflict { current })
                .with_extension("current_version", current.get())
        }
        other => ApiError::from(other),
    }
}

/// An entity body with its version as `ETag`. Related entities' names depend on the viewer, so
/// `If-None-Match` never short-circuits it.
pub(crate) fn versioned<T: Serialize>(version: Version, id: Uuid, body: T) -> Versioned<T> {
    Versioned::new(version, body)
        .resource(id)
        .varies_with_access()
}

/// [`versioned`] for a body that also carries content of other entities (a task's key, kind and
/// due date): each is declared so an idempotent replay re-authorizes it.
pub(crate) fn versioned_with<T: Serialize>(
    version: Version,
    id: Uuid,
    others: impl IntoIterator<Item = Uuid>,
    body: T,
) -> Versioned<T> {
    others
        .into_iter()
        .fold(versioned(version, id, body), Versioned::resource)
}

pub(crate) fn ok<T: Serialize>(v: Versioned<T>) -> Response {
    v.respond(&wrapt_http::IfNoneMatch::default())
}

/// The CRM routes of groups A and B, mounted at `/api/v1`.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .merge(pipelines::routes())
        .merge(companies::routes())
        .merge(deals::routes())
        .merge(people::routes())
        .merge(query::routes())
        .merge(export::routes())
        .merge(matching::routes())
        .merge(signals::routes())
        .merge(timeline::routes());
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
