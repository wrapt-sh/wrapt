//! Thin REST handlers and request bodies (ADR-0004, plan section 4). Authorization and mutation
//! stay in the service; the handlers map its failures to problems, put the entity's version in
//! the `ETag` and answer `202` for an agent's write that was held for review.

mod attendees;
mod calendar;
mod campaigns;
mod currency;
mod experiment;
mod goals;
mod import;
mod leads;
mod lifecycle;
mod links;
mod measurement;
mod partners;
mod portfolio;
mod readouts;
mod spend;
mod tasks;
mod templates;

use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use uuid::Uuid;
use wrapt_campaigns_api::{CampaignsError, ProposalRef, WriteOutcome};
use wrapt_core::{ErrorCode, FieldError, Problem, Version};
use wrapt_http::{ApiError, ApiRouter, Versioned};

use crate::service::Service;

/// A request body that is a `wrapt-campaigns-api` command: validation lives in the service, so
/// the wrapper only satisfies the platform's `garde` bound.
macro_rules! body {
    ($name:ident, $command:ty) => {
        #[derive(Debug, Clone, serde::Deserialize, garde::Validate, utoipa::ToSchema)]
        #[serde(transparent)]
        pub(crate) struct $name(#[garde(skip)] pub(crate) $command);
    };
}
pub(crate) use body;

/// The platform list parameters without `project`, which `ProjectParam` reads.
pub(crate) struct Listed(pub(crate) wrapt_http::ListQuery);

impl<S: Send + Sync> axum::extract::FromRequestParts<S> for Listed {
    type Rejection = ApiError;
    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        _: &S,
    ) -> Result<Self, ApiError> {
        let rest: Vec<&str> = parts
            .uri
            .query()
            .unwrap_or("")
            .split('&')
            .filter(|p| *p != "project" && !p.starts_with("project="))
            .collect();
        Ok(Self(wrapt_http::ListQuery::parse(&rest.join("&"))?))
    }
}

/// The empty body of an action that takes no input.
#[derive(Debug, Clone, Default, serde::Deserialize, garde::Validate, utoipa::ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct Empty {}

/// `202`: an agent's write waits for review (ADR-0004).
#[derive(Debug, Serialize, utoipa::ToSchema)]
#[schema(as = CampaignProposed)]
pub(crate) struct Proposed {
    /// `proposed`.
    pub(crate) status: String,
    /// The proposal key, `PC-n`.
    pub(crate) proposal: String,
    /// Where a person reviews it.
    pub(crate) review_url: String,
}

/// The `202` answer for a held write.
pub(crate) fn proposed(p: ProposalRef) -> Response {
    (
        StatusCode::ACCEPTED,
        axum::Json(Proposed {
            status: "proposed".to_owned(),
            review_url: format!("/review/{}", p.key),
            proposal: p.key,
        }),
    )
        .into_response()
}

/// Maps a service failure to its problem. A campaign-specific failure carries its stable code as
/// `module_code`; a failed guard also names the guard; a stale version names the current one.
pub(crate) fn problem(e: CampaignsError) -> ApiError {
    let code = e.module_code();
    let guard = match &e {
        CampaignsError::GuardFailed { guard } => Some(guard.as_str()),
        _ => None,
    };
    let error = match e {
        CampaignsError::Invalid(errors) => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail(format!("{} field(s) are invalid.", errors.len()))
                .errors(errors),
        ),
        CampaignsError::CurrencyMismatch { pointer } => ApiError::new(
            Problem::new(ErrorCode::ValidationFailed)
                .detail("The amount is not in the company currency.")
                .errors(vec![FieldError::new(
                    &pointer,
                    "currency_mismatch",
                    "Amounts are in the company currency.",
                )]),
        ),
        CampaignsError::VersionConflict { current } => {
            ApiError::from(CampaignsError::VersionConflict { current })
                .with_extension("current_version", current.get())
        }
        CampaignsError::Disabled => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("The Campaigns module is turned off."),
        CampaignsError::CrmUnavailable => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("This needs the CRM, and the CRM plugin is not enabled.")
            .with_extension("reason", "crm_unavailable"),
        CampaignsError::AbUnavailable => ApiError::from_code(ErrorCode::ServiceUnavailable)
            .with_detail("A test link needs the A/B Tests module, which is not enabled.")
            .with_extension("reason", "ab_unavailable"),
        other => ApiError::from(other),
    };
    let error = match guard {
        Some(guard) => error.with_extension("guard", guard),
        None => error,
    };
    match code {
        Some(code) => error.with_extension("module_code", code),
        None => error,
    }
}

/// An entity body with its version as `ETag`. People's names depend on the viewer, so
/// `If-None-Match` never short-circuits it.
pub(crate) fn versioned<T: Serialize>(version: Version, id: Uuid, body: T) -> Versioned<T> {
    Versioned::new(version, body)
        .resource(id)
        .varies_with_access()
}

/// A body of an entity that has no graph id of its own.
pub(crate) fn versioned_plain<T: Serialize>(version: Version, body: T) -> Versioned<T> {
    Versioned::new(version, body).varies_with_access()
}

pub(crate) fn ok<T: Serialize>(v: Versioned<T>) -> Response {
    v.respond(&wrapt_http::IfNoneMatch::default())
}

/// A write that is applied or held: the applied value through `done`, a proposal as `202`.
pub(crate) fn outcome<T>(outcome: WriteOutcome<T>, done: impl FnOnce(T) -> Response) -> Response {
    match outcome {
        WriteOutcome::Applied(v) => done(v),
        WriteOutcome::Proposed(p) => proposed(p),
    }
}

/// The Campaigns routes, mounted at `/api/v1`.
pub(crate) fn routes(service: Service) -> ApiRouter {
    let api = ApiRouter::<Service>::new()
        .merge(campaigns::routes())
        .merge(calendar::routes())
        .merge(portfolio::routes())
        .merge(currency::routes())
        .merge(lifecycle::routes())
        .merge(goals::routes())
        .merge(import::routes())
        .merge(links::routes())
        .merge(partners::routes())
        .merge(spend::routes())
        .merge(tasks::routes())
        .merge(readouts::routes())
        .merge(measurement::routes())
        .merge(leads::routes())
        .merge(attendees::routes())
        .merge(experiment::routes())
        .merge(templates::routes());
    ApiRouter::<Service>::new()
        .nest("/api/v1", api)
        .with_state(service)
}
