//! The demo dataset (OS6f): what each module holds, apply and remove.
//!
//! Admin human principals only; the two changes also need a recent sign-in (step-up). Each change
//! writes one audit event carrying counts only.
use axum::extract::State;
use serde::Serialize;
use serde_json::json;
use utoipa::ToSchema;
use utoipa_axum::routes;
use wrapt_authz::{require_admin, require_step_up};
use wrapt_core::{Actor, ErrorCode, Problem};
use wrapt_db::Tx;
use wrapt_http::{ApiError, Ctx, Json};

use crate::Platform;
use crate::demo::{self, DemoModuleReport, DemoModuleStatus};

pub(super) fn routes(platform: Platform) -> wrapt_http::ApiRouter {
    let api = wrapt_http::ApiRouter::<Platform>::new()
        .routes(routes!(admin_demo_status))
        .routes(routes!(admin_demo_apply))
        .routes(routes!(admin_demo_remove));
    wrapt_http::ApiRouter::new()
        .nest("/api/v1", api)
        .with_state(platform)
}

#[derive(Serialize, ToSchema)]
struct DemoStatus {
    /// Every module with a demo, in apply order.
    modules: Vec<DemoModuleStatus>,
}

#[derive(Serialize, ToSchema)]
struct DemoReport {
    /// What each module did, in the order it ran (remove runs in reverse).
    modules: Vec<DemoModuleReport>,
}

#[utoipa::path(get,path="/admin/demo",operation_id="admin_demo_status",tag="admin", responses((status=200,description="Per module: whether it is enabled and how many demo tags it holds",body=DemoStatus),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access required",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_demo_status(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<DemoStatus>, ApiError> {
    require_admin(cx.principal())?;
    let acting = acting(&platform, &cx)?;
    Ok(Json(DemoStatus {
        modules: demo::status(&platform, &acting).await,
    }))
}

#[utoipa::path(post,path="/admin/demo:apply",operation_id="admin_demo_apply",tag="admin", responses((status=200,description="What each enabled module created; one that failed or is not enabled is reported, not an error",body=DemoReport),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_demo_apply(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<DemoReport>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let acting = acting(&platform, &cx)?;
    let modules = demo::apply(&platform, &acting).await;
    let created: u32 = modules.iter().map(|m| m.created).sum();
    let failed = modules.iter().filter(|m| m.error.is_some()).count();
    audit(
        &platform,
        &cx,
        "demo.applied",
        json!({"created": created, "failed": failed}),
    )
    .await?;
    Ok(Json(DemoReport { modules }))
}

#[utoipa::path(post,path="/admin/demo:remove",operation_id="admin_demo_remove",tag="admin", responses((status=200,description="What each enabled module removed and kept (records a person edited are kept)",body=DemoReport),
(status=401,description="Sign-in required",body=Problem,content_type="application/problem+json"),
(status=403,description="Admin access or recent sign-in required",body=Problem,content_type="application/problem+json"),
(status=503,description="Maintenance",body=Problem,content_type="application/problem+json")))]
async fn admin_demo_remove(
    State(platform): State<Platform>,
    cx: Ctx,
) -> Result<Json<DemoReport>, ApiError> {
    require_admin(cx.principal())?;
    require_step_up(cx.principal(), cx.now())?;
    let acting = acting(&platform, &cx)?;
    let modules = demo::remove(&platform, &acting).await;
    let removed: u32 = modules.iter().map(|m| m.removed).sum();
    let kept: u32 = modules.iter().map(|m| m.kept).sum();
    let failed = modules.iter().filter(|m| m.error.is_some()).count();
    audit(
        &platform,
        &cx,
        "demo.removed",
        json!({"removed": removed, "kept": kept, "failed": failed}),
    )
    .await?;
    Ok(Json(DemoReport { modules }))
}

/// The request's context with its projects restricted to the first one (demo records live there).
fn acting(platform: &Platform, cx: &Ctx) -> Result<wrapt_core::Ctx, ApiError> {
    let principal = demo::in_first_project(platform, cx.principal().clone());
    let actor: Actor = cx.actor().clone();
    wrapt_core::Ctx::builder(actor, principal, platform.clock.clone())
        .request_id(cx.request_id())
        .correlation_id(cx.correlation_id())
        .build()
        .map_err(|_| ApiError::from_code(ErrorCode::Internal))
}

/// One audit event for the change, in its own transaction after the modules' work.
async fn audit(
    platform: &Platform,
    cx: &Ctx,
    action: &str,
    details: serde_json::Value,
) -> Result<(), ApiError> {
    let mut tx = Tx::begin(&platform.db, wrapt_events::AUDIT_SCHEMA, cx).await?;
    super::audit_change(&mut tx, cx, action, details).await?;
    tx.commit().await?;
    Ok(())
}
