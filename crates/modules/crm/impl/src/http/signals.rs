//! Signals over HTTP (CC5 D6, D8, D9, D11): the Signals list and its count, acknowledging and
//! following up, the Revenue panel of a company, and the administrator's rule settings.
//! Authorization and checks live in the service; a bad rule parameter answers `422` with a JSON
//! pointer under `/params`.

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::Response,
};
use serde::Deserialize;
use utoipa::IntoParams;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_crm_api::{
    AccountLink, CompanyRevenue, FollowUpSignal, LinkAccount, PatchSignalRule, Signal, SignalCount,
    SignalModule, SignalPage, SignalQuery, SignalRule, SignalRuleKey, SignalState,
};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, ProjectParam, precondition};

use super::{body, failure, ok, versioned};
use crate::service::Service;

body!(PatchSignalRuleBody, PatchSignalRule);
body!(FollowUpSignalBody, FollowUpSignal);
body!(LinkAccountBody, LinkAccount);

/// Filters and paging of the Signals list.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct SignalsParams {
    /// The project (ADR-0112), read by the `project` extractor.
    #[param(ignore)]
    #[allow(dead_code)]
    project: Option<String>,
    /// `new` (the default) or `all`.
    #[param(inline)]
    state: Option<SignalState>,
    /// One company, `C-n`.
    company: Option<String>,
    /// One source: `web`, `product`, `revenue` or `ab`.
    #[param(inline)]
    source: Option<SignalModule>,
    /// Only companies owned by this user: a user id or `@me`.
    owner: Option<String>,
    /// The opaque continuation of the previous page.
    cursor: Option<String>,
    /// The page size, 1 to 200 (default 50).
    limit: Option<u32>,
}

/// The state parameter of the count.
#[derive(Debug, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct CountParams {
    /// The project (ADR-0112), read by the `project` extractor.
    #[param(ignore)]
    #[allow(dead_code)]
    project: Option<String>,
    /// `new` (the default) or `all`.
    #[param(inline)]
    state: Option<SignalState>,
    /// Only companies owned by this user: a user id or `@me`.
    owner: Option<String>,
}

/// Signals of the companies the caller may read, newest first, with the number it may not read.
#[utoipa::path(get, path = "/crm/signals", operation_id = "crm_signals_list", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see."), SignalsParams),
    responses((status = 200, description = "A page of signals", body = SignalPage)))]
async fn list_signals(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(p): Query<SignalsParams>,
) -> Result<Json<SignalPage>, ApiError> {
    let s = s.in_project(project.0);
    let query = SignalQuery {
        state: p.state,
        company: p.company,
        source: p.source,
        owner: p.owner,
        cursor: p.cursor,
        limit: p.limit,
    };
    s.list_signals(&cx, query).await.map(Json).map_err(failure)
}

/// The number of signals the caller may read in a state, for the tab badge.
#[utoipa::path(get, path = "/crm/signals:count", operation_id = "crm_signals_count", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off; `all` lists every project the caller can see."), CountParams),
    responses((status = 200, description = "Count", body = SignalCount)))]
async fn count_signals(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Query(p): Query<CountParams>,
) -> Result<Json<SignalCount>, ApiError> {
    let s = s.in_project(project.0);
    s.count_signals_in(&cx, p.state.unwrap_or(SignalState::New), p.owner)
        .await
        .map(|count| Json(SignalCount { count }))
        .map_err(failure)
}

/// Acknowledges a signal; a second call returns the stored acknowledgement.
#[utoipa::path(post, path = "/crm/signals/{id}:acknowledge", operation_id = "crm_signals_acknowledge", tag = "crm",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 200, description = "The signal", body = Signal)))]
async fn acknowledge(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
) -> Result<Json<Signal>, ApiError> {
    s.acknowledge_signal_in(&cx, id)
        .await
        .map(Json)
        .map_err(failure)
}

/// Sets the next action of the company's open deal, then acknowledges the signal. `409` without
/// an open deal; a retried `request_id` creates one task.
#[utoipa::path(post, path = "/crm/signals/{id}:followUp", operation_id = "crm_signals_follow_up", tag = "crm",
    params(("id" = Uuid, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = FollowUpSignalBody,
    responses((status = 200, description = "The signal", body = Signal)))]
async fn follow_up(
    State(s): State<Service>,
    cx: Ctx,
    Path(id): Path<Uuid>,
    Json(body): Json<FollowUpSignalBody>,
) -> Result<Json<Signal>, ApiError> {
    s.follow_up_signal_in(&cx, id, body.0)
        .await
        .map(Json)
        .map_err(failure)
}

/// The Revenue panel of a company: absent, hidden from the caller, or shown.
#[utoipa::path(get, path = "/companies/{key}/revenue", operation_id = "companies_revenue", tag = "crm",
    params(("key" = String, Path)),
    responses((status = 200, description = "The panel", body = CompanyRevenue)))]
async fn revenue(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<CompanyRevenue>, ApiError> {
    s.company_revenue_in(&cx, &key)
        .await
        .map(Json)
        .map_err(failure)
}

/// The product accounts linked to a company, and those unlinked by hand.
#[utoipa::path(get, path = "/companies/{key}/accounts", operation_id = "companies_accounts_list", tag = "crm",
    params(("key" = String, Path)),
    responses((status = 200, description = "Accounts", body = Vec<AccountLink>)))]
async fn accounts_list(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<Vec<AccountLink>>, ApiError> {
    s.company_accounts_in(&cx, &key)
        .await
        .map(Json)
        .map_err(failure)
}

/// Links a product account to the company by hand; it moves the account when it was linked
/// elsewhere, and automatic linking never undoes it.
#[utoipa::path(post, path = "/companies/{key}/accounts", operation_id = "companies_accounts_link", tag = "crm",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = LinkAccountBody,
    responses((status = 200, description = "The link", body = AccountLink)))]
async fn accounts_link(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<LinkAccountBody>,
) -> Result<Json<AccountLink>, ApiError> {
    s.link_account_in(&cx, &key, body.0)
        .await
        .map(Json)
        .map_err(failure)
}

/// Unlinks a product account from the company by hand; automatic linking does not bring it back.
#[utoipa::path(delete, path = "/companies/{key}/accounts/{account_ref}", operation_id = "companies_accounts_unlink", tag = "crm",
    params(("key" = String, Path), ("account_ref" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    responses((status = 204, description = "Unlinked")))]
async fn accounts_unlink(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, account_ref)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    s.unlink_account_in(&cx, &key, &account_ref)
        .await
        .map(|()| StatusCode::NO_CONTENT)
        .map_err(failure)
}

/// Lists the signal rules and their settings (administrators).
#[utoipa::path(get, path = "/crm/signal-rules", operation_id = "crm_signal_rules_list", tag = "crm",
    params(("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off.")),
    responses((status = 200, description = "Rules", body = Vec<SignalRule>)))]
pub(crate) async fn list(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
) -> Result<Json<Vec<SignalRule>>, ApiError> {
    s.in_project(project.0)
        .list_signal_rules(&cx)
        .await
        .map(Json)
        .map_err(failure)
}

/// Changes one rule's switch, parameters or cooldown (administrators; audited).
#[utoipa::path(patch, path = "/crm/signal-rules/{key}", operation_id = "crm_signal_rules_update", tag = "crm",
    params(("key" = SignalRuleKey, Path), ("project" = Option<String>, Query, description = "The project, a slug or id. Optional while the caller has one project or isolation is off."), ("If-Match" = Option<String>, Header), ("Idempotency-Key" = Option<String>, Header)),
    request_body = PatchSignalRuleBody,
    responses((status = 200, description = "Rule", body = SignalRule, headers(("ETag" = String)))))]
pub(crate) async fn update(
    State(s): State<Service>,
    cx: Ctx,
    project: ProjectParam,
    Path(key): Path<SignalRuleKey>,
    if_match: IfMatch,
    Json(body): Json<PatchSignalRuleBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let rule = s
        .in_project(project.0)
        .patch_signal_rule(&cx, key, body.0, expected)
        .await
        .map_err(failure)?;
    Ok(ok(versioned(rule.version, uuid::Uuid::nil(), rule)))
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(list))
        .routes(routes!(update))
        .routes(routes!(list_signals))
        .routes(routes!(count_signals))
        .routes(routes!(acknowledge))
        .routes(routes!(follow_up))
        .routes(routes!(revenue))
        .routes(routes!(accounts_list, accounts_link))
        .routes(routes!(accounts_unlink))
}
