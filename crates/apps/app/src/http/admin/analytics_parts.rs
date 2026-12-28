//! Which server parts of the analytics plugins this installation has (ADR-0133 section 6). The
//! setups of Revenue, Web, Product and the CRM read it, so it belongs to no plugin and answers
//! whichever of them is on.
use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use serde::Serialize;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_authz::require_admin;
use wrapt_clickhouse::ClickHouse;
use wrapt_core::Problem;
use wrapt_http::{ApiError, Ctx, Json};
use wrapt_revenue::{DbtRunner, RunnerError};

/// How long a part may take to answer before it counts as unreachable.
const PATIENCE: Duration = Duration::from_secs(5);

#[derive(Clone)]
struct Deps {
    clickhouse: Option<ClickHouse>,
    runner: Arc<dyn DbtRunner>,
}

pub(super) fn routes(platform: &crate::Platform) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Deps>::new().routes(routes!(analytics_parts));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(Deps {
            clickhouse: platform.clickhouse.clone(),
            runner: crate::modules::revenue::dbt_runner(platform),
        })
}

/// One part of the installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, ToSchema)]
#[serde(rename_all = "snake_case")]
enum PartState {
    /// It is there and answers.
    Ready,
    /// The installation does not have it.
    Missing,
    /// It is set up and does not answer.
    Unreachable,
}

/// The server parts of the analytics plugins.
#[derive(Debug, Serialize, ToSchema)]
struct AnalyticsParts {
    /// The analytics store (ClickHouse).
    store: PartState,
    /// The service that calculates revenue.
    revenue: PartState,
}

async fn store(clickhouse: Option<&ClickHouse>) -> PartState {
    let Some(clickhouse) = clickhouse else {
        return PartState::Missing;
    };
    match tokio::time::timeout(PATIENCE, clickhouse.ping()).await {
        Ok(Ok(())) => PartState::Ready,
        _ => PartState::Unreachable,
    }
}

async fn revenue(runner: &dyn DbtRunner) -> PartState {
    match tokio::time::timeout(PATIENCE, runner.check()).await {
        Ok(Ok(())) => PartState::Ready,
        Ok(Err(RunnerError::Unavailable)) => PartState::Missing,
        _ => PartState::Unreachable,
    }
}

/// Which server parts the analytics plugins have here. Administrators only.
#[utoipa::path(get,path="/analytics/parts",operation_id="analytics_parts",tag="analytics",
    responses((status=200,description="The parts and their state",body=AnalyticsParts),
    (status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
    (status=403,description="Admin access required",body=Problem,content_type="application/problem+json")))]
async fn analytics_parts(State(s): State<Deps>, cx: Ctx) -> Result<Json<AnalyticsParts>, ApiError> {
    require_admin(cx.principal())?;
    let (store, revenue) = tokio::join!(store(s.clickhouse.as_ref()), revenue(s.runner.as_ref()));
    Ok(Json(AnalyticsParts { store, revenue }))
}
