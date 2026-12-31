//! What people and agents reach: the public routes and the agent tool.

use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use garde::Validate;
use serde::{Deserialize, Serialize};
use utoipa::ToSchema;
use utoipa_axum::routes;
use uuid::Uuid;
use wrapt_core::error::HasErrorCode as _;
use wrapt_http::{ApiError, ApiRouter, Ctx, Json, ResponseResources};
use wrapt_mcp_api::{Access, ToolError, ToolOutput, ToolSpec, Toolset};

use crate::counters::{Counter, Counters};

/// The counters.
#[derive(Debug, Serialize, ToSchema, schemars::JsonSchema)]
struct CounterList {
    /// Oldest first.
    items: Vec<Counter>,
}

/// A new counter.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct NewCounter {
    /// What it counts.
    #[garde(length(chars, min = 1, max = 200))]
    name: String,
    /// The project it belongs to.
    #[garde(skip)]
    #[serde(default)]
    project_id: Option<Uuid>,
}

/// How much to add.
#[derive(Debug, Deserialize, Validate, ToSchema)]
#[serde(deny_unknown_fields)]
struct Amount {
    /// The number; less than zero takes away.
    #[garde(range(min = -1000, max = 1000))]
    amount: i64,
}

/// Every counter the caller may see.
#[utoipa::path(get, path = "/counters", operation_id = "counters_list", tag = "counters",
    responses((status = 200, description = "The counters", body = CounterList)))]
async fn list(State(counters): State<Counters>, cx: Ctx) -> Result<Json<CounterList>, ApiError> {
    let items = counters.list(&cx).await?;
    Ok(Json(CounterList { items }))
}

/// Creates a counter.
#[utoipa::path(post, path = "/counters", operation_id = "counters_create", tag = "counters",
    request_body = NewCounter,
    responses((status = 201, description = "The new counter", body = Counter)))]
async fn create(
    State(counters): State<Counters>,
    cx: Ctx,
    Json(new): Json<NewCounter>,
) -> Result<(StatusCode, Extension<ResponseResources>, Json<Counter>), ApiError> {
    let (id, counter) = counters.create(&cx, &new.name, new.project_id).await?;
    // The same request a second time gets this answer again, if the caller may still read it.
    let about = Extension(ResponseResources(vec![id]));
    Ok((StatusCode::CREATED, about, Json(counter)))
}

/// Adds to a counter, a moment later.
#[utoipa::path(post, path = "/counters/{key}:add", operation_id = "counters_add", tag = "counters",
    params(("key" = String, Path, description = "The key, such as CNT-3.")),
    request_body = Amount,
    responses((status = 202, description = "It will be added")))]
async fn add(
    State(counters): State<Counters>,
    cx: Ctx,
    Path(key): Path<String>,
    Json(input): Json<Amount>,
) -> Result<StatusCode, ApiError> {
    counters.add_later(&cx, &key, input.amount).await?;
    Ok(StatusCode::ACCEPTED)
}

pub(crate) fn router(counters: Counters) -> ApiRouter {
    ApiRouter::new().nest(
        "/api/v1",
        ApiRouter::new()
            .routes(routes!(list, create))
            .routes(routes!(add))
            .with_state(counters),
    )
}

/// `counters.list`. What it may do and who may call it stands in the manifest.
pub(crate) fn list_tool(counters: Counters) -> ToolSpec {
    ToolSpec {
        name: "counters.list",
        title: "List counters",
        description: "counters, count, number. Every counter with its key and its number.",
        toolset: Toolset::Core,
        access: Access::Read,
        scopes: &["counters:read"],
        data_classes: &[],
        external_channel: false,
        untrusted_output: false,
        input: || schemars::json_schema!({"type": "object", "properties": {}}),
        output: || schemars::schema_for!(CounterList),
        always_load: false,
        expensive: false,
        run_scoped: false,
        handler: Arc::new(move |call| {
            let counters = counters.clone();
            Box::pin(async move {
                let items = counters
                    .list(&call.cx)
                    .await
                    .map_err(|e| ToolError::new(e.error_code(), e.to_string()))?;
                Ok(ToolOutput::ok(serde_json::json!({ "items": items })))
            })
        }),
    }
}
