//! The router and the rmcp handler (plan D11).

use std::sync::Arc;

use axum::Router;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::routing::post_service;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, Implementation, ListToolsResult,
    PaginatedRequestParams, ServerCapabilities, ServerConfig, Tool,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use wrapt_http::{Authentication, HttpContext};

use crate::audit::McpAuditSink;
use wrapt_core::alarm::AgentAlarm;

use crate::call::{self, Caller};
use crate::config::McpConfig;
use crate::guard::guard;
use crate::instructions;
use crate::list::{self, definition};
use crate::registry::ToolRegistry;

/// The rmcp handler: stateless, one clone per request.
#[derive(Clone)]
struct Gateway {
    registry: Arc<ToolRegistry>,
    audit: Arc<dyn McpAuditSink>,
    alarm: Option<Arc<dyn AgentAlarm>>,
    run_gate: Option<Arc<dyn wrapt_mcp_api::RunToolGate>>,
    projects: Option<Arc<dyn crate::projects::ProjectsInfo>>,
}

impl Gateway {
    /// The caller from the request parts that rmcp injects. The guard has run, so a missing
    /// authentication here is a wiring fault, never a client error.
    async fn caller(context: &RequestContext<RoleServer>) -> Result<Caller, McpError> {
        let fault = || McpError::internal_error("internal error", None);
        let parts = context.extensions.get::<Parts>().ok_or_else(fault)?;
        let Some(Authentication::Authenticated(who)) = parts.extensions.get::<Authentication>()
        else {
            return Err(fault());
        };
        let http = parts
            .extensions
            .get::<Arc<HttpContext>>()
            .cloned()
            .ok_or_else(fault)?;
        let mut clone = parts.clone();
        let cx = wrapt_http::Ctx::from_request_parts(&mut clone, &())
            .await
            .map_err(|_| fault())?
            .0;
        Ok(Caller {
            cx,
            who: who.clone(),
            http,
        })
    }
}

impl ServerHandler for Gateway {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("wrapt", env!("CARGO_PKG_VERSION")))
            .with_instructions(instructions::text(self.registry.leaves_plugins_out()))
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.registry
            .get(name)
            .filter(|t| self.registry.is_enabled(t))
            .map(|t| definition(t, None))
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, McpError> {
        let caller = Self::caller(&context).await?;
        Ok(list::list(&self.registry, &caller.cx).await)
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        let caller = Self::caller(&context).await?;
        call::call(
            &self.registry,
            self.audit.as_ref(),
            self.alarm.as_deref(),
            self.run_gate.as_deref(),
            self.projects.as_deref(),
            caller,
            &request.name,
            request.arguments,
        )
        .await
        .map(Into::into)
    }
}

/// The router that serves `POST /mcp` (stateless Streamable HTTP over `registry`); `GET` and
/// `DELETE` answer `405`.
///
/// The composition root merges it before `wrapt_http::layers::apply`, so every request goes
/// through KR7's authentication, limits, request ids and problems; this router adds the guard
/// (credentials, principal kind, `Accept`) in front of rmcp.
pub fn router(registry: Arc<ToolRegistry>, config: McpConfig) -> Router {
    let gateway = Gateway {
        registry,
        audit: config.audit,
        alarm: config.alarm,
        run_gate: config.run_gate,
        projects: config.projects,
    };
    let service = StreamableHttpService::new(
        move || Ok(gateway.clone()),
        Arc::new(NeverSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_allowed_hosts(config.allowed_hosts),
    );
    Router::new()
        .route("/mcp", post_service(service))
        .layer(axum::middleware::from_fn(guard))
}
