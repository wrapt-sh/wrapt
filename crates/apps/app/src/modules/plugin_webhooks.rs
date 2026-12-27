//! The Inbox item of a service plugin whose webhook deliveries were switched off (PL8 A5,
//! ADR-0006 "Webhook delivery"): `harness.plugin_webhooks_disabled`.
//!
//! The plugins service emits `plugins.plugin.webhooks_disabled` with the installing admin as the
//! recipient when a plugin's deliveries failed for 24 hours. The describer turns it into one
//! alert for that admin. The item names the plugin id and what to do, never a delivery body; it
//! has no subject entity (a plugin is not an entity of the graph).

use std::sync::Arc;

use wrapt_core::id::UserId;
use wrapt_plugins::{WEBHOOKS_DISABLED, WebhooksDisabledV1};
use wrapt_shell_api::{
    Channel, EventView, InboxClass, InboxDescriber, InboxDraft, InboxTypeSpec, Lifecycle,
    PrimaryAction, Severity,
};

/// The Inbox type.
pub const TYPE_ID: &str = "harness.plugin_webhooks_disabled";

/// The type: an alert the admin dismisses once the service is fixed.
#[must_use]
pub fn inbox_type() -> InboxTypeSpec {
    InboxTypeSpec {
        id: TYPE_ID,
        class: InboxClass::Alert,
        severity: Severity::Bad,
        lifecycle: Lifecycle::Event,
        group_key: None,
        default_channels: &[Channel::InApp, Channel::EmailImmediate],
        resolve_on: &[],
        rate_limit_per_hour: 20,
        done_allowed: true,
    }
}

/// The describer of the event.
#[must_use]
pub fn inbox_describer() -> (&'static str, Arc<dyn InboxDescriber>) {
    (WEBHOOKS_DISABLED, Arc::new(Disabled))
}

struct Disabled;

impl InboxDescriber for Disabled {
    fn describe(&self, event: &EventView) -> Vec<InboxDraft> {
        if event.event_type != WEBHOOKS_DISABLED {
            return Vec::new();
        }
        let Ok(p) = serde_json::from_value::<WebhooksDisabledV1>(event.payload.clone()) else {
            return Vec::new();
        };
        if p.recipients.is_empty() {
            return Vec::new();
        }
        vec![InboxDraft {
            project_id: None,
            type_id: TYPE_ID.to_owned(),
            recipients: p
                .recipients
                .iter()
                .copied()
                .map(UserId::from_uuid)
                .collect(),
            subject_ref: None,
            source_ref: None,
            title: format!(
                "Webhook deliveries to plugin {} were switched off",
                p.plugin
            ),
            body_md: format!(
                "Deliveries to plugin `{}` failed for 24 hours, so they were switched off and \
                 queued ones were cancelled. Fix the service, then retry a dead delivery of the \
                 plugin in the admin screen to switch them back on.",
                p.plugin
            ),
            due_at: None,
            group_vars: std::collections::BTreeMap::new(),
            primary_action: PrimaryAction::Open,
            dedupe_key: Some(format!("{TYPE_ID}:{}", p.plugin)),
            test: false,
        }]
    }
}
