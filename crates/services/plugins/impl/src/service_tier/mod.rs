//! The service tier (PL8, ADR-0115 section 2): plugins that run as a separate service. This
//! module holds its state; later tasks add credentials, the service client, webhooks, events,
//! the MCP proxy and `plugin_data` on top of [`repo`].

pub(crate) mod client;
pub(crate) mod credentials;
pub(crate) mod data;
pub(crate) mod events;
pub(crate) mod health;
pub(crate) mod panels;
pub(crate) mod repo;
pub(crate) mod runtime;
pub(crate) mod tool_call;
pub(crate) mod tools;
pub(crate) mod webhooks;

pub use client::{
    ApprovedEndpoint, Method, ServiceCallError, ServiceClient, ServiceRequest, ServiceResponse,
};
pub use events::{
    PLUGIN_EVENT_PUBLISHED, PluginEventPublishedV1, WEBHOOKS_DISABLED, WebhooksDisabledV1,
    module_events, webhook_consumer,
};
pub use health::HealthReport;
pub use runtime::{DeliveryGate, DeliveryHold, ServiceRuntime, WebhookAccess};
pub use tool_call::{KIND as SERVICE_TOOL_CALL_KIND, LatePlugins, service_tool_handler};
pub use webhooks::retry_delay_secs;
