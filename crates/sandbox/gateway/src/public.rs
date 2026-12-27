//! Public listener: preview hosts dispatch before console/SSH/health path routing.

use crate::GatewayState;
use axum::{
    Json, Router,
    extract::{Request, State},
    middleware::{self, Next},
    response::Response,
    routing::get,
};
use serde::Serialize;
use std::sync::Arc;
use wrapt_console_api::preview::PreviewHost;

/// Builds the public router with console, SSH and tunnel health.
pub fn router(state: Arc<GatewayState>) -> Router {
    Router::new()
        .route("/healthz", get(health))
        .route("/console", get(crate::browser::console))
        .route("/ssh", get(crate::browser::ssh))
        .with_state(state.clone())
        .layer(middleware::from_fn_with_state(state, host_route))
}

async fn host_route(
    State(state): State<Arc<GatewayState>>,
    request: Request,
    next: Next,
) -> Response {
    let host = request
        .headers()
        .get(http::header::HOST)
        .and_then(|h| h.to_str().ok())
        .and_then(|host| PreviewHost::parse(host, &state.settings.preview_domain));
    if let Some(host) = host {
        crate::preview::handle(state, host, request).await
    } else {
        next.run(request).await
    }
}

#[derive(Serialize)]
struct Health {
    status: &'static str,
    tunnels: usize,
}
async fn health(State(state): State<Arc<GatewayState>>) -> Json<Health> {
    Json(Health {
        status: "ok",
        tunnels: state.tunnels.len(),
    })
}
