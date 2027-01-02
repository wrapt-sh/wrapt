//! The public routes of plugins that are programs of their own. The server has checked the
//! sign-in, the origin and the rate limits before a request arrives here; the plugin gets it with
//! a signed statement of who is calling.

use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::response::{IntoResponse as _, Response};
use axum::routing::any;
use wrapt_core::ErrorCode;
use wrapt_http::ApiError;
use wrapt_plugins::{PluginCall, Plugins, forward_routes};

use super::plugin_sockets::Sockets;
use crate::plugin_gate::UNAVAILABLE;

/// The way to the plugins. Cheap to clone.
#[derive(Clone)]
pub(crate) struct Forward {
    pub(crate) plugins: Plugins,
    /// `None` where the server holds no long connections.
    pub(crate) sockets: Option<Arc<Sockets>>,
}

impl Forward {
    /// The answer of the plugin that owns the request's path; `None` when no installed plugin does.
    pub(crate) async fn answer(&self, request: Request) -> Option<Response> {
        let programs = self.plugins.process_plugins()?;
        if let Some(path) = programs.websocket_at(request.uri().path()) {
            return Some(match &self.sockets {
                _ if !path.enabled => off(),
                None => ApiError::from_code(ErrorCode::ServiceUnavailable).into_response(),
                Some(sockets) => sockets.open(programs, &path.plugin, request).await,
            });
        }
        match forward_routes(programs, request).await {
            PluginCall::NotMine => None,
            PluginCall::Off(_) => Some(off()),
            PluginCall::Answer(response) => Some(response),
        }
    }
}

fn off() -> Response {
    ApiError::from_code(ErrorCode::NotFound)
        .with_detail("This plugin is not enabled")
        .with_extension("module_code", UNAVAILABLE)
        .into_response()
}

/// Every path of the API that the server itself does not know. Not in the OpenAPI document.
pub(crate) fn router(forward: Forward) -> Router {
    Router::new().route(
        "/api/v1/{*rest}",
        any(move |request: Request| async move {
            forward
                .answer(request)
                .await
                .unwrap_or_else(|| ApiError::from_code(ErrorCode::NotFound).into_response())
        }),
    )
}
