//! The public routes of plugins that are programs of their own. The server has checked the
//! sign-in, the origin and the rate limits before a request arrives here; the plugin gets it with
//! a signed statement of who is calling.

use axum::Router;
use axum::extract::Request;
use axum::response::{IntoResponse as _, Response};
use axum::routing::any;
use wrapt_core::ErrorCode;
use wrapt_http::ApiError;
use wrapt_plugins::{PluginCall, Plugins, forward_routes};

use crate::plugin_gate::UNAVAILABLE;

/// The answer of the plugin that owns the request's path; `None` when no installed plugin does.
pub(crate) async fn forward(plugins: &Plugins, request: Request) -> Option<Response> {
    let programs = plugins.process_plugins()?;
    match forward_routes(programs, request).await {
        PluginCall::NotMine => None,
        PluginCall::Off(_) => Some(
            ApiError::from_code(ErrorCode::NotFound)
                .with_detail("This plugin is not enabled")
                .with_extension("module_code", UNAVAILABLE)
                .into_response(),
        ),
        PluginCall::Answer(response) => Some(response),
    }
}

/// Every path of the API that the server itself does not know. Not in the OpenAPI document.
pub(crate) fn router(plugins: Plugins) -> Router {
    Router::new().route(
        "/api/v1/{*rest}",
        any(move |request: Request| async move {
            forward(&plugins, request)
                .await
                .unwrap_or_else(|| ApiError::from_code(ErrorCode::NotFound).into_response())
        }),
    )
}
