//! Plugin events (PL8 D5) and the registrations the service tier makes in the events registry.
//!
//! The events registry is static, so a plugin's own event types cannot be registered. A plugin
//! publishes through one core type, [`PLUGIN_EVENT_PUBLISHED`], with the plugin's type in the
//! payload; other plugins consume it through `events_consume` entries that name the plugin's type
//! (webhook matching reads the payload type, see `webhooks`). The event is public by design and
//! its payload is untrusted content: it is delivered as data, never acted on by core.

use std::sync::Arc;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;
use wrapt_core::refs::{ExternalRef, Ref};
use wrapt_core::{Ctx, FieldError};
use wrapt_db::Tx;
use wrapt_events::{
    AclSnapshot, ConsumerSpec, Emitter, EventDraft, EventFilter, EventHandler, EventSpec,
    HandlerCtx, HandlerError, ModuleEvents, Subject,
};
use wrapt_plugins_api::{PluginsError, PublishEventRequest, PublishedEvent};

use crate::SCHEMA;
use crate::error::{internal, sqlx_err};
use crate::repo;
use crate::service::{Plugins, gate};
use crate::service_tier::repo as tier_repo;

/// The core event type every plugin event is published as.
pub const PLUGIN_EVENT_PUBLISHED: &str = "plugins.plugin_event.published";
/// Emitted when a plugin's webhook subscription is turned off after 24 hours of failures; the
/// shell's Inbox describer turns it into an item for the installing admin.
pub const WEBHOOKS_DISABLED: &str = "plugins.plugin.webhooks_disabled";
/// The name of the built-in consumer that queues webhook deliveries.
pub const WEBHOOK_CONSUMER: &str = "plugins.webhooks";

/// The largest `data` a plugin may publish.
pub const MAX_DATA_BYTES: usize = 64 * 1024;
const MAX_SUBJECT_CHARS: usize = 200;

/// The payload of [`PLUGIN_EVENT_PUBLISHED`], version 1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct PluginEventPublishedV1 {
    /// The publishing plugin.
    pub plugin: String,
    /// The plugin's own event type (`acme_sync.run.finished`).
    #[serde(rename = "type")]
    pub event_type: String,
    /// What it is about, as the plugin named it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    /// The plugin's payload (untrusted content).
    pub data: serde_json::Value,
}

/// The payload of [`WEBHOOKS_DISABLED`], version 1.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct WebhooksDisabledV1 {
    /// The plugin whose deliveries were switched off.
    pub plugin: String,
    /// Why (`failing_24h`).
    pub reason: String,
    /// The admins to tell (the installing admin).
    #[schemars(with = "Vec<String>")]
    pub recipients: Vec<Uuid>,
}

/// The events this service registers, for `AppBuilder::events`.
#[must_use]
pub fn module_events() -> ModuleEvents {
    ModuleEvents {
        schema: SCHEMA,
        module: wrapt_plugins_api::MODULE,
        emitter: Emitter::Module,
        events: vec![
            EventSpec::new(PLUGIN_EVENT_PUBLISHED)
                .version::<PluginEventPublishedV1>(1)
                .webhook_public(),
            EventSpec::new(WEBHOOKS_DISABLED).version::<WebhooksDisabledV1>(1),
        ],
        describer: None,
    }
}

/// Where the consumer finds the service: the composition root hands a getter because the service
/// is built after the events registry.
pub type PluginsSource = Arc<dyn Fn() -> Option<Plugins> + Send + Sync>;

struct WebhookHandler {
    source: PluginsSource,
}

impl EventHandler for WebhookHandler {
    fn handle<'a>(
        &'a self,
        cx: &'a HandlerCtx,
        event: &'a wrapt_events::Event,
    ) -> futures_core::future::BoxFuture<'a, Result<(), HandlerError>> {
        Box::pin(async move {
            let Some(plugins) = (self.source)() else {
                // The service is not built yet: offer the event again at the next poll.
                return Err(HandlerError::Defer(
                    "the plugins service is not ready".into(),
                ));
            };
            plugins
                .enqueue_webhooks(cx.ctx(), event)
                .await
                .map_err(|e| HandlerError::Retryable(e.to_string()))
        })
    }
}

/// The built-in consumer `plugins.webhooks` on the public events feed: it queues one delivery per
/// enabled service plugin that consumes the event and may read its object. Registered once, with
/// a static name. It receives events as stored (`envelope_only`), so an upcaster can never keep
/// an event from it.
#[must_use]
pub fn webhook_consumer(source: PluginsSource) -> ConsumerSpec {
    ConsumerSpec::new(
        WEBHOOK_CONSUMER,
        EventFilter::All,
        Arc::new(WebhookHandler { source }),
    )
    .envelope_only()
}

/// A stable id for the plugin, the "id" of the subject of its events.
pub(crate) fn plugin_subject(plugin: &str) -> Result<Subject, PluginsError> {
    let digest = Sha256::digest(format!("workplace.plugin:{plugin}").as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    let reference = ExternalRef::new("plugin", plugin).map_err(|e| internal(&e))?;
    Ok(Subject {
        reference: Ref::External(reference),
        id: Uuid::from_bytes(bytes),
        version: None,
    })
}

fn invalid(pointer: &str, code: &str, message: &str) -> PluginsError {
    PluginsError::Invalid(vec![FieldError::new(pointer, code, message)])
}

/// The namespace a plugin's event types live in: the plugin id with `-` as `_`.
#[must_use]
pub fn event_namespace(plugin_id: &str) -> String {
    format!("{}.", plugin_id.replace('-', "_"))
}

impl Plugins {
    /// Publishes a plugin event in the caller's own transaction `tx` (a transaction of the
    /// plugins schema): it commits or rolls back with the caller's work, and a rolled back event
    /// is never delivered. The caller is the plugin's own token (its plugin id must be `id`) or
    /// an admin.
    ///
    /// # Errors
    /// See [`PluginServiceTier::publish_event`](wrapt_plugins_api::PluginServiceTier::publish_event).
    pub async fn publish_event_in(
        &self,
        cx: &Ctx,
        tx: &mut Tx,
        id: &str,
        req: PublishEventRequest,
    ) -> Result<PublishedEvent, PluginsError> {
        match &cx.principal().plugin_id {
            Some(own) if own == id => {}
            Some(_) => return Err(PluginsError::Forbidden),
            None => gate(cx, true)?,
        }
        let runtime = self
            .service_runtime()
            .ok_or(PluginsError::Unavailable)?
            .clone();
        let rows = repo::all(tx, false).await.map_err(sqlx_err)?;
        let row = rows
            .iter()
            .find(|r| r.id == id)
            .ok_or(PluginsError::NotFound)?;
        let service = self
            .approved_service_of(tx, row)
            .await?
            .ok_or(PluginsError::InvalidState("not_enabled"))?;
        // The type: approved, in the plugin's own namespace, and never a core event type.
        let ty = req.event_type.as_str();
        if !ty.starts_with(&event_namespace(id)) || runtime.registered_types.contains(ty) {
            return Err(invalid(
                "/type",
                "not_in_namespace",
                "A plugin publishes only event types in its own namespace, never a core type.",
            ));
        }
        if !service
            .manifest
            .permissions
            .events_publish
            .iter()
            .any(|t| t == ty)
        {
            return Err(invalid(
                "/type",
                "not_approved",
                "The event type is not in the plugin's approved events_publish.",
            ));
        }
        if !req.data.is_object() {
            return Err(invalid("/data", "not_object", "The data is a JSON object."));
        }
        let size = serde_json::to_vec(&req.data)
            .map_err(|e| internal(&e))?
            .len();
        if size > MAX_DATA_BYTES {
            return Err(invalid("/data", "too_large", "The data is at most 64 KiB."));
        }
        if req
            .subject
            .as_ref()
            .is_some_and(|s| s.chars().count() > MAX_SUBJECT_CHARS)
        {
            return Err(invalid(
                "/subject",
                "too_long",
                "The subject is at most 200 characters.",
            ));
        }
        if let Some(project) = req.project {
            let held = tier_repo::live_credential(tx, id)
                .await
                .map_err(sqlx_err)?
                .is_some_and(|c| c.project_ids.contains(&project));
            if !held {
                return Err(invalid(
                    "/project",
                    "not_held",
                    "The project is not one the plugin's token holds.",
                ));
            }
        }
        let payload = PluginEventPublishedV1 {
            plugin: id.to_owned(),
            event_type: req.event_type,
            subject: req.subject,
            data: req.data,
        };
        let draft = EventDraft::new(
            PLUGIN_EVENT_PUBLISHED,
            plugin_subject(id)?,
            &payload,
            AclSnapshot::org().in_project(req.project),
        )
        .map_err(|e| internal(&e))?;
        let event_id = runtime.events.emit(tx, draft).await.map_err(|e| match e {
            wrapt_events::EventsError::PayloadTooLarge { .. } => {
                invalid("/data", "too_large", "The data is at most 64 KiB.")
            }
            other => internal(&other),
        })?;
        Ok(PublishedEvent {
            event_id: event_id.as_uuid(),
        })
    }
}
