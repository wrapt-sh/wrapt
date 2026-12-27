//! The planner, manual results, import, decisions and alert acknowledgement (plan D12, D17, D22,
//! D23): `POST /ab:plan`, `PATCH /ab/{key}/manual-results`, `POST /ab:import`,
//! `POST /ab/{key}:decide|iterate`, `POST /ab/{key}/alerts/{id}:acknowledge`,
//! `GET /ab/{key}/results` and `POST /ab/{key}:refresh` (D15, D21).

use axum::extract::{Path, Query, State};
use axum::response::Response;
use serde::Deserialize;
use utoipa_axum::routes;
use wrapt_ab_api::{
    AcknowledgeAlert, Alert, AlertId, DecideExperiment, DecideResult, Experiment, ExperimentHealth,
    ExperimentResults, ImportCsv, ImportReport, IterateExperiment, ManualResults, PlanResult,
    PlanSample, ResultSnapshot,
};
use wrapt_http::{ApiError, ApiRouter, Ctx, IfMatch, Json, precondition};

use super::{body, ok, problem, versioned};
use crate::service::Service;

body!(PlanBody, PlanSample);
body!(ManualBody, ManualResults);
body!(DecideBody, DecideExperiment);
body!(IterateBody, IterateExperiment);
body!(AckBody, AcknowledgeAlert);
body!(ImportBody, ImportCsv);

/// The query of `POST /ab:import`.
#[derive(Debug, Deserialize)]
struct ImportParams {
    #[serde(default)]
    commit: bool,
}

/// The power calculator: units per arm, duration in whole weeks and the detectable lift. With
/// `experiment` the plan is written to that draft.
#[utoipa::path(post, path = "/ab:plan", operation_id = "ab_plan", tag = "ab",
    params(("If-Match" = Option<String>, Header)),
    request_body = PlanBody,
    responses((status = 200, description = "The plan", body = PlanResult)))]
async fn plan(
    State(s): State<Service>,
    cx: Ctx,
    if_match: IfMatch,
    Json(body): Json<PlanBody>,
) -> Result<Json<PlanResult>, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    Box::pin(s.plan_sample(&cx, body.0, expected))
        .await
        .map(Json)
        .map_err(problem)
}

/// Stores hand-entered results as a `manual` snapshot (stopped experiments, and experiments in
/// manual-results mode).
#[utoipa::path(patch, path = "/ab/{key}/manual-results", operation_id = "ab_manual_results", tag = "ab",
    params(("key" = String, Path), ("Idempotency-Key" = Option<String>, Header)),
    request_body = ManualBody,
    responses((status = 200, description = "The snapshot", body = ResultSnapshot)))]
async fn manual_results(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<ManualBody>,
) -> Result<Json<ResultSnapshot>, ApiError> {
    s.put_manual_results(&cx, &key, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

/// Imports experiments from CSV (`title, task_key, hypothesis, metric, variants, units_A,
/// conv_A, units_B, conv_B, start, end, decision, rationale`). A dry run is the default and
/// writes nothing; `?commit=true` writes when every row is clean.
#[utoipa::path(post, path = "/ab:import", operation_id = "ab_import", tag = "ab",
    params(("commit" = Option<bool>, Query, description = "Write the rows; the default is a dry run.")),
    request_body = ImportBody,
    responses((status = 200, description = "The per-row report", body = ImportReport)))]
async fn import(
    State(s): State<Service>,
    cx: Ctx,
    Query(params): Query<ImportParams>,
    Json(body): Json<ImportBody>,
) -> Result<Json<ImportReport>, ApiError> {
    s.import_csv(&cx, &body.0.csv, params.commit)
        .await
        .map(Json)
        .map_err(problem)
}

/// Records the decision of a stopped experiment (a running one is stopped first) and creates the
/// follow-up tasks. People only; agents propose through `ab.propose_change`.
#[utoipa::path(post, path = "/ab/{key}:decide", operation_id = "ab_decide", tag = "ab",
    params(("key" = String, Path), ("If-Match" = Option<String>, Header)),
    request_body = DecideBody,
    responses((status = 200, description = "The decision and the experiment", body = DecideResult, headers(("ETag" = String)))))]
async fn decide(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    if_match: IfMatch,
    Json(body): Json<DecideBody>,
) -> Result<Response, ApiError> {
    let expected = precondition(&if_match, None)?.expected();
    let done = s
        .decide_experiment(&cx, &key, body.0, expected)
        .await
        .map_err(problem)?;
    Ok(ok(versioned(
        done.experiment.version,
        done.experiment.id.as_uuid(),
        done,
    )))
}

/// A new draft prefilled from a decided experiment: same origin task, an `iterates` link.
#[utoipa::path(post, path = "/ab/{key}:iterate", operation_id = "ab_iterate", tag = "ab",
    params(("key" = String, Path)),
    request_body = IterateBody,
    responses((status = 201, description = "The new draft", body = Experiment, headers(("Location" = String), ("ETag" = String)))))]
async fn iterate(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(body): Json<IterateBody>,
) -> Result<Response, ApiError> {
    let e = s
        .iterate_experiment(&cx, &key, body.0)
        .await
        .map_err(problem)?;
    let location = format!("/api/v1/ab/{}", e.key);
    Ok(versioned(e.version, e.id.as_uuid(), e).created(location))
}

/// Acknowledges an open alert; sample ratio mismatch and guardrail alerts need a reason.
#[utoipa::path(post, path = "/ab/{key}/alerts/{id}:acknowledge", operation_id = "ab_alert_acknowledge", tag = "ab",
    params(("key" = String, Path), ("id" = String, Path, description = "The alert id.")),
    request_body = AckBody,
    responses((status = 200, description = "The resolved alert", body = Alert)))]
async fn acknowledge(
    State(s): State<Service>,
    cx: Ctx,
    Path((key, id)): Path<(String, String)>,
    Json(body): Json<AckBody>,
) -> Result<Json<Alert>, ApiError> {
    let alert = id
        .parse::<uuid::Uuid>()
        .map(AlertId::from_uuid)
        .map_err(|_| problem(wrapt_ab_api::AbError::NotFound))?;
    s.ack_alert(&cx, &key, alert, body.0)
        .await
        .map(Json)
        .map_err(problem)
}

/// The results page: the latest snapshot per metric, the health, alerts and the exposure series.
/// A person's read marks the snapshots viewed.
#[utoipa::path(get, path = "/ab/{key}/results", operation_id = "ab_results", tag = "ab",
    params(("key" = String, Path)),
    responses((status = 200, description = "The results page", body = ExperimentResults)))]
async fn results(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<ExperimentResults>, ApiError> {
    s.read_results(&cx, &key).await.map(Json).map_err(problem)
}

/// Runs the health check now; at most once per 10 minutes per experiment (`429` otherwise).
#[utoipa::path(post, path = "/ab/{key}:refresh", operation_id = "ab_refresh", tag = "ab",
    params(("key" = String, Path)),
    responses((status = 200, description = "The health just computed", body = ExperimentHealth)))]
async fn refresh(
    State(s): State<Service>,
    cx: Ctx,
    Path(key): Path<String>,
) -> Result<Json<ExperimentHealth>, ApiError> {
    s.refresh_now(&cx, &key).await.map(Json).map_err(problem)
}

pub(crate) fn routes() -> ApiRouter<Service> {
    ApiRouter::<Service>::new()
        .routes(routes!(plan))
        .routes(routes!(manual_results))
        .routes(routes!(import))
        .routes(routes!(decide))
        .routes(routes!(iterate))
        .routes(routes!(acknowledge))
        .routes(routes!(results))
        .routes(routes!(refresh))
}
