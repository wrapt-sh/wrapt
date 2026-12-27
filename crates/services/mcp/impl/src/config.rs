//! Gateway configuration.

use std::fmt;
use std::sync::Arc;

use wrapt_core::alarm::AgentAlarm;
use wrapt_mcp_api::RunToolGate;

use crate::audit::{McpAuditSink, TracingAudit};

/// The hosts rmcp accepts in the `Host` header when nothing else is configured.
pub const DEFAULT_ALLOWED_HOSTS: &[&str] = &["localhost", "127.0.0.1", "[::1]"];

/// What [`router`](crate::router) needs besides the registry.
#[derive(Clone)]
pub struct McpConfig {
    /// Hostnames or `host:port` authorities rmcp accepts in `Host` (DNS-rebinding defence). The
    /// composition root adds the public and sandbox hosts.
    pub allowed_hosts: Vec<String>,
    /// Where call records go; the default logs them.
    pub audit: Arc<dyn McpAuditSink>,
    /// Receives `WriteRateLimited` when the agent write charge refuses a write (ADR-0057 control
    /// 14). `None` raises nothing.
    pub alarm: Option<Arc<dyn AgentAlarm>>,
    /// The hook for tool calls of sandbox loop runs (AG6d D13). `None` changes nothing.
    pub run_gate: Option<Arc<dyn RunToolGate>>,
    /// Resolves a slug an agent bound to a project names (ADR-0112): the same project passes, any
    /// other is `project.mismatch`. Without it only an id can match.
    pub projects: Option<Arc<dyn crate::projects::ProjectsInfo>>,
}

impl McpConfig {
    /// Starts a configuration with the defaults.
    #[must_use]
    pub fn builder() -> McpConfigBuilder {
        McpConfigBuilder {
            config: Self::default(),
        }
    }
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            allowed_hosts: DEFAULT_ALLOWED_HOSTS
                .iter()
                .map(|h| (*h).to_owned())
                .collect(),
            audit: Arc::new(TracingAudit),
            alarm: None,
            run_gate: None,
            projects: None,
        }
    }
}

impl fmt::Debug for McpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("McpConfig")
            .field("allowed_hosts", &self.allowed_hosts)
            .field("alarm", &self.alarm.is_some())
            .field("run_gate", &self.run_gate.is_some())
            .finish_non_exhaustive()
    }
}

/// Builds an [`McpConfig`].
#[derive(Debug, Clone)]
pub struct McpConfigBuilder {
    config: McpConfig,
}

impl McpConfigBuilder {
    /// Replaces the allowed hosts.
    #[must_use]
    pub fn allowed_hosts<I, S>(mut self, hosts: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.config.allowed_hosts = hosts.into_iter().map(Into::into).collect();
        self
    }

    /// Replaces the audit sink.
    #[must_use]
    pub fn audit(mut self, audit: Arc<dyn McpAuditSink>) -> Self {
        self.config.audit = audit;
        self
    }

    /// Sets the hook the agent write charge raises `WriteRateLimited` on.
    #[must_use]
    pub fn alarm(mut self, alarm: Arc<dyn AgentAlarm>) -> Self {
        self.config.alarm = Some(alarm);
        self
    }

    /// Sets the run-aware hook for sandbox loop runs.
    #[must_use]
    pub fn run_gate(mut self, gate: Arc<dyn RunToolGate>) -> Self {
        self.config.run_gate = Some(gate);
        self
    }

    /// Sets the projects lookup that compares the `project` an agent names with its grant's.
    #[must_use]
    pub fn projects(mut self, projects: Arc<dyn crate::projects::ProjectsInfo>) -> Self {
        self.config.projects = Some(projects);
        self
    }

    /// The configuration.
    #[must_use]
    pub fn build(self) -> McpConfig {
        self.config
    }
}
